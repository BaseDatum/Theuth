//! Floating inline formatting toolbar matching `NoteFormattingToolbar.tsx`.
//!
//! Owned by lane `viewer-editor-chrome`.
//! Port of `crates/desktop/ui/src/components/editor/NoteFormattingToolbar.tsx` and
//! `crates/desktop/ui/src/components/editor/toolbar.ts`.

use rune::{
    Align, Color, Cursor, Cx, El, FileDialogOptions, FileDialogResult, Icon, Key, KeyEvent, Side,
    TextEdit, Tx, col, el, row, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_xs, tok, weight};
use crate::ui::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, PopoverProps, TooltipOptions,
    apply_shadow_lg, dropdown_menu_item, dropdown_menu_with, popover_with, tooltip_with,
};

use super::blocks::{self, DocBlockKind};
use super::find_plugin::{find_block, find_block_mut, sync_blocks_text_to_yjs};
use super::guest_attachments;
use super::note_images;

const MAX_INDENT: u8 = 6;

// Lucide icons not generated into `crate::icons`.
static ALIGN_LEFT_ICON: Icon = Icon {
    name: "lucide-align-left",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 12H3"/><path d="M17 18H3"/><path d="M21 6H3"/></g>"#,
};
static ALIGN_CENTER_ICON: Icon = Icon {
    name: "lucide-align-center",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 12H7"/><path d="M19 18H5"/><path d="M21 6H3"/></g>"#,
};
static ALIGN_RIGHT_ICON: Icon = Icon {
    name: "lucide-align-right",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12H9"/><path d="M21 18H7"/><path d="M21 6H3"/></g>"#,
};
static TABLE_CELLS_MERGE_ICON: Icon = Icon {
    name: "lucide-table-cells-merge",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 21v-6"/><path d="M12 9V3"/><path d="M3 15h18"/><path d="M3 9h18"/><rect width="18" height="18" x="3" y="3" rx="2"/></g>"#,
};

/// Named color swatches matching BlockNote's `ColorStyleButton` palette.
pub const COLOR_SWATCHES: &[(&str, &str)] = &[
    ("default", "Default"),
    ("gray", "Gray"),
    ("brown", "Brown"),
    ("red", "Red"),
    ("orange", "Orange"),
    ("yellow", "Yellow"),
    ("green", "Green"),
    ("blue", "Blue"),
    ("purple", "Purple"),
    ("pink", "Pink"),
];

/// Map a BlockNote color name to a foreground swatch color.
pub fn resolve_text_color(name: &str, t: &Tok) -> Option<Color> {
    match name {
        "gray" => Some(t.fg_tertiary),
        "brown" => Some(Color::srgb(0x9E6B4F)),
        "red" => Some(t.status_danger_fg),
        "orange" => Some(Color::srgb(0xD97A29)),
        "yellow" => Some(t.status_warning_fg),
        "green" => Some(t.status_success_fg),
        "blue" => Some(t.status_info_fg),
        "purple" => Some(Color::srgb(0x9E6BD9)),
        "pink" => Some(Color::srgb(0xD65C94)),
        _ => None,
    }
}

/// Map a BlockNote background color name to a subtle block wash.
pub fn resolve_background_color(name: &str, t: &Tok) -> Option<Color> {
    resolve_text_color(name, t).map(|c| c.alpha(0.14))
}

/// Toolbar-local transient state stored inside `FindBarState` (which lives in `EditorState`)
/// so `TextEdit` has a stable `&mut State` borrow for `El::on_edit` without modifying
/// frozen `DocEditorInstance` or `InlineMarks` structs in `mod.rs`.
#[derive(Default)]
pub struct ToolbarLocalState {
    pub(super) link_edit: TextEdit,
    pub(super) link_popover_doc: Option<String>,
    pub(super) caption_edit: TextEdit,
    pub(super) caption_popover_doc: Option<String>,
    pub(super) rename_edit: TextEdit,
    pub(super) rename_popover_doc: Option<String>,
    pub(super) underline: bool,
}

