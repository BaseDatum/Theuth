//! Board section parsing & collapsible `##` sections (`Sections.tsx`, Design 71 M9).
//!
//! Splits a flat top-level block stream into lead blocks (before the first `##`)
//! plus collapsible level-2 sections, computes TOC entries (H1–H3) and per-section
//! anchor counts, and renders collapsible section headers with gutter chevrons and
//! collapsed summary metadata (`N blocks · M anchors`).
//!
//! Owned by lane `viewer-board`.

use rune::{col, el, row, text, Cursor, Cx, El, TextStyle};

use crate::app::State;
use crate::icons;
use crate::theme::{font, tok};

use super::blocks::{classify_code, code_anchor, plain_text, BlockKind, CodeKind, DocBlock, Inline};
use super::units::units_of;

/// Frozen public seam type representing a parsed heading entry.
#[derive(Clone, Debug)]
pub struct BoardSection {
    pub id: String,
    pub title: String,
    pub level: u8,
}

/// One level-2 section of a board (heading plus body blocks up to the next `##`).
#[derive(Clone, Debug)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub heading: DocBlock,
    pub body: Vec<DocBlock>,
    /// Grounding references inside the section (inline `code:` links, excerpts, diagram refs).
    pub anchors: usize,
    /// Top-level blocks inside `body`.
    pub blocks: usize,
}

/// One entry in the board's table of contents (headings level 1–3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub id: String,
    pub title: String,
    pub level: u8,
    /// Enclosing `##` section id, if the heading is a `##` or lives inside one.
    pub section_id: Option<String>,
}

/// Result of partitioning top-level blocks into lead blocks and `##` sections.
#[derive(Clone, Debug, Default)]
pub struct PartitionedBoard {
    pub lead: Vec<DocBlock>,
    pub sections: Vec<Section>,
}

/// Partition `blocks` at every top-level `##` (`level == 2`) heading.
/// Blocks before the first `##` become `lead` (not collapsible).
pub fn sections_of(blocks: &[DocBlock]) -> PartitionedBoard {
    let mut lead = Vec::new();
    let mut sections: Vec<Section> = Vec::new();
    let mut cur_heading: Option<DocBlock> = None;
    let mut cur_body: Vec<DocBlock> = Vec::new();

    let flush = |heading: DocBlock, body: Vec<DocBlock>, out: &mut Vec<Section>| {
        let anchors = count_anchors(&body);
        let block_count = body.len();
        let title = plain_text(heading.inline_content());
        out.push(Section {
            id: heading.id.clone(),
            title,
            heading,
            body,
            anchors,
            blocks: block_count,
        });
    };

    for b in blocks {
        if matches!(b.kind, BlockKind::Heading { level: 2, .. }) {
            if let Some(h) = cur_heading.take() {
                flush(h, std::mem::take(&mut cur_body), &mut sections);
            }
            cur_heading = Some(b.clone());
        } else if cur_heading.is_some() {
            cur_body.push(b.clone());
        } else {
            lead.push(b.clone());
        }
    }

    if let Some(h) = cur_heading.take() {
        flush(h, cur_body, &mut sections);
    }

    PartitionedBoard { lead, sections }
}

/// Count grounding references inside `blocks` (recursive into nested children):
/// - inline `code:` links that parse as valid anchors
/// - `excerpt` code blocks (1 each)
/// - board diagram code blocks (number of addressable units with an anchor)
pub fn count_anchors(blocks: &[DocBlock]) -> usize {
    let mut n = 0usize;
    for b in blocks {
        if let BlockKind::CodeBlock { language, content } = &b.kind {
            let code = plain_text(content);
            match classify_code(language, &code) {
                CodeKind::Excerpt(_) => n += 1,
                CodeKind::Diagram(d) => {
                    n += units_of(&d).into_iter().filter(|u| u.anchor.is_some()).count();
                }
                _ => {}
            }
        }
        for item in b.inline_content() {
            if let Inline::Link { href, .. } = item {
                if code_anchor(href).is_some() {
                    n += 1;
                }
            }
        }
        if !b.children.is_empty() {
            n += count_anchors(&b.children);
        }
    }
    n
}

