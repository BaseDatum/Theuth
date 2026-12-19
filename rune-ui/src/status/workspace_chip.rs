//! `WorkspaceChip`: mineral colour dot, slide transition on workspace switch, horizontal
//! drag-to-swipe cycling, and workspace switcher popover with inline rename, edit, delete,
//! archived restore, and "New space…".
//!
//! Lane: `status-bar`.
//! React source: `crates/desktop/ui/src/components/status/WorkspaceChip.tsx`.

#![allow(dead_code)]

use rune::{
    Align, Cursor, Cx, Drag, El, Key, KeyEvent, Phase, PointerPress, ScrollSpec, Side, Spring,
    SpringPair, TextStyle, Transition, Tx, col, el, row, spacer, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::{Lens, MAIN_ID};
use crate::sidebar::workspaces::{
    active_lens, active_lenses, archived_lenses, open_create_space_editor, open_delete_confirm,
    open_edit_space_editor, restore_space_rpc, shortcut_hint, space_swatch_color, switch_space,
    update_space_inline,
};
use crate::status::StatusPopover;
use crate::status::parts::status_text_style;
use crate::status::store;
use crate::theme::{font, tok, weight};
use crate::ui::popover::{PopoverProps, popover_with};

const POPOVER_KEY: &str = "status/workspace-switcher";
const TRIGGER_KEY: &str = "status/workspace-chip";

/// Render the `WorkspaceChip` and its anchored switcher popover.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let active = active_lens(s);
    let active_list = active_lenses(s);
    let archived_list = archived_lenses(s);
    let active_idx = active_list
        .iter()
        .position(|l| l.id == active.id)
        .unwrap_or(0);

    let (slide_dir, slide_seq) = store::ws_slide_state(&active.id, active_idx, |prev_id| {
        active_list
            .iter()
            .position(|l| l.id == prev_id)
            .unwrap_or(0)
    });

    let open = s.status.active_popover == Some(StatusPopover::WorkspaceSwitcher);
    let dot_color = space_swatch_color(&active, t);
    let reduced = cx.system_reduced_motion() || rune::is_headless();

    // Animated label pill content (160 ms horizontal slide on switch).
    let mut label_el = text(active.name.clone())
        .key(format!("status/ws-label/{slide_seq}"))
        .font(status_text_style(weight::MEDIUM))
        .color(t.fg_secondary)
        .max_w(130.0)
        .truncate()
        .unselectable();

    if !reduced && slide_dir != 0 {
        let dx = if slide_dir > 0 { 10.0 } else { -10.0 };
        let trans = Transition::asymmetric(
            Transition::offset(dx, 0.0).combined(Transition::opacity()),
            Transition::opacity(),
        )
        .springs(SpringPair::new(
            Spring::new(0.16, 0.0),
            Spring::new(0.10, 0.0),
        ));
        label_el = label_el.transition(trans);
    }

    let mut chip_children: Vec<El> = Vec::with_capacity(3);
    if let Some(c) = dot_color {
        chip_children.push(
            el().size(6.0, 6.0)
                .radius(3.0)
                .shrink_by(0.0)
                .fill(c)
                .a11y_hidden(),
        );
    }
    chip_children.push(label_el);
    chip_children.push(
        icons::chevron_up(9.0, t.fg_tertiary)
            .shrink_by(0.0)
            .a11y_hidden(),
    );

    let trigger = row()
        .key(TRIGGER_KEY)
        .role("button")
        .label(format!("Space: {}", active.name))
        .h(17.0)
        .px(7.0)
        .gap(5.0)
        .items_center()
        .shrink_by(0.0)
        .radius(999.0)
        .fill(if open { t.accent } else { t.card.alpha(0.82) })
        .border(1.0, if open { t.border } else { t.border_subtle })
        .hover_fill(t.accent)
        .hover_border(t.border)
        .press_fill(t.accent)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .clip_x()
        .on_drag(|s: &mut State, drag: &mut Drag, tx: &mut Tx| match drag.phase {
            Phase::Down => {
                store::ws_swipe_start();
                tx.live_only();
            }
            Phase::Move => {
                let step = store::ws_swipe_check(drag.dx, drag.dy);
                if step != 0 {
                    step_workspace(s, step, tx);
                } else {
                    tx.live_only();
                }
            }
            Phase::Up => {
                let _ = store::ws_swipe_consumed();
                tx.live_only();
            }
        })
        .on_press(|s: &mut State, _tx: &mut Tx| {
            if store::ws_swipe_consumed() {
                return;
            }
            store::toggle_popover(s, StatusPopover::WorkspaceSwitcher);
        })
        .children(chip_children);

    let content = if open {
        build_switcher_content(s, cx, &active, &active_list, &archived_list)
    } else {
        el()
    };

    popover_with(
        cx,
        POPOVER_KEY,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::Start)
            .side_offset(6.0)
            .width(Some(240.0))
            .padding(6.0)
            .wire_trigger_toggle(false)
            .a11y_label("Switch space")
            .on_close(|s, _tx| {
                store::ws_cancel_rename(s);
                store::close_all_status_popovers(s);
            }),
    )
}

