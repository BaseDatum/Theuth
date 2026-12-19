//! Primary rich block editor surface over `yrs::XmlFragment` (`"document-store"`).
//!
//! Ports `crates/desktop/ui/src/components/editor/Editor.tsx`.
//!
//! ## Performance & Architecture Invariants
//! - **Single live editable widget**: ONLY the currently focused block mounts a live keyboard
//!   input surface; all other blocks render as lightweight styled rows (`Text`, inline
//!   `[[note]]`/`TASK-123` pills, or specialized block cards) and switch focus on click or
//!   `↑`/`↓` boundary keys.
//! - **Revision-cached decoding**: `blocks::cached_blocks(s, doc_id)` caches `Vec<DocBlock>`
//!   keyed by `DocChannel.revision`; `view()` never walks `yrs::XmlFragment` on every frame.
//! - **Zero hover state mutations**: block side gutters (`+` & `grip_vertical`) use Rune
//!   `.hover_group()` + `.group_opacity(0.0, 1.0)`.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{
    Align, Cursor, Cx, Drag, El, Key, KeyEvent, Phase, Side, TextStyle, Tx, col, el, row, text,
};

use crate::app::State;
use crate::doc_sync::{self, SaveStatusKind};
use crate::icons;
use crate::theme::{
    Tok, radius, text_2xl, text_base, text_lg, text_sm, text_xl, text_xs, text_xs_mono, tok,
    weight,
};
use crate::ui::popover::popover_portal;
use crate::ui::{
    ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps, DropdownMenuProps,
    PopoverProps, button, dropdown_menu_item, dropdown_menu_with,
};
use crate::viewers::editor::{
    blocks::{self, DocBlock, DocBlockKind},
    code_block, file_block, find_plugin, formatting_toolbar, frontmatter_block,
    image_block, image_lightbox, note_images, note_links, reveal, shortcuts, task_key_links,
};

#[derive(Clone, Debug, Default)]
struct DragReorderState {
    dragging_doc: Option<String>,
    from_index: usize,
    target_index: usize,
    active: bool,
}

thread_local! {
    static DRAG_STATE: RefCell<DragReorderState> = RefCell::new(DragReorderState::default());
    /// Active table cell edit `(block_id, row_idx, col_idx)` per doc.
    static ACTIVE_TABLE_CELL: RefCell<HashMap<String, (String, usize, usize)>> = RefCell::new(HashMap::new());
}

fn drag_state() -> DragReorderState {
    DRAG_STATE.with(|d| d.borrow().clone())
}

fn set_drag_state(s: &mut State, st: DragReorderState, tx: &mut Tx) {
    DRAG_STATE.with(|d| *d.borrow_mut() = st);
    let rev = s.ui.highlighted_index("editor-drag-rev");
    s.ui.set_highlighted_index("editor-drag-rev", rev.wrapping_add(1));
    tx.instant();
}

fn focus_block(s: &mut State, doc_id: &str, block_id: &str, caret_byte: Option<usize>, tx: &mut Tx) {
    let flat = blocks::flatten_blocks(&blocks::cached_blocks(s, doc_id));
    let len = flat
        .iter()
        .find(|b| b.id == block_id)
        .map(|b| b.text.len())
        .unwrap_or(0);
    let pos = caret_byte.map(|c| c.min(len)).unwrap_or(len);

    let inst = s.viewers.editor.docs.entry(doc_id.to_owned()).or_default();
    inst.focused_block_id = Some(block_id.to_owned());
    inst.selection_range = Some((pos, pos));
    inst.slash_menu_open = false;
    inst.slash_query.clear();
    inst.slash_index = 0;

    reveal::clear_reveal_for_block(doc_id, block_id);
    tx.focus(format!("editor-live-{doc_id}-{block_id}"), false);
    tx.instant();
}

/// Frozen seam (`CONTRACT.md`): primary block editor entry point.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, editable: bool) -> El {
    let _rev = s.ui.highlighted_index(&format!("editor-rev:{doc_id}"));
    let _drag_rev = s.ui.highlighted_index("editor-drag-rev");
    let _reveal_rev = s.ui.highlighted_index("editor-reveal-rev");
    let _link_rev = s.ui.highlighted_index("editor-link-prompt-rev");

    let t = tok(cx);
    let raw_blocks = blocks::cached_blocks(s, doc_id);
    let mut flat = blocks::flatten_blocks(&raw_blocks);

    // Ensure an editable document always displays at least one starter paragraph row.
    if flat.is_empty() && editable {
        flat.push(DocBlock {
            id: "starter-0".to_owned(),
            kind: DocBlockKind::Paragraph,
            text: String::new(),
            indent: 0,
            children: Vec::new(),
        });
    }

    let inst = s.viewers.editor.docs.get(doc_id);
    let focused_id = inst.and_then(|d| d.focused_block_id.as_deref());
    let selection_range = inst.and_then(|d| d.selection_range);
    let slash_open = editable && inst.map(|d| d.slash_menu_open).unwrap_or(false);
    let slash_query = inst.map(|d| d.slash_query.as_str()).unwrap_or("");
    let slash_index = inst.map(|d| d.slash_index).unwrap_or(0);
    let drag = drag_state();

    let mut root = col()
        .key(format!("editor-surface-{doc_id}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0);

    // Chrome overlays from `viewer-editor-chrome` seam (FindBar is mounted on the outer
    // scroll viewport by `note_page` / `document_page` matching `FindBar.tsx`'s portal):
    if editable {
        if let Some(toolbar_el) = formatting_toolbar::view(s, cx, doc_id) {
            root = root.child(toolbar_el);
        }
    }

    // Inline `⌘K` Link URL bar when active
    if editable {
        let lp = shortcuts::link_prompt_state(doc_id);
        if lp.open {
            root = root.child(view_link_prompt_bar(cx, doc_id, &lp));
        }
    }

    // Main blocks column
    let mut blocks_col = col()
        .key(format!("editor-blocks-{doc_id}"))
        .w_full()
        .min_w(0.0)
        .gap(2.0);

    if flat.is_empty() {
        blocks_col = blocks_col.child(
            col()
                .w_full()
                .py(28.0)
                .items_center()
                .child(text("Empty document").font(text_sm(weight::NORMAL)).color(t.fg_tertiary)),
        );
    } else {
        for (idx, block) in flat.iter().enumerate() {
            let is_focused = editable && focused_id == Some(block.id.as_str());
            let prev_id = idx.checked_sub(1).and_then(|i| flat.get(i)).map(|b| b.id.clone());
            let next_id = flat.get(idx + 1).map(|b| b.id.clone());
            let ordinal = blocks::numbered_list_ordinal(&flat, idx);

            // Drop indicator bar above target index while dragging
            if drag.active
                && drag.dragging_doc.as_deref() == Some(doc_id)
                && drag.target_index == idx
                && drag.from_index != idx
            {
                blocks_col = blocks_col.child(
                    el()
                        .key(format!("editor-drop-line-{doc_id}-{idx}"))
                        .w_full()
                        .h(2.0)
                        .radius(radius::FULL)
                        .fill(t.fg_accent),
                );
            }

            let row_el = view_block_row(
                s,
                cx,
                doc_id,
                block,
                idx,
                flat.len(),
                ordinal,
                editable,
                is_focused,
                selection_range,
                prev_id,
                next_id,
            );
            blocks_col = blocks_col.child(row_el);

            // Anchor slash command popover immediately below the focused block
            if is_focused && slash_open {
                blocks_col = blocks_col.child(view_slash_popover(
                    cx,
                    doc_id,
                    &block.id,
                    slash_query,
                    slash_index,
                ));
            }

            // Anchor `[[` note-link popover when open on this block
            if is_focused {
                if let Some(nl_pop) = note_links::view_note_link_popover(s, cx, doc_id) {
                    blocks_col = blocks_col.child(nl_pop);
                }
            }
        }
    }

    // Trailing click-to-append area so clicking below the last block focuses or creates a paragraph.
    if editable {
        let d_tail = doc_id.to_owned();
        let last_id = flat.last().map(|b| b.id.clone());
        let last_empty_para = flat
            .last()
            .map(|b| matches!(b.kind, DocBlockKind::Paragraph) && b.text.is_empty())
            .unwrap_or(false);
        blocks_col = blocks_col.child(
            el()
                .key(format!("editor-tail-hit-{doc_id}"))
                .w_full()
                .h(96.0)
                .cursor(Cursor::Text)
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    if last_empty_para {
                        if let Some(ref lid) = last_id {
                            focus_block(s2, &d_tail, lid, Some(0), tx);
                            return;
                        }
                    }
                    let new_id = blocks::insert_block_after(
                        s2,
                        &d_tail,
                        last_id.as_deref(),
                        DocBlockKind::Paragraph,
                        String::new(),
                        0,
                        tx,
                    );
                    focus_block(s2, &d_tail, &new_id, Some(0), tx);
                }),
        );
    }

    root = root.child(blocks_col);

    // Status & awareness footer
    root = root.child(view_status_footer(s, cx, doc_id, editable));

    // Fullscreen image lightbox overlay (owned by viewer-editor-chrome)
    if let Some(lb) = image_lightbox::view(s, cx) {
        root = root.child(lb);
    }

    root
}