/// Inline formatting marks toggleable from the floating toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineMarkKind {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
}

// ---------------------------------------------------------------------------
// Link URL normalization (exact port of `normalizeLinkHref` in NoteFormattingToolbar.tsx)
// ---------------------------------------------------------------------------

/// Normalizes a user-entered link href: preserves explicit safe schemes (`https:`, `http:`,
/// `theuth:`, `mailto:`, `tel:`, `code:`), root-relative `/`, and fragment `#` URLs;
/// prepends `https://` to bare hostnames.
pub fn normalize_link_href(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("theuth:")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("code:")
        || trimmed.starts_with('/')
        || trimmed.starts_with('#')
    {
        trimmed.to_owned()
    } else if has_url_scheme(&lower) {
        // Reject unsupported explicit schemes (e.g. javascript:) matching `links.isValidLink`.
        String::new()
    } else {
        format!("https://{trimmed}")
    }
}

fn has_url_scheme(lower: &str) -> bool {
    let Some(colon) = lower.find(':') else {
        return false;
    };
    if colon == 0 {
        return false;
    }
    let prefix = &lower[..colon];
    let mut chars = prefix.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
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
        }

        if let (Some(bid), Some((raw_a, raw_b))) =
            (doc.focused_block_id.clone(), doc.selection_range)
        {
            if let Some(block) = find_block_mut(&mut doc.blocks, &bid) {
                let (start, end) = clamp_selection_to_char_bounds(&block.text, raw_a, raw_b);
                if start < end {
                    let (open, close) = mark_delimiters(mark);
                    let selected = &block.text[start..end];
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

fn unlink_selection(s: &mut State, doc_id: &str, tx: &mut Tx) {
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

/// Adjusts the focused block's indentation (`delta = +1` for nest, `-1` for unnest).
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

fn open_caption_popover(s: &mut State, doc_id: &str, initial: String, tx: &mut Tx) {
    let tb = &mut s.viewers.editor.find.toolbar;
    tb.caption_edit.text = initial;
    tb.caption_edit.anchor = 0;
    tb.caption_edit.focus = tb.caption_edit.text.len();
    tb.caption_popover_doc = Some(doc_id.to_owned());
    s.ui.open(&caption_popover_key(doc_id));
    tx.focus(caption_input_key(doc_id), false);
    tx.instant();
}

fn close_caption_popover(s: &mut State, tx: &mut Tx) {
    if let Some(doc_id) = s.viewers.editor.find.toolbar.caption_popover_doc.take() {
        s.ui.close(&caption_popover_key(&doc_id));
    }
    tx.instant();
}

fn open_rename_popover(s: &mut State, doc_id: &str, initial: String, tx: &mut Tx) {
    let tb = &mut s.viewers.editor.find.toolbar;
    tb.rename_edit.text = initial;
    tb.rename_edit.anchor = 0;
    tb.rename_edit.focus = tb.rename_edit.text.len();
    tb.rename_popover_doc = Some(doc_id.to_owned());
    s.ui.open(&rename_popover_key(doc_id));
    tx.focus(rename_input_key(doc_id), false);
    tx.instant();
}

fn close_rename_popover(s: &mut State, tx: &mut Tx) {
    if let Some(doc_id) = s.viewers.editor.find.toolbar.rename_popover_doc.take() {
        s.ui.close(&rename_popover_key(&doc_id));
    }
    tx.instant();
}

fn replace_media_block(doc_id: String, block_id: String, is_image: bool, tx: &mut Tx) {
    let opts = FileDialogOptions {
        title: if is_image {
            "Replace image".into()
        } else {
            "Replace file".into()
        },
        ..Default::default()
    };
    tx.open_file(opts, move |_s: &mut State, res: FileDialogResult, _tx2: &mut Tx| {
        let Ok(Some(path)) = res else {
            return;
        };
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| if is_image { "image.png" } else { "file.bin" }.to_owned());
        let doc_apply = doc_id.clone();
        let block_apply = block_id.clone();
        let name_apply = filename.clone();
        crate::bg::spawn_then(
            "theuth-editor-replace-media",
            move || std::fs::read(&path).map_err(|e| format!("Failed to read file: {e}")),
            move |s3, read_res, tx3| {
                let Ok(bytes) = read_res else {
                    return;
                };
                let size = bytes.len() as u64;
                let ext = if is_image {
                    note_images::image_ext_for("", &name_apply)
                } else {
                    note_images::file_ext_for("", &name_apply)
                };
                let d_up = doc_apply.clone();
                let b_up = block_apply.clone();
                let n_up = name_apply.clone();
                note_images::upload_attachment_bytes(s3, &bytes, &ext, move |s4, up_res, tx4| {
                    if let Ok(url) = up_res {
                        if is_image {
                            blocks::update_image_props(s4, &d_up, &b_up, Some(url.clone()), None, None, tx4);
                            note_images::ensure_image(s4, &d_up, &url);
                        } else {
                            blocks::update_file_props(s4, &d_up, &b_up, url, n_up, size, tx4);
                        }
                    }
                });
                tx3.instant();
            },
        );
    });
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

fn color_popover_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/color-popover")
}

fn caption_popover_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/caption-popover")
}

fn caption_input_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/caption-input")
}

fn rename_popover_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/rename-popover")
}

