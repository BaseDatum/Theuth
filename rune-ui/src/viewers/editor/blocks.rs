//! Block model, `yrs::XmlFragment` (`"document-store"`) decoding/encoding, revision cache,
//! Yjs mutations, undo/redo stacks, Markdown auto-shortcuts, and `/` slash-command catalog.
//!
//! Ports `packages/documents/src/schema.ts` and block-level helpers from `Editor.tsx`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use rune::Tx;
use yrs::types::text::YChange;
use yrs::types::xml::XmlOut;
use yrs::{
    Any, Out, ReadTxn, Text as _, Transact as _, TransactionMut, Xml as _, XmlElementPrelim,
    XmlElementRef, XmlFragment as _, XmlTextPrelim, XmlTextRef,
};

use crate::app::State;
use crate::doc_sync::{self, DocOrigin};
use crate::viewers::editor::DocEditorInstance;

/// Fragment name shared across desktop, engine, and MCP (`packages/documents/src/schema.ts`).
pub const DOCUMENT_STORE_FRAGMENT: &str = "document-store";

/// Frozen seam (`CONTRACT.md`): block kind variants matching the BlockNote / Yjs schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocBlockKind {
    Paragraph,
    Heading(u8),
    BulletListItem,
    NumberedListItem,
    CheckListItem { checked: bool },
    Quote,
    CodeBlock { language: String },
    Frontmatter,
    Image { url: String, caption: String },
    File { url: String, name: String, size: u64 },
    Table,
    Divider,
}

/// Frozen seam (`CONTRACT.md`): one decoded document block.
#[derive(Clone, Debug)]
pub struct DocBlock {
    pub id: String,
    pub kind: DocBlockKind,
    pub text: String,
    pub indent: u8,
    pub children: Vec<DocBlock>,
}

/// Inline text marks decoded from Yjs `XmlText` formatting deltas (BlockNote / ProseMirror marks).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditorInlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

impl EditorInlineStyle {
    pub fn is_plain(&self) -> bool {
        !self.bold
            && !self.italic
            && !self.underline
            && !self.strike
            && !self.code
            && self.link.is_none()
    }
}

/// A styled UTF-8 byte range inside `DocBlock.text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorInlineRun {
    pub start: usize,
    pub end: usize,
    pub style: EditorInlineStyle,
}

/// Extra per-block metadata not carried directly on the frozen `DocBlock` struct
/// (e.g. image preview width, file caption, table cells, alignment, text/bg color, inline runs).
#[derive(Clone, Debug, Default)]
pub struct BlockExtra {
    pub preview_width: Option<f32>,
    pub file_caption: Option<String>,
    pub table_rows: Vec<Vec<String>>,
    pub text_alignment: Option<String>,
    pub text_color: Option<String>,
    pub background_color: Option<String>,
    pub inline_runs: Vec<EditorInlineRun>,
}

#[derive(Clone, Debug)]
struct BlockCacheEntry {
    revision: u64,
    blocks: Vec<DocBlock>,
    extras: HashMap<String, BlockExtra>,
}

#[derive(Clone, Debug, Default)]
struct UndoStack {
    undo: Vec<Vec<DocBlock>>,
    redo: Vec<Vec<DocBlock>>,
}

const MAX_UNDO_DEPTH: usize = 100;

thread_local! {
    static BLOCK_CACHE: RefCell<HashMap<String, BlockCacheEntry>> = RefCell::new(HashMap::new());
    static UNDO_STACKS: RefCell<HashMap<String, UndoStack>> = RefCell::new(HashMap::new());
    static NEXT_BLOCK_SEQ: RefCell<u64> = RefCell::new(1);
}

/// Generate a deterministic-format unique block ID compatible with BlockNote UUID/short IDs.
pub fn next_block_id() -> String {
    let seq = NEXT_BLOCK_SEQ.with(|c| {
        let mut v = c.borrow_mut();
        let cur = *v;
        *v = cur.wrapping_add(1);
        cur
    });
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("blk-{:x}-{:x}", nanos ^ (seq.wrapping_mul(0x9e37_79b9)), seq)
}

/// Frozen seam (`CONTRACT.md`): decode `yrs::Doc`'s `"document-store"` `XmlFragment` into `Vec<DocBlock>`.
pub fn decode_blocks(ydoc: &yrs::Doc) -> Vec<DocBlock> {
    let (blocks, _) = decode_blocks_with_extras(ydoc);
    blocks
}

/// Decode `yrs::Doc`'s `"document-store"` `XmlFragment` into `(blocks, extras)`.
pub fn decode_blocks_with_extras(ydoc: &yrs::Doc) -> (Vec<DocBlock>, HashMap<String, BlockExtra>) {
    let frag = ydoc.get_or_insert_xml_fragment(DOCUMENT_STORE_FRAGMENT);
    let txn = ydoc.transact();
    let mut extras = HashMap::new();
    let mut out = Vec::new();
    let mut fallback_idx = 0usize;

    for child in frag.children(&txn) {
        if let XmlOut::Element(el) = child {
            match el.try_tag().map(|t| &**t) {
                Some("blockGroup") => {
                    decode_block_group(&txn, &el, 0, &mut out, &mut extras, &mut fallback_idx);
                }
                Some("blockContainer") => {
                    if let Some(block) =
                        decode_block_container(&txn, &el, 0, &mut extras, &mut fallback_idx)
                    {
                        out.push(block);
                    }
                }
                Some(_) => {
                    if let Some(block) =
                        decode_content_element(&txn, &el, None, 0, &mut extras, &mut fallback_idx)
                    {
                        out.push(block);
                    }
                }
                None => {}
            }
        }
    }

    (out, extras)
}

fn decode_block_group<T: ReadTxn>(
    txn: &T,
    group: &XmlElementRef,
    indent: u8,
    out: &mut Vec<DocBlock>,
    extras: &mut HashMap<String, BlockExtra>,
    fallback_idx: &mut usize,
) {
    for child in group.children(txn) {
        if let XmlOut::Element(el) = child {
            match el.try_tag().map(|t| &**t) {
                Some("blockContainer") => {
                    if let Some(block) =
                        decode_block_container(txn, &el, indent, extras, fallback_idx)
                    {
                        out.push(block);
                    }
                }
                Some("blockGroup") => {
                    decode_block_group(
                        txn,
                        &el,
                        indent.saturating_add(1),
                        out,
                        extras,
                        fallback_idx,
                    );
                }
                Some(_) => {
                    if let Some(block) =
                        decode_content_element(txn, &el, None, indent, extras, fallback_idx)
                    {
                        out.push(block);
                    }
                }
                None => {}
            }
        }
    }
}

fn decode_block_container<T: ReadTxn>(
    txn: &T,
    container: &XmlElementRef,
    indent: u8,
    extras: &mut HashMap<String, BlockExtra>,
    fallback_idx: &mut usize,
) -> Option<DocBlock> {
    let container_id = container
        .get_attribute(txn, "id")
        .map(|v| v.to_string(txn))
        .filter(|s| !s.is_empty());

    let mut content_block: Option<DocBlock> = None;
    let mut children = Vec::new();

    for child in container.children(txn) {
        if let XmlOut::Element(el) = child {
            if el.try_tag().map(|t| &**t) == Some("blockGroup") {
                decode_block_group(
                    txn,
                    &el,
                    indent.saturating_add(1),
                    &mut children,
                    extras,
                    fallback_idx,
                );
            } else if content_block.is_none() {
                content_block = decode_content_element(
                    txn,
                    &el,
                    container_id.as_deref(),
                    indent,
                    extras,
                    fallback_idx,
                );
            }
        }
    }

    if let Some(mut b) = content_block {
        b.children = children;
        Some(b)
    } else if !children.is_empty() {
        let id = container_id.unwrap_or_else(|| {
            *fallback_idx += 1;
            format!("b-{}", *fallback_idx)
        });
        Some(DocBlock {
            id,
            kind: DocBlockKind::Paragraph,
            text: String::new(),
            indent,
            children,
        })
    } else {
        None
    }
}

fn attr_str<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> Option<String> {
    el.get_attribute(txn, name).map(|v| v.to_string(txn))
}

fn attr_bool<T: ReadTxn>(txn: &T, el: &XmlElementRef, name: &str) -> bool {
    match attr_str(txn, el, name).as_deref() {
        Some("true") | Some("1") | Some("yes") => true,
        _ => false,
    }
}

/// Extract plain text from a `yrs::XmlTextRef` without XML-serialized formatting tags.
///
/// `XmlTextRef::get_string` serializes Yjs text formatting attributes as XML markup
/// (e.g. `<code>stop</code>`), so readers and word counters must walk `diff(YChange::identity)`
/// instead.
pub fn xml_text_plain<T: ReadTxn>(txn: &T, t: &XmlTextRef) -> String {
    let mut out = String::new();
    for diff in t.diff(txn, YChange::identity) {
        if let Out::Any(Any::String(s)) = diff.insert {
            out.push_str(&s);
        }
    }
    out
}