#[allow(clippy::too_many_arguments)]
fn view_block_row(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    idx: usize,
    total_blocks: usize,
    ordinal: usize,
    editable: bool,
    is_focused: bool,
    selection_range: Option<(usize, usize)>,
    prev_id: Option<String>,
    next_id: Option<String>,
) -> El {
    let t = tok(cx);
    let indent_px = (block.indent as f32) * 24.0;
    let pulse = reveal::pulse_strength(doc_id, &block.id);
    let attr_label = reveal::block_attribution_label(doc_id, &block.id);

    // Block body content: ONLY mount a live editable input for the single focused text block.
    let content_el = match &block.kind {
        DocBlockKind::Frontmatter => frontmatter_block::view(s, cx, doc_id, block),
        DocBlockKind::CodeBlock { .. } => code_block::view(s, cx, doc_id, block, editable),
        DocBlockKind::Image { .. } => image_block::view(s, cx, doc_id, block),
        DocBlockKind::File { .. } => file_block::view(s, cx, doc_id, block),
        DocBlockKind::Divider => view_divider_block(cx, doc_id, block, editable),
        DocBlockKind::Table => view_table_block(s, cx, doc_id, block, editable),
        _ => {
            if is_focused {
                view_focused_editable_block(
                    cx,
                    doc_id,
                    block,
                    ordinal,
                    selection_range,
                    prev_id,
                    next_id,
                )
            } else {
                view_inactive_text_block(s, cx, doc_id, block, ordinal, editable)
            }
        }
    };

    let mut outer = row()
        .key(format!("editor-block-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(4.0)
        .py(2.0)
        .px(4.0)
        .radius(radius::MD)
        .hover_group();

    // Reveal highlight pulse background / ring, or block custom background color
    if pulse > 0.01 {
        outer = outer
            .fill(t.bg_layer_2)
            .border(1.0, t.fg_accent);
    } else if let Some(bg_col) = blocks::block_extra(doc_id, &block.id)
        .background_color
        .as_deref()
        .and_then(|name| formatting_toolbar::resolve_background_color(name, t))
    {
        outer = outer.fill(bg_col);
    }

    // Hover-revealed side gutter (`+` add block + `grip_vertical` drag/action handle)
    if editable {
        outer = outer.child(view_side_gutter(s, cx, doc_id, block, idx, total_blocks));
    }

    // Indented block content column + optional agent attribution badge
    let mut main_col = col()
        .grow(1.0)
        .min_w(0.0)
        .pl(indent_px)
        .child(content_el);

    if let Some(label) = attr_label {
        main_col = main_col.child(
            row()
                .pt(2.0)
                .items_center()
                .gap(4.0)
                .child(icons::sparkles(10.0, t.fg_accent))
                .child(text(format!("Edited by {label}")).font(text_xs(weight::MEDIUM)).color(t.fg_accent)),
        );
    }

    outer.child(main_col)
}

fn view_side_gutter(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    idx: usize,
    total_blocks: usize,
) -> El {
    let t = tok(cx);

    // `+` quick insert button
    let d_add = doc_id.to_owned();
    let b_add = block.id.clone();
    let indent_add = block.indent;
    let add_btn = el()
        .key(format!("editor-add-{doc_id}-{}", block.id))
        .w(20.0)
        .h(22.0)
        .radius(radius::SM)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .child(
            row()
                .w_full()
                .h_full()
                .items_center()
                .justify_center()
                .child(icons::plus(13.0, t.fg_tertiary)),
        )
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            let new_id = blocks::insert_block_after(
                s2,
                &d_add,
                Some(&b_add),
                DocBlockKind::Paragraph,
                "/".to_owned(),
                indent_add,
                tx,
            );
            focus_block(s2, &d_add, &new_id, Some(1), tx);
            if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_add) {
                inst.slash_menu_open = true;
                inst.slash_query.clear();
                inst.slash_index = 0;
            }
            tx.instant();
        });

    // `grip_vertical` drag handle + block action dropdown menu
    let menu_key = format!("editor-blk-menu-{doc_id}-{}", block.id);
    let menu_open = s.ui.is_open(&menu_key);

    let d_drag = doc_id.to_owned();
    let drag_trigger = el()
        .key(format!("editor-grip-{doc_id}-{}", block.id))
        .w(20.0)
        .h(22.0)
        .radius(radius::SM)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Grab)
        .child(
            row()
                .w_full()
                .h_full()
                .items_center()
                .justify_center()
                .child(icons::grip_vertical(13.0, t.fg_tertiary)),
        )
        .on_drag(move |s2: &mut State, d: &mut Drag, tx: &mut Tx| match d.phase {
            Phase::Down => {
                set_drag_state(
                    s2,
                    DragReorderState {
                        dragging_doc: Some(d_drag.clone()),
                        from_index: idx,
                        target_index: idx,
                        active: true,
                    },
                    tx,
                );
            }
            Phase::Move => {
                let delta_rows = (d.dy / 30.0).round() as isize;
                let max_idx = total_blocks.saturating_sub(1) as isize;
                let next_target = (idx as isize + delta_rows).clamp(0, max_idx) as usize;
                let mut cur = drag_state();
                if cur.active && cur.target_index != next_target {
                    cur.target_index = next_target;
                    set_drag_state(s2, cur, tx);
                }
            }
            Phase::Up => {
                let cur = drag_state();
                set_drag_state(s2, DragReorderState::default(), tx);
                if cur.active && cur.from_index != cur.target_index {
                    blocks::move_block_index(s2, &d_drag, cur.from_index, cur.target_index, tx);
                }
            }
        });

    // Block action menu entries
    let mut entries = Vec::new();
    entries.push(DropdownEntry::Label("Turn into".to_owned(), false));
    for &(cmd_id, label) in blocks::turn_into_options() {
        let d_ti = doc_id.to_owned();
        let b_ti = block.id.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("turn-{cmd_id}"),
            label,
            DropdownMenuItemProps::default(),
            move |s2, tx| {
                blocks::apply_slash_command(s2, &d_ti, &b_ti, cmd_id, tx);
            },
        )));
    }
    entries.push(DropdownEntry::Separator);

    let d_up = doc_id.to_owned();
    let b_up = block.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        "move-up",
        "Move up",
        DropdownMenuItemProps::default()
            .disabled(idx == 0)
            .icon(icons::arrow_up(12.0, t.fg_secondary)),
        move |s2, tx| {
            blocks::move_block_delta(s2, &d_up, &b_up, -1, tx);
        },
    )));

    let d_dn = doc_id.to_owned();
    let b_dn = block.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        "move-down",
        "Move down",
        DropdownMenuItemProps::default()
            .disabled(idx + 1 >= total_blocks)
            .icon(icons::arrow_down(12.0, t.fg_secondary)),
        move |s2, tx| {
            blocks::move_block_delta(s2, &d_dn, &b_dn, 1, tx);
        },
    )));

    let d_ind = doc_id.to_owned();
    let b_ind = block.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        "indent",
        "Indent",
        DropdownMenuItemProps::default()
            .icon(icons::indent_increase(12.0, t.fg_secondary))
            .shortcut("Tab"),
        move |s2, tx| {
            blocks::indent_block(s2, &d_ind, &b_ind, tx);
        },
    )));

    let d_out = doc_id.to_owned();
    let b_out = block.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        "outdent",
        "Outdent",
        DropdownMenuItemProps::default()
            .disabled(block.indent == 0)
            .icon(icons::indent_decrease(12.0, t.fg_secondary))
            .shortcut("⇧Tab"),
        move |s2, tx| {
            blocks::outdent_block(s2, &d_out, &b_out, tx);
        },
    )));

    let d_dup = doc_id.to_owned();
    let b_dup = block.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        "duplicate",
        "Duplicate",
        DropdownMenuItemProps::default().icon(icons::copy(12.0, t.fg_secondary)),
        move |s2, tx| {
            if let Some(new_id) = blocks::duplicate_block(s2, &d_dup, &b_dup, tx) {
                focus_block(s2, &d_dup, &new_id, None, tx);
            }
        },
    )));

    let anchor_link = format!("/notes/{doc_id}#{}", block.id);
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        "copy-anchor",
        "Copy link to block",
        DropdownMenuItemProps::default().icon(icons::link(12.0, t.fg_secondary)),
        move |_s2, tx| {
            tx.copy(anchor_link.clone());
        },
    )));

    entries.push(DropdownEntry::Separator);

    let d_del = doc_id.to_owned();
    let b_del = block.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        "delete",
        "Delete block",
        DropdownMenuItemProps::default()
            .destructive()
            .icon(icons::trash_2(12.0, t.status_danger_fg)),
        move |s2, tx| {
            blocks::remove_block(s2, &d_del, &b_del, tx);
        },
    )));

    let grip_menu = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        drag_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .min_width(196.0)
            .max_height(340.0)
            .a11y_label("Block actions"),
    );

    row()
        .items_center()
        .gap(2.0)
        .pt(2.0)
        .group_opacity(if menu_open { 1.0 } else { 0.0 }, 1.0)
        .child(add_btn)
        .child(grip_menu)
}

