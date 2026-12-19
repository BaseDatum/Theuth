//! Floating inline formatting toolbar anchored above non-empty text selection.
//!
//! Owned by lane `viewer-editor-chrome`.
//! Port of `crates/desktop/ui/src/components/editor/NoteFormattingToolbar.tsx` and
//! `crates/desktop/ui/src/components/editor/toolbar.ts`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{
    Align, Cursor, Cx, El, Key, KeyEvent, Side, TextEdit, Tx, col, el, row, text, text_input,
};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, PopoverProps, TooltipOptions,
    apply_shadow_lg, dropdown_menu_item, dropdown_menu_with, popover_with, tooltip_with,
};

use super::blocks::{DocBlock, DocBlockKind};
use super::find_plugin::{find_block, find_block_mut, sync_blocks_text_to_yjs};
use super::guest_attachments;

const MAX_INDENT: u8 = 6;
const COPY_FEEDBACK_MS: u64 = 1600;

/// Toolbar-local transient state stored inside `FindBarState` (which lives in `EditorState`)
/// so `TextEdit` has a stable `&mut State` borrow for `El::on_edit` without modifying
/// frozen `DocEditorInstance` or `InlineMarks` structs in `mod.rs`.
#[derive(Default)]
pub struct ToolbarLocalState {
    pub(super) link_edit: TextEdit,
    pub(super) link_popover_doc: Option<String>,
    pub(super) underline: bool,
    pub(super) copied_until_ms: u64,
}

/// Inline formatting marks toggleable from the floating toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineMarkKind {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    Highlight,
}

// ---------------------------------------------------------------------------
// Link URL normalization (exact port of `normalizeLinkHref` in NoteFormattingToolbar.tsx)
// ---------------------------------------------------------------------------

/// Normalizes a user-entered link href: preserves `http://`, `https://`, `mailto:`, `tel:`,
/// root-relative `/`, and fragment `#` URLs; prepends `https://` to bare hostnames.
pub fn normalize_link_href(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || trimmed.starts_with('/')
        || trimmed.starts_with('#')
    {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    }
}

/// Parses a markdown link `[label](url)` if `slice` is exactly a markdown link, returning `(label, url)`.
fn parse_markdown_link(slice: &str) -> Option<(&str, &str)> {
    let inner = slice.strip_prefix('[')?;
    let close_bracket = inner.find("](")?;
    let label = &inner[..close_bracket];
    let rest = &inner[close_bracket + 2..];
    let url = rest.strip_suffix(')')?;
    if url.contains(')') {
        return None;
    }
    Some((label, url))
}

fn clamp_selection_to_char_bounds(text: &str, a: usize, b: usize) -> (usize, usize) {
    let len = text.len();
    let mut start = a.min(b).min(len);
    let mut end = a.max(b).min(len);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    while end < len && !text.is_char_boundary(end) {
        end += 1;
    }
    (start, end)
}

fn mark_delimiters(mark: InlineMarkKind) -> (&'static str, &'static str) {
    match mark {
        InlineMarkKind::Bold => ("**", "**"),
        InlineMarkKind::Italic => ("*", "*"),
        InlineMarkKind::Underline => ("<u>", "</u>"),
        InlineMarkKind::Strike => ("~~", "~~"),
        InlineMarkKind::Code => ("`", "`"),
        InlineMarkKind::Highlight => ("==", "=="),
    }
}

// ---------------------------------------------------------------------------
// Formatting mutations (mutates DocEditorInstance + syncs to Yjs)
// ---------------------------------------------------------------------------