fn attr_any_truthy(v: &Any) -> bool {
    match v {
        Any::Null | Any::Undefined => false,
        Any::Bool(b) => *b,
        _ => true,
    }
}

fn attr_any_href(v: &Any) -> Option<String> {
    match v {
        Any::String(s) if !s.is_empty() => Some(s.to_string()),
        Any::Map(m) => match m.get("href") {
            Some(Any::String(s)) if !s.is_empty() => Some(s.to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn merge_inline_style(base: &EditorInlineStyle, overlay: &EditorInlineStyle) -> EditorInlineStyle {
    EditorInlineStyle {
        bold: base.bold || overlay.bold,
        italic: base.italic || overlay.italic,
        underline: base.underline || overlay.underline,
        strike: base.strike || overlay.strike,
        code: base.code || overlay.code,
        link: overlay.link.clone().or_else(|| base.link.clone()),
    }
}

fn push_inline_run(runs: &mut Vec<EditorInlineRun>, start: usize, end: usize, style: EditorInlineStyle) {
    if end <= start || style.is_plain() {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.end == start
        && last.style == style
    {
        last.end = end;
    } else {
        runs.push(EditorInlineRun { start, end, style });
    }
}

fn extract_inline_rec<T: ReadTxn>(
    txn: &T,
    el: &XmlElementRef,
    inherited: &EditorInlineStyle,
    buf: &mut String,
    runs: &mut Vec<EditorInlineRun>,
) {
    for child in el.children(txn) {
        match child {
            XmlOut::Text(t) => {
                for diff in t.diff(txn, YChange::identity) {
                    let Out::Any(Any::String(s)) = diff.insert else {
                        continue;
                    };
                    if s.is_empty() {
                        continue;
                    }
                    let mut st = inherited.clone();
                    if let Some(attrs) = diff.attributes.as_deref() {
                        for (k, v) in attrs.iter() {
                            match k.as_ref() {
                                "bold" | "strong" => st.bold = st.bold || attr_any_truthy(v),
                                "italic" | "em" => st.italic = st.italic || attr_any_truthy(v),
                                "underline" | "u" => {
                                    st.underline = st.underline || attr_any_truthy(v)
                                }
                                "strike" | "strikethrough" | "s" => {
                                    st.strike = st.strike || attr_any_truthy(v)
                                }
                                "code" => st.code = st.code || attr_any_truthy(v),
                                "link" | "a" => {
                                    if let Some(href) = attr_any_href(v) {
                                        st.link = Some(href);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    let start = buf.len();
                    buf.push_str(&s);
                    let end = buf.len();
                    push_inline_run(runs, start, end, st);
                }
            }
            XmlOut::Element(sub) => {
                let tag = sub.try_tag();
                match tag.map(|t| &**t) {
                    Some("hardBreak") | Some("br") => buf.push('\n'),
                    Some("link") | Some("a") => {
                        let href = attr_str(txn, &sub, "href").unwrap_or_default();
                        let mut next = inherited.clone();
                        if !href.is_empty() {
                            next.link = Some(href.clone());
                        }
                        let before = buf.len();
                        extract_inline_rec(txn, &sub, &next, buf, runs);
                        if buf.len() == before && !href.is_empty() {
                            let start = buf.len();
                            buf.push_str(&href);
                            let end = buf.len();
                            push_inline_run(runs, start, end, next);
                        }
                    }
                    Some("code") => {
                        let mut next = inherited.clone();
                        next.code = true;
                        extract_inline_rec(txn, &sub, &next, buf, runs);
                    }
                    Some("strong") | Some("b") | Some("bold") => {
                        let mut next = inherited.clone();
                        next.bold = true;
                        extract_inline_rec(txn, &sub, &next, buf, runs);
                    }
                    Some("em") | Some("i") | Some("italic") => {
                        let mut next = inherited.clone();
                        next.italic = true;
                        extract_inline_rec(txn, &sub, &next, buf, runs);
                    }
                    Some("u") | Some("underline") => {
                        let mut next = inherited.clone();
                        next.underline = true;
                        extract_inline_rec(txn, &sub, &next, buf, runs);
                    }
                    Some("s") | Some("del") | Some("strike") | Some("strikethrough") => {
                        let mut next = inherited.clone();
                        next.strike = true;
                        extract_inline_rec(txn, &sub, &next, buf, runs);
                    }
                    _ => extract_inline_rec(txn, &sub, inherited, buf, runs),
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
}

fn extract_inline_content<T: ReadTxn>(
    txn: &T,
    el: &XmlElementRef,
) -> (String, Vec<EditorInlineRun>) {
    let mut buf = String::new();
    let mut runs = Vec::new();
    let base = EditorInlineStyle::default();
    extract_inline_rec(txn, el, &base, &mut buf, &mut runs);
    (buf, runs)
}

fn extract_inline_text<T: ReadTxn>(txn: &T, el: &XmlElementRef) -> String {
    let (buf, _) = extract_inline_content(txn, el);
    buf
}

/// Parse simple inline HTML formatting tags (`<code>`, `<strong>`/`<b>`, `<em>`/`<i>`,
/// `<u>`, `<s>`/`<del>`) into plain text + `EditorInlineRun`s when a block has no decoded
/// Yjs inline runs. Returns `None` if no supported tag pair is found.
pub fn parse_inline_html_fallback(raw: &str) -> Option<(String, Vec<EditorInlineRun>)> {
    if !raw.contains('<') {
        return None;
    }
    const TAGS: &[(&str, &str)] = &[
        ("<code>", "</code>"),
        ("<strong>", "</strong>"),
        ("<b>", "</b>"),
        ("<em>", "</em>"),
        ("<i>", "</i>"),
        ("<u>", "</u>"),
        ("<s>", "</s>"),
        ("<del>", "</del>"),
    ];
    let mut matched_any = false;
    let mut out = String::with_capacity(raw.len());
    let mut runs = Vec::new();
    let mut stack: Vec<(&str, EditorInlineStyle)> = Vec::new();
    let mut i = 0usize;
    let bytes = raw.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rest = &raw[i..];
            // Check closing tag matching top of stack first.
            if let Some((expected_close, _)) = stack.last()
                && rest.starts_with(expected_close)
            {
                i += expected_close.len();
                stack.pop();
                continue;
            }
            // Check opening tag with a matching closing tag later in the string.
            let mut opened = false;
            for &(open_tag, close_tag) in TAGS {
                if rest.starts_with(open_tag) && rest[open_tag.len()..].contains(close_tag) {
                    let mut st = EditorInlineStyle::default();
                    match open_tag {
                        "<code>" => st.code = true,
                        "<strong>" | "<b>" => st.bold = true,
                        "<em>" | "<i>" => st.italic = true,
                        "<u>" => st.underline = true,
                        "<s>" | "<del>" => st.strike = true,
                        _ => {}
                    }
                    stack.push((close_tag, st));
                    i += open_tag.len();
                    matched_any = true;
                    opened = true;
                    break;
                }
            }
            if opened {
                continue;
            }
        }
        // Advance at least one UTF-8 char (up to the next '<').
        let step = raw[i..].chars().next().map_or(1, char::len_utf8);
        let next_lt = raw[i + step..]
            .find('<')
            .map(|d| i + step + d)
            .unwrap_or(raw.len());
        let chunk = &raw[i..next_lt];
        let start = out.len();
        out.push_str(chunk);
        let end = out.len();
        if !stack.is_empty() {
            let mut combined = EditorInlineStyle::default();
            for (_, st) in &stack {
                combined = merge_inline_style(&combined, st);
            }
            push_inline_run(&mut runs, start, end, combined);
        }
        i = next_lt;
    }

    if matched_any {
        Some((out, runs))
    } else {
        None
    }
}

fn decode_table_rows<T: ReadTxn>(txn: &T, table_el: &XmlElementRef) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for child in table_el.children(txn) {
        if let XmlOut::Element(el) = child {
            match el.try_tag().map(|t| &**t) {
                Some("tableRow") | Some("tr") => {
                    let mut cells = Vec::new();
                    for cell_child in el.children(txn) {
                        if let XmlOut::Element(cell_el) = cell_child {
                            cells.push(extract_inline_text(txn, &cell_el));
                        }
                    }
                    rows.push(cells);
                }
                Some("tableContent") | Some("tbody") | Some("thead") => {
                    rows.extend(decode_table_rows(txn, &el));
                }
                _ => {}
            }
        }
    }
    rows
}

fn decode_content_element<T: ReadTxn>(
    txn: &T,
    el: &XmlElementRef,
    container_id: Option<&str>,
    indent: u8,
    extras: &mut HashMap<String, BlockExtra>,
    fallback_idx: &mut usize,
) -> Option<DocBlock> {
    let tag = el.try_tag()?;
    let id = container_id
        .map(str::to_owned)
        .or_else(|| attr_str(txn, el, "id").filter(|s| !s.is_empty()))
        .unwrap_or_else(|| {
            *fallback_idx += 1;
            format!("b-{}", *fallback_idx)
        });

    let mut extra = BlockExtra::default();
    let (kind, text) = match tag.as_ref() {
        "paragraph" => {
            let (t, runs) = extract_inline_content(txn, el);
            extra.inline_runs = runs;
            (DocBlockKind::Paragraph, t)
        }
        "heading" => {
            let level = attr_str(txn, el, "level")
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(1)
                .clamp(1, 3);
            let (t, runs) = extract_inline_content(txn, el);
            extra.inline_runs = runs;
            (DocBlockKind::Heading(level), t)
        }
        "bulletListItem" => {
            let (t, runs) = extract_inline_content(txn, el);
            extra.inline_runs = runs;
            (DocBlockKind::BulletListItem, t)
        }
        "numberedListItem" => {
            let (t, runs) = extract_inline_content(txn, el);
            extra.inline_runs = runs;
            (DocBlockKind::NumberedListItem, t)
        }
        "checkListItem" => {
            let (t, runs) = extract_inline_content(txn, el);
            extra.inline_runs = runs;
            (
                DocBlockKind::CheckListItem {
                    checked: attr_bool(txn, el, "checked"),
                },
                t,
            )
        }
        "quote" | "blockquote" => {
            let (t, runs) = extract_inline_content(txn, el);
            extra.inline_runs = runs;
            (DocBlockKind::Quote, t)
        }
        "codeBlock" => {
            let language = attr_str(txn, el, "language")
                .unwrap_or_else(|| "text".to_owned());
            (DocBlockKind::CodeBlock { language }, extract_inline_text(txn, el))
        }
        "frontmatter" => {
            let yaml = attr_str(txn, el, "yaml")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| extract_inline_text(txn, el));
            (DocBlockKind::Frontmatter, yaml)
        }
        "image" => {
            let url = attr_str(txn, el, "url").unwrap_or_default();
            let caption = attr_str(txn, el, "caption").unwrap_or_default();
            if let Some(pw) = attr_str(txn, el, "previewWidth").and_then(|s| s.parse::<f32>().ok())
            {
                if pw > 0.0 {
                    extra.preview_width = Some(pw);
                }
            }
            (DocBlockKind::Image { url, caption }, String::new())
        }
        "file" => {
            let url = attr_str(txn, el, "url").unwrap_or_default();
            let name = attr_str(txn, el, "name").unwrap_or_default();
            let size = attr_str(txn, el, "size")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            extra.file_caption = attr_str(txn, el, "caption").filter(|s| !s.is_empty());
            (DocBlockKind::File { url, name, size }, String::new())
        }
        "table" => {
            let rows = decode_table_rows(txn, el);
            let flat = if rows.is_empty() {
                extract_inline_text(txn, el)
            } else {
                rows.iter()
                    .map(|r| r.join(" | "))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            extra.table_rows = rows;
            (DocBlockKind::Table, flat)
        }
        "divider" | "horizontalRule" | "hr" => (DocBlockKind::Divider, String::new()),
        _ => {
            let (t, runs) = extract_inline_content(txn, el);
            extra.inline_runs = runs;
            (DocBlockKind::Paragraph, t)
        }
    };

    extra.text_alignment = attr_str(txn, el, "textAlignment")
        .filter(|s| matches!(s.as_str(), "left" | "center" | "right" | "justify"));
    extra.text_color = attr_str(txn, el, "textColor")
        .filter(|s| !s.is_empty() && s != "default");
    extra.background_color = attr_str(txn, el, "backgroundColor")
        .filter(|s| !s.is_empty() && s != "default");

    if extra.preview_width.is_some()
        || extra.file_caption.is_some()
        || !extra.table_rows.is_empty()
        || extra.text_alignment.is_some()
        || extra.text_color.is_some()
        || extra.background_color.is_some()
        || !extra.inline_runs.is_empty()
    {
        extras.insert(id.clone(), extra);
    }

    Some(DocBlock {
        id,
        kind,
        text,
        indent,
        children: Vec::new(),
    })
}

/// Return cached decoded blocks for `doc_id`, re-decoding `yrs::XmlFragment` ONLY when
/// `DocChannel.revision` changes (CRITICAL RUNE PERF RULE).
pub fn cached_blocks(s: &State, doc_id: &str) -> Vec<DocBlock> {
    let channel_rev = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|c| c.revision)
        .unwrap_or(0);

    // Check thread-local revision cache first.
    if let Some(hit) = BLOCK_CACHE.with(|c| {
        let map = c.borrow();
        map.get(doc_id).and_then(|entry| {
            if entry.revision == channel_rev {
                Some(entry.blocks.clone())
            } else {
                None
            }
        })
    }) {
        return hit;
    }

    // If DocChannel is open, decode from yrs::Doc and populate cache.
    if let Some((decoded, extras)) =
        doc_sync::with_doc(s, doc_id, |ydoc| decode_blocks_with_extras(ydoc))
    {
        let blocks = if decoded.is_empty() {
            // Fall back to DocEditorInstance.blocks if channel hasn't hydrated yet.
            s.viewers
                .editor
                .docs
                .get(doc_id)
                .map(|inst| inst.blocks.clone())
                .unwrap_or_default()
        } else {
            decoded
        };
        BLOCK_CACHE.with(|c| {
            c.borrow_mut().insert(
                doc_id.to_owned(),
                BlockCacheEntry {
                    revision: channel_rev,
                    blocks: blocks.clone(),
                    extras,
                },
            );
        });
        return blocks;
    }

    // Otherwise fall back to DocEditorInstance.blocks (useful in offline/headless previews).
    s.viewers
        .editor
        .docs
        .get(doc_id)
        .map(|inst| inst.blocks.clone())
        .unwrap_or_default()
}

/// Read extra metadata (`preview_width`, `file_caption`, `table_rows`) for a decoded block.
pub fn block_extra(doc_id: &str, block_id: &str) -> BlockExtra {
    BLOCK_CACHE.with(|c| {
        c.borrow()
            .get(doc_id)
            .and_then(|e| e.extras.get(block_id))
            .cloned()
            .unwrap_or_default()
    })
}

/// Update cached extra metadata (e.g. during live image width resize).
pub fn set_block_extra_preview_width(doc_id: &str, block_id: &str, width: f32) {
    BLOCK_CACHE.with(|c| {
        if let Some(entry) = c.borrow_mut().get_mut(doc_id) {
            entry
                .extras
                .entry(block_id.to_owned())
                .or_default()
                .preview_width = Some(width);
        }
    });
}

/// Invalidate the cached block decode for `doc_id`.
pub fn invalidate_cache(doc_id: &str) {
    BLOCK_CACHE.with(|c| {
        c.borrow_mut().remove(doc_id);
    });
}

/// Ensure `s.viewers.editor.docs[doc_id]` is synchronized with the latest `doc_sync` revision.
pub fn sync_instance_blocks<'a>(s: &'a mut State, doc_id: &str) -> &'a mut DocEditorInstance {
    let channel_rev = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|c| c.revision)
        .unwrap_or(0);

    let needs_decode = s
        .viewers
        .editor
        .docs
        .get(doc_id)
        .map(|inst| inst.yjs_revision != channel_rev || (inst.blocks.is_empty() && channel_rev > 0))
        .unwrap_or(true);

    if needs_decode {
        let blocks = cached_blocks(s, doc_id);
        let inst = s.viewers.editor.docs.entry(doc_id.to_owned()).or_default();
        if !blocks.is_empty() || inst.blocks.is_empty() {
            inst.blocks = blocks;
        }
        inst.yjs_revision = channel_rev;
    }

    s.viewers.editor.docs.entry(doc_id.to_owned()).or_default()
}

/// Flatten nested blocks into display order while preserving each block's `indent`.
pub fn flatten_blocks(blocks: &[DocBlock]) -> Vec<DocBlock> {
    let mut out = Vec::with_capacity(blocks.len());
    fn walk(list: &[DocBlock], depth: u8, out: &mut Vec<DocBlock>) {
        for b in list {
            let mut flat = b.clone();
            flat.indent = b.indent.max(depth);
            flat.children.clear();
            out.push(flat);
            if !b.children.is_empty() {
                walk(&b.children, depth.saturating_add(1), out);
            }
        }
    }
    walk(blocks, 0, &mut out);
    out
}

/// Compute 1-based ordinal for a `NumberedListItem` at flat index `idx` within contiguous same-indent run.
pub fn numbered_list_ordinal(flat: &[DocBlock], idx: usize) -> usize {
    let Some(cur) = flat.get(idx) else {
        return 1;
    };
    if !matches!(cur.kind, DocBlockKind::NumberedListItem) {
        return 1;
    }
    let indent = cur.indent;
    let mut count = 1usize;
    let mut i = idx;
    while i > 0 {
        i -= 1;
        let prev = &flat[i];
        if prev.indent > indent {
            continue;
        }
        if prev.indent < indent {
            break;
        }
        if matches!(prev.kind, DocBlockKind::NumberedListItem) {
            count += 1;
        } else {
            break;
        }
    }
    count
}

/// Parse pipe-delimited table text into a 2D cell grid if `extra.table_rows` is empty.
pub fn parse_table_cells(text: &str, extra: &BlockExtra) -> Vec<Vec<String>> {
    if !extra.table_rows.is_empty() {
        return extra.table_rows.clone();
    }
    let rows: Vec<Vec<String>> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            line.trim()
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_owned())
                .collect()
        })
        .collect();
    if rows.is_empty() {
        vec![
            vec!["Column 1".to_owned(), "Column 2".to_owned()],
            vec![String::new(), String::new()],
        ]
    } else {
        rows
    }
}

/// Serialize a flat block list back into `yrs::Doc`'s `"document-store"` `XmlFragment`
/// inside an open `TransactionMut`.
pub fn write_blocks_to_txn(
    txn: &mut TransactionMut,
    ydoc: &yrs::Doc,
    blocks: &[DocBlock],
    extras: &HashMap<String, BlockExtra>,
) {
    let frag = ydoc.get_or_insert_xml_fragment(DOCUMENT_STORE_FRAGMENT);
    let existing = frag.len(txn);
    if existing > 0 {
        frag.remove_range(txn, 0, existing);
    }
    let root_group = frag.push_back(txn, XmlElementPrelim::empty("blockGroup"));
    write_slice_into_group(txn, &root_group, blocks, extras);
}

fn write_slice_into_group(
    txn: &mut TransactionMut,
    group: &XmlElementRef,
    blocks: &[DocBlock],
    extras: &HashMap<String, BlockExtra>,
) {
    for block in blocks {
        let container = group.push_back(txn, XmlElementPrelim::empty("blockContainer"));
        container.insert_attribute(txn, "id", block.id.as_str());
        write_block_content(txn, &container, block, extras.get(&block.id));
        if !block.children.is_empty() {
            let child_group = container.push_back(txn, XmlElementPrelim::empty("blockGroup"));
            write_slice_into_group(txn, &child_group, &block.children, extras);
        }
    }
}

fn apply_common_block_attrs(
    txn: &mut TransactionMut,
    el: &XmlElementRef,
    extra: Option<&BlockExtra>,
) {
    let Some(ex) = extra else {
        return;
    };
    if let Some(ref align) = ex.text_alignment {
        el.insert_attribute(txn, "textAlignment", align.as_str());
    }
    if let Some(ref tc) = ex.text_color {
        el.insert_attribute(txn, "textColor", tc.as_str());
    }
    if let Some(ref bg) = ex.background_color {
        el.insert_attribute(txn, "backgroundColor", bg.as_str());
    }
}

fn write_block_content(
    txn: &mut TransactionMut,
    container: &XmlElementRef,
    block: &DocBlock,
    extra: Option<&BlockExtra>,
) {
    match &block.kind {
        DocBlockKind::Paragraph => {
            let el = container.push_back(txn, XmlElementPrelim::empty("paragraph"));
            apply_common_block_attrs(txn, &el, extra);
            if !block.text.is_empty() {
                el.push_back(txn, XmlTextPrelim::new(block.text.as_str()));
            }
        }
        DocBlockKind::Heading(level) => {
            let el = container.push_back(txn, XmlElementPrelim::empty("heading"));
            el.insert_attribute(txn, "level", (*level).clamp(1, 3).to_string());
            apply_common_block_attrs(txn, &el, extra);
            if !block.text.is_empty() {
                el.push_back(txn, XmlTextPrelim::new(block.text.as_str()));
            }
        }
        DocBlockKind::BulletListItem => {
            let el = container.push_back(txn, XmlElementPrelim::empty("bulletListItem"));
            apply_common_block_attrs(txn, &el, extra);
            if !block.text.is_empty() {
                el.push_back(txn, XmlTextPrelim::new(block.text.as_str()));
            }
        }
        DocBlockKind::NumberedListItem => {
            let el = container.push_back(txn, XmlElementPrelim::empty("numberedListItem"));
            apply_common_block_attrs(txn, &el, extra);
            if !block.text.is_empty() {
                el.push_back(txn, XmlTextPrelim::new(block.text.as_str()));
            }
        }
        DocBlockKind::CheckListItem { checked } => {
            let el = container.push_back(txn, XmlElementPrelim::empty("checkListItem"));
            el.insert_attribute(txn, "checked", if *checked { "true" } else { "false" });
            apply_common_block_attrs(txn, &el, extra);
            if !block.text.is_empty() {
                el.push_back(txn, XmlTextPrelim::new(block.text.as_str()));
            }
        }
        DocBlockKind::Quote => {
            let el = container.push_back(txn, XmlElementPrelim::empty("quote"));
            apply_common_block_attrs(txn, &el, extra);
            if !block.text.is_empty() {
                el.push_back(txn, XmlTextPrelim::new(block.text.as_str()));
            }
        }
        DocBlockKind::CodeBlock { language } => {
            let el = container.push_back(txn, XmlElementPrelim::empty("codeBlock"));
            el.insert_attribute(
                txn,
                "language",
                if language.is_empty() {
                    "text"
                } else {
                    language.as_str()
                },
            );
            if !block.text.is_empty() {
                el.push_back(txn, XmlTextPrelim::new(block.text.as_str()));
            }
        }
        DocBlockKind::Frontmatter => {
            let el = container.push_back(txn, XmlElementPrelim::empty("frontmatter"));
            el.insert_attribute(txn, "yaml", block.text.as_str());
        }
        DocBlockKind::Image { url, caption } => {
            let el = container.push_back(txn, XmlElementPrelim::empty("image"));
            el.insert_attribute(txn, "url", url.as_str());
            el.insert_attribute(txn, "caption", caption.as_str());
            if let Some(pw) = extra.and_then(|e| e.preview_width) {
                el.insert_attribute(txn, "previewWidth", (pw.round() as i32).to_string());
            }
            apply_common_block_attrs(txn, &el, extra);
        }
        DocBlockKind::File { url, name, size } => {
            let el = container.push_back(txn, XmlElementPrelim::empty("file"));
            el.insert_attribute(txn, "url", url.as_str());
            el.insert_attribute(txn, "name", name.as_str());
            if *size > 0 {
                el.insert_attribute(txn, "size", size.to_string());
            }
            if let Some(cap) = extra.and_then(|e| e.file_caption.as_deref()) {
                el.insert_attribute(txn, "caption", cap);
            }
            apply_common_block_attrs(txn, &el, extra);
        }
        DocBlockKind::Table => {
            let el = container.push_back(txn, XmlElementPrelim::empty("table"));
            let rows = parse_table_cells(&block.text, &extra.cloned().unwrap_or_default());
            let content = el.push_back(txn, XmlElementPrelim::empty("tableContent"));
            for row in rows {
                let tr = content.push_back(txn, XmlElementPrelim::empty("tableRow"));
                for cell in row {
                    let td = tr.push_back(txn, XmlElementPrelim::empty("tableCell"));
                    if !cell.is_empty() {
                        td.push_back(txn, XmlTextPrelim::new(cell.as_str()));
                    }
                }
            }
        }
        DocBlockKind::Divider => {
            let _ = container.push_back(txn, XmlElementPrelim::empty("divider"));
        }
    }
}

/// Core mutation primitive: snapshot undo, run `mutate(&mut flat_blocks)`, commit to
/// `s.viewers.editor.docs[doc_id]`, sync to `doc_sync::transact_local`, and bump revision cache.
pub fn mutate_blocks<F>(s: &mut State, doc_id: &str, record_undo: bool, tx: &mut Tx, mutate: F)
where
    F: FnOnce(&mut Vec<DocBlock>),
{
    let current = flatten_blocks(&cached_blocks(s, doc_id));
    let mut next = current.clone();
    if next.is_empty() {
        next.push(DocBlock {
            id: next_block_id(),
            kind: DocBlockKind::Paragraph,
            text: String::new(),
            indent: 0,
            children: Vec::new(),
        });
    }

    if record_undo {
        UNDO_STACKS.with(|stacks| {
            let mut map = stacks.borrow_mut();
            let st = map.entry(doc_id.to_owned()).or_default();
            st.undo.push(current);
            if st.undo.len() > MAX_UNDO_DEPTH {
                st.undo.remove(0);
            }
            st.redo.clear();
        });
    }

    mutate(&mut next);
    if next.is_empty() {
        next.push(DocBlock {
            id: next_block_id(),
            kind: DocBlockKind::Paragraph,
            text: String::new(),
            indent: 0,
            children: Vec::new(),
        });
    }

    commit_blocks(s, doc_id, next, tx);
}

fn commit_blocks(s: &mut State, doc_id: &str, blocks: Vec<DocBlock>, tx: &mut Tx) {
    let extras = BLOCK_CACHE.with(|c| {
        c.borrow()
            .get(doc_id)
            .map(|e| e.extras.clone())
            .unwrap_or_default()
    });

    // Apply to live Yjs document via doc_sync::transact_local if channel exists.
    let ydoc_clone = s.doc_sync.channels.get(doc_id).map(|ch| ch.doc.clone());
    if let Some(ydoc) = ydoc_clone {
        let blocks_for_yjs = blocks.clone();
        let extras_for_yjs = extras.clone();
        let _ = doc_sync::transact_local(
            s,
            doc_id,
            DocOrigin::Owner,
            move |txn| {
                write_blocks_to_txn(txn, &ydoc, &blocks_for_yjs, &extras_for_yjs);
            },
            tx,
        );
    }

    // Bump channel revision if present so revision-keyed cache stays coherent even when
    // doc_sync's stub transact_local hasn't been wired yet.
    let new_rev = if let Some(ch) = s.doc_sync.channels.get_mut(doc_id) {
        ch.revision = ch.revision.wrapping_add(1);
        ch.revision
    } else {
        s.viewers
            .editor
            .docs
            .get(doc_id)
            .map(|d| d.yjs_revision.wrapping_add(1))
            .unwrap_or(1)
    };

    BLOCK_CACHE.with(|c| {
        c.borrow_mut().insert(
            doc_id.to_owned(),
            BlockCacheEntry {
                revision: new_rev,
                blocks: blocks.clone(),
                extras,
            },
        );
    });

    let inst = s.viewers.editor.docs.entry(doc_id.to_owned()).or_default();
    inst.blocks = blocks;
    inst.yjs_revision = new_rev;

    // Bump a UI signal key so any memoized views redraw immediately.
    let ui_k = format!("editor-rev:{doc_id}");
    let v = s.ui.highlighted_index(&ui_k);
    s.ui.set_highlighted_index(&ui_k, v.wrapping_add(1));
    tx.instant();
}

/// Undo last local block mutation for `doc_id`.
pub fn undo(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    let current = flatten_blocks(&cached_blocks(s, doc_id));
    let popped = UNDO_STACKS.with(|stacks| {
        let mut map = stacks.borrow_mut();
        let st = map.entry(doc_id.to_owned()).or_default();
        let prev = st.undo.pop()?;
        st.redo.push(current);
        if st.redo.len() > MAX_UNDO_DEPTH {
            st.redo.remove(0);
        }
        Some(prev)
    });
    if let Some(prev) = popped {
        commit_blocks(s, doc_id, prev, tx);
        true
    } else {
        false
    }
}

/// Redo last undone block mutation for `doc_id`.
pub fn redo(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    let current = flatten_blocks(&cached_blocks(s, doc_id));
    let popped = UNDO_STACKS.with(|stacks| {
        let mut map = stacks.borrow_mut();
        let st = map.entry(doc_id.to_owned()).or_default();
        let next = st.redo.pop()?;
        st.undo.push(current);
        if st.undo.len() > MAX_UNDO_DEPTH {
            st.undo.remove(0);
        }
        Some(next)
    });
    if let Some(next) = popped {
        commit_blocks(s, doc_id, next, tx);
        true
    } else {
        false
    }
}

pub fn can_undo(doc_id: &str) -> bool {
    UNDO_STACKS.with(|s| s.borrow().get(doc_id).map(|u| !u.undo.is_empty()).unwrap_or(false))
}

pub fn can_redo(doc_id: &str) -> bool {
    UNDO_STACKS.with(|s| s.borrow().get(doc_id).map(|u| !u.redo.is_empty()).unwrap_or(false))
}

// ---------------------------------------------------------------------------
// High-level block mutations
// ---------------------------------------------------------------------------

pub fn update_block_text(s: &mut State, doc_id: &str, block_id: &str, text: String, tx: &mut Tx) {
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            b.text = text;
        }
    });
}

pub fn set_block_kind(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    kind: DocBlockKind,
    tx: &mut Tx,
) {
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            b.kind = kind;
        }
    });
}