fn text_style_for_kind(kind: &DocBlockKind) -> TextStyle {
    match kind {
        DocBlockKind::Heading(1) => text_2xl(weight::BOLD),
        DocBlockKind::Heading(2) => text_xl(weight::SEMIBOLD),
        DocBlockKind::Heading(3) => text_lg(weight::SEMIBOLD),
        DocBlockKind::Quote => text_base(weight::NORMAL),
        _ => text_base(weight::NORMAL),
    }
}

fn block_placeholder(kind: &DocBlockKind) -> &'static str {
    match kind {
        DocBlockKind::Heading(1) => "Heading 1",
        DocBlockKind::Heading(2) => "Heading 2",
        DocBlockKind::Heading(3) => "Heading 3",
        DocBlockKind::BulletListItem | DocBlockKind::NumberedListItem => "List item",
        DocBlockKind::CheckListItem { .. } => "To-do",
        DocBlockKind::Quote => "Quote…",
        _ => "Type '/' for commands, '[[' to link a note…",
    }
}

fn view_block_prefix(
    cx: &Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    ordinal: usize,
    editable: bool,
) -> Option<El> {
    let t = tok(cx);
    match &block.kind {
        DocBlockKind::BulletListItem => Some(
            row()
                .w(20.0)
                .pt(2.0)
                .justify_center()
                .child(text("•").font(text_base(weight::BOLD)).color(t.fg_secondary)),
        ),
        DocBlockKind::NumberedListItem => Some(
            row()
                .min_w(22.0)
                .pt(2.0)
                .justify_end()
                .pr(4.0)
                .child(text(format!("{ordinal}.")).font(text_sm(weight::MEDIUM)).color(t.fg_secondary)),
        ),
        DocBlockKind::CheckListItem { checked } => {
            let is_checked = *checked;
            let d_chk = doc_id.to_owned();
            let b_chk = block.id.clone();
            let mut box_el = row()
                .key(format!("editor-chk-{doc_id}-{}", block.id))
                .w(20.0)
                .pt(3.0)
                .justify_center()
                .child(if is_checked {
                    icons::check_square(15.0, t.fg_accent)
                } else {
                    icons::square(15.0, t.fg_tertiary)
                });
            if editable {
                box_el = box_el
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s2: &mut State, tx: &mut Tx| {
                        blocks::toggle_checklist(s2, &d_chk, &b_chk, tx);
                    });
            }
            Some(box_el)
        }
        _ => None,
    }
}