/// Toggles an inline mark on the active selection in `doc_id` and syncs the block to Yjs.
pub fn toggle_inline_mark(s: &mut State, doc_id: &str, mark: InlineMarkKind, tx: &mut Tx) {
    let mut yjs_updates: Vec<(String, String)> = Vec::new();
    {
        let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) else {
            return;
        };
        match mark {
            InlineMarkKind::Bold => doc.active_marks.bold = !doc.active_marks.bold,
            InlineMarkKind::Italic => doc.active_marks.italic = !doc.active_marks.italic,
            InlineMarkKind::Underline => {}
            InlineMarkKind::Strike => doc.active_marks.strike = !doc.active_marks.strike,
            InlineMarkKind::Code => doc.active_marks.code = !doc.active_marks.code,
            InlineMarkKind::Highlight => doc.active_marks.highlight = !doc.active_marks.highlight,
        }

        if let (Some(bid), Some((raw_a, raw_b))) =
            (doc.focused_block_id.clone(), doc.selection_range)
        {
            if let Some(block) = find_block_mut(&mut doc.blocks, &bid) {
                let (start, end) = clamp_selection_to_char_bounds(&block.text, raw_a, raw_b);
                if start < end {
                    let (open, close) = mark_delimiters(mark);
                    let selected = &block.text[start..end];
                    // Check whether the selection itself or immediate surroundings carry the delimiter.
                    let inner_wrapped = selected.len() >= open.len() + close.len()
                        && selected.starts_with(open)
                        && selected.ends_with(close);
                    let outer_wrapped = start >= open.len()
                        && block.text.len() >= end + close.len()
                        && block.text[start - open.len()..start] == *open
                        && block.text[end..end + close.len()] == *close;

                    if inner_wrapped {
                        let unwrapped = selected[open.len()..selected.len() - close.len()].to_owned();
                        let new_end = start + unwrapped.len();
                        block.text.replace_range(start..end, &unwrapped);
                        doc.selection_range = Some((start, new_end));
                    } else if outer_wrapped {
                        let inner = selected.to_owned();
                        let new_start = start - open.len();
                        let new_end = new_start + inner.len();
                        block
                            .text
                            .replace_range(new_start..end + close.len(), &inner);
                        doc.selection_range = Some((new_start, new_end));
                    } else {
                        let wrapped = format!("{open}{selected}{close}");
                        let new_end = start + wrapped.len();
                        block.text.replace_range(start..end, &wrapped);
                        doc.selection_range = Some((start, new_end));
                    }
                    yjs_updates.push((bid, block.text.clone()));
                    doc.yjs_revision = doc.yjs_revision.wrapping_add(1);
                }
            }
        }
    }

    if mark == InlineMarkKind::Underline {
        s.viewers.editor.find.toolbar.underline = !s.viewers.editor.find.toolbar.underline;
    }

    if !yjs_updates.is_empty() {
        sync_blocks_text_to_yjs(s, doc_id, yjs_updates, tx);
    }
    tx.instant();
}

/// Opens the Link URL popover for `doc_id`, pre-filling any existing markdown link URL in the
/// active selection and focusing the URL input.
pub fn open_link_popover(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let existing_url = s
        .viewers
        .editor
        .docs
        .get(doc_id)
        .and_then(|doc| {
            let bid = doc.focused_block_id.as_deref()?;
            let (raw_a, raw_b) = doc.selection_range?;
            let block = find_block(&doc.blocks, bid)?;
            let (start, end) = clamp_selection_to_char_bounds(&block.text, raw_a, raw_b);
            if start >= end {
                return None;
            }
            parse_markdown_link(&block.text[start..end]).map(|(_, u)| u.to_owned())
        })
        .unwrap_or_default();

    let tb = &mut s.viewers.editor.find.toolbar;
    tb.link_edit.text = existing_url;
    tb.link_edit.anchor = 0;
    tb.link_edit.focus = tb.link_edit.text.len();
    tb.link_popover_doc = Some(doc_id.to_owned());

    let pop_key = link_popover_key(doc_id);
    s.ui.open(&pop_key);
    tx.focus(link_input_key(doc_id), false);
    tx.instant();
}

/// Closes the Link URL popover.
pub fn close_link_popover(s: &mut State, tx: &mut Tx) {
    if let Some(doc_id) = s.viewers.editor.find.toolbar.link_popover_doc.take() {
        s.ui.close(&link_popover_key(&doc_id));
    }
    tx.instant();
}