/// Step the active workspace forward (`+1`) or backward (`-1`) across non-archived spaces.
fn step_workspace(s: &mut State, dir: i8, tx: &mut Tx) {
    let list = active_lenses(s);
    if list.len() <= 1 {
        return;
    }
    let cur = active_lens(s);
    let cur_idx = list.iter().position(|l| l.id == cur.id).unwrap_or(0);
    let next_idx = if dir > 0 {
        (cur_idx + 1) % list.len()
    } else if cur_idx == 0 {
        list.len() - 1
    } else {
        cur_idx - 1
    };
    let next_id = list[next_idx].id.clone();
    store::ws_note_switch(cur_idx, next_idx, &next_id);
    switch_space(s, &next_id, tx);
}

fn build_switcher_content(
    s: &State,
    cx: &Cx<State>,
    active: &Lens,
    active_list: &[Lens],
    archived_list: &[Lens],
) -> El {
    let t = tok(cx);
    let action_id = store::ws_action_id();
    let renaming_id = store::ws_renaming_id();

    let header_style = TextStyle::new(10.0, weight::MEDIUM)
        .lh(14.0)
        .tracking(0.5)
        .family(font::SANS);

    let mut list_rows: Vec<El> = Vec::with_capacity(active_list.len() * 2);
    for (idx, lens) in active_list.iter().enumerate() {
        let is_active = lens.id == active.id;
        let is_renaming = renaming_id.as_deref() == Some(lens.id.as_str());
        let is_action_open = action_id.as_deref() == Some(lens.id.as_str());
        let is_main = lens.id == MAIN_ID;

        if is_renaming {
            list_rows.push(build_inline_rename_row(s, cx, lens));
            continue;
        }

        let dot_c = space_swatch_color(lens, t).unwrap_or_else(|| t.fg_tertiary.alpha(0.35));
        let id_click = lens.id.clone();
        let id_ctx = lens.id.clone();
        let cur_idx = active_list
            .iter()
            .position(|l| l.id == active.id)
            .unwrap_or(0);

        let mut row_children: Vec<El> = Vec::with_capacity(4);
        row_children.push(
            el().size(7.0, 7.0)
                .radius(3.5)
                .shrink_by(0.0)
                .fill(dot_c)
                .a11y_hidden(),
        );
        row_children.push(
            text(lens.name.clone())
                .font(TextStyle::new(12.0, if is_active { weight::MEDIUM } else { weight::NORMAL }).lh(16.0).family(font::SANS))
                .color(if is_active { t.popover_foreground } else { t.fg_secondary })
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .unselectable(),
        );

        if is_active {
            row_children.push(
                icons::check(12.0, t.popover_foreground)
                    .shrink_by(0.0)
                    .a11y_hidden(),
            );
        }
        if let Some(hint) = shortcut_hint(idx) {
            row_children.push(
                text(hint)
                    .font(TextStyle::new(10.0, weight::NORMAL).lh(14.0).family(font::MONO))
                    .color(t.muted_foreground)
                    .shrink_by(0.0)
                    .unselectable(),
            );
        }

        let mut item = row()
            .key(format!("status/ws-item/{}", lens.id))
            .role("option")
            .label(lens.name.clone())
            .w_full()
            .min_w(0.0)
            .h(26.0)
            .px(8.0)
            .gap(8.0)
            .items_center()
            .radius(5.0)
            .fill(if is_active {
                t.accent.alpha(0.7)
            } else {
                rune::Color::TRANSPARENT
            })
            .hover_fill(t.accent)
            .press_fill(t.accent)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .focus_ring(1.5, 0.0, t.ring)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                store::ws_note_switch(cur_idx, idx, &id_click);
                switch_space(s, &id_click, tx);
                store::close_all_status_popovers(s);
            })
            .children(row_children);

        if !is_main {
            item = item.on_secondary_press(move |_s: &mut State, _pt: PointerPress, _tx: &mut Tx| {
                let next = if store::ws_action_id().as_deref() == Some(id_ctx.as_str()) {
                    None
                } else {
                    Some(id_ctx.clone())
                };
                store::ws_set_action_id(next);
            });
        }

        list_rows.push(item);

        if is_action_open && !is_main {
            list_rows.push(build_space_actions_bar(cx, lens));
        }
    }

    let mut root_children: Vec<El> = Vec::with_capacity(6);

    root_children.push(
        row()
            .w_full()
            .px(8.0)
            .py(3.0)
            .items_center()
            .child(
                text("SPACES")
                    .font(header_style)
                    .color(t.muted_foreground)
                    .unselectable(),
            ),
    );

    root_children.push(
        col()
            .key("status/ws-list")
            .role("listbox")
            .w_full()
            .min_w(0.0)
            .max_h(260.0)
            .gap(1.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children(list_rows),
    );

    if !archived_list.is_empty() {
        root_children.push(
            el().w_full()
                .h(1.0)
                .my(4.0)
                .fill(t.border_subtle)
                .a11y_hidden(),
        );
        root_children.push(
            row()
                .w_full()
                .px(8.0)
                .py(2.0)
                .items_center()
                .child(
                    text("ARCHIVED")
                        .font(header_style)
                        .color(t.muted_foreground)
                        .unselectable(),
                ),
        );

        let mut arch_rows: Vec<El> = Vec::with_capacity(archived_list.len());
        for lens in archived_list {
            let dot_c = space_swatch_color(lens, t).unwrap_or_else(|| t.fg_tertiary.alpha(0.35));
            let restore_id = lens.id.clone();
            arch_rows.push(
                row()
                    .key(format!("status/ws-arch/{}", lens.id))
                    .w_full()
                    .min_w(0.0)
                    .h(24.0)
                    .px(8.0)
                    .gap(8.0)
                    .items_center()
                    .radius(5.0)
                    .child(
                        el().size(6.0, 6.0)
                            .radius(3.0)
                            .shrink_by(0.0)
                            .fill(dot_c.alpha(0.55))
                            .a11y_hidden(),
                    )
                    .child(
                        text(lens.name.clone())
                            .font(TextStyle::new(11.5, weight::NORMAL).lh(15.0).family(font::SANS))
                            .color(t.muted_foreground)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate()
                            .unselectable(),
                    )
                    .child(
                        row()
                            .key(format!("status/ws-restore/{}", lens.id))
                            .role("button")
                            .label(format!("Restore {}", lens.name))
                            .h(18.0)
                            .px(6.0)
                            .gap(4.0)
                            .items_center()
                            .shrink_by(0.0)
                            .radius(4.0)
                            .hover_fill(t.accent)
                            .press_fill(t.accent)
                            .cursor(Cursor::Pointer)
                            .focusable(true)
                            .press_on_return()
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                restore_space_rpc(s, restore_id.clone(), false);
                            })
                            .child(icons::rotate_ccw(10.0, t.fg_secondary).a11y_hidden())
                            .child(
                                text("Restore")
                                    .font(status_text_style(weight::MEDIUM))
                                    .color(t.fg_secondary)
                                    .unselectable(),
                            ),
                    ),
            );
        }
        root_children.push(col().w_full().min_w(0.0).gap(1.0).children(arch_rows));
    }

    // Footer: hairline + "New space…"
    root_children.push(
        el().w_full()
            .h(1.0)
            .my(4.0)
            .fill(t.border_subtle)
            .a11y_hidden(),
    );
    root_children.push(
        row()
            .key("status/ws-new")
            .role("button")
            .label("New space")
            .w_full()
            .h(26.0)
            .px(8.0)
            .gap(8.0)
            .items_center()
            .radius(5.0)
            .hover_fill(t.accent)
            .press_fill(t.accent)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .focus_ring(1.5, 0.0, t.ring)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                store::close_all_status_popovers(s);
                open_create_space_editor(s);
            })
            .child(icons::plus(12.0, t.muted_foreground).a11y_hidden())
            .child(
                text("New space…")
                    .font(TextStyle::new(12.0, weight::NORMAL).lh(16.0).family(font::SANS))
                    .color(t.fg_secondary)
                    .unselectable(),
            ),
    );

    col()
        .w_full()
        .min_w(0.0)
        .gap(1.0)
        .children(root_children)
}