pub fn toggle_checklist(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) {
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            if let DocBlockKind::CheckListItem { checked } = &mut b.kind {
                *checked = !*checked;
            }
        }
    });
}

pub fn update_code_language(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    language: String,
    tx: &mut Tx,
) {
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            b.kind = DocBlockKind::CodeBlock { language };
        }
    });
}

pub fn update_frontmatter_yaml(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    yaml: String,
    tx: &mut Tx,
) {
    update_block_text(s, doc_id, block_id, yaml, tx);
}

pub fn update_image_props(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    url: Option<String>,
    caption: Option<String>,
    preview_width: Option<f32>,
    tx: &mut Tx,
) {
    if let Some(w) = preview_width {
        set_block_extra_preview_width(doc_id, block_id, w);
    }
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            if let DocBlockKind::Image {
                url: cur_url,
                caption: cur_cap,
            } = &mut b.kind
            {
                if let Some(u) = url {
                    *cur_url = u;
                }
                if let Some(c) = caption {
                    *cur_cap = c;
                }
            }
        }
    });
}

pub fn update_file_props(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    url: String,
    name: String,
    size: u64,
    tx: &mut Tx,
) {
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            b.kind = DocBlockKind::File { url, name, size };
        }
    });
}

fn mutate_block_extra<F>(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx, edit: F)
where
    F: FnOnce(&mut BlockExtra),
{
    let blocks = cached_blocks(s, doc_id);
    let rev = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|c| c.revision)
        .unwrap_or_else(|| {
            s.viewers
                .editor
                .docs
                .get(doc_id)
                .map(|d| d.yjs_revision)
                .unwrap_or(0)
        });
    BLOCK_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        let entry = map.entry(doc_id.to_owned()).or_insert_with(|| BlockCacheEntry {
            revision: rev,
            blocks,
            extras: HashMap::new(),
        });
        let ex = entry.extras.entry(block_id.to_owned()).or_default();
        edit(ex);
    });
    mutate_blocks(s, doc_id, true, tx, |_| {});
}