/// Render a lightweight, non-mounted inactive block row (with inline `[[note]]` and `TASK-123` pills).
fn view_inactive_text_block(
    s: &State,
    cx: &Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    ordinal: usize,
    editable: bool,
) -> El {
    let t = tok(cx);
    let style = text_style_for_kind(&block.kind);
    let extra = blocks::block_extra(doc_id, &block.id);
    let text_align = match extra.text_alignment.as_deref() {
        Some("center") => Align::Center,
        Some("right") => Align::End,
        _ => Align::Start,
    };
    let is_checked = matches!(block.kind, DocBlockKind::CheckListItem { checked: true });
    let fg = if let Some(custom_fg) = extra
        .text_color
        .as_deref()
        .and_then(|name| formatting_toolbar::resolve_text_color(name, t))
    {
        custom_fg
    } else if is_checked {
        t.fg_tertiary
    } else if matches!(block.kind, DocBlockKind::Quote) {
        t.fg_secondary
    } else {
        t.fg_primary
    };

    let body_el = if block.text.is_empty() {
        text(if editable { " " } else { "" })
            .font(style)
            .color(t.fg_tertiary)
            .align(text_align)
            .w_full()
    } else {
        render_inline_rich_text(s, cx, doc_id, &block.id, &block.text, style, fg, text_align)
    };

    let mut content = row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(6.0);

    if matches!(block.kind, DocBlockKind::Quote) {
        content = content
            .pl(12.0)
            .py(3.0)
            .child(el().w(3.0).min_h(20.0).radius(radius::FULL).fill(t.border_strong))
            .child(col().grow(1.0).min_w(0.0).child(body_el));
    } else {
        if let Some(prefix) = view_block_prefix(cx, doc_id, block, ordinal, editable) {
            content = content.child(prefix);
        }
        content = content.child(col().grow(1.0).min_w(0.0).child(body_el));
    }

    if editable {
        let d_f = doc_id.to_owned();
        let b_f = block.id.clone();
        let end_pos = block.text.len();
        content = content
            .cursor(Cursor::Text)
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                focus_block(s2, &d_f, &b_f, Some(end_pos), tx);
            });
    }

    content
}

/// Collect `rune::Span`s and strikethrough ranges for a text slice `seg` starting at `seg_offset`,
/// combining `EditorInlineRun` marks (code, bold, italic, underline, strike, link) and Find highlights.
fn collect_segment_spans(
    seg: &str,
    seg_offset: usize,
    inline_runs: &[blocks::EditorInlineRun],
    match_ranges: &[(std::ops::Range<usize>, bool)],
    style: TextStyle,
    fg: rune::Color,
    t: &Tok,
) -> (Vec<rune::Span>, Vec<(usize, usize, Option<rune::Color>)>) {
    let seg_end = seg_offset + seg.len();
    let mut spans = Vec::new();
    let mut strikes = Vec::new();
    let code_bg = t.bg_layer_2.alpha(0.65);

    for run in inline_runs {
        let lo = run.start.max(seg_offset);
        let hi = run.end.min(seg_end);
        if lo >= hi {
            continue;
        }
        let rel_lo = lo - seg_offset;
        let rel_hi = hi - seg_offset;
        if !seg.is_char_boundary(rel_lo) || !seg.is_char_boundary(rel_hi) {
            continue;
        }
        let st = &run.style;
        if st.bold || st.italic || st.underline || st.code || st.link.is_some() {
            let mut sp = rune::Span::new(rel_lo, rel_hi);
            if st.bold {
                sp = sp.bold();
            }
            if st.italic {
                sp = sp.italic();
            }
            if st.code {
                sp = sp
                    .mono()
                    .size((style.size * 0.875).max(11.5))
                    .bg(code_bg, 3.0)
                    .color(t.fg_primary);
            }
            if st.link.is_some() {
                sp = sp
                    .color(t.fg_accent)
                    .underline(t.fg_accent.alpha(0.42));
            } else if st.underline {
                sp = sp.underline(fg);
            }
            spans.push(sp);
        }
        if st.strike {
            strikes.push((rel_lo, rel_hi, None));
        }
    }

    for (r, is_active) in match_ranges {
        let lo = r.start.max(seg_offset);
        let hi = r.end.min(seg_end);
        if lo < hi {
            let rel_lo = lo - seg_offset;
            let rel_hi = hi - seg_offset;
            if seg.is_char_boundary(rel_lo) && seg.is_char_boundary(rel_hi) {
                let sp = if *is_active {
                    rune::Span::new(rel_lo, rel_hi)
                        .bg(t.fg_accent, 1.5)
                        .color(t.fg_inverse)
                } else {
                    rune::Span::new(rel_lo, rel_hi).bg(t.fg_accent.alpha(0.25), 1.5)
                };
                spans.push(sp);
            }
        }
    }

    (spans, strikes)
}

/// Render a text slice applying overlapping inline marks and Find match highlight spans.
#[allow(clippy::too_many_arguments)]
fn render_segment_with_highlights(
    seg: &str,
    seg_offset: usize,
    inline_runs: &[blocks::EditorInlineRun],
    match_ranges: &[(std::ops::Range<usize>, bool)],
    style: TextStyle,
    fg: rune::Color,
    t: &Tok,
) -> El {
    let (spans, strikes) =
        collect_segment_spans(seg, seg_offset, inline_runs, match_ranges, style, fg, t);
    if spans.is_empty() && strikes.is_empty() {
        text(seg).font(style).color(fg)
    } else {
        let mut node = rune::rich(seg, spans).font(style).color(fg);
        if !strikes.is_empty() {
            node = node.strikes(strikes);
        }
        node
    }
}

/// Render rich inline text segments splitting out `[[note]]` links and `TASK-123` key pills,
/// applying Yjs inline marks (inline code, bold, italic, underline, strike, links),
/// and applying inline Find match highlight spans when the Find bar is active.
#[allow(clippy::too_many_arguments)]
fn render_inline_rich_text(
    s: &State,
    cx: &Cx<State>,
    doc_id: &str,
    block_id: &str,
    raw: &str,
    style: TextStyle,
    fg: rune::Color,
    text_align: Align,
) -> El {
    #[derive(Clone)]
    enum InlineToken {
        NoteLink(usize, usize, String),
        TaskKey(usize, usize, String),
    }

    let t = tok(cx);
    let extra_runs = blocks::block_extra(doc_id, block_id).inline_runs;
    let fallback_parsed = if extra_runs.is_empty() {
        blocks::parse_inline_html_fallback(raw)
    } else {
        None
    };
    let (display_text, inline_runs): (&str, &[blocks::EditorInlineRun]) =
        if let Some((ref cleaned, ref parsed_runs)) = fallback_parsed {
            (cleaned.as_str(), parsed_runs.as_slice())
        } else {
            (raw, extra_runs.as_slice())
        };

    let find_active = s.viewers.editor.find.open
        && s.viewers.editor.find.active_doc_id.as_deref() == Some(doc_id)
        && !s.viewers.editor.find.matches.is_empty();

    let match_ranges = if find_active {
        find_plugin::match_spans_for_block(
            &s.viewers.editor.find.matches,
            s.viewers.editor.find.active_index,
            block_id,
        )
    } else {
        Vec::new()
    };

    let mut tokens: Vec<InlineToken> = Vec::new();
    for (a, b, target) in note_links::parse_note_links(display_text) {
        tokens.push(InlineToken::NoteLink(a, b, target));
    }
    for (a, b, key) in task_key_links::parse_task_keys(display_text) {
        let overlaps = tokens.iter().any(|tok| match tok {
            InlineToken::NoteLink(sa, sb, _) | InlineToken::TaskKey(sa, sb, _) => {
                a < *sb && *sa < b
            }
        });
        if !overlaps {
            tokens.push(InlineToken::TaskKey(a, b, key));
        }
    }

    if tokens.is_empty() {
        let (spans, strikes) = collect_segment_spans(
            display_text,
            0,
            inline_runs,
            &match_ranges,
            style,
            fg,
            t,
        );
        if !spans.is_empty() || !strikes.is_empty() {
            let mut node = rune::rich(display_text, spans)
                .font(style)
                .color(fg)
                .align(text_align)
                .w_full()
                .wrap();
            if !strikes.is_empty() {
                node = node.strikes(strikes);
            }
            return node;
        }
        return text(display_text)
            .font(style)
            .color(fg)
            .align(text_align)
            .w_full()
            .wrap();
    }

    tokens.sort_by_key(|tok| match tok {
        InlineToken::NoteLink(a, _, _) | InlineToken::TaskKey(a, _, _) => *a,
    });

    let mut flow = row().w_full().min_w(0.0).flex_wrap().items_center().gap(4.0);
    flow = match text_align {
        Align::Center => flow.justify_center(),
        Align::End => flow.justify_end(),
        _ => flow,
    };
    let mut cursor = 0usize;
    for (i, tok) in tokens.into_iter().enumerate() {
        match tok {
            InlineToken::NoteLink(a, b, target) => {
                if a > cursor {
                    let seg = display_text[cursor..a].trim_end();
                    if !seg.is_empty() {
                        flow = flow.child(render_segment_with_highlights(
                            seg,
                            cursor,
                            inline_runs,
                            &match_ranges,
                            style,
                            fg,
                            t,
                        ));
                    }
                }
                flow = flow.child(note_links::view_note_link_pill(
                    cx,
                    format!("nl-pill-{doc_id}-{block_id}-{i}"),
                    &target,
                ));
                cursor = b;
            }
            InlineToken::TaskKey(a, b, key) => {
                if a > cursor {
                    let seg = display_text[cursor..a].trim_end();
                    if !seg.is_empty() {
                        flow = flow.child(render_segment_with_highlights(
                            seg,
                            cursor,
                            inline_runs,
                            &match_ranges,
                            style,
                            fg,
                            t,
                        ));
                    }
                }
                flow = flow.child(task_key_links::view_task_key_pill(
                    s,
                    cx,
                    format!("tk-pill-{doc_id}-{block_id}-{i}"),
                    &key,
                ));
                cursor = b;
            }
        }
    }
    if cursor < display_text.len() {
        let slice = &display_text[cursor..];
        let trimmed = slice.trim_start();
        let lead = slice.len() - trimmed.len();
        if !trimmed.is_empty() {
            flow = flow.child(render_segment_with_highlights(
                trimmed,
                cursor + lead,
                inline_runs,
                &match_ranges,
                style,
                fg,
                t,
            ));
        }
    }
    flow
}