fn build_inline_rename_row(s: &State, cx: &Cx<State>, lens: &Lens) -> El {
    let t = tok(cx);
    let dot_c = space_swatch_color(lens, t).unwrap_or_else(|| t.fg_tertiary.alpha(0.35));
    let id_submit = lens.id.clone();

    row()
        .key(format!("status/ws-rename-row/{}", lens.id))
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .px(6.0)
        .gap(6.0)
        .items_center()
        .radius(5.0)
        .fill(t.accent.alpha(0.45))
        .child(
            el().size(7.0, 7.0)
                .radius(3.5)
                .shrink_by(0.0)
                .fill(dot_c)
                .a11y_hidden(),
        )
        .child(
            text_input(
                &s.sidebar.spaces.rename_edit,
                TextStyle::new(12.0, weight::NORMAL).lh(16.0).family(font::SANS),
            )
            .key(format!("status/ws-rename-input/{}", lens.id))
            .label("Rename space")
            .single_line()
            .align_y(Align::Center)
            .autofocus()
            .h(22.0)
            .grow(1.0)
            .min_w(0.0)
            .px(6.0)
            .radius(4.0)
            .fill(t.background)
            .border(1.0, t.ring)
            .color(t.foreground)
            .caret(t.foreground, t.primary.alpha(0.25))
            .on_edit(|s: &mut State| &mut s.sidebar.spaces.rename_edit)
            .on_submit(move |s: &mut State, _tx: &mut Tx| {
                let next = s.sidebar.spaces.rename_edit.text.trim().to_string();
                store::ws_cancel_rename(s);
                if !next.is_empty() {
                    update_space_inline(s, id_submit.clone(), Some(next), None);
                }
            })
            .on_input_key(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
                if ev.key == Key::Escape {
                    store::ws_cancel_rename(s);
                    true
                } else {
                    false
                }
            }),
        )
}