/// Applies `raw_url` (normalized via [`normalize_link_href`]) to the active selection in `doc_id`.
/// An empty URL removes an existing link (matching `NoteFormattingToolbar.tsx`).
pub fn apply_link(s: &mut State, doc_id: &str, raw_url: &str, tx: &mut Tx) {
    let href = normalize_link_href(raw_url);
    if href.is_empty() {
        unlink_selection(s, doc_id, tx);
        return;
    }

    let mut yjs_updates: Vec<(String, String)> = Vec::new();
    if let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) {
        if let (Some(bid), Some((raw_a, raw_b))) =
            (doc.focused_block_id.clone(), doc.selection_range)
        {
            if let Some(block) = find_block_mut(&mut doc.blocks, &bid) {
                let (start, end) = clamp_selection_to_char_bounds(&block.text, raw_a, raw_b);
                if start < end {
                    let slice = &block.text[start..end];
                    let label = parse_markdown_link(slice)
                        .map(|(l, _)| l.to_owned())
                        .unwrap_or_else(|| slice.to_owned());
                    let replacement = format!("[{label}]({href})");
                    let new_end = start + replacement.len();
                    block.text.replace_range(start..end, &replacement);
                    doc.selection_range = Some((start, new_end));
                    yjs_updates.push((bid, block.text.clone()));
                    doc.yjs_revision = doc.yjs_revision.wrapping_add(1);
                }
            }
        }
    }

    close_link_popover(s, tx);
    if !yjs_updates.is_empty() {
        sync_blocks_text_to_yjs(s, doc_id, yjs_updates, tx);
    }
    tx.instant();
}

/// Unwraps a markdown link `[label](url)` in the active selection back to `label`.
pub fn unlink_selection(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let mut yjs_updates: Vec<(String, String)> = Vec::new();
    if let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) {
        if let (Some(bid), Some((raw_a, raw_b))) =
            (doc.focused_block_id.clone(), doc.selection_range)
        {
            if let Some(block) = find_block_mut(&mut doc.blocks, &bid) {
                let (start, end) = clamp_selection_to_char_bounds(&block.text, raw_a, raw_b);
                if start < end {
                    let slice = &block.text[start..end];
                    if let Some((label, _)) = parse_markdown_link(slice) {
                        let plain = label.to_owned();
                        let new_end = start + plain.len();
                        block.text.replace_range(start..end, &plain);
                        doc.selection_range = Some((start, new_end));
                        yjs_updates.push((bid, block.text.clone()));
                        doc.yjs_revision = doc.yjs_revision.wrapping_add(1);
                    }
                }
            }
        }
    }

    close_link_popover(s, tx);
    if !yjs_updates.is_empty() {
        sync_blocks_text_to_yjs(s, doc_id, yjs_updates, tx);
    }
    tx.instant();
}

/// Converts the currently focused block's [`DocBlockKind`] and syncs to Yjs.
pub fn convert_focused_block(s: &mut State, doc_id: &str, target: DocBlockKind, tx: &mut Tx) {
    let mut yjs_updates: Vec<(String, String)> = Vec::new();
    if let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) {
        if let Some(bid) = doc.focused_block_id.clone() {
            if let Some(block) = find_block_mut(&mut doc.blocks, &bid) {
                if block.kind != target {
                    block.kind = target;
                    yjs_updates.push((bid, block.text.clone()));
                    doc.yjs_revision = doc.yjs_revision.wrapping_add(1);
                }
            }
        }
    }
    if !yjs_updates.is_empty() {
        sync_blocks_text_to_yjs(s, doc_id, yjs_updates, tx);
    }
    tx.instant();
}

/// Adjusts the focused block's indentation (`delta = +1` for indent, `-1` for outdent).
pub fn indent_focused_block(s: &mut State, doc_id: &str, delta: i8, tx: &mut Tx) {
    let mut yjs_updates: Vec<(String, String)> = Vec::new();
    if let Some(doc) = s.viewers.editor.docs.get_mut(doc_id) {
        if let Some(bid) = doc.focused_block_id.clone() {
            if let Some(block) = find_block_mut(&mut doc.blocks, &bid) {
                let next = if delta > 0 {
                    block.indent.saturating_add(delta as u8).min(MAX_INDENT)
                } else {
                    block.indent.saturating_sub(delta.unsigned_abs())
                };
                if next != block.indent {
                    block.indent = next;
                    yjs_updates.push((bid, block.text.clone()));
                    doc.yjs_revision = doc.yjs_revision.wrapping_add(1);
                }
            }
        }
    }
    if !yjs_updates.is_empty() {
        sync_blocks_text_to_yjs(s, doc_id, yjs_updates, tx);
    }
    tx.instant();
}