/// Mount THE SINGLE live editable input widget for the currently focused text block.
#[allow(clippy::too_many_arguments)]
fn view_focused_editable_block(
    cx: &Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    ordinal: usize,
    selection_range: Option<(usize, usize)>,
    prev_id: Option<String>,
    next_id: Option<String>,
) -> El {
    let t = tok(cx);
    let style = text_style_for_kind(&block.kind);
    let caret = selection_range
        .map(|(_, e)| blocks::clamp_char_boundary(&block.text, e))
        .unwrap_or(block.text.len());
    let sel_start = selection_range
        .map(|(a, _)| blocks::clamp_char_boundary(&block.text, a))
        .unwrap_or(caret);

    // Visual text with live caret bar (`|`) at insertion point
    let display_el = if block.text.is_empty() {
        row()
            .w_full()
            .items_center()
            .gap(1.0)
            .child(el().w(1.5).h(18.0).fill(t.fg_accent))
            .child(text(block_placeholder(&block.kind)).font(style).color(t.fg_tertiary))
    } else {
        let before = &block.text[..caret];
        let after = &block.text[caret..];
        let has_sel = sel_start != caret;
        let display_str = if has_sel {
            block.text.clone()
        } else {
            format!("{before}|{after}")
        };
        text(display_str).font(style).color(t.fg_primary).w_full().wrap()
    };

    let live_key = format!("editor-live-{doc_id}-{}", block.id);
    let d_key = doc_id.to_owned();
    let b_key = block.id.clone();
    let cur_text_key = block.text.clone();
    let cur_kind_key = block.kind.clone();
    let d_paste = doc_id.to_owned();
    let b_paste = block.id.clone();
    let cur_text_paste = block.text.clone();

    let field = col()
        .key(live_key.clone())
        .grow(1.0)
        .min_w(0.0)
        .px(4.0)
        .py(1.0)
        .radius(radius::SM)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .focusable(true)
        .cursor(Cursor::Text)
        .child(display_el)
        .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
            let _plain = shortcuts::consume_plain_paste();
            let clean = pasted.replace("\r\n", "\n");
            let mut next = cur_text_paste.clone();
            let ins = blocks::clamp_char_boundary(&next, caret);
            let insert_str = if let Some(bare_url) = note_images::parse_single_bare_url(&clean) {
                bare_url
            } else {
                clean.replace('\n', " ")
            };
            next.insert_str(ins, &insert_str);
            let new_caret = ins + insert_str.len();
            if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_paste) {
                inst.selection_range = Some((new_caret, new_caret));
            }
            blocks::update_block_text(s2, &d_paste, &b_paste, next.clone(), tx);
            note_links::update_popup_from_text(s2, &d_paste, &b_paste, &next, true, tx);
            // Resolve any pasted task keys automatically.
            let keys: Vec<String> = task_key_links::parse_task_keys(&next)
                .into_iter()
                .map(|(_, _, k)| k)
                .collect();
            if !keys.is_empty() {
                task_key_links::ensure_task_keys_resolved(s2, &keys, tx);
            }
        })
        .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            let text_now = cur_text_key.clone();
            let (sel_a, sel_b) = s2
                .viewers
                .editor
                .docs
                .get(&d_key)
                .and_then(|d| d.selection_range)
                .unwrap_or((text_now.len(), text_now.len()));
            let lo = blocks::clamp_char_boundary(&text_now, sel_a.min(sel_b));
            let hi = blocks::clamp_char_boundary(&text_now, sel_a.max(sel_b));
            let cur_pos = blocks::clamp_char_boundary(&text_now, sel_b);

            match &ev.key {
                Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                    let mut next = String::with_capacity(text_now.len() + ch.len());
                    next.push_str(&text_now[..lo]);
                    next.push_str(ch);
                    next.push_str(&text_now[hi..]);
                    let new_pos = lo + ch.len();

                    // Check Markdown auto-shortcuts on Paragraph blocks (`# `, `- `, `1. `, `[ ] `, `> `, ```` ``` ````, `---`)
                    if matches!(cur_kind_key, DocBlockKind::Paragraph) {
                        if let Some(sc) = blocks::detect_markdown_shortcut(&next) {
                            let is_div = matches!(sc.kind, DocBlockKind::Divider);
                            let bid = b_key.clone();
                            let rem = sc.remainder.clone();
                            let kind = sc.kind;
                            blocks::mutate_blocks(s2, &d_key, true, tx, move |list| {
                                if let Some(p) = list.iter().position(|b| b.id == bid) {
                                    list[p].kind = kind;
                                    list[p].text = rem;
                                    if is_div {
                                        let next_b = DocBlock {
                                            id: blocks::next_block_id(),
                                            kind: DocBlockKind::Paragraph,
                                            text: String::new(),
                                            indent: 0,
                                            children: Vec::new(),
                                        };
                                        list.insert(p + 1, next_b);
                                    }
                                }
                            });
                            if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                                inst.selection_range = Some((0, 0));
                                inst.slash_menu_open = false;
                            }
                            return true;
                        }
                    }

                    // Update `/` slash command trigger state
                    if let Some(q) = blocks::detect_slash_trigger(&next) {
                        if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                            inst.slash_menu_open = true;
                            inst.slash_query = q;
                            inst.slash_index = 0;
                        }
                    } else if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        inst.slash_menu_open = false;
                        inst.slash_query.clear();
                    }

                    if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        inst.selection_range = Some((new_pos, new_pos));
                    }
                    blocks::update_block_text(s2, &d_key, &b_key, next.clone(), tx);
                    note_links::update_popup_from_text(s2, &d_key, &b_key, &next, true, tx);
                    let keys: Vec<String> = task_key_links::parse_task_keys(&next)
                        .into_iter()
                        .map(|(_, _, k)| k)
                        .collect();
                    if !keys.is_empty() {
                        task_key_links::ensure_task_keys_resolved(s2, &keys, tx);
                    }
                    true
                }
                Key::Backspace => {
                    if lo != hi {
                        let mut next = String::with_capacity(text_now.len());
                        next.push_str(&text_now[..lo]);
                        next.push_str(&text_now[hi..]);
                        if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                            inst.selection_range = Some((lo, lo));
                        }
                        blocks::update_block_text(s2, &d_key, &b_key, next.clone(), tx);
                        note_links::update_popup_from_text(s2, &d_key, &b_key, &next, true, tx);
                        return true;
                    }
                    if cur_pos == 0 {
                        if let Some((merged_id, join_off)) =
                            blocks::merge_block_with_prev(s2, &d_key, &b_key, tx)
                        {
                            focus_block(s2, &d_key, &merged_id, Some(join_off), tx);
                        }
                        return true;
                    }
                    let prev_char_idx = text_now[..cur_pos]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    let mut next = String::with_capacity(text_now.len());
                    next.push_str(&text_now[..prev_char_idx]);
                    next.push_str(&text_now[cur_pos..]);
                    if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        inst.selection_range = Some((prev_char_idx, prev_char_idx));
                        if let Some(q) = blocks::detect_slash_trigger(&next) {
                            inst.slash_menu_open = true;
                            inst.slash_query = q;
                        } else {
                            inst.slash_menu_open = false;
                            inst.slash_query.clear();
                        }
                    }
                    blocks::update_block_text(s2, &d_key, &b_key, next.clone(), tx);
                    note_links::update_popup_from_text(s2, &d_key, &b_key, &next, true, tx);
                    true
                }
                Key::Delete => {
                    if lo != hi {
                        let mut next = String::with_capacity(text_now.len());
                        next.push_str(&text_now[..lo]);
                        next.push_str(&text_now[hi..]);
                        if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                            inst.selection_range = Some((lo, lo));
                        }
                        blocks::update_block_text(s2, &d_key, &b_key, next, tx);
                        return true;
                    }
                    if cur_pos < text_now.len() {
                        let next_char_len = text_now[cur_pos..]
                            .chars()
                            .next()
                            .map(|c| c.len_utf8())
                            .unwrap_or(0);
                        let mut next = String::with_capacity(text_now.len());
                        next.push_str(&text_now[..cur_pos]);
                        next.push_str(&text_now[cur_pos + next_char_len..]);
                        blocks::update_block_text(s2, &d_key, &b_key, next, tx);
                    }
                    true
                }
                Key::Enter => {
                    let new_id = blocks::split_block_at(s2, &d_key, &b_key, cur_pos, tx);
                    focus_block(s2, &d_key, &new_id, Some(0), tx);
                    true
                }
                Key::Left => {
                    if cur_pos == 0 {
                        if let Some(ref pid) = prev_id {
                            focus_block(s2, &d_key, pid, None, tx);
                            return true;
                        }
                    }
                    let prev_char = text_now[..cur_pos]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        let anchor = if ev.mods.shift { sel_a } else { prev_char };
                        inst.selection_range = Some((anchor, prev_char));
                    }
                    tx.instant();
                    true
                }
                Key::Right => {
                    if cur_pos >= text_now.len() {
                        if let Some(ref nid) = next_id {
                            focus_block(s2, &d_key, nid, Some(0), tx);
                            return true;
                        }
                    }
                    let step = text_now[cur_pos..]
                        .chars()
                        .next()
                        .map(|c| c.len_utf8())
                        .unwrap_or(0);
                    let next_pos = (cur_pos + step).min(text_now.len());
                    if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        let anchor = if ev.mods.shift { sel_a } else { next_pos };
                        inst.selection_range = Some((anchor, next_pos));
                    }
                    tx.instant();
                    true
                }
                Key::Home => {
                    if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        let anchor = if ev.mods.shift { sel_a } else { 0 };
                        inst.selection_range = Some((anchor, 0));
                    }
                    tx.instant();
                    true
                }
                Key::End => {
                    let end = text_now.len();
                    if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        let anchor = if ev.mods.shift { sel_a } else { end };
                        inst.selection_range = Some((anchor, end));
                    }
                    tx.instant();
                    true
                }
                Key::Up => {
                    if let Some(ref pid) = prev_id {
                        focus_block(s2, &d_key, pid, None, tx);
                        return true;
                    }
                    false
                }
                Key::Down => {
                    if let Some(ref nid) = next_id {
                        focus_block(s2, &d_key, nid, Some(0), tx);
                        return true;
                    }
                    false
                }
                Key::Escape => {
                    if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_key) {
                        inst.focused_block_id = None;
                        inst.slash_menu_open = false;
                    }
                    note_links::close_popup(&d_key);
                    tx.blur();
                    true
                }
                _ => false,
            }
        });

    let mut content = row().w_full().min_w(0.0).items_start().gap(6.0);
    if matches!(block.kind, DocBlockKind::Quote) {
        content = content
            .pl(12.0)
            .py(3.0)
            .child(el().w(3.0).min_h(22.0).radius(radius::FULL).fill(t.fg_accent))
            .child(field);
    } else {
        if let Some(prefix) = view_block_prefix(cx, doc_id, block, ordinal, true) {
            content = content.child(prefix);
        }
        content = content.child(field);
    }
    content
}

