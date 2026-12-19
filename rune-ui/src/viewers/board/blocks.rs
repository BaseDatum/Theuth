//! Headless BlockNote Yjs `"document-store"` block reader, code-block classifier, and excerpts index.
//!
//! Ports `crates/desktop/ui/src/components/board/blocks.ts`.
//!
//! Owned by lane `viewer-board`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use rune::{Cx, El};
use serde_json::Value;
use yrs::types::text::YChange;
use yrs::types::xml::XmlOut;
use yrs::{Any, Out, ReadTxn, Text, Transact, Xml, XmlElementRef, XmlFragment};

use crate::app::State;
use crate::session::model3d_card::parse_scene3d_json;
use crate::session::surface::parse::parse_spec;
use crate::viewers::board::anchors::{Anchor, parse_anchor};

/// Canonical Yjs `XmlFragment` name shared with `crates/document` and BlockNote.
pub const FRAGMENT: &str = "document-store";

/// Inline formatting flags on a text run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
}

/// One styled text run inside a block or link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineRun {
    pub text: String,
    pub styles: InlineStyle,
}

/// Inline content as BlockNote types it: styled text runs and links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text(InlineRun),
    Link {
        href: String,
        content: Vec<InlineRun>,
    },
}

/// One cell in a BlockNote table block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCell {
    pub content: Vec<Inline>,
    pub colspan: u32,
    pub rowspan: u32,
}

/// One row in a BlockNote table block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRow {
    pub cells: Vec<TableCell>,
}

/// Parsed table payload of a `table` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableContent {
    pub rows: Vec<TableRow>,
    pub header_rows: usize,
}

/// Typed BlockNote block variants read from the Yjs `"document-store"` `XmlFragment`.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockKind {
    Frontmatter { yaml: String },
    Heading { level: u8, content: Vec<Inline> },
    Paragraph { content: Vec<Inline> },
    BulletListItem { content: Vec<Inline> },
    NumberedListItem { content: Vec<Inline> },
    CheckListItem { checked: bool, content: Vec<Inline> },
    ToggleListItem { content: Vec<Inline> },
    Quote { content: Vec<Inline> },
    Divider,
    Table(TableContent),
    CodeBlock { language: String, content: Vec<Inline> },
    Image {
        url: String,
        caption: String,
        preview_width: Option<f32>,
    },
    File {
        url: String,
        name: String,
        caption: String,
        size: Option<u64>,
    },
    Unsupported { block_type: String, raw: String },
}

/// One BlockNote `blockContainer` node with its stable `id`, typed content, and nested children.
#[derive(Clone, Debug, PartialEq)]
pub struct DocBlock {
    pub id: String,
    pub kind: BlockKind,
    pub children: Vec<DocBlock>,
}

impl DocBlock {
    pub fn inline_content(&self) -> &[Inline] {
        match &self.kind {
            BlockKind::Heading { content, .. }
            | BlockKind::Paragraph { content }
            | BlockKind::BulletListItem { content }
            | BlockKind::NumberedListItem { content }
            | BlockKind::CheckListItem { content, .. }
            | BlockKind::ToggleListItem { content }
            | BlockKind::Quote { content }
            | BlockKind::CodeBlock { content, .. } => content,
            BlockKind::Frontmatter { .. }
            | BlockKind::Divider
            | BlockKind::Table(_)
            | BlockKind::Image { .. }
            | BlockKind::File { .. }
            | BlockKind::Unsupported { .. } => &[],
        }
    }

    pub fn is_frontmatter(&self) -> bool {
        matches!(self.kind, BlockKind::Frontmatter { .. })
    }

    pub fn is_list_item(&self) -> bool {
        matches!(
            self.kind,
            BlockKind::BulletListItem { .. }
                | BlockKind::NumberedListItem { .. }
                | BlockKind::CheckListItem { .. }
                | BlockKind::ToggleListItem { .. }
        )
    }

    pub fn list_tag(&self) -> Option<&'static str> {
        match self.kind {
            BlockKind::BulletListItem { .. } => Some("bulletListItem"),
            BlockKind::NumberedListItem { .. } => Some("numberedListItem"),
            BlockKind::CheckListItem { .. } => Some("checkListItem"),
            BlockKind::ToggleListItem { .. } => Some("toggleListItem"),
            _ => None,
        }
    }
}