pub fn set_block_alignment(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    alignment: &str,
    tx: &mut Tx,
) {
    let next = match alignment {
        "center" | "right" | "justify" => Some(alignment.to_owned()),
        _ => None,
    };
    mutate_block_extra(s, doc_id, block_id, tx, move |ex| {
        ex.text_alignment = next;
    });
}

pub fn set_block_text_color(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    color: Option<&str>,
    tx: &mut Tx,
) {
    let next = color
        .filter(|c| !c.is_empty() && *c != "default")
        .map(str::to_owned);
    mutate_block_extra(s, doc_id, block_id, tx, move |ex| {
        ex.text_color = next;
    });
}

pub fn set_block_background_color(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    color: Option<&str>,
    tx: &mut Tx,
) {
    let next = color
        .filter(|c| !c.is_empty() && *c != "default")
        .map(str::to_owned);
    mutate_block_extra(s, doc_id, block_id, tx, move |ex| {
        ex.background_color = next;
    });
}

pub fn set_file_caption(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    caption: String,
    tx: &mut Tx,
) {
    let trimmed = caption.trim().to_owned();
    let next = (!trimmed.is_empty()).then_some(trimmed);
    mutate_block_extra(s, doc_id, block_id, tx, move |ex| {
        ex.file_caption = next;
    });
}