fn build_space_actions_bar(cx: &Cx<State>, lens: &Lens) -> El {
    let t = tok(cx);
    let id_rename = lens.id.clone();
    let name_rename = lens.name.clone();
    let id_edit = lens.id.clone();
    let id_delete = lens.id.clone();

    row()
        .key(format!("status/ws-actions/{}", lens.id))
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(3.0)
        .gap(4.0)
        .items_center()
        .radius(4.0)
        .fill(t.layer_2)
        .child(action_chip(
            cx,
            format!("status/ws-act-rename/{}", lens.id),
            icons::pencil(10.0, t.fg_secondary),
            "Rename",
            t.fg_secondary,
            move |s, _tx| {
                store::ws_begin_rename(s, id_rename.clone(), &name_rename);
            },
        ))
        .child(action_chip(
            cx,
            format!("status/ws-act-edit/{}", lens.id),
            icons::sliders_horizontal(10.0, t.fg_secondary),
            "Edit",
            t.fg_secondary,
            move |s, _tx| {
                store::close_all_status_popovers(s);
                open_edit_space_editor(s, &id_edit);
            },
        ))
        .child(spacer())
        .child(action_chip(
            cx,
            format!("status/ws-act-delete/{}", lens.id),
            icons::trash_2(10.0, t.danger),
            "Delete",
            t.danger,
            move |s, _tx| {
                store::close_all_status_popovers(s);
                open_delete_confirm(s, &id_delete);
            },
        ))
}

fn action_chip(
    cx: &Cx<State>,
    key: String,
    icon: El,
    label: &'static str,
    fg: rune::Color,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(20.0)
        .px(5.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(4.0)
        .hover_fill(t.accent)
        .press_fill(t.accent)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(on_press)
        .child(icon.a11y_hidden())
        .child(
            text(label)
                .font(status_text_style(weight::MEDIUM))
                .color(fg)
                .unselectable(),
        )
}