/// Parsed props of a `json-render` `Excerpt` element (matches `ExcerptProps` in `Excerpt.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcerptProps {
    pub path: String,
    pub text: String,
    pub start: u32,
    pub lang: Option<String>,
    pub caption: Option<String>,
    pub mark: Vec<(u32, u32)>,
    pub symbol: Option<String>,
}

impl ExcerptProps {
    pub fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let path = obj.get("path")?.as_str()?.to_owned();
        let text = obj
            .get("text")
            .or_else(|| obj.get("code"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let start = obj
            .get("start")
            .or_else(|| obj.get("startLine"))
            .and_then(Value::as_u64)
            .map(|n| (n as u32).max(1))
            .unwrap_or(1);
        let lang = obj
            .get("lang")
            .or_else(|| obj.get("language"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let caption = obj
            .get("caption")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let symbol = obj
            .get("symbol")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut mark = Vec::new();
        if let Some(arr) = obj.get("mark").and_then(Value::as_array) {
            for item in arr {
                if let Some(pair) = item.as_array()
                    && pair.len() >= 2
                    && let (Some(a), Some(b)) = (pair[0].as_u64(), pair[1].as_u64())
                {
                    mark.push((a as u32, b as u32));
                } else if let Some(n) = item.as_u64() {
                    mark.push((n as u32, n as u32));
                }
            }
        }
        if let Some(arr) = obj.get("highlights").and_then(Value::as_array) {
            for item in arr {
                if let Some(n) = item.as_u64() {
                    mark.push((n as u32, n as u32));
                }
            }
        }
        Some(Self {
            path,
            text,
            start,
            lang,
            caption,
            mark,
            symbol,
        })
    }
}

/// Supported board diagram root types (71 §2.4, 123 §7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagramKind {
    Graph,
    Sequence,
    StateMachine,
    Entities,
    Swimlane,
    GraphDelta,
    Tree,
}

impl DiagramKind {
    pub fn from_root_type(ty: &str, props: &Value) -> Option<Self> {
        match ty {
            "Graph" => Some(Self::Graph),
            "Sequence" => Some(Self::Sequence),
            "StateMachine" => Some(Self::StateMachine),
            "Entities" => Some(Self::Entities),
            "Swimlane" => Some(Self::Swimlane),
            "GraphDelta" => Some(Self::GraphDelta),
            "Tree" | "TreeDiagram" => {
                // `Tree` only when drawn as nodes/org/nested; the list form is prose-width.
                let layout = props.get("layout").and_then(Value::as_str);
                if ty == "Tree" && matches!(layout, None | Some("list")) {
                    None
                } else {
                    Some(Self::Tree)
                }
            }
            _ => None,
        }
    }

    pub fn surface_kind(self) -> &'static str {
        match self {
            Self::Graph => "Graph",
            Self::Sequence => "Sequence",
            Self::StateMachine => "StateMachine",
            Self::Entities => "Entities",
            Self::Swimlane => "Swimlane",
            Self::GraphDelta => "GraphDelta",
            Self::Tree => "TreeDiagram",
        }
    }
}

/// A parsed board diagram root block.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagram {
    pub kind: DiagramKind,
    pub props: Value,
}

/// Classification of a `codeBlock` in the board reader (71 §2.2).
#[derive(Clone, Debug, PartialEq)]
pub enum CodeKind {
    Excerpt(ExcerptProps),
    Diagram(Diagram),
    Surface { code: String, is_model3d: bool },
    Invalid { code: String, error: String },
    Mermaid { code: String },
    Typst { code: String },
    Code { lang: String, text: String },
}

/// One top-level `Excerpt` block in document order — the code windows the side pane can show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardExcerpt {
    pub block_id: String,
    pub props: ExcerptProps,
    pub anchor: Anchor,
}