/// Merge adjacent cells in a table block (combines the last two columns of each row with >= 2 cells).
pub fn merge_table_cells(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) {
    let extra = block_extra(doc_id, block_id);
    let flat = flatten_blocks(&cached_blocks(s, doc_id));
    let Some(block) = flat.iter().find(|b| b.id == block_id && matches!(b.kind, DocBlockKind::Table))
    else {
        return;
    };
    let mut rows = parse_table_cells(&block.text, &extra);
    let mut changed = false;
    for row in &mut rows {
        if row.len() >= 2 {
            let right = row.pop().unwrap_or_default();
            if let Some(left) = row.last_mut() {
                if !right.is_empty() {
                    if !left.is_empty() {
                        left.push(' ');
                    }
                    left.push_str(&right);
                }
            }
            changed = true;
        }
    }
    if !changed {
        return;
    }
    let flat_text = rows
        .iter()
        .map(|r| r.join(" | "))
        .collect::<Vec<_>>()
        .join("\n");
    let rows_store = rows;
    let rev = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|c| c.revision)
        .unwrap_or(0);
    let cached = cached_blocks(s, doc_id);
    BLOCK_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        let entry = map.entry(doc_id.to_owned()).or_insert_with(|| BlockCacheEntry {
            revision: rev,
            blocks: cached,
            extras: HashMap::new(),
        });
        entry.extras.entry(block_id.to_owned()).or_default().table_rows = rows_store;
    });
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            b.text = flat_text;
        }
    });
}

