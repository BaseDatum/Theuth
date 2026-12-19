//! Right-side table of contents rail (`components/notes/NoteOutline.tsx`).
//!
//! Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`.
//! Extracts headings from the live `yrs::Doc` `"document-store"` fragment (falling back to
//! `editor.docs` blocks), computes relative indentation depth, scrolls the clicked block
//! into view via `Tx::scroll_to_anchor` + `Tx::scroll_into_view` + `editor::reveal::reveal_block`,
//! and displays document stats in the rail footer.

use rune::{Cursor, Cx, El, Key, KeyEvent, ScrollAnchor, ScrollSpec, Tx, col, el, row, text};
use yrs::types::xml::XmlOut;
use yrs::{ReadTxn, Transact as _, Xml as _, XmlFragment as _};

use crate::app::State;
use crate::icons;
use crate::theme::{radius, text_px, text_xs, tok, weight};
use crate::ui::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::viewers::editor::blocks::{DocBlock, DocBlockKind};
use crate::viewers::notes::stats::{fmt_count, format_reading_time, stats_for_doc};

/// Minimum number of headings before the outline toggle is promoted (`NoteOutline.tsx`).
pub const OUTLINE_MIN_HEADINGS: usize = 2;

/// Width of the docked outline rail (`w-[236px]`).
pub const OUTLINE_RAIL_WIDTH: f32 = 236.0;

/// One heading entry extracted from a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineHeading {
    pub block_id: String,
    pub level: u8,
    pub text: String,
}

/// Returns `true` when `k` is `Shift+Cmd+O` / `Shift+Ctrl+O`.
pub fn is_outline_key(k: &KeyEvent) -> bool {
    let primary = k.mods.cmd || k.mods.ctrl;
    if !primary || !k.mods.shift || k.mods.alt {
        return false;
    }
    matches!(&k.key, Key::Text(s) if s.eq_ignore_ascii_case("o"))
}

/// Platform shortcut label matching `NoteOutline.tsx`.
pub fn outline_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⇧⌘O"
    } else {
        "Ctrl+Shift+O"
    }
}

/// Extract headings from a live `yrs::Doc`'s `"document-store"` fragment.
pub fn extract_headings_from_doc(doc: &yrs::Doc) -> Vec<OutlineHeading> {
    let frag = doc.get_or_insert_xml_fragment("document-store");
    let txn = doc.transact();
    let mut out = Vec::new();
    let mut fallback_idx = 0usize;
    for child in frag.children(&txn) {
        collect_xml_headings(&txn, child, None, &mut out, &mut fallback_idx);
    }
    out
}

fn collect_xml_headings<T: ReadTxn>(
    txn: &T,
    node: XmlOut,
    container_id: Option<&str>,
    out: &mut Vec<OutlineHeading>,
    fallback_idx: &mut usize,
) {
    let XmlOut::Element(el) = node else {
        return;
    };
    let tag = el.try_tag();
    match tag.map(|t| &**t) {
        Some("blockGroup") => {
            for child in el.children(txn) {
                collect_xml_headings(txn, child, None, out, fallback_idx);
            }
        }
        Some("blockContainer") => {
            let cid = el
                .get_attribute(txn, "id")
                .map(|v| v.to_string(txn))
                .filter(|s| !s.is_empty());
            for child in el.children(txn) {
                collect_xml_headings(txn, child, cid.as_deref(), out, fallback_idx);
            }
        }
        Some("heading") => {
            let level = el
                .get_attribute(txn, "level")
                .map(|v| v.to_string(txn))
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(1)
                .clamp(1, 6);
            let mut text_buf = String::new();
            collect_heading_text(txn, XmlOut::Element(el), &mut text_buf);
            let trimmed = text_buf.trim().to_owned();
            if !trimmed.is_empty() {
                let block_id = container_id.map(str::to_owned).unwrap_or_else(|| {
                    let i = *fallback_idx;
                    *fallback_idx += 1;
                    format!("heading-{i}")
                });
                out.push(OutlineHeading {
                    block_id,
                    level,
                    text: trimmed,
                });
            }
        }
        _ => {}
    }
}

fn collect_heading_text<T: ReadTxn>(txn: &T, node: XmlOut, buf: &mut String) {
    match node {
        XmlOut::Text(t) => buf.push_str(&crate::viewers::editor::blocks::xml_text_plain(txn, &t)),
        XmlOut::Element(el) => {
            for child in el.children(txn) {
                collect_heading_text(txn, child, buf);
            }
        }
        XmlOut::Fragment(f) => {
            for child in f.children(txn) {
                collect_heading_text(txn, child, buf);
            }
        }
    }
}

/// Extract headings from decoded editor `DocBlock`s.
pub fn extract_headings_from_blocks(blocks: &[DocBlock]) -> Vec<OutlineHeading> {
    let mut out = Vec::new();
    collect_block_headings(blocks, &mut out);
    out
}

fn collect_block_headings(blocks: &[DocBlock], out: &mut Vec<OutlineHeading>) {
    for b in blocks {
        if let DocBlockKind::Heading(level) = b.kind {
            let trimmed = b.text.trim();
            if !trimmed.is_empty() {
                out.push(OutlineHeading {
                    block_id: b.id.clone(),
                    level: level.clamp(1, 6),
                    text: trimmed.to_owned(),
                });
            }
        }
        if !b.children.is_empty() {
            collect_block_headings(&b.children, out);
        }
    }
}