fn view_divider_block(cx: &Cx<State>, doc_id: &str, block: &DocBlock, editable: bool) -> El {
    let t = tok(cx);
    let mut div_row = row()
        .key(format!("editor-div-{doc_id}-{}", block.id))
        .w_full()
        .py(10.0)
        .items_center()
        .child(el().w_full().h(1.0).fill(t.border_default));

    if editable {
        let d_id = doc_id.to_owned();
        let b_id = block.id.clone();
        div_row = div_row.on_press(move |s2: &mut State, tx: &mut Tx| {
            let inst = s2.viewers.editor.docs.entry(d_id.clone()).or_default();
            inst.focused_block_id = Some(b_id.clone());
            tx.instant();
        });
    }
    div_row
}

fn view_table_block(
    s: &State,
    cx: &Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    editable: bool,
) -> El {
    let _rev = s.ui.highlighted_index(&format!("editor-table:{doc_id}"));
    let t = tok(cx);
    let extra = blocks::block_extra(doc_id, &block.id);
    let rows_data = blocks::parse_table_cells(&block.text, &extra);
    let active_cell = ACTIVE_TABLE_CELL.with(|m| m.borrow().get(doc_id).cloned());

    let mut table = col()
        .key(format!("editor-table-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .border(1.0, t.border_default)
        .clip_rounded(radius::MD);

    for (r_idx, cells) in rows_data.iter().enumerate() {
        let is_header = r_idx == 0;
        let mut tr = row()
            .key(format!("editor-tr-{doc_id}-{}-{r_idx}", block.id))
            .w_full()
            .min_w(0.0)
            .fill(if is_header {
                t.bg_layer_2
            } else {
                t.bg_layer_1
            });

        for (c_idx, cell_val) in cells.iter().enumerate() {
            let is_active = editable
                && active_cell
                    .as_ref()
                    .map(|(bid, r, c)| bid == &block.id && *r == r_idx && *c == c_idx)
                    .unwrap_or(false);

            let cell_key = format!("editor-td-{doc_id}-{}-{r_idx}-{c_idx}", block.id);
            let mut td = col()
                .key(cell_key.clone())
                .grow(1.0)
                .min_w(64.0)
                .px(10.0)
                .py(6.0)
                .border(1.0, if is_active { t.ring } else { t.border_subtle })
                .child(
                    text(if cell_val.is_empty() { " " } else { cell_val }).font(text_sm(if is_header {
                            weight::SEMIBOLD
                        } else {
                            weight::NORMAL
                        })).color(t.fg_primary)
                    .w_full()
                    .wrap(),
                );

            if editable {
                let d_p = doc_id.to_owned();
                let b_p = block.id.clone();
                let ck_f = cell_key.clone();
                let d_k = doc_id.to_owned();
                let b_k = block.id.clone();
                let rows_k = rows_data.clone();

                td = td
                    .focusable(true)
                    .cursor(Cursor::Text)
                    .on_press(move |s2: &mut State, tx: &mut Tx| {
                        ACTIVE_TABLE_CELL.with(|m| {
                            m.borrow_mut().insert(d_p.clone(), (b_p.clone(), r_idx, c_idx));
                        });
                        let rev = s2.ui.highlighted_index(&format!("editor-table:{d_p}"));
                        s2.ui.set_highlighted_index(
                            &format!("editor-table:{d_p}"),
                            rev.wrapping_add(1),
                        );
                        tx.focus(ck_f.clone(), false);
                    })
                    .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                        let mut next_rows = rows_k.clone();
                        match &ev.key {
                            Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                                if let Some(cell) =
                                    next_rows.get_mut(r_idx).and_then(|r| r.get_mut(c_idx))
                                {
                                    cell.push_str(ch);
                                }
                                let serialized = next_rows
                                    .iter()
                                    .map(|r| r.join(" | "))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                blocks::update_block_text(s2, &d_k, &b_k, serialized, tx);
                                true
                            }
                            Key::Backspace => {
                                if let Some(cell) =
                                    next_rows.get_mut(r_idx).and_then(|r| r.get_mut(c_idx))
                                {
                                    cell.pop();
                                }
                                let serialized = next_rows
                                    .iter()
                                    .map(|r| r.join(" | "))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                blocks::update_block_text(s2, &d_k, &b_k, serialized, tx);
                                true
                            }
                            _ => false,
                        }
                    });
            }
            tr = tr.child(td);
        }
        table = table.child(tr);
    }

    if editable {
        let d_add = doc_id.to_owned();
        let b_add = block.id.clone();
        let rows_add = rows_data.clone();
        let cols_n = rows_data.first().map(|r| r.len()).unwrap_or(2).max(1);
        table = table.child(
            row()
                .w_full()
                .px(8.0)
                .py(4.0)
                .fill(t.bg_layer_2)
                .child(
                    button(
                        cx,
                        row()
                            .items_center()
                            .gap(4.0)
                            .child(icons::plus(11.0, t.fg_secondary))
                            .child(text("Add row").font(text_xs(weight::MEDIUM)).color(t.fg_secondary)),
                        ButtonVariant::Ghost,
                        ButtonSize::Xs,
                    )
                    .key(format!("editor-table-add-row-{doc_id}-{}", block.id))
                    .on_press(move |s2: &mut State, tx: &mut Tx| {
                        let mut next_rows = rows_add.clone();
                        next_rows.push(vec![String::new(); cols_n]);
                        let serialized = next_rows
                            .iter()
                            .map(|r| r.join(" | "))
                            .collect::<Vec<_>>()
                            .join("\n");
                        blocks::update_block_text(s2, &d_add, &b_add, serialized, tx);
                    }),
                ),
        );
    }

    table
}