/// Insert a new block immediately after `after_id` (or at end if `None`) and return its new ID.
pub fn insert_block_after(
    s: &mut State,
    doc_id: &str,
    after_id: Option<&str>,
    kind: DocBlockKind,
    text: String,
    indent: u8,
    tx: &mut Tx,
) -> String {
    let new_id = next_block_id();
    let new_block = DocBlock {
        id: new_id.clone(),
        kind,
        text,
        indent,
        children: Vec::new(),
    };
    let after = after_id.map(str::to_owned);
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(ref target) = after {
            if let Some(pos) = blocks.iter().position(|b| &b.id == target) {
                blocks.insert(pos + 1, new_block);
                return;
            }
        }
        blocks.push(new_block);
    });
    new_id
}

/// Insert a new block immediately before `before_id` (or at index 0 if `None`).
pub fn insert_block_before(
    s: &mut State,
    doc_id: &str,
    before_id: Option<&str>,
    kind: DocBlockKind,
    text: String,
    indent: u8,
    tx: &mut Tx,
) -> String {
    let new_id = next_block_id();
    let new_block = DocBlock {
        id: new_id.clone(),
        kind,
        text,
        indent,
        children: Vec::new(),
    };
    let before = before_id.map(str::to_owned);
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(ref target) = before {
            if let Some(pos) = blocks.iter().position(|b| &b.id == target) {
                blocks.insert(pos, new_block);
                return;
            }
        }
        blocks.insert(0, new_block);
    });
    new_id
}

/// Remove a block by ID, returning the neighbor block ID to focus next.
pub fn remove_block(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) -> Option<String> {
    let flat = flatten_blocks(&cached_blocks(s, doc_id));
    let pos = flat.iter().position(|b| b.id == block_id)?;
    let next_focus = if pos > 0 {
        Some(flat[pos - 1].id.clone())
    } else if pos + 1 < flat.len() {
        Some(flat[pos + 1].id.clone())
    } else {
        None
    };

    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if blocks.len() <= 1 {
            if let Some(b) = blocks.first_mut() {
                b.kind = DocBlockKind::Paragraph;
                b.text.clear();
                b.indent = 0;
            }
        } else {
            blocks.retain(|b| b.id != bid);
        }
    });

    let final_focus = next_focus.or_else(|| {
        s.viewers
            .editor
            .docs
            .get(doc_id)
            .and_then(|d| d.blocks.first().map(|b| b.id.clone()))
    });
    if let Some(inst) = s.viewers.editor.docs.get_mut(doc_id) {
        inst.focused_block_id = final_focus.clone();
    }
    final_focus
}

pub fn duplicate_block(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) -> Option<String> {
    let new_id = next_block_id();
    let bid = block_id.to_owned();
    let nid = new_id.clone();
    let mut found = false;
    mutate_blocks(s, doc_id, true, tx, |blocks| {
        if let Some(pos) = blocks.iter().position(|b| b.id == bid) {
            let mut copy = blocks[pos].clone();
            copy.id = nid.clone();
            blocks.insert(pos + 1, copy);
            found = true;
        }
    });
    if found { Some(new_id) } else { None }
}

/// Reorder block from `from_idx` to `to_idx` (used by drag-handle reorder and Move Up/Down).
pub fn move_block_index(
    s: &mut State,
    doc_id: &str,
    from_idx: usize,
    to_idx: usize,
    tx: &mut Tx,
) {
    if from_idx == to_idx {
        return;
    }
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if from_idx >= blocks.len() {
            return;
        }
        let target = to_idx.min(blocks.len().saturating_sub(1));
        let item = blocks.remove(from_idx);
        blocks.insert(target, item);
    });
}

pub fn move_block_delta(s: &mut State, doc_id: &str, block_id: &str, delta: isize, tx: &mut Tx) {
    let flat = flatten_blocks(&cached_blocks(s, doc_id));
    let Some(pos) = flat.iter().position(|b| b.id == block_id) else {
        return;
    };
    let target = (pos as isize + delta).clamp(0, flat.len().saturating_sub(1) as isize) as usize;
    move_block_index(s, doc_id, pos, target, tx);
}

pub fn indent_block(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) {
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            b.indent = b.indent.saturating_add(1).min(6);
        }
    });
}

pub fn outdent_block(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) {
    let bid = block_id.to_owned();
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == bid) {
            b.indent = b.indent.saturating_sub(1);
        }
    });
}

/// Split a block at `byte_offset` when pressing Enter.
/// - Empty list/quote/checklist item converts back to `Paragraph` instead of inserting a new block.
/// - Non-empty list/checklist item continues the same list kind (unchecked for checklist).
/// - Headings/paragraphs create a new `Paragraph` after.
pub fn split_block_at(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    byte_offset: usize,
    tx: &mut Tx,
) -> String {
    let flat = flatten_blocks(&cached_blocks(s, doc_id));
    let Some(cur) = flat.iter().find(|b| b.id == block_id).cloned() else {
        return block_id.to_owned();
    };

    // Empty list / quote item exits list mode back to Paragraph.
    let is_list_or_quote = matches!(
        cur.kind,
        DocBlockKind::BulletListItem
            | DocBlockKind::NumberedListItem
            | DocBlockKind::CheckListItem { .. }
            | DocBlockKind::Quote
    );
    if is_list_or_quote && cur.text.trim().is_empty() {
        set_block_kind(s, doc_id, block_id, DocBlockKind::Paragraph, tx);
        return block_id.to_owned();
    }

    let safe_off = clamp_char_boundary(&cur.text, byte_offset);
    let head = cur.text[..safe_off].to_owned();
    let tail = cur.text[safe_off..].to_owned();

    let next_kind = match cur.kind {
        DocBlockKind::BulletListItem => DocBlockKind::BulletListItem,
        DocBlockKind::NumberedListItem => DocBlockKind::NumberedListItem,
        DocBlockKind::CheckListItem { .. } => DocBlockKind::CheckListItem { checked: false },
        _ => DocBlockKind::Paragraph,
    };

    let new_id = next_block_id();
    let bid = block_id.to_owned();
    let nid = new_id.clone();
    let indent = cur.indent;

    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(pos) = blocks.iter().position(|b| b.id == bid) {
            blocks[pos].text = head;
            blocks.insert(
                pos + 1,
                DocBlock {
                    id: nid,
                    kind: next_kind,
                    text: tail,
                    indent,
                    children: Vec::new(),
                },
            );
        }
    });

    new_id
}

/// Merge `block_id` into the previous text block on Backspace at offset 0.
/// Returns `Some((prev_block_id, join_byte_offset))` if merged.
pub fn merge_block_with_prev(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    tx: &mut Tx,
) -> Option<(String, usize)> {
    let flat = flatten_blocks(&cached_blocks(s, doc_id));
    let pos = flat.iter().position(|b| b.id == block_id)?;
    let cur = &flat[pos];

    // If non-paragraph (heading, list, quote), convert to Paragraph first.
    if matches!(
        cur.kind,
        DocBlockKind::Heading(_)
            | DocBlockKind::BulletListItem
            | DocBlockKind::NumberedListItem
            | DocBlockKind::CheckListItem { .. }
            | DocBlockKind::Quote
    ) {
        set_block_kind(s, doc_id, block_id, DocBlockKind::Paragraph, tx);
        return Some((block_id.to_owned(), 0));
    }

    if cur.indent > 0 {
        outdent_block(s, doc_id, block_id, tx);
        return Some((block_id.to_owned(), 0));
    }

    if pos == 0 {
        return None;
    }
    let prev = &flat[pos - 1];
    if !is_text_editable_kind(&prev.kind) {
        if cur.text.is_empty() {
            remove_block(s, doc_id, block_id, tx);
        }
        return Some((prev.id.clone(), prev.text.len()));
    }

    let prev_id = prev.id.clone();
    let join_offset = prev.text.len();
    let cur_text = cur.text.clone();
    let bid = block_id.to_owned();

    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(p) = blocks.iter().position(|b| b.id == bid) {
            if p > 0 {
                blocks[p - 1].text.push_str(&cur_text);
                blocks.remove(p);
            }
        }
    });

    Some((prev_id, join_offset))
}

pub fn is_text_editable_kind(kind: &DocBlockKind) -> bool {
    matches!(
        kind,
        DocBlockKind::Paragraph
            | DocBlockKind::Heading(_)
            | DocBlockKind::BulletListItem
            | DocBlockKind::NumberedListItem
            | DocBlockKind::CheckListItem { .. }
            | DocBlockKind::Quote
    )
}

pub fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Toggle a markdown inline delimiter (`**`, `*`, `<u>`/`</u>`, `` ` ``, `~~`, `==`) around
/// the active selection range or whole block text.
pub fn toggle_inline_mark_in_text(
    text: &str,
    range: Option<(usize, usize)>,
    open: &str,
    close: &str,
) -> (String, (usize, usize)) {
    let (start, end) = range
        .map(|(a, b)| {
            let lo = clamp_char_boundary(text, a.min(b));
            let hi = clamp_char_boundary(text, a.max(b));
            (lo, hi)
        })
        .unwrap_or((0, text.len()));

    let selected = &text[start..end];
    if selected.starts_with(open) && selected.ends_with(close) && selected.len() >= open.len() + close.len() {
        let unwrapped = &selected[open.len()..selected.len() - close.len()];
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..start]);
        out.push_str(unwrapped);
        out.push_str(&text[end..]);
        let new_end = start + unwrapped.len();
        return (out, (start, new_end));
    }

    let mut out = String::with_capacity(text.len() + open.len() + close.len());
    out.push_str(&text[..start]);
    out.push_str(open);
    out.push_str(selected);
    out.push_str(close);
    out.push_str(&text[end..]);
    let new_start = start + open.len();
    let new_end = new_start + selected.len();
    (out, (new_start, new_end))
}

// ---------------------------------------------------------------------------
// Markdown auto-shortcuts (`# `, `- `, `1. `, `[ ] `, ```` ``` ````, `> `, `---`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownShortcut {
    pub kind: DocBlockKind,
    pub remainder: String,
}