fn rename_input_key(doc_id: &str) -> String {
    format!("editor-fmt-toolbar:{doc_id}/rename-input")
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

fn badge_glyph(label: &str, color: Color) -> El {
    el().size(16.0, 16.0)
        .center()
        .child(text(label.to_owned()).font(text_px(10.5, 14.7, weight::SEMIBOLD)).color(color))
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
        Color::TRANSPARENT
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

/// Renders the floating inline formatting pill toolbar matching `NoteFormattingToolbar.tsx`:
/// `BlockTypeSelect · TableCellMerge · FileCaption · FileReplace · FileRename · FileDelete ·
/// NoteFileDownload · Bold · Italic · Underline · Strikethrough · Inline code ·
/// Align left/center/right · Colour (text+bg) · Nest · Unnest · Link`.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let doc = s.viewers.editor.docs.get(doc_id)?;
    let menu_key = block_type_menu_key(doc_id);
    let pop_key = link_popover_key(doc_id);
    let color_key = color_popover_key(doc_id);
    let cap_key = caption_popover_key(doc_id);
    let ren_key = rename_popover_key(doc_id);

    let link_open = s.viewers.editor.find.toolbar.link_popover_doc.as_deref() == Some(doc_id)
        || s.ui.is_open(&pop_key);
    let menu_open = s.ui.is_open(&menu_key);
    let color_open = s.ui.is_open(&color_key);
    let cap_open = s.viewers.editor.find.toolbar.caption_popover_doc.as_deref() == Some(doc_id)
        || s.ui.is_open(&cap_key);
    let ren_open = s.viewers.editor.find.toolbar.rename_popover_doc.as_deref() == Some(doc_id)
        || s.ui.is_open(&ren_key);

    let focused_block = doc
        .focused_block_id
        .as_deref()
        .and_then(|bid| find_block(&doc.blocks, bid));

    let has_text_selection = doc.selection_range.is_some_and(|(a, b)| a != b);
    let is_image = focused_block.is_some_and(|b| matches!(b.kind, DocBlockKind::Image { .. }));
    let is_file = focused_block.is_some_and(|b| matches!(b.kind, DocBlockKind::File { .. }));
    let is_media = is_image || is_file;
    let is_table = focused_block.is_some_and(|b| matches!(b.kind, DocBlockKind::Table));
    let is_text_block = focused_block.is_none_or(|b| !matches!(
        b.kind,
        DocBlockKind::Image { .. } | DocBlockKind::File { .. } | DocBlockKind::Table | DocBlockKind::Frontmatter
    ));
    let media_selected = is_media && doc.selection_range.is_some();
    let table_selected = is_table && doc.selection_range.is_some();

    if !has_text_selection
        && !link_open
        && !menu_open
        && !color_open
        && !cap_open
        && !ren_open
        && !media_selected
        && !table_selected
    {
        return None;
    }

    let t = tok(cx);
    let base_key = format!("editor-fmt-toolbar:{doc_id}");
    let focused_id = focused_block.map(|b| b.id.clone());
    let focused_extra = focused_id
        .as_deref()
        .map(|bid| blocks::block_extra(doc_id, bid))
        .unwrap_or_default();
    let current_kind = focused_block
        .map(|b| b.kind.clone())
        .unwrap_or(DocBlockKind::Paragraph);
    let current_indent = focused_block.map(|b| b.indent).unwrap_or(0);

    let mut pill_row = row()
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
        .wheel_passes_below();

    // ---- 1. BlockTypeSelect ----
    if is_text_block {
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
                Color::TRANSPARENT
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
        pill_row = pill_row.child(turn_into);
    }

    // ---- 2. TableCellMerge ----
    if is_table {
        if let Some(ref bid) = focused_id {
            let doc_m = doc_id.to_owned();
            let bid_m = bid.clone();
            pill_row = pill_row.child(toolbar_btn(
                t,
                format!("{base_key}/table-merge"),
                "Merge cells",
                rune::icon(&TABLE_CELLS_MERGE_ICON, 14.0).color(t.fg_primary),
                false,
                false,
                move |s, tx| blocks::merge_table_cells(s, &doc_m, &bid_m, tx),
            ));
        }
    }

    // ---- 3-7. FileCaption · FileReplace · FileRename · FileDelete · NoteFileDownload ----
    if let Some(block) = focused_block {
        if is_media {
            let (media_url, cur_caption, cur_name, cur_size) = match &block.kind {
                DocBlockKind::Image { url, caption } => {
                    (url.clone(), caption.clone(), String::new(), 0u64)
                }
                DocBlockKind::File { url, name, size } => (
                    url.clone(),
                    focused_extra.file_caption.clone().unwrap_or_default(),
                    name.clone(),
                    *size,
                ),
                _ => (String::new(), String::new(), String::new(), 0u64),
            };

            // 3. FileCaption
            let doc_cap_open = doc_id.to_owned();
            let cur_cap_init = cur_caption.clone();
            let cap_trigger = tooltip_with(
                el()
                    .key(format!("{base_key}/file-caption"))
                    .role("button")
                    .label("Edit caption")
                    .size(28.0, 28.0)
                    .center()
                    .radius(radius::MD)
                    .fill(if cap_open {
                        t.fg_accent.alpha(0.16)
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(t.bg_layer_3)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if s.viewers.editor.find.toolbar.caption_popover_doc.as_deref()
                            == Some(doc_cap_open.as_str())
                        {
                            close_caption_popover(s, tx);
                        } else {
                            open_caption_popover(s, &doc_cap_open, cur_cap_init.clone(), tx);
                        }
                    })
                    .child(icons::captions(
                        14.0,
                        if cap_open { t.fg_accent } else { t.fg_primary },
                    )),
                "Edit caption",
                TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
            );
            let doc_cap_commit = doc_id.to_owned();
            let bid_cap_commit = block.id.clone();
            let cap_input = text_input(
                &s.viewers.editor.find.toolbar.caption_edit,
                text_xs(weight::NORMAL),
            )
            .key(caption_input_key(doc_id))
            .label("Caption")
            .placeholder("Add a caption…", t.fg_tertiary)
            .single_line()
            .align_y(Align::Center)
            .select_all_on_focus(true)
            .h(28.0)
            .w(220.0)
            .px(8.0)
            .radius(radius::MD)
            .fill(t.bg_page)
            .border(1.0, t.border_default)
            .focus_border(t.fg_accent)
            .color(t.fg_primary)
            .caret(t.fg_primary, t.fg_accent.alpha(0.25))
            .on_edit(|st: &mut State| &mut st.viewers.editor.find.toolbar.caption_edit)
            .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| match ev.key {
                Key::Enter => {
                    let next_cap = st.viewers.editor.find.toolbar.caption_edit.text.clone();
                    if is_image {
                        blocks::update_image_props(
                            st,
                            &doc_cap_commit,
                            &bid_cap_commit,
                            None,
                            Some(next_cap),
                            None,
                            tx,
                        );
                    } else {
                        blocks::set_file_caption(st, &doc_cap_commit, &bid_cap_commit, next_cap, tx);
                    }
                    close_caption_popover(st, tx);
                    true
                }
                Key::Escape => {
                    close_caption_popover(st, tx);
                    true
                }
                _ => false,
            });
            pill_row = pill_row.child(popover_with(
                cx,
                cap_key,
                cap_open,
                cap_trigger,
                cap_input,
                PopoverProps::default()
                    .side(Side::Bottom)
                    .align(Align::Center)
                    .side_offset(8.0)
                    .width(None)
                    .padding(8.0)
                    .radius(10.0)
                    .wire_trigger_toggle(false)
                    .a11y_label("Edit caption")
                    .on_close(|s, tx| {
                        s.viewers.editor.find.toolbar.caption_popover_doc = None;
                        tx.instant();
                    }),
            ));

            // 4. FileReplace
            let doc_rep = doc_id.to_owned();
            let bid_rep = block.id.clone();
            pill_row = pill_row.child(toolbar_btn(
                t,
                format!("{base_key}/file-replace"),
                if is_image { "Replace image" } else { "Replace file" },
                icons::replace(14.0, t.fg_primary),
                false,
                false,
                move |_s, tx| replace_media_block(doc_rep.clone(), bid_rep.clone(), is_image, tx),
            ));

            // 5. FileRename (for File blocks)
            if is_file {
                let doc_ren_open = doc_id.to_owned();
                let cur_name_init = cur_name.clone();
                let ren_trigger = tooltip_with(
                    el()
                        .key(format!("{base_key}/file-rename"))
                        .role("button")
                        .label("Rename file")
                        .size(28.0, 28.0)
                        .center()
                        .radius(radius::MD)
                        .fill(if ren_open {
                            t.fg_accent.alpha(0.16)
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover(t.bg_layer_3)
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            if s.viewers.editor.find.toolbar.rename_popover_doc.as_deref()
                                == Some(doc_ren_open.as_str())
                            {
                                close_rename_popover(s, tx);
                            } else {
                                open_rename_popover(s, &doc_ren_open, cur_name_init.clone(), tx);
                            }
                        })
                        .child(icons::pencil(
                            14.0,
                            if ren_open { t.fg_accent } else { t.fg_primary },
                        )),
                    "Rename file",
                    TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
                );
                let doc_ren_commit = doc_id.to_owned();
                let bid_ren_commit = block.id.clone();
                let url_ren_commit = media_url.clone();
                let ren_input = text_input(
                    &s.viewers.editor.find.toolbar.rename_edit,
                    text_xs(weight::NORMAL),
                )
                .key(rename_input_key(doc_id))
                .label("File name")
                .placeholder("File name", t.fg_tertiary)
                .single_line()
                .align_y(Align::Center)
                .select_all_on_focus(true)
                .h(28.0)
                .w(220.0)
                .px(8.0)
                .radius(radius::MD)
                .fill(t.bg_page)
                .border(1.0, t.border_default)
                .focus_border(t.fg_accent)
                .color(t.fg_primary)
                .caret(t.fg_primary, t.fg_accent.alpha(0.25))
                .on_edit(|st: &mut State| &mut st.viewers.editor.find.toolbar.rename_edit)
                .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| match ev.key {
                    Key::Enter => {
                        let next_name = st
                            .viewers
                            .editor
                            .find
                            .toolbar
                            .rename_edit
                            .text
                            .trim()
                            .to_owned();
                        if !next_name.is_empty() {
                            blocks::update_file_props(
                                st,
                                &doc_ren_commit,
                                &bid_ren_commit,
                                url_ren_commit.clone(),
                                next_name,
                                cur_size,
                                tx,
                            );
                        }
                        close_rename_popover(st, tx);
                        true
                    }
                    Key::Escape => {
                        close_rename_popover(st, tx);
                        true
                    }
                    _ => false,
                });
                pill_row = pill_row.child(popover_with(
                    cx,
                    ren_key,
                    ren_open,
                    ren_trigger,
                    ren_input,
                    PopoverProps::default()
                        .side(Side::Bottom)
                        .align(Align::Center)
                        .side_offset(8.0)
                        .width(None)
                        .padding(8.0)
                        .radius(10.0)
                        .wire_trigger_toggle(false)
                        .a11y_label("Rename file")
                        .on_close(|s, tx| {
                            s.viewers.editor.find.toolbar.rename_popover_doc = None;
                            tx.instant();
                        }),
                ));
            }

            // 6. FileDelete
            let doc_del = doc_id.to_owned();
            let bid_del = block.id.clone();
            pill_row = pill_row.child(toolbar_btn(
                t,
                format!("{base_key}/file-delete"),
                if is_image { "Delete image" } else { "Delete file" },
                icons::trash_2(14.0, t.fg_primary),
                false,
                false,
                move |s, tx| {
                    blocks::remove_block(s, &doc_del, &bid_del, tx);
                },
            ));

            // 7. NoteFileDownload
            if !media_url.is_empty() {
                let doc_dl = doc_id.to_owned();
                let url_dl = media_url.clone();
                let name_dl = if is_file && !cur_name.trim().is_empty() {
                    cur_name
                } else if !cur_caption.trim().is_empty() {
                    cur_caption
                } else {
                    guest_attachments::basename_for_url(&media_url)
                };
                pill_row = pill_row.child(toolbar_btn(
                    t,
                    format!("{base_key}/file-download"),
                    if is_image { "Download image" } else { "Download file" },
                    icons::download(14.0, t.fg_primary),
                    false,
                    false,
                    move |s, tx| {
                        guest_attachments::save_attachment(s, &doc_dl, &url_dl, &name_dl, tx);
                    },
                ));
            }
        }
    }

    // ---- 8-13. Text formatting controls ----
    if is_text_block {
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

        // 8. Bold · Italic · Underline · Strikethrough · Inline code
        pill_row = pill_row
            .child(mark_btn(
                "bold",
                "Bold (⌘B)",
                marks.bold,
                icons::bold(14.0, if marks.bold { t.fg_accent } else { t.fg_primary }),
                InlineMarkKind::Bold,
            ))
            .child(mark_btn(
                "italic",
                "Italic (⌘I)",
                marks.italic,
                icons::italic(14.0, if marks.italic { t.fg_accent } else { t.fg_primary }),
                InlineMarkKind::Italic,
            ))
            .child(mark_btn(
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
            ))
            .child(mark_btn(
                "strike",
                "Strikethrough (⌘⇧X)",
                marks.strike,
                icons::strikethrough(14.0, if marks.strike { t.fg_accent } else { t.fg_primary }),
                InlineMarkKind::Strike,
            ))
            .child(mark_btn(
                "code",
                "Inline code (⌘E)",
                marks.code,
                icons::code(14.0, if marks.code { t.fg_accent } else { t.fg_primary }),
                InlineMarkKind::Code,
            ));

        // 9. Align left / center / right
        let cur_align = focused_extra.text_alignment.as_deref().unwrap_or("left");
        for &(align_val, tip, icon_def) in &[
            ("left", "Align text left", &ALIGN_LEFT_ICON),
            ("center", "Align text center", &ALIGN_CENTER_ICON),
            ("right", "Align text right", &ALIGN_RIGHT_ICON),
        ] {
            let active = cur_align == align_val;
            let doc_al = doc_id.to_owned();
            let bid_al = focused_id.clone();
            pill_row = pill_row.child(toolbar_btn(
                t,
                format!("{base_key}/align-{align_val}"),
                tip,
                rune::icon(icon_def, 14.0).color(if active { t.fg_accent } else { t.fg_primary }),
                active,
                bid_al.is_none(),
                move |s, tx| {
                    if let Some(ref bid) = bid_al {
                        blocks::set_block_alignment(s, &doc_al, bid, align_val, tx);
                    }
                },
            ));
        }

        // 10. Colour (text + background swatches)
        let cur_text_color = focused_extra.text_color.as_deref().unwrap_or("default");
        let cur_bg_color = focused_extra.background_color.as_deref().unwrap_or("default");
        let has_custom_color = cur_text_color != "default" || cur_bg_color != "default";
        let color_trigger = tooltip_with(
            el()
                .key(format!("{base_key}/color-trigger"))
                .role("button")
                .label("Colors")
                .size(28.0, 28.0)
                .center()
                .radius(radius::MD)
                .fill(if color_open || has_custom_color {
                    t.fg_accent.alpha(0.16)
                } else {
                    Color::TRANSPARENT
                })
                .hover(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .child(icons::palette(
                    14.0,
                    if color_open || has_custom_color {
                        t.fg_accent
                    } else {
                        t.fg_primary
                    },
                )),
            "Colors",
            TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
        );

        let mut text_swatches = row().items_center().gap(4.0).flex_wrap().max_w(212.0);
        let mut bg_swatches = row().items_center().gap(4.0).flex_wrap().max_w(212.0);
        for &(cname, clabel) in COLOR_SWATCHES {
            let swatch_fg = resolve_text_color(cname, t).unwrap_or(t.fg_primary);
            let active_tc = cur_text_color == cname;
            let doc_tc = doc_id.to_owned();
            let bid_tc = focused_id.clone();
            let ck_tc = color_key.clone();
            text_swatches = text_swatches.child(tooltip_with(
                el()
                    .key(format!("{base_key}/tc-{cname}"))
                    .role("button")
                    .label(format!("Text {clabel}"))
                    .size(22.0, 22.0)
                    .center()
                    .radius(radius::SM)
                    .fill(t.bg_layer_2)
                    .border(
                        1.0,
                        if active_tc {
                            t.fg_accent
                        } else {
                            t.border_subtle
                        },
                    )
                    .hover_border(t.border_strong)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if let Some(ref bid) = bid_tc {
                            blocks::set_block_text_color(
                                s,
                                &doc_tc,
                                bid,
                                (cname != "default").then_some(cname),
                                tx,
                            );
                        }
                        s.ui.close(&ck_tc);
                        tx.instant();
                    })
                    .child(text("A").font(text_xs(weight::SEMIBOLD)).color(swatch_fg)),
                format!("Text: {clabel}"),
                TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
            ));

            let swatch_bg = resolve_background_color(cname, t).unwrap_or(t.bg_page);
            let active_bg = cur_bg_color == cname;
            let doc_bg = doc_id.to_owned();
            let bid_bg = focused_id.clone();
            let ck_bg = color_key.clone();
            bg_swatches = bg_swatches.child(tooltip_with(
                el()
                    .key(format!("{base_key}/bg-{cname}"))
                    .role("button")
                    .label(format!("Background {clabel}"))
                    .size(22.0, 22.0)
                    .center()
                    .radius(radius::SM)
                    .fill(swatch_bg)
                    .border(
                        1.0,
                        if active_bg {
                            t.fg_accent
                        } else {
                            t.border_subtle
                        },
                    )
                    .hover_border(t.border_strong)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if let Some(ref bid) = bid_bg {
                            blocks::set_block_background_color(
                                s,
                                &doc_bg,
                                bid,
                                (cname != "default").then_some(cname),
                                tx,
                            );
                        }
                        s.ui.close(&ck_bg);
                        tx.instant();
                    }),
                format!("Background: {clabel}"),
                TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
            ));
        }

        let color_popover_body = col()
            .key(format!("{base_key}/color-body"))
            .gap(8.0)
            .child(
                col()
                    .gap(4.0)
                    .child(text("Text").font(text_xs(weight::MEDIUM)).color(t.fg_secondary))
                    .child(text_swatches),
            )
            .child(
                col()
                    .gap(4.0)
                    .child(
                        text("Background")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(bg_swatches),
            );

        pill_row = pill_row.child(popover_with(
            cx,
            color_key,
            color_open,
            color_trigger,
            color_popover_body,
            PopoverProps::default()
                .side(Side::Bottom)
                .align(Align::Center)
                .side_offset(8.0)
                .width(None)
                .padding(10.0)
                .radius(10.0)
                .a11y_label("Text and background colors"),
        ));
    }

    // ---- 11. Nest block (Tab) · 12. Unnest block (⇧Tab) ----
    let doc_nest = doc_id.to_owned();
    pill_row = pill_row.child(toolbar_btn(
        t,
        format!("{base_key}/nest"),
        "Nest block (Tab)",
        icons::indent_increase(14.0, t.fg_primary),
        false,
        current_indent >= MAX_INDENT,
        move |s, tx| indent_focused_block(s, &doc_nest, 1, tx),
    ));

    let doc_unnest = doc_id.to_owned();
    pill_row = pill_row.child(toolbar_btn(
        t,
        format!("{base_key}/unnest"),
        "Unnest block (⇧Tab)",
        icons::indent_decrease(14.0, t.fg_primary),
        false,
        current_indent == 0,
        move |s, tx| indent_focused_block(s, &doc_unnest, -1, tx),
    ));

    // ---- 13. Link (single URL input: Enter commits, empty deletes link, Esc closes) ----
    if is_text_block {
        let selection_has_link = focused_block
            .and_then(|block| {
                let (a, b) = doc.selection_range?;
                let (start, end) = clamp_selection_to_char_bounds(&block.text, a, b);
                (start < end).then(|| parse_markdown_link(&block.text[start..end]).is_some())
            })
            .unwrap_or(false);

        let doc_link_toggle = doc_id.to_owned();
        let link_trigger = tooltip_with(
            el()
                .key(format!("{base_key}/link-trigger"))
                .role("button")
                .label("Create link (⌘K)")
                .size(28.0, 28.0)
                .center()
                .radius(radius::MD)
                .fill(if link_open || selection_has_link {
                    t.fg_accent.alpha(0.16)
                } else {
                    Color::TRANSPARENT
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
            "Create link (⌘K)",
            TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
        );

        let doc_link_enter = doc_id.to_owned();
        let link_input = text_input(
            &s.viewers.editor.find.toolbar.link_edit,
            text_xs(weight::NORMAL),
        )
        .key(link_input_key(doc_id))
        .label("Enter URL")
        .placeholder("Enter URL", t.fg_tertiary)
        .single_line()
        .align_y(Align::Center)
        .select_all_on_focus(true)
        .h(28.0)
        .w(240.0)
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

        let link_control = popover_with(
            cx,
            pop_key,
            link_open,
            link_trigger,
            link_input,
            PopoverProps::default()
                .side(Side::Bottom)
                .align(Align::Center)
                .side_offset(8.0)
                .width(None)
                .padding(8.0)
                .radius(10.0)
                .wire_trigger_toggle(false)
                .a11y_label("Create link")
                .on_close(|s, tx| {
                    s.viewers.editor.find.toolbar.link_popover_doc = None;
                    tx.instant();
                }),
        );
        pill_row = pill_row.child(link_control);
    }

    let pill = apply_shadow_lg(pill_row);

    Some(
        el().key(format!("{base_key}/host"))
            .pin(Some(10.0), Some(0.0), None, Some(0.0))
            .paint_order(25)
            .center()
            .wheel_passes_below()
            .child(pill),
    )
}