fn view_slash_popover(
    cx: &Cx<State>,
    doc_id: &str,
    block_id: &str,
    query: &str,
    selected_idx: usize,
) -> El {
    let t = tok(cx);
    let items = blocks::filter_slash_items(query);
    let mut list = col().w_full().gap(2.0);

    list = list.child(
        row()
            .w_full()
            .px(8.0)
            .py(4.0)
            .items_center()
            .justify_between()
            .child(text("Insert block").font(text_xs(weight::MEDIUM)).color(t.fg_tertiary))
            .child(text(if query.is_empty() { "/" } else { query }).font(text_xs_mono(weight::NORMAL)).color(t.fg_secondary)),
    );

    if items.is_empty() {
        list = list.child(
            row()
                .w_full()
                .px(8.0)
                .py(10.0)
                .child(text("No matching block types").font(text_xs(weight::NORMAL)).color(t.fg_tertiary)),
        );
    } else {
        let mut last_group = "";
        for (i, cmd) in items.iter().enumerate() {
            if cmd.group != last_group {
                last_group = cmd.group;
                list = list.child(
                    row()
                        .w_full()
                        .px(8.0)
                        .pt(6.0)
                        .pb(2.0)
                        .child(text(cmd.group).font(text_xs(weight::SEMIBOLD)).color(t.fg_tertiary)),
                );
            }

            let is_sel = i == selected_idx.min(items.len().saturating_sub(1));
            let d_cmd = doc_id.to_owned();
            let b_cmd = block_id.to_owned();
            let cmd_id = cmd.id;

            let mut item = row()
                .key(format!("slash-item-{doc_id}-{}", cmd.id))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::MD)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .child(
                    row()
                        .w(24.0)
                        .h(24.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2)
                        .border(1.0, t.border_subtle)
                        .items_center()
                        .justify_center()
                        .child(text(cmd.badge).font(text_xs_mono(weight::SEMIBOLD)).color(t.fg_secondary)),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(cmd.title).font(text_sm(weight::MEDIUM)).color(t.fg_primary)
                                .truncate()
                                .w_full(),
                        )
                        .child(
                            text(cmd.subtext).font(text_xs(weight::NORMAL)).color(t.fg_tertiary)
                                .truncate()
                                .w_full(),
                        ),
                )
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    blocks::apply_slash_command(s2, &d_cmd, &b_cmd, cmd_id, tx);
                });

            if is_sel {
                item = item.fill(t.bg_layer_2);
            }
            list = list.child(item);
        }
    }

    let d_close = doc_id.to_owned();
    popover_portal(
        cx,
        format!("editor-slash-popover-{doc_id}"),
        true,
        list,
        PopoverProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .width(Some(284.0))
            .max_height(320.0)
            .padding(6.0)
            .a11y_label("Slash command menu")
            .on_close(move |s2, tx| {
                if let Some(inst) = s2.viewers.editor.docs.get_mut(&d_close) {
                    inst.slash_menu_open = false;
                    inst.slash_query.clear();
                }
                tx.instant();
            }),
    )
}