/// Detect whether newly typed text at the start of a paragraph triggers a Markdown block shortcut.
pub fn detect_markdown_shortcut(text: &str) -> Option<MarkdownShortcut> {
    if let Some(rest) = text.strip_prefix("### ") {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::Heading(3),
            remainder: rest.to_owned(),
        });
    }
    if let Some(rest) = text.strip_prefix("## ") {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::Heading(2),
            remainder: rest.to_owned(),
        });
    }
    if let Some(rest) = text.strip_prefix("# ") {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::Heading(1),
            remainder: rest.to_owned(),
        });
    }
    if let Some(rest) = text
        .strip_prefix("- [ ] ")
        .or_else(|| text.strip_prefix("[ ] "))
    {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::CheckListItem { checked: false },
            remainder: rest.to_owned(),
        });
    }
    if let Some(rest) = text
        .strip_prefix("- [x] ")
        .or_else(|| text.strip_prefix("- [X] "))
        .or_else(|| text.strip_prefix("[x] "))
        .or_else(|| text.strip_prefix("[X] "))
    {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::CheckListItem { checked: true },
            remainder: rest.to_owned(),
        });
    }
    if let Some(rest) = text
        .strip_prefix("- ")
        .or_else(|| text.strip_prefix("* "))
        .or_else(|| text.strip_prefix("+ "))
    {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::BulletListItem,
            remainder: rest.to_owned(),
        });
    }
    if let Some(rest) = text.strip_prefix("> ") {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::Quote,
            remainder: rest.to_owned(),
        });
    }
    // `1. ` or any `<digits>. `
    if let Some(dot_space) = text.find(". ") {
        if dot_space > 0 && dot_space <= 4 && text[..dot_space].chars().all(|c| c.is_ascii_digit())
        {
            return Some(MarkdownShortcut {
                kind: DocBlockKind::NumberedListItem,
                remainder: text[dot_space + 2..].to_owned(),
            });
        }
    }
    // Code fence: ``` or ```rust (triggered on space or newline)
    if let Some(after) = text.strip_prefix("```") {
        if after == " " || after.ends_with(' ') || after.ends_with('\n') {
            let lang = after.trim();
            return Some(MarkdownShortcut {
                kind: DocBlockKind::CodeBlock {
                    language: if lang.is_empty() {
                        "text".to_owned()
                    } else {
                        lang.to_owned()
                    },
                },
                remainder: String::new(),
            });
        }
    }
    // Horizontal divider: --- / *** / ___
    let trimmed = text.trim();
    if trimmed == "---" || trimmed == "***" || trimmed == "___" {
        return Some(MarkdownShortcut {
            kind: DocBlockKind::Divider,
            remainder: String::new(),
        });
    }
    None
}

// ---------------------------------------------------------------------------
// Slash command menu (`/` — matches `SLASH_KEYS` + custom items in `Editor.tsx`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct SlashCommand {
    pub id: &'static str,
    pub title: &'static str,
    pub subtext: &'static str,
    pub group: &'static str,
    pub aliases: &'static [&'static str],
    pub badge: &'static str,
}

pub const SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        id: "paragraph",
        title: "Paragraph",
        subtext: "Plain body text",
        group: "Basic blocks",
        aliases: &["p", "text", "body"],
        badge: "T",
    },
    SlashCommand {
        id: "heading",
        title: "Heading 1",
        subtext: "Top-level section heading",
        group: "Headings",
        aliases: &["h1", "heading1", "title", "#"],
        badge: "H1",
    },
    SlashCommand {
        id: "heading_2",
        title: "Heading 2",
        subtext: "Medium section heading",
        group: "Headings",
        aliases: &["h2", "heading2", "##"],
        badge: "H2",
    },
    SlashCommand {
        id: "heading_3",
        title: "Heading 3",
        subtext: "Small subsection heading",
        group: "Headings",
        aliases: &["h3", "heading3", "###"],
        badge: "H3",
    },
    SlashCommand {
        id: "bullet_list",
        title: "Bullet List",
        subtext: "Unordered bulleted list",
        group: "Lists",
        aliases: &["ul", "list", "bullet", "-"],
        badge: "•",
    },
    SlashCommand {
        id: "numbered_list",
        title: "Numbered List",
        subtext: "Ordered numbered list",
        group: "Lists",
        aliases: &["ol", "numbered", "1."],
        badge: "1.",
    },
    SlashCommand {
        id: "check_list",
        title: "Check List",
        subtext: "Interactive to-do checklist",
        group: "Lists",
        aliases: &["todo", "task", "checkbox", "check", "[]"],
        badge: "☑",
    },
    SlashCommand {
        id: "quote",
        title: "Quote",
        subtext: "Highlighted pull quote",
        group: "Basic blocks",
        aliases: &["blockquote", ">"],
        badge: "❝",
    },
    SlashCommand {
        id: "code_block",
        title: "Code Block",
        subtext: "Syntax-highlighted code with language picker",
        group: "Basic blocks",
        aliases: &["code", "pre", "fence", "```"],
        badge: "</>",
    },
    SlashCommand {
        id: "diagram",
        title: "Diagram",
        subtext: "Mermaid flowchart, sequence or architecture diagram",
        group: "Visuals",
        aliases: &["mermaid", "flowchart", "sequence", "graph", "chart"],
        badge: "◇",
    },
    SlashCommand {
        id: "typst",
        title: "Typst Formula / Doc",
        subtext: "Live-rendered Typst block",
        group: "Visuals",
        aliases: &["math", "latex", "formula"],
        badge: "τ",
    },
    SlashCommand {
        id: "cell",
        title: "Cell",
        subtext: "Runnable code cell (bash, python, js)",
        group: "Visuals",
        aliases: &["run", "exec", "shell", "python", "bash"],
        badge: "▶",
    },
    SlashCommand {
        id: "table",
        title: "Table",
        subtext: "Structured rows and columns",
        group: "Basic blocks",
        aliases: &["grid", "columns"],
        badge: "⊞",
    },
    SlashCommand {
        id: "divider",
        title: "Divider",
        subtext: "Horizontal section rule",
        group: "Basic blocks",
        aliases: &["hr", "rule", "line", "---"],
        badge: "—",
    },
    SlashCommand {
        id: "image",
        title: "Image",
        subtext: "Embed an image attachment or URL",
        group: "Media",
        aliases: &["img", "photo", "picture"],
        badge: "🖼",
    },
    SlashCommand {
        id: "file",
        title: "File",
        subtext: "Attach a downloadable file card",
        group: "Media",
        aliases: &["attachment", "pdf", "upload"],
        badge: "📎",
    },
    SlashCommand {
        id: "frontmatter",
        title: "Frontmatter",
        subtext: "Collapsible YAML metadata header",
        group: "Metadata",
        aliases: &["yaml", "meta", "properties", "header"],
        badge: "yml",
    },
    SlashCommand {
        id: "ask_theuth",
        title: "Ask theuth…",
        subtext: "Send selection or document context to theuth",
        group: "theuth",
        aliases: &["ai", "agent", "theuth", "ask", "chat"],
        badge: "θ",
    },
];

pub fn filter_slash_items(query: &str) -> Vec<&'static SlashCommand> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return SLASH_COMMANDS.iter().collect();
    }
    SLASH_COMMANDS
        .iter()
        .filter(|cmd| {
            cmd.title.to_ascii_lowercase().contains(&q)
                || cmd.id.to_ascii_lowercase().contains(&q)
                || cmd.subtext.to_ascii_lowercase().contains(&q)
                || cmd.group.to_ascii_lowercase().contains(&q)
                || cmd
                    .aliases
                    .iter()
                    .any(|a| a.to_ascii_lowercase().contains(&q))
        })
        .collect()
}