/// Resolve headings for `doc_id` from `doc_sync` with editor-block fallback.
pub fn headings_for_doc(s: &State, doc_id: &str) -> Vec<OutlineHeading> {
    if let Some(h) = crate::doc_sync::with_doc(s, doc_id, extract_headings_from_doc)
        && !h.is_empty()
    {
        return h;
    }
    if let Some(inst) = s.viewers.editor.docs.get(doc_id) {
        return extract_headings_from_blocks(&inst.blocks);
    }
    Vec::new()
}

/// Anchor key convention matching `editor` block containers (`editor-block-{doc_id}-{block_id}`).
pub fn block_anchor_key(doc_id: &str, block_id: &str) -> String {
    format!("editor-block-{doc_id}-{block_id}")
}

/// Scroll the editor viewport to `block_id` via `Tx::scroll_to_anchor` + `editor::reveal::reveal_block`
/// (which triggers the 1.2s highlight pulse and focuses the block) and record it as active.
pub fn jump_to_heading(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) {
    let key = block_anchor_key(doc_id, block_id);
    crate::viewers::editor::reveal::reveal_block(s, doc_id, block_id, tx);
    tx.scroll_to_anchor(ScrollAnchor::new(key, 0.0));

    let ui = s.viewers.notes.ui_mut(doc_id);
    ui.active_heading_id = Some(block_id.to_owned());
    ui.highlight_heading_id = Some(block_id.to_owned());
    ui.highlight_until_ms = crate::composer_meta::money::now_ms() as f64 + 1200.0;
}

/// Frozen seam (`CONTRACT.md`): docked right-hand NoteOutline rail (`236 px`).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let headings = headings_for_doc(s, doc_id);
    let min_level = headings.iter().map(|h| h.level).min().unwrap_or(1);
    let active_id = s
        .viewers
        .notes
        .by_id
        .get(doc_id)
        .and_then(|u| u.active_heading_id.as_deref())
        .or_else(|| {
            s.viewers
                .editor
                .docs
                .get(doc_id)
                .and_then(|d| d.focused_block_id.as_deref())
        });
    let doc_stats = stats_for_doc(s, doc_id);

    let id_close = doc_id.to_owned();
    let header = row()
        .key(format!("notes/{doc_id}/outline/header"))
        .w_full()
        .h(38.0)
        .px(12.0)
        .items_center()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::table_of_contents(13.0, t.fg_tertiary))
                .child(
                    text("Outline")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(if headings.is_empty() {
                    el()
                } else {
                    text(headings.len().to_string())
                        .font(text_px(10.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .px(5.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(t.muted.alpha(0.6))
                }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::x(13.0, t.fg_tertiary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notes/{doc_id}/outline/close"))
                    .a11y_label("Close outline"),
            )
            .press_on_return()
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.ui_mut(&id_close).outline_open = false;
            }),
        );

    let body = if headings.is_empty() {
        col()
            .key(format!("notes/{doc_id}/outline/empty"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(14.0)
            .py(24.0)
            .gap(4.0)
            .child(
                text("No headings yet")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text("Add # headings to navigate sections from here.")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else {
        let mut list = col()
            .key(format!("notes/{doc_id}/outline/list"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .px(8.0)
            .py(8.0)
            .gap(2.0);

        for (idx, h) in headings.iter().enumerate() {
            let depth = h.level.saturating_sub(min_level).min(3);
            let indent_px = 8.0 + (depth as f32) * 12.0;
            let is_active = active_id == Some(h.block_id.as_str());
            let is_top = depth == 0;

            let id_doc = doc_id.to_owned();
            let id_block = h.block_id.clone();

            let mut item = row()
                .key(format!("notes/{doc_id}/outline/item/{idx}/{}", h.block_id))
                .w_full()
                .min_h(26.0)
                .pl(indent_px)
                .pr(8.0)
                .py(4.0)
                .items_center()
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .fill(if is_active {
                    t.accent.alpha(0.55)
                } else {
                    rune::Color::TRANSPARENT
                })
                .hover_fill(t.accent.alpha(0.45))
                .role("button")
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    jump_to_heading(st, &id_doc, &id_block, tx);
                });

            if is_active {
                item = item.border_sides([0.0, 0.0, 0.0, 2.0], t.fg_accent);
            }

            item = item.child(
                text(h.text.clone())
                    .font(text_px(
                        if is_top { 12.0 } else { 11.5 },
                        16.0,
                        if is_active || is_top {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        },
                    ))
                    .color(if is_active {
                        t.foreground
                    } else if is_top {
                        t.fg_primary
                    } else {
                        t.fg_secondary
                    })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );

            list = list.child(item);
        }
        list
    };

    let footer = row()
        .key(format!("notes/{doc_id}/outline/footer"))
        .w_full()
        .px(12.0)
        .py(8.0)
        .items_center()
        .justify_between()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            text(format!("{} words", fmt_count(doc_stats.words)))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text(format_reading_time(doc_stats))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    col()
        .key(format!("notes/{doc_id}/outline-rail"))
        .w(OUTLINE_RAIL_WIDTH)
        .shrink_by(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.bg_layer_1.alpha(0.65))
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
        .child(header)
        .child(body)
        .child(footer)
}