impl BoardExcerpt {
    pub fn line_range(&self) -> (u32, u32) {
        match &self.anchor {
            Anchor::Code {
                lines: Some(range), ..
            } => *range,
            _ => {
                let len = excerpt_lines(&self.props.text).len().max(1) as u32;
                (self.props.start, self.props.start + len - 1)
            }
        }
    }
}

/// Split an excerpt's `text` into lines matching `surface/parse.ts#excerptLines`.
pub fn excerpt_lines(text: &str) -> Vec<&str> {
    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    trimmed
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

/// Plain text of a block's inline content — the claim line a prose anchor pins with.
pub fn plain_text(content: &[Inline]) -> String {
    let mut out = String::new();
    for item in content {
        match item {
            Inline::Text(run) => out.push_str(&run.text),
            Inline::Link { content, .. } => {
                for run in content {
                    out.push_str(&run.text);
                }
            }
        }
    }
    out
}

/// Plain text of a slice of styled runs.
pub fn plain_text_runs(runs: &[InlineRun]) -> String {
    let mut out = String::new();
    for run in runs {
        out.push_str(&run.text);
    }
    out
}

/// Parse a simple YAML header field (`root: ...`) from a frontmatter block (71 §2.1).
pub fn parse_yaml_field(yaml: &str, key: &str) -> Option<String> {
    for raw_line in yaml.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line == "---" {
            continue;
        }
        let Some((k, rest)) = line.split_once(':') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let val = rest.trim();
        if val.is_empty() {
            return None;
        }
        if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
            if let Ok(unescaped) = serde_json::from_str::<String>(val) {
                return Some(unescaped);
            }
            return Some(val[1..val.len() - 1].to_owned());
        }
        if val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2 {
            return Some(val[1..val.len() - 1].replace("''", "'"));
        }
        return Some(val.to_owned());
    }
    None
}

/// `root:` from the leading frontmatter block (71 §2.1), for `code_locate` and "Open the file".
pub fn root_of(blocks: &[DocBlock]) -> Option<String> {
    match blocks.first()?.kind {
        BlockKind::Frontmatter { ref yaml } => parse_yaml_field(yaml, "root"),
        _ => None,
    }
}

/// The anchor a `code:` href carries, or `None` for any other link (or a malformed one).
pub fn code_anchor(href: &str) -> Option<Anchor> {
    let rest = href.strip_prefix("code:")?;
    parse_anchor(rest).ok()
}

/// `Excerpt(path, start, text)` -> `path#L<start>-L<start+lines-1>` (71 §2.3).
pub fn excerpt_anchor(p: &ExcerptProps) -> Anchor {
    let start = p.start.max(1);
    let count = excerpt_lines(&p.text).len().max(1) as u32;
    Anchor::Code {
        path: p.path.clone(),
        lines: Some((start, start + count - 1)),
    }
}

/// Classify a `codeBlock` by its language and parsed payload (71 §2.2).
pub fn classify_code(lang: &str, text: &str) -> CodeKind {
    let lang_trim = lang.trim();
    if lang_trim == "mermaid" || lang_trim == "mmd" {
        return CodeKind::Mermaid {
            code: text.to_owned(),
        };
    }
    if lang_trim == "typst" || lang_trim == "typ" {
        return CodeKind::Typst {
            code: text.to_owned(),
        };
    }
    if lang_trim == "model3d" {
        return match parse_scene3d_json(text) {
            Ok(_) => CodeKind::Surface {
                code: text.to_owned(),
                is_model3d: true,
            },
            Err(error) => CodeKind::Invalid {
                code: text.to_owned(),
                error,
            },
        };
    }
    if lang_trim != "json-render" && lang_trim != "jsonrender" {
        return CodeKind::Code {
            lang: lang_trim.to_owned(),
            text: text.to_owned(),
        };
    }
    let spec = match parse_spec(text, false) {
        Ok(s) => s,
        Err(error) => {
            return CodeKind::Invalid {
                code: text.to_owned(),
                error,
            };
        }
    };
    if let Some(root) = spec.elements.get(&spec.root) {
        if root.kind == "Excerpt"
            && let Some(props) = ExcerptProps::from_value(&root.props)
        {
            return CodeKind::Excerpt(props);
        }
        if let Some(kind) = DiagramKind::from_root_type(&root.kind, &root.props) {
            return CodeKind::Diagram(Diagram {
                kind,
                props: root.props.clone(),
            });
        }
    }
    CodeKind::Surface {
        code: text.to_owned(),
        is_model3d: false,
    }
}