/// Apply a selected slash command to `block_id` (stripping the trailing `/query` trigger text).
pub fn apply_slash_command(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    cmd_id: &str,
    tx: &mut Tx,
) {
    // Close slash menu state first.
    if let Some(inst) = s.viewers.editor.docs.get_mut(doc_id) {
        inst.slash_menu_open = false;
        inst.slash_query.clear();
        inst.slash_index = 0;
    }

    // Strip the `/query` trigger from the block text.
    let cleaned_text = {
        let flat = flatten_blocks(&cached_blocks(s, doc_id));
        flat.iter()
            .find(|b| b.id == block_id)
            .map(|b| strip_trailing_slash_trigger(&b.text))
            .unwrap_or_default()
    };

    if cmd_id == "ask_theuth" {
        update_block_text(s, doc_id, block_id, cleaned_text, tx);
        // Open ask-theuth bar if available or focus composer.
        crate::app::navigate(s, crate::app::Route::NewChat, tx);
        return;
    }

    let (new_kind, new_text) = match cmd_id {
        "paragraph" => (DocBlockKind::Paragraph, cleaned_text),
        "heading" => (DocBlockKind::Heading(1), cleaned_text),
        "heading_2" => (DocBlockKind::Heading(2), cleaned_text),
        "heading_3" => (DocBlockKind::Heading(3), cleaned_text),
        "bullet_list" => (DocBlockKind::BulletListItem, cleaned_text),
        "numbered_list" => (DocBlockKind::NumberedListItem, cleaned_text),
        "check_list" => (DocBlockKind::CheckListItem { checked: false }, cleaned_text),
        "quote" => (DocBlockKind::Quote, cleaned_text),
        "code_block" => (
            DocBlockKind::CodeBlock {
                language: "text".to_owned(),
            },
            cleaned_text,
        ),
        "diagram" => (
            DocBlockKind::CodeBlock {
                language: "mermaid".to_owned(),
            },
            if cleaned_text.is_empty() {
                "flowchart LR\n  A[Start] --> B[End]".to_owned()
            } else {
                cleaned_text
            },
        ),
        "typst" => (
            DocBlockKind::CodeBlock {
                language: "typst".to_owned(),
            },
            if cleaned_text.is_empty() {
                "$ sum_(i=1)^n i = (n(n+1)) / 2 $".to_owned()
            } else {
                cleaned_text
            },
        ),
        "cell" => (
            DocBlockKind::CodeBlock {
                language: "bash".to_owned(),
            },
            if cleaned_text.is_empty() {
                "# Runnable cell\necho \"hello\"".to_owned()
            } else {
                cleaned_text
            },
        ),
        "table" => (
            DocBlockKind::Table,
            if cleaned_text.is_empty() {
                "Column 1 | Column 2 | Column 3\n |  | ".to_owned()
            } else {
                cleaned_text
            },
        ),
        "divider" => (DocBlockKind::Divider, String::new()),
        "image" => (
            DocBlockKind::Image {
                url: String::new(),
                caption: String::new(),
            },
            String::new(),
        ),
        "file" => (
            DocBlockKind::File {
                url: String::new(),
                name: "Untitled file".to_owned(),
                size: 0,
            },
            String::new(),
        ),
        "frontmatter" => (
            DocBlockKind::Frontmatter,
            if cleaned_text.is_empty() {
                "type: note\ntitle: Untitled\ntags: []".to_owned()
            } else {
                cleaned_text
            },
        ),
        _ => (DocBlockKind::Paragraph, cleaned_text),
    };

    let bid = block_id.to_owned();
    let is_divider = matches!(new_kind, DocBlockKind::Divider);
    mutate_blocks(s, doc_id, true, tx, move |blocks| {
        if let Some(pos) = blocks.iter().position(|b| b.id == bid) {
            blocks[pos].kind = new_kind;
            blocks[pos].text = new_text;
            if is_divider {
                let after = DocBlock {
                    id: next_block_id(),
                    kind: DocBlockKind::Paragraph,
                    text: String::new(),
                    indent: 0,
                    children: Vec::new(),
                };
                blocks.insert(pos + 1, after);
            }
        }
    });
}

fn strip_trailing_slash_trigger(text: &str) -> String {
    if let Some(pos) = text.rfind('/') {
        let prefix = &text[..pos];
        let valid_boundary = prefix.is_empty() || prefix.ends_with(char::is_whitespace);
        if valid_boundary && !text[pos + 1..].contains(char::is_whitespace) {
            return prefix.trim_end().to_owned();
        }
    }
    text.to_owned()
}

/// Detect whether `text` ends with an active `/` slash trigger and return the filter query.
pub fn detect_slash_trigger(text: &str) -> Option<String> {
    let pos = text.rfind('/')?;
    let prefix = &text[..pos];
    let valid_boundary = prefix.is_empty() || prefix.ends_with(char::is_whitespace);
    if !valid_boundary {
        return None;
    }
    let query = &text[pos + 1..];
    if query.contains(char::is_whitespace) {
        return None;
    }
    Some(query.to_owned())
}

/// Collect all image `(url, caption)` pairs across a document (used when opening `ImageLightboxState`).
pub fn collect_doc_images(blocks: &[DocBlock]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for b in flatten_blocks(blocks) {
        if let DocBlockKind::Image { url, caption } = b.kind {
            if !url.is_empty() {
                out.push((url, caption));
            }
        }
    }
    out
}

/// Convenience summary of all document block kinds for the "Turn into" menu.
pub fn turn_into_options() -> &'static [(&'static str, &'static str)] {
    &[
        ("paragraph", "Paragraph"),
        ("heading", "Heading 1"),
        ("heading_2", "Heading 2"),
        ("heading_3", "Heading 3"),
        ("bullet_list", "Bullet List"),
        ("numbered_list", "Numbered List"),
        ("check_list", "Check List"),
        ("quote", "Quote"),
        ("code_block", "Code Block"),
        ("divider", "Divider"),
    ]
}

/// Lookup map from block ID to flat index.
pub fn block_index_map(flat: &[DocBlock]) -> BTreeMap<String, usize> {
    flat.iter()
        .enumerate()
        .map(|(i, b)| (b.id.clone(), i))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::types::Attrs;

    #[test]
    fn decode_yjs_xml_text_code_and_marks_without_raw_tags() {
        let doc = yrs::Doc::new();
        {
            let frag = doc.get_or_insert_xml_fragment(DOCUMENT_STORE_FRAGMENT);
            let mut txn = doc.transact_mut();
            let group = frag.push_back(&mut txn, XmlElementPrelim::empty("blockGroup"));
            let container = group.push_back(&mut txn, XmlElementPrelim::empty("blockContainer"));
            container.insert_attribute(&mut txn, "id", "b-code-1");
            let item = container.push_back(&mut txn, XmlElementPrelim::empty("bulletListItem"));
            let xt = item.push_back(&mut txn, XmlTextPrelim::new(""));
            let full = "turn ended (stop) — undo: dreaming_undo(\"2026-12-19\")";
            xt.insert(&mut txn, 0, full);
            let mut code_attrs = Attrs::new();
            code_attrs.insert("code".into(), Any::Map(std::sync::Arc::new(HashMap::new())));
            xt.format(&mut txn, 12, 4, code_attrs);
            let mut code_attrs2 = Attrs::new();
            code_attrs2.insert("code".into(), Any::Bool(true));
            let undo_offset = full.find("dreaming_undo").unwrap() as u32;
            let undo_len = "dreaming_undo(\"2026-12-19\")".len() as u32;
            xt.format(&mut txn, undo_offset, undo_len, code_attrs2);
        }

        let (blocks, extras) = decode_blocks_with_extras(&doc);
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0].text,
            "turn ended (stop) — undo: dreaming_undo(\"2026-12-19\")"
        );
        assert!(!blocks[0].text.contains("<code>"));
        let extra = extras.get("b-code-1").expect("extra inline runs");
        assert_eq!(extra.inline_runs.len(), 2);
        assert!(extra.inline_runs[0].style.code);
        assert_eq!(
            &blocks[0].text[extra.inline_runs[0].start..extra.inline_runs[0].end],
            "stop"
        );
        assert!(extra.inline_runs[1].style.code);
        assert_eq!(
            &blocks[0].text[extra.inline_runs[1].start..extra.inline_runs[1].end],
            "dreaming_undo(\"2026-12-19\")"
        );
    }

    #[test]
    fn inline_html_fallback_parses_code_and_preserves_multibyte_and_generics() {
        let raw = "turn ended (<code>stop</code>) — undo: <code>dreaming_undo(\"2026-12-19\")</code> · <strong>ok</strong>";
        let (clean, runs) = parse_inline_html_fallback(raw).expect("should parse");
        assert_eq!(
            clean,
            "turn ended (stop) — undo: dreaming_undo(\"2026-12-19\") · ok"
        );
        assert_eq!(runs.len(), 3);
        assert!(runs[0].style.code);
        assert_eq!(&clean[runs[0].start..runs[0].end], "stop");
        assert!(runs[1].style.code);
        assert_eq!(&clean[runs[1].start..runs[1].end], "dreaming_undo(\"2026-12-19\")");
        assert!(runs[2].style.bold);
        assert_eq!(&clean[runs[2].start..runs[2].end], "ok");

        // Plain Rust generics should NOT be treated as inline HTML.
        assert!(parse_inline_html_fallback("Vec<String> and Result<T, E>").is_none());
    }
}