/// Extract H1–H3 TOC entries with enclosing `##` section tracking (`tocOf` in `Sections.tsx`).
pub fn toc_of(blocks: &[DocBlock]) -> Vec<TocEntry> {
    let mut out = Vec::new();
    let mut current_section: Option<String> = None;
    for b in blocks {
        if let BlockKind::Heading { level, content } = &b.kind {
            if *level == 2 {
                current_section = Some(b.id.clone());
            } else if *level == 1 {
                current_section = None;
            }
            if (1..=3).contains(level) {
                let title = plain_text(content).trim().to_owned();
                if !title.is_empty() {
                    out.push(TocEntry {
                        id: b.id.clone(),
                        title,
                        level: *level,
                        section_id: current_section.clone(),
                    });
                }
            }
        }
    }
    out
}

/// Convert parsed TOC entries to the frozen `BoardSection` representation.
pub fn board_sections_of(blocks: &[DocBlock]) -> Vec<BoardSection> {
    toc_of(blocks)
        .into_iter()
        .map(|e| BoardSection {
            id: e.id,
            title: e.title,
            level: e.level,
        })
        .collect()
}

/// Stable per-document, per-section collapse storage key (`collapseKey` in `Sections.tsx`).
pub fn collapse_key(doc_id: &str, section_id: &str) -> String {
    format!("theuth.board.collapse:{doc_id}:{section_id}")
}

/// Format the collapsed section metadata summary: `"N block(s) · M anchor(s)"`.
pub fn format_collapsed_meta(blocks: usize, anchors: usize) -> String {
    let b = if blocks == 1 {
        "1 block".to_owned()
    } else {
        format!("{blocks} blocks")
    };
    if anchors == 0 {
        b
    } else if anchors == 1 {
        format!("{b} · 1 anchor")
    } else {
        format!("{b} · {anchors} anchors")
    }
}

/// Render a collapsible `##` section header and (when expanded) its body blocks.
pub fn view_section<F>(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    section: &Section,
    collapsed: bool,
    serif: bool,
    narrow: bool,
    render_body: F,
) -> El
where
    F: FnOnce(&State, &mut Cx<State>, &[DocBlock]) -> El,
{
    let t = tok(cx);
    let doc_id_owned = doc_id.to_owned();
    let sec_id_owned = section.id.clone();

    let chev_icon = icons::chevron_down(14.0, t.fg_tertiary);
    let chev = el()
        .size(18.0, 18.0)
        .center()
        .child(if collapsed {
            chev_icon.rotate(-std::f32::consts::FRAC_PI_2)
        } else {
            chev_icon
        });

    let heading_style = TextStyle::new(24.0, 500.0)
        .lh(30.0)
        .tracking(-0.36)
        .family(if serif { font::SERIF } else { font::SANS });

    let heading_title = if section.title.is_empty() {
        "Untitled section".to_owned()
    } else {
        section.title.clone()
    };

    let mut chev = Some(chev);
    let mut header_inner = row().w_full().items_center().gap(8.0);
    if narrow {
        if let Some(c) = chev.take() {
            header_inner = header_inner.child(c);
        }
    }
    header_inner = header_inner.child(
        text(heading_title)
            .font(heading_style)
            .color(if collapsed {
                t.fg_secondary
            } else {
                t.fg_primary
            })
            .grow(1.0)
            .min_w(0.0),
    );

    if collapsed {
        header_inner = header_inner.child(
            text(format_collapsed_meta(section.blocks, section.anchors))
                .font(TextStyle::new(12.0, 400.0).lh(16.0).mono())
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );
    }

    let mut header_btn = el()
        .key(format!("board-sec-hdr-{doc_id}-{}", section.id))
        .w_full()
        .py(4.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(t.fg_accent.alpha(0.05))
        .label(if collapsed {
            format!("Expand section {}", section.title)
        } else {
            format!("Collapse section {}", section.title)
        })
        .child(header_inner)
        .on_press(move |s: &mut State| {
            let ui = s.viewers.board.ui_mut(&doc_id_owned);
            if !ui.collapsed.remove(&sec_id_owned) {
                ui.collapsed.insert(sec_id_owned.clone());
            }
        });

    if !narrow {
        if let Some(c) = chev.take() {
            header_btn = header_btn.child(el().pin(Some(-24.0), Some(9.0), None, None).child(c));
        }
    }

    let mut wrapper = col()
        .key(format!("board-block-{}", section.id))
        .w_full()
        .mt(44.0)
        .child(header_btn);

    if !collapsed && !section.body.is_empty() {
        wrapper = wrapper.child(
            col()
                .w_full()
                .mt(8.0)
                .child(render_body(s, cx, &section.body)),
        );
    }

    wrapper
}