// ---------------------------------------------------------------------------
// Keys & UI helpers
// ---------------------------------------------------------------------------

fn link_popover_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/link-popover")
}

fn link_input_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/link-input")
}

fn block_type_menu_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/block-type-menu")
}

fn block_kind_label(kind: &DocBlockKind) -> &'static str {
    match kind {
        DocBlockKind::Paragraph => "Text",
        DocBlockKind::Heading(1) => "Heading 1",
        DocBlockKind::Heading(2) => "Heading 2",
        DocBlockKind::Heading(_) => "Heading 3",
        DocBlockKind::BulletListItem => "Bullet list",
        DocBlockKind::NumberedListItem => "Numbered list",
        DocBlockKind::CheckListItem { .. } => "Checklist",
        DocBlockKind::Quote => "Quote",
        DocBlockKind::CodeBlock { .. } => "Code",
        DocBlockKind::Divider => "Divider",
        DocBlockKind::Frontmatter => "Frontmatter",
        DocBlockKind::Image { .. } => "Image",
        DocBlockKind::File { .. } => "File",
        DocBlockKind::Table => "Table",
    }
}

fn badge_glyph(label: &str, color: rune::Color) -> El {
    el().size(16.0, 16.0)
        .center()
        .child(text(label.to_owned()).font(text_px(10.5, 14.7, weight::SEMIBOLD)).color(color))
}

fn toolbar_divider(t: &'static Tok) -> El {
    el().w(1.0).h(16.0).mx(2.0).fill(t.border_subtle)
}

fn toolbar_btn(
    t: &'static Tok,
    key: String,
    tip: &str,
    icon: El,
    active: bool,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let bg = if active {
        t.fg_accent.alpha(0.16)
    } else {
        rune::Color::TRANSPARENT
    };
    let mut btn = el()
        .key(key)
        .role("button")
        .label(tip.to_owned())
        .size(28.0, 28.0)
        .center()
        .radius(radius::MD)
        .fill(bg)
        .disabled(disabled)
        .opacity(if disabled { 0.4 } else { 1.0 });

    if !disabled {
        btn = btn
            .hover(if active {
                t.fg_accent.alpha(0.24)
            } else {
                t.bg_layer_3
            })
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(on_press);
    }

    tooltip_with(
        btn.child(icon),
        tip,
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    )
}

// ---------------------------------------------------------------------------
// Frozen seam: `formatting_toolbar::view`
// ---------------------------------------------------------------------------