/// Every top-level `Excerpt` block in document order — the code windows the side pane can show.
pub fn excerpts_of(blocks: &[DocBlock]) -> Vec<BoardExcerpt> {
    let mut out = Vec::new();
    for b in blocks {
        if let BlockKind::CodeBlock { language, content } = &b.kind {
            let text = plain_text(content);
            if let CodeKind::Excerpt(props) = classify_code(language, &text) {
                let anchor = excerpt_anchor(&props);
                out.push(BoardExcerpt {
                    block_id: b.id.clone(),
                    props,
                    anchor,
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Headless Yjs `"document-store"` XmlFragment reader + revision memoization
// ---------------------------------------------------------------------------

struct BlockCacheEntry {
    revision: u64,
    blocks: Arc<Vec<DocBlock>>,
}

thread_local! {
    static BLOCK_CACHE: RefCell<HashMap<String, BlockCacheEntry>> = RefCell::new(HashMap::new());
}

/// Memoize parsed `DocBlock`s by `(doc_id, channel.revision)` so `view()` never walks `yrs::XmlFragment`
/// on unchanged frames (CONTRACT §L.9 trap #7).
pub fn memoized_blocks(doc_id: &str, doc: &yrs::Doc, revision: u64) -> Arc<Vec<DocBlock>> {
    BLOCK_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(entry) = map.get(doc_id)
            && entry.revision == revision
        {
            return Arc::clone(&entry.blocks);
        }
        let blocks = Arc::new(read_blocks_from_doc(doc));
        if map.len() >= 64 && !map.contains_key(doc_id) {
            map.clear();
        }
        map.insert(
            doc_id.to_owned(),
            BlockCacheEntry {
                revision,
                blocks: Arc::clone(&blocks),
            },
        );
        blocks
    })
}

/// Read the top-level BlockNote blocks directly from `doc`'s `"document-store"` `XmlFragment`.
pub fn read_blocks_from_doc(doc: &yrs::Doc) -> Vec<DocBlock> {
    let frag = doc.get_or_insert_xml_fragment(FRAGMENT);
    let txn = doc.transact();
    let mut out = Vec::new();
    let mut synthetic_idx = 0usize;
    for child in frag.children(&txn) {
        if let XmlOut::Element(el) = child {
            match el.try_tag().map(|t| &**t) {
                Some("blockGroup") => {
                    read_block_group(&txn, &el, &mut out, &mut synthetic_idx);
                }
                Some("blockContainer") => {
                    if let Some(b) = read_block_container(&txn, &el, &mut synthetic_idx) {
                        out.push(b);
                    }
                }
                _ => {
                    if let Some(b) = read_bare_block_element(&txn, &el, &mut synthetic_idx) {
                        out.push(b);
                    }
                }
            }
        }
    }
    out
}

fn read_block_group<T: ReadTxn>(
    txn: &T,
    group: &XmlElementRef,
    out: &mut Vec<DocBlock>,
    synthetic_idx: &mut usize,
) {
    for child in group.children(txn) {
        if let XmlOut::Element(el) = child {
            match el.try_tag().map(|t| &**t) {
                Some("blockContainer") => {
                    if let Some(b) = read_block_container(txn, &el, synthetic_idx) {
                        out.push(b);
                    }
                }
                Some("blockGroup") => {
                    read_block_group(txn, &el, out, synthetic_idx);
                }
                _ => {
                    if let Some(b) = read_bare_block_element(txn, &el, synthetic_idx) {
                        out.push(b);
                    }
                }
            }
        }
    }
}

fn attr_str<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<String> {
    el.get_attribute(txn, name).map(|v| v.to_string(txn))
}

fn attr_u8<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<u8> {
    attr_str(txn, el, name)?.trim().parse::<u8>().ok()
}

fn attr_bool<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> bool {
    matches!(
        attr_str(txn, el, name).as_deref(),
        Some("true" | "1" | "yes")
    )
}

fn read_block_container<T: ReadTxn>(
    txn: &T,
    container: &XmlElementRef,
    synthetic_idx: &mut usize,
) -> Option<DocBlock> {
    let id = attr_str(txn, container, "id").unwrap_or_else(|| {
        *synthetic_idx += 1;
        format!("blk-{}", *synthetic_idx)
    });
    let mut kind: Option<BlockKind> = None;
    let mut children = Vec::new();

    for child in container.children(txn) {
        if let XmlOut::Element(el) = child {
            match el.try_tag().map(|t| &**t) {
                Some("blockGroup") => {
                    read_block_group(txn, &el, &mut children, synthetic_idx);
                }
                Some(_) if kind.is_none() => {
                    kind = Some(read_block_kind(txn, &el));
                }
                _ => {}
            }
        }
    }

    Some(DocBlock {
        id,
        kind: kind.unwrap_or(BlockKind::Paragraph {
            content: Vec::new(),
        }),
        children,
    })
}

fn read_bare_block_element<T: ReadTxn>(
    txn: &T,
    el: &XmlElementRef,
    synthetic_idx: &mut usize,
) -> Option<DocBlock> {
    let id = attr_str(txn, el, "id").unwrap_or_else(|| {
        *synthetic_idx += 1;
        format!("blk-{}", *synthetic_idx)
    });
    Some(DocBlock {
        id,
        kind: read_block_kind(txn, el),
        children: Vec::new(),
    })
}

fn read_block_kind<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> BlockKind {
    let tag = el.try_tag().map(|t| t.to_string()).unwrap_or_default();
    match tag.as_str() {
        "frontmatter" => {
            let yaml = attr_str(txn, el, "yaml").unwrap_or_else(|| read_element_plain_text(txn, el));
            BlockKind::Frontmatter { yaml }
        }
        "heading" => {
            let level = attr_u8(txn, el, "level").unwrap_or(1).clamp(1, 3);
            let content = read_inlines(txn, el);
            BlockKind::Heading { level, content }
        }
        "paragraph" => BlockKind::Paragraph {
            content: read_inlines(txn, el),
        },
        "bulletListItem" => BlockKind::BulletListItem {
            content: read_inlines(txn, el),
        },
        "numberedListItem" => BlockKind::NumberedListItem {
            content: read_inlines(txn, el),
        },
        "checkListItem" => BlockKind::CheckListItem {
            checked: attr_bool(txn, el, "checked"),
            content: read_inlines(txn, el),
        },
        "toggleListItem" => BlockKind::ToggleListItem {
            content: read_inlines(txn, el),
        },
        "quote" | "blockquote" => BlockKind::Quote {
            content: read_inlines(txn, el),
        },
        "divider" | "horizontalRule" => BlockKind::Divider,
        "codeBlock" => {
            let language = attr_str(txn, el, "language").unwrap_or_default();
            let raw_text = read_element_plain_text(txn, el);
            let content = if raw_text.is_empty() {
                Vec::new()
            } else {
                vec![Inline::Text(InlineRun {
                    text: raw_text,
                    styles: InlineStyle::default(),
                })]
            };
            BlockKind::CodeBlock { language, content }
        }
        "table" => BlockKind::Table(read_table(txn, el)),
        "image" => {
            let url = attr_str(txn, el, "url").unwrap_or_default();
            let caption = attr_str(txn, el, "caption").unwrap_or_default();
            let preview_width = attr_str(txn, el, "previewWidth")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|w| w.is_finite() && *w > 0.0);
            BlockKind::Image {
                url,
                caption,
                preview_width,
            }
        }
        "file" => {
            let url = attr_str(txn, el, "url").unwrap_or_default();
            let name = attr_str(txn, el, "name").unwrap_or_default();
            let caption = attr_str(txn, el, "caption").unwrap_or_default();
            let size = attr_str(txn, el, "size").and_then(|s| s.trim().parse::<u64>().ok());
            BlockKind::File {
                url,
                name,
                caption,
                size,
            }
        }
        other => {
            let text = read_element_plain_text(txn, el);
            BlockKind::Unsupported {
                block_type: other.to_owned(),
                raw: text,
            }
        }
    }
}

fn read_element_plain_text<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> String {
    let mut out = String::new();
    for child in el.children(txn) {
        match child {
            XmlOut::Text(t) => {
                out.push_str(&crate::viewers::editor::blocks::xml_text_plain(txn, &t))
            }
            XmlOut::Element(sub) => out.push_str(&read_element_plain_text(txn, &sub)),
            XmlOut::Fragment(_) => {}
        }
    }
    out
}

fn read_inlines<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> Vec<Inline> {
    let mut out = Vec::new();
    for child in el.children(txn) {
        match child {
            XmlOut::Text(t) => {
                for diff in t.diff(txn, YChange::identity) {
                    let text_str = match diff.insert {
                        Out::Any(Any::String(s)) => s.to_string(),
                        _ => continue,
                    };
                    if text_str.is_empty() {
                        continue;
                    }
                    let mut styles = InlineStyle::default();
                    let mut link_href: Option<String> = None;
                    if let Some(attrs) = diff.attributes.as_deref() {
                        for (k, v) in attrs.iter() {
                            match k.as_ref() {
                                "bold" | "strong" => styles.bold = attr_is_truthy(v),
                                "italic" | "em" => styles.italic = attr_is_truthy(v),
                                "underline" | "u" => styles.underline = attr_is_truthy(v),
                                "strike" | "strikethrough" | "s" => styles.strike = attr_is_truthy(v),
                                "code" => styles.code = attr_is_truthy(v),
                                "link" => {
                                    link_href = extract_link_href(v);
                                }
                                _ => {}
                            }
                        }
                    }
                    let run = InlineRun {
                        text: text_str,
                        styles,
                    };
                    if let Some(href) = link_href {
                        // Merge adjacent runs sharing the exact same link href.
                        if let Some(Inline::Link {
                            href: prev_href,
                            content,
                        }) = out.last_mut()
                            && prev_href == &href
                        {
                            content.push(run);
                        } else {
                            out.push(Inline::Link {
                                href,
                                content: vec![run],
                            });
                        }
                    } else {
                        out.push(Inline::Text(run));
                    }
                }
            }
            XmlOut::Element(sub) => {
                let tag = sub.try_tag().map(|t| t.to_string()).unwrap_or_default();
                if tag == "a" || tag == "link" {
                    let href = attr_str(txn, &sub, "href").unwrap_or_default();
                    let nested = read_inlines(txn, &sub);
                    let mut runs = Vec::new();
                    for item in nested {
                        match item {
                            Inline::Text(r) => runs.push(r),
                            Inline::Link { content, .. } => runs.extend(content),
                        }
                    }
                    if !href.is_empty() {
                        out.push(Inline::Link {
                            href,
                            content: runs,
                        });
                    } else {
                        for r in runs {
                            out.push(Inline::Text(r));
                        }
                    }
                } else {
                    let mut nested = read_inlines(txn, &sub);
                    let apply = |st: &mut InlineStyle| match tag.as_str() {
                        "code" => st.code = true,
                        "strong" | "b" | "bold" => st.bold = true,
                        "em" | "i" | "italic" => st.italic = true,
                        "u" | "underline" => st.underline = true,
                        "s" | "del" | "strike" | "strikethrough" => st.strike = true,
                        _ => {}
                    };
                    for item in &mut nested {
                        match item {
                            Inline::Text(r) => apply(&mut r.styles),
                            Inline::Link { content, .. } => {
                                for r in content {
                                    apply(&mut r.styles);
                                }
                            }
                        }
                    }
                    out.extend(nested);
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
    out
}

fn attr_is_truthy(v: &Any) -> bool {
    match v {
        Any::Null | Any::Undefined => false,
        Any::Bool(b) => *b,
        _ => true,
    }
}

fn extract_link_href(v: &Any) -> Option<String> {
    match v {
        Any::String(s) if !s.is_empty() => Some(s.to_string()),
        Any::Map(m) => match m.get("href") {
            Some(Any::String(s)) if !s.is_empty() => Some(s.to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn read_table<T: ReadTxn>(txn: &T, table_el: &XmlElementRef) -> TableContent {
    let mut rows = Vec::new();
    let mut header_rows = attr_str(txn, table_el, "headerRows")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    let mut row_elements = Vec::new();
    for child in table_el.children(txn) {
        if let XmlOut::Element(el) = child {
            match el.try_tag().map(|t| &**t) {
                Some("tableRow") => row_elements.push(el),
                Some("tableContent") | Some("tbody") | Some("thead") => {
                    for sub in el.children(txn) {
                        if let XmlOut::Element(r) = sub
                            && r.try_tag().map(|t| &**t) == Some("tableRow")
                        {
                            row_elements.push(r);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    for (idx, row_el) in row_elements.iter().enumerate() {
        let mut cells = Vec::new();
        let mut all_headers = true;
        let mut any_cell = false;
        for cell_node in row_el.children(txn) {
            if let XmlOut::Element(cell_el) = cell_node {
                let tag = cell_el.try_tag().map(|t| t.to_string()).unwrap_or_default();
                if tag != "tableCell" && tag != "tableHeader" {
                    continue;
                }
                any_cell = true;
                if tag != "tableHeader" {
                    all_headers = false;
                }
                let colspan = attr_str(txn, &cell_el, "colspan")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(1)
                    .max(1);
                let rowspan = attr_str(txn, &cell_el, "rowspan")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(1)
                    .max(1);
                let content = read_inlines(txn, &cell_el);
                cells.push(TableCell {
                    content,
                    colspan,
                    rowspan,
                });
            }
        }
        if any_cell && all_headers && idx == header_rows {
            header_rows += 1;
        }
        rows.push(TableRow { cells });
    }

    TableContent { rows, header_rows }
}

/// Frozen seam function: render the board blocks for `doc_id`.
pub fn view_blocks(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    crate::viewers::board::board_reader::view_doc_blocks(s, cx, doc_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::{Transact, XmlElementPrelim};

    #[test]
    fn decodes_image_and_file_blocks_from_yjs() {
        let doc = yrs::Doc::new();
        let frag = doc.get_or_insert_xml_fragment(FRAGMENT);
        {
            let mut txn = doc.transact_mut();
            let group = frag.push_back(&mut txn, XmlElementPrelim::empty("blockGroup"));
            let c1 = group.push_back(&mut txn, XmlElementPrelim::empty("blockContainer"));
            c1.insert_attribute(&mut txn, "id", "img-1");
            let img = c1.push_back(&mut txn, XmlElementPrelim::empty("image"));
            img.insert_attribute(&mut txn, "url", "attachments/slide-chart.png");
            img.insert_attribute(&mut txn, "caption", "Q3 Slide Chart");
            img.insert_attribute(&mut txn, "previewWidth", "640");

            let c2 = group.push_back(&mut txn, XmlElementPrelim::empty("blockContainer"));
            c2.insert_attribute(&mut txn, "id", "file-1");
            let file = c2.push_back(&mut txn, XmlElementPrelim::empty("file"));
            file.insert_attribute(&mut txn, "url", "attachments/deck.pptx");
            file.insert_attribute(&mut txn, "name", "deck.pptx");
            file.insert_attribute(&mut txn, "size", "42000");
        }

        let blocks = read_blocks_from_doc(&doc);
        assert_eq!(blocks.len(), 2);
        match &blocks[0].kind {
            BlockKind::Image {
                url,
                caption,
                preview_width,
            } => {
                assert_eq!(url, "attachments/slide-chart.png");
                assert_eq!(caption, "Q3 Slide Chart");
                assert_eq!(*preview_width, Some(640.0));
            }
            other => panic!("expected BlockKind::Image, got {other:?}"),
        }
        match &blocks[1].kind {
            BlockKind::File {
                url,
                name,
                size,
                ..
            } => {
                assert_eq!(url, "attachments/deck.pptx");
                assert_eq!(name, "deck.pptx");
                assert_eq!(*size, Some(42000));
            }
            other => panic!("expected BlockKind::File, got {other:?}"),
        }
    }
}