fn view_link_prompt_bar(
    cx: &Cx<State>,
    doc_id: &str,
    lp: &shortcuts::LinkPromptState,
) -> El {
    let t = tok(cx);
    let input_key = format!("editor-link-prompt-{doc_id}");
    let ik = input_key.clone();
    let d_k = doc_id.to_owned();
    let d_p = doc_id.to_owned();
    let d_apply = doc_id.to_owned();
    let d_cancel = doc_id.to_owned();
    let lp_k = lp.clone();
    let lp_p = lp.clone();
    let lp_apply = lp.clone();

    row()
        .key(format!("editor-link-bar-{doc_id}"))
        .w_full()
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(6.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(icons::link(13.0, t.fg_accent))
        .child(
            row()
                .key(input_key)
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::SM)
                .fill(t.bg_layer_2)
                .border(1.0, t.ring)
                .focusable(true)
                .cursor(Cursor::Text)
                .child(
                    text(if lp.url_draft.is_empty() {
                            "https://… or note title"
                        } else {
                            lp.url_draft.as_str()
                        }).font(text_xs(weight::NORMAL)).color(if lp.url_draft.is_empty() {
                            t.fg_tertiary
                        } else {
                            t.fg_primary
                        })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
                )
                .on_press(move |_s2: &mut State, tx: &mut Tx| {
                    tx.focus(ik.clone(), true);
                })
                .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
                    let mut next = lp_p.clone();
                    next.url_draft.push_str(pasted.trim());
                    shortcuts::set_link_prompt(s2, &d_p, next, tx);
                })
                .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                    Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                        let mut next = lp_k.clone();
                        next.url_draft.push_str(ch);
                        shortcuts::set_link_prompt(s2, &d_k, next, tx);
                        true
                    }
                    Key::Backspace => {
                        let mut next = lp_k.clone();
                        next.url_draft.pop();
                        shortcuts::set_link_prompt(s2, &d_k, next, tx);
                        true
                    }
                    Key::Enter => {
                        apply_link_prompt(s2, &d_k, &lp_k, tx);
                        true
                    }
                    Key::Escape => {
                        shortcuts::close_link_prompt(s2, &d_k, tx);
                        true
                    }
                    _ => false,
                }),
        )
        .child(
            button(cx, "Apply", ButtonVariant::Secondary, ButtonSize::Xs)
                .key(format!("editor-link-apply-{doc_id}"))
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    apply_link_prompt(s2, &d_apply, &lp_apply, tx);
                }),
        )
        .child(
            button(
                cx,
                icons::x(12.0, t.fg_secondary),
                ButtonVariant::Ghost,
                ButtonSize::IconXs,
            )
            .key(format!("editor-link-close-{doc_id}"))
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                shortcuts::close_link_prompt(s2, &d_cancel, tx);
            }),
        )
}

fn apply_link_prompt(
    s: &mut State,
    doc_id: &str,
    lp: &shortcuts::LinkPromptState,
    tx: &mut Tx,
) {
    let url = lp.url_draft.trim();
    if !url.is_empty() {
        let flat = blocks::flatten_blocks(&blocks::cached_blocks(s, doc_id));
        if let Some(blk) = flat.iter().find(|b| b.id == lp.block_id) {
            let sel = s
                .viewers
                .editor
                .docs
                .get(doc_id)
                .and_then(|d| d.selection_range);
            let open = "[";
            let close = format!("]({url})");
            let (next_text, _) =
                blocks::toggle_inline_mark_in_text(&blk.text, sel.filter(|(a, b)| a != b), open, &close);
            blocks::update_block_text(s, doc_id, &lp.block_id, next_text, tx);
        }
    }
    shortcuts::close_link_prompt(s, doc_id, tx);
}

fn view_status_footer(s: &State, cx: &Cx<State>, doc_id: &str, editable: bool) -> El {
    let t = tok(cx);
    let status = doc_sync::save_status(s, doc_id);
    let (dot_color, status_label) = if !editable {
        (t.fg_tertiary, "read only".to_owned())
    } else {
        match status {
            SaveStatusKind::Idle | SaveStatusKind::Saved => (t.status_success_fg, "live".to_owned()),
            SaveStatusKind::Saving => (t.status_info_fg, "saving…".to_owned()),
            SaveStatusKind::Offline(n) => (
                t.status_warning_fg,
                if n > 0 {
                    format!("offline · {n} queued")
                } else {
                    "offline".to_owned()
                },
            ),
            SaveStatusKind::Error(ref msg) => (t.status_danger_fg, format!("sync error: {msg}")),
        }
    };

    let mut left = row()
        .items_center()
        .gap(6.0)
        .child(el().w(6.0).h(6.0).radius(radius::FULL).fill(dot_color))
        .child(text(status_label).font(text_xs_mono(weight::NORMAL)).color(t.fg_tertiary));

    // Remote peer / agent presence indicators from DocChannel.awareness
    if let Some(ch) = s.doc_sync.channels.get(doc_id) {
        if !ch.awareness.peers.is_empty() {
            for peer in ch.awareness.peers.values().take(4) {
                let label = if peer.name.trim().is_empty() {
                    "theuth"
                } else {
                    peer.name.as_str()
                };
                left = left.child(
                    row()
                        .key(format!("editor-peer-{doc_id}-{}", peer.client_id))
                        .items_center()
                        .gap(4.0)
                        .px(6.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2)
                        .border(1.0, t.border_subtle)
                        .child(icons::sparkles(10.0, t.fg_accent))
                        .child(text(label).font(text_xs(weight::MEDIUM)).color(t.fg_secondary)),
                );
            }
        }
    }

    let mut right = row().items_center().gap(6.0);
    if editable {
        let can_u = blocks::can_undo(doc_id);
        let can_r = blocks::can_redo(doc_id);
        let d_u = doc_id.to_owned();
        let d_r = doc_id.to_owned();
        right = right
            .child(
                button(
                    cx,
                    icons::undo_2(12.0, if can_u { t.fg_secondary } else { t.fg_tertiary }),
                    ButtonVariant::Ghost,
                    ButtonSize::IconXs,
                )
                .key(format!("editor-undo-{doc_id}"))
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    let _ = blocks::undo(s2, &d_u, tx);
                }),
            )
            .child(
                button(
                    cx,
                    icons::redo_2(12.0, if can_r { t.fg_secondary } else { t.fg_tertiary }),
                    ButtonVariant::Ghost,
                    ButtonSize::IconXs,
                )
                .key(format!("editor-redo-{doc_id}"))
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    let _ = blocks::redo(s2, &d_r, tx);
                }),
            );
    }

    row()
        .key(format!("editor-footer-{doc_id}"))
        .w_full()
        .pt(12.0)
        .items_center()
        .justify_between()
        .child(left)
        .child(right)
}