/// Renders the floating inline formatting pill toolbar when `doc_id` has a non-empty text
/// selection (or an active Link popover / Turn-into menu, or a selected Image/File block).
///
/// Includes:
/// - Block-type "Turn into" dropdown (Text, H1/H2/H3, Bullet, Numbered, Checklist, Quote, Code, Divider)
/// - Inline marks: Bold (`⌘B`), Italic (`⌘I`), Underline (`⌘U`), Strikethrough (`⌘⇧X`), Inline Code (`⌘E`), Highlight (`⌘⇧H`)
/// - Link popover (`⌘K`) with URL input, Apply, and Unlink
/// - Indent (`Tab`) & Outdent (`⇧Tab`)
/// - Contextual Image / File copy & download actions (matching `NoteFormattingToolbar.tsx`)
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let doc = s.viewers.editor.docs.get(doc_id)?;
    let menu_key = block_type_menu_key(doc_id);
    let pop_key = link_popover_key(doc_id);
    let link_open = s.viewers.editor.find.toolbar.link_popover_doc.as_deref() == Some(doc_id)
        || s.ui.is_open(&pop_key);
    let menu_open = s.ui.is_open(&menu_key);

    let focused_block = doc
        .focused_block_id
        .as_deref()
        .and_then(|bid| find_block(&doc.blocks, bid));

    let has_text_selection = doc.selection_range.is_some_and(|(a, b)| a != b);
    let media_selected = focused_block.is_some_and(|b| {
        matches!(b.kind, DocBlockKind::Image { .. } | DocBlockKind::File { .. })
            && doc.selection_range.is_some()
    });

    if !has_text_selection && !link_open && !menu_open && !media_selected {
        return None;
    }

    let t = tok(cx);
    let base_key = format!("editor-fmt-toolbar:{doc_id}");

    // ---- Contextual media toolbar when an Image or File block is selected without text ----
    if !has_text_selection && !link_open && !menu_open {
        if let Some(block) = focused_block {
            match &block.kind {
                DocBlockKind::Image { url, caption } => {
                    let copied = now_ms() < s.viewers.editor.find.toolbar.copied_until_ms;
                    let url_copy = url.clone();
                    let url_dl = url.clone();
                    let caption_dl = caption.clone();
                    let doc_dl = doc_id.to_owned();
                    let url_open = url.clone();
                    let doc_open = doc_id.to_owned();

                    let pill = apply_shadow_lg(
                        row()
                            .key(format!("{base_key}/media-pill"))
                            .items_center()
                            .gap(2.0)
                            .h(36.0)
                            .px(6.0)
                            .radius(12.0)
                            .fill(t.bg_elevated.alpha(0.95))
                            .border(1.0, t.border_default)
                            .backdrop_blur(8.0)
                            .hit()
                            .wheel_passes_below()
                            .child(toolbar_btn(
                                t,
                                format!("{base_key}/img-preview"),
                                "Preview image",
                                icons::image(14.0, t.fg_primary),
                                false,
                                url.is_empty(),
                                move |s, tx| {
                                    super::image_lightbox::open_for_doc(s, &doc_open, &url_open, tx);
                                },
                            ))
                            .child(toolbar_btn(
                                t,
                                format!("{base_key}/img-copy"),
                                if copied { "Copied" } else { "Copy image" },
                                if copied {
                                    icons::check(14.0, t.status_success_fg)
                                } else {
                                    icons::copy(14.0, t.fg_primary)
                                },
                                false,
                                url.is_empty(),
                                move |s, tx| {
                                    tx.copy(url_copy.clone());
                                    s.viewers.editor.find.toolbar.copied_until_ms =
                                        now_ms().saturating_add(COPY_FEEDBACK_MS);
                                    tx.instant();
                                },
                            ))
                            .child(toolbar_btn(
                                t,
                                format!("{base_key}/img-download"),
                                "Download image",
                                icons::download(14.0, t.fg_primary),
                                false,
                                url.is_empty(),
                                move |s, tx| {
                                    let name = if !caption_dl.trim().is_empty() {
                                        caption_dl.clone()
                                    } else {
                                        guest_attachments::basename_for_url(&url_dl)
                                    };
                                    guest_attachments::save_attachment(s, &doc_dl, &url_dl, &name, tx);
                                },
                            )),
                    );

                    return Some(
                        el().key(format!("{base_key}/host"))
                            .pin(Some(10.0), Some(0.0), None, Some(0.0))
                            .paint_order(25)
                            .center()
                            .wheel_passes_below()
                            .child(pill),
                    );
                }
                DocBlockKind::File { url, name, .. } => {
                    let url_dl = url.clone();
                    let name_dl = name.clone();
                    let doc_dl = doc_id.to_owned();
                    let pill = apply_shadow_lg(
                        row()
                            .key(format!("{base_key}/file-pill"))
                            .items_center()
                            .gap(2.0)
                            .h(36.0)
                            .px(6.0)
                            .radius(12.0)
                            .fill(t.bg_elevated.alpha(0.95))
                            .border(1.0, t.border_default)
                            .backdrop_blur(8.0)
                            .hit()
                            .wheel_passes_below()
                            .child(toolbar_btn(
                                t,
                                format!("{base_key}/file-download"),
                                "Download file",
                                icons::download(14.0, t.fg_primary),
                                false,
                                url.is_empty(),
                                move |s, tx| {
                                    guest_attachments::save_attachment(
                                        s, &doc_dl, &url_dl, &name_dl, tx,
                                    );
                                },
                            )),
                    );

                    return Some(
                        el().key(format!("{base_key}/host"))
                            .pin(Some(10.0), Some(0.0), None, Some(0.0))
                            .paint_order(25)
                            .center()
                            .wheel_passes_below()
                            .child(pill),
                    );
                }
                _ => {}
            }
        }
    }

    // ---- 1. Block-type "Turn into" dropdown ----
    let current_kind = focused_block
        .map(|b| b.kind.clone())
        .unwrap_or(DocBlockKind::Paragraph);
    let current_indent = focused_block.map(|b| b.indent).unwrap_or(0);

    let turn_into_trigger = row()
        .key(format!("{base_key}/turn-into-trigger"))
        .role("button")
        .label("Turn into block type")
        .items_center()
        .gap(4.0)
        .h(28.0)
        .px(8.0)
        .radius(radius::MD)
        .fill(if menu_open {
            t.bg_layer_3
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .child(
            text(block_kind_label(&current_kind))
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        )
        .child(icons::chevron_down(12.0, t.fg_tertiary));

    let make_kind_item = |id: &str,
                          label: &str,
                          icon: El,
                          target: DocBlockKind,
                          selected: bool|
     -> DropdownEntry {
        let doc_sel = doc_id.to_owned();
        let mut props = DropdownMenuItemProps::default().icon(icon);
        if selected {
            props = props.trailing(icons::check(13.0, t.fg_accent));
        }
        dropdown_menu_item(
            cx,
            &menu_key,
            format!("{base_key}/kind-{id}"),
            label,
            props,
            move |s, tx| convert_focused_block(s, &doc_sel, target.clone(), tx),
        )
        .into()
    };

    let entries = vec![
        DropdownEntry::Label("Turn into".to_owned(), false),
        make_kind_item(
            "paragraph",
            "Text",
            icons::pilcrow(13.0, t.fg_secondary),
            DocBlockKind::Paragraph,
            matches!(current_kind, DocBlockKind::Paragraph),
        ),
        make_kind_item(
            "h1",
            "Heading 1",
            badge_glyph("H1", t.fg_secondary),
            DocBlockKind::Heading(1),
            matches!(current_kind, DocBlockKind::Heading(1)),
        ),
        make_kind_item(
            "h2",
            "Heading 2",
            badge_glyph("H2", t.fg_secondary),
            DocBlockKind::Heading(2),
            matches!(current_kind, DocBlockKind::Heading(2)),
        ),
        make_kind_item(
            "h3",
            "Heading 3",
            badge_glyph("H3", t.fg_secondary),
            DocBlockKind::Heading(3),
            matches!(current_kind, DocBlockKind::Heading(3)),
        ),
        DropdownEntry::Separator,
        make_kind_item(
            "bullet",
            "Bullet list",
            icons::list(13.0, t.fg_secondary),
            DocBlockKind::BulletListItem,
            matches!(current_kind, DocBlockKind::BulletListItem),
        ),
        make_kind_item(
            "numbered",
            "Numbered list",
            icons::list_ordered(13.0, t.fg_secondary),
            DocBlockKind::NumberedListItem,
            matches!(current_kind, DocBlockKind::NumberedListItem),
        ),
        make_kind_item(
            "checklist",
            "Checklist",
            icons::list_checks(13.0, t.fg_secondary),
            DocBlockKind::CheckListItem { checked: false },
            matches!(current_kind, DocBlockKind::CheckListItem { .. }),
        ),
        DropdownEntry::Separator,
        make_kind_item(
            "quote",
            "Quote",
            badge_glyph("”", t.fg_secondary),
            DocBlockKind::Quote,
            matches!(current_kind, DocBlockKind::Quote),
        ),
        make_kind_item(
            "code",
            "Code block",
            icons::code_2(13.0, t.fg_secondary),
            DocBlockKind::CodeBlock {
                language: String::new(),
            },
            matches!(current_kind, DocBlockKind::CodeBlock { .. }),
        ),
        make_kind_item(
            "divider",
            "Divider",
            icons::minus(13.0, t.fg_secondary),
            DocBlockKind::Divider,
            matches!(current_kind, DocBlockKind::Divider),
        ),
    ];

    let turn_into = dropdown_menu_with(
        cx,
        menu_key.clone(),
        menu_open,
        turn_into_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .side_offset(6.0)
            .min_width(180.0)
            .a11y_label("Turn block into"),
    );

    // ---- 2. Inline mark toggles (Bold, Italic, Underline, Strike, Code, Highlight) ----
    let marks = &doc.active_marks;
    let underline_active = s.viewers.editor.find.toolbar.underline;

    let mark_btn = |id: &str,
                    tip: &str,
                    active: bool,
                    icon: El,
                    kind: InlineMarkKind|
     -> El {
        let doc_m = doc_id.to_owned();
        toolbar_btn(
            t,
            format!("{base_key}/mark-{id}"),
            tip,
            icon,
            active,
            false,
            move |s, tx| toggle_inline_mark(s, &doc_m, kind, tx),
        )
    };

    let bold_btn = mark_btn(
        "bold",
        "Bold (⌘B)",
        marks.bold,
        icons::bold(
            14.0,
            if marks.bold { t.fg_accent } else { t.fg_primary },
        ),
        InlineMarkKind::Bold,
    );
    let italic_btn = mark_btn(
        "italic",
        "Italic (⌘I)",
        marks.italic,
        icons::italic(
            14.0,
            if marks.italic { t.fg_accent } else { t.fg_primary },
        ),
        InlineMarkKind::Italic,
    );
    let underline_btn = mark_btn(
        "underline",
        "Underline (⌘U)",
        underline_active,
        icons::underline(
            14.0,
            if underline_active {
                t.fg_accent
            } else {
                t.fg_primary
            },
        ),
        InlineMarkKind::Underline,
    );
    let strike_btn = mark_btn(
        "strike",
        "Strikethrough (⌘⇧X)",
        marks.strike,
        icons::strikethrough(
            14.0,
            if marks.strike { t.fg_accent } else { t.fg_primary },
        ),
        InlineMarkKind::Strike,
    );
    let code_btn = mark_btn(
        "code",
        "Inline code (⌘E)",
        marks.code,
        icons::code(
            14.0,
            if marks.code { t.fg_accent } else { t.fg_primary },
        ),
        InlineMarkKind::Code,
    );
    let highlight_btn = mark_btn(
        "highlight",
        "Highlight (⌘⇧H)",
        marks.highlight,
        icons::highlighter(
            14.0,
            if marks.highlight {
                t.fg_accent
            } else {
                t.fg_primary
            },
        ),
        InlineMarkKind::Highlight,
    );

    // ---- 3. Link popover (URL input + Apply + Unlink) ----
    let selection_has_link = focused_block
        .and_then(|block| {
            let (a, b) = doc.selection_range?;
            let (start, end) = clamp_selection_to_char_bounds(&block.text, a, b);
            (start < end)
                .then(|| parse_markdown_link(&block.text[start..end]).is_some())
        })
        .unwrap_or(false);

    let doc_link_toggle = doc_id.to_owned();
    let link_trigger = tooltip_with(
        el()
            .key(format!("{base_key}/link-trigger"))
            .role("button")
            .label("Add or edit link (⌘K)")
            .size(28.0, 28.0)
            .center()
            .radius(radius::MD)
            .fill(if link_open || selection_has_link {
                t.fg_accent.alpha(0.16)
            } else {
                rune::Color::TRANSPARENT
            })
            .hover(if link_open || selection_has_link {
                t.fg_accent.alpha(0.24)
            } else {
                t.bg_layer_3
            })
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if s.viewers.editor.find.toolbar.link_popover_doc.as_deref()
                    == Some(doc_link_toggle.as_str())
                {
                    close_link_popover(s, tx);
                } else {
                    open_link_popover(s, &doc_link_toggle, tx);
                }
            })
            .child(icons::link(
                14.0,
                if link_open || selection_has_link {
                    t.fg_accent
                } else {
                    t.fg_primary
                },
            )),
        "Link (⌘K)",
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    );

    let doc_link_enter = doc_id.to_owned();
    let link_input = text_input(
        &s.viewers.editor.find.toolbar.link_edit,
        text_xs(weight::NORMAL),
    )
    .key(link_input_key(doc_id))
    .label("Link URL")
    .placeholder("https://example.com", t.fg_tertiary)
    .single_line()
    .align_y(Align::Center)
    .select_all_on_focus(true)
    .h(28.0)
    .w(212.0)
    .px(8.0)
    .radius(radius::MD)
    .fill(t.bg_page)
    .border(1.0, t.border_default)
    .focus_border(t.fg_accent)
    .color(t.fg_primary)
    .caret(t.fg_primary, t.fg_accent.alpha(0.25))
    .on_edit(|st: &mut State| &mut st.viewers.editor.find.toolbar.link_edit)
    .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| match ev.key {
        Key::Enter => {
            let raw = st.viewers.editor.find.toolbar.link_edit.text.clone();
            apply_link(st, &doc_link_enter, &raw, tx);
            true
        }
        Key::Escape => {
            close_link_popover(st, tx);
            true
        }
        _ => false,
    });

    let doc_link_apply = doc_id.to_owned();
    let link_apply_btn = tooltip_with(
        el()
            .key(format!("{base_key}/link-apply"))
            .role("button")
            .label("Apply link")
            .h(28.0)
            .px(10.0)
            .center()
            .radius(radius::MD)
            .fill(t.fg_accent)
            .hover(t.fg_accent_hover)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let raw = s.viewers.editor.find.toolbar.link_edit.text.clone();
                apply_link(s, &doc_link_apply, &raw, tx);
            })
            .child(
                text("Apply")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_inverse),
            ),
        "Apply link (Enter)",
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    );

    let doc_link_unlink = doc_id.to_owned();
    let link_unlink_btn = tooltip_with(
        el()
            .key(format!("{base_key}/link-unlink"))
            .role("button")
            .label("Remove link")
            .size(28.0, 28.0)
            .center()
            .radius(radius::MD)
            .fill(t.bg_layer_2)
            .border(1.0, t.border_subtle)
            .hover(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                unlink_selection(s, &doc_link_unlink, tx);
            })
            .child(icons::unlink(13.0, t.fg_secondary)),
        "Remove link",
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    );

    let link_popover_body = col()
        .key(format!("{base_key}/link-popover-body"))
        .gap(6.0)
        .child(
            text("Link URL")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(link_input)
                .child(link_apply_btn)
                .child(link_unlink_btn),
        );

    let link_control = popover_with(
        cx,
        pop_key,
        link_open,
        link_trigger,
        link_popover_body,
        PopoverProps::default()
            .side(Side::Bottom)
            .align(Align::Center)
            .side_offset(8.0)
            .width(None)
            .padding(10.0)
            .radius(10.0)
            .wire_trigger_toggle(false)
            .a11y_label("Edit link URL")
            .on_close(|s, tx| {
                s.viewers.editor.find.toolbar.link_popover_doc = None;
                tx.instant();
            }),
    );

    // ---- 4. Indent / Outdent controls ----
    let doc_outdent = doc_id.to_owned();
    let outdent_btn = toolbar_btn(
        t,
        format!("{base_key}/outdent"),
        "Decrease indent (⇧Tab)",
        icons::indent_decrease(14.0, t.fg_primary),
        false,
        current_indent == 0,
        move |s, tx| indent_focused_block(s, &doc_outdent, -1, tx),
    );

    let doc_indent = doc_id.to_owned();
    let indent_btn = toolbar_btn(
        t,
        format!("{base_key}/indent"),
        "Increase indent (Tab)",
        icons::indent_increase(14.0, t.fg_primary),
        false,
        current_indent >= MAX_INDENT,
        move |s, tx| indent_focused_block(s, &doc_indent, 1, tx),
    );

    // ---- Assemble floating pill ----
    let pill = apply_shadow_lg(
        row()
            .key(format!("{base_key}/pill"))
            .role("toolbar")
            .label("Text formatting")
            .items_center()
            .gap(2.0)
            .h(36.0)
            .px(6.0)
            .radius(12.0)
            .fill(t.bg_elevated.alpha(0.95))
            .border(1.0, t.border_default)
            .backdrop_blur(8.0)
            .hit()
            .wheel_passes_below()
            .child(turn_into)
            .child(toolbar_divider(t))
            .child(bold_btn)
            .child(italic_btn)
            .child(underline_btn)
            .child(strike_btn)
            .child(code_btn)
            .child(highlight_btn)
            .child(toolbar_divider(t))
            .child(link_control)
            .child(toolbar_divider(t))
            .child(outdent_btn)
            .child(indent_btn),
    );

    Some(
        el().key(format!("{base_key}/host"))
            .pin(Some(10.0), Some(0.0), None, Some(0.0))
            .paint_order(25)
            .center()
            .wheel_passes_below()
            .child(pill),
    )
}
