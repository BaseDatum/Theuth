//! `WorkspaceSwitcherDialog`, `SpaceEditorDialog`, `ArchiveSpaceDialog`, `DeleteSpaceDialog`,
//! and `SpaceArchivedBanner`.
//!
//! Ports `components/sidebar/WorkspaceSwitcher.tsx` and its companion space dialogs
//! (`SpaceEditorDialog.tsx`, `SpaceIconPicker.tsx`, `ProjectMultiSelect.tsx`,
//! `ArchiveSpaceDialog.tsx`, `DeleteSpaceDialog.tsx`, `SpaceArchivedBanner.tsx`).
//! Owned by the `sidebar-spaces` lane.

#![allow(dead_code)]

use std::collections::BTreeSet;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, PointerPress, ScrollSpec, Side, TextStyle, Tx,
    col, el, row, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::project_style::{
    PROJECT_ICON_NAMES, ProjectColorKey, ProjectColorPickerSize, color_for, project_color_picker,
    render_project_glyph,
};
use crate::new_chat::pickers::{Lens, MAIN_ID, archived_project_names};
use crate::sidebar::workspaces::{
    active_lenses, active_lens, add_editor_env, apply_editor_env, archived_lenses,
    close_space_editor, close_switcher, confirm_archive_space, confirm_delete_space,
    lens_project_count, open_archive_confirm, open_create_space_editor, open_delete_confirm,
    open_edit_space_editor, ordered_lenses, other_spaces_for_project, restore_space_rpc,
    shortcut_hint, sole_projects_of_space, space_marker, submit_space_editor, switch_space,
    toggle_editor_project, update_space_inline,
};
use crate::theme::{self, Tok, font, radius, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{DialogProps, dialog_description, dialog_header, dialog_title, dialog_with};
use crate::ui::input::{InputProps, input_with};
use crate::ui::popover::{PopoverAnchor, PopoverProps, popover_portal};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::ui::{OVERLAY_POPOVERS, apply_shadow_md};

// ---------------------------------------------------------------------------
// Frozen public entry point 1: `workspace_switcher_dialog`
// ---------------------------------------------------------------------------

/// Space switcher modal dialog (`WorkspaceSwitcherDialog`) plus floating `SpaceArchivedBanner`
/// portal when the active space was archived or deleted remotely.
pub fn workspace_switcher_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let mut mount = el()
        .key("sidebar/spaces/switcher-mount")
        .size(0.0, 0.0)
        .child(switcher_modal(s, cx))
        .child(switcher_context_menu_portal(s, cx));

    if let Some(banner) = remote_archived_banner_surface(s, cx) {
        mount = mount.portal(OVERLAY_POPOVERS, banner);
    }

    mount
}

// ---------------------------------------------------------------------------
// Frozen public entry point 2: `space_editor_dialog`
// ---------------------------------------------------------------------------

/// Create / edit Space modal dialog (`SpaceEditorDialog`) plus `ArchiveSpaceDialog` and
/// `DeleteSpaceDialog` confirmations.
pub fn space_editor_dialog(s: &State, cx: &mut Cx<State>) -> El {
    el().key("sidebar/spaces/editor-mount")
        .size(0.0, 0.0)
        .child(editor_modal(s, cx))
        .child(archive_confirm_modal(s, cx))
        .child(delete_confirm_modal(s, cx))
}

// ---------------------------------------------------------------------------
// Floating `SpaceArchivedBanner` (remote archive / remote delete notice)
// ---------------------------------------------------------------------------

fn remote_archived_banner_surface(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let t = tok(cx);
    let active = active_lens(s);
    let busy = s.sidebar.spaces.lifecycle_busy;

    let archived_target = s
        .sidebar
        .spaces
        .remote_archived_banner
        .clone()
        .or_else(|| {
            if active.id != MAIN_ID && active.archived {
                Some((active.id.clone(), active.name.clone()))
            } else {
                None
            }
        });

    if let Some((archived_id, archived_name)) = archived_target {
        let restore_id = archived_id.clone();
        let pill = apply_shadow_md(
            row()
                .key("sidebar/spaces/archived-banner-pill")
                .role("status")
                .items_center()
                .gap(10.0)
                .px(12.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(t.popover)
                .border(1.0, t.border)
                .child(
                    el().size(16.0, 16.0)
                        .center()
                        .a11y_hidden()
                        .child(icons::archive(14.0, t.warning)),
                )
                .child(
                    text(format!("\"{archived_name}\" is archived."))
                        .font(theme::text_xs(weight::MEDIUM))
                        .color(t.popover_foreground),
                )
                .child(
                    button_with(
                        cx,
                        "Switch to Main",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key("sidebar/spaces/archived-banner-main"),
                    )
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.sidebar.spaces.remote_archived_banner = None;
                        switch_space(s, MAIN_ID, tx);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Restore",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key("sidebar/spaces/archived-banner-restore")
                            .disabled(busy),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        restore_space_rpc(s, restore_id.clone(), true);
                    }),
                )
                .child(
                    el().key("sidebar/spaces/archived-banner-dismiss")
                        .role("button")
                        .label("Dismiss notice")
                        .size(22.0, 22.0)
                        .center()
                        .radius(5.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.accent)
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.sidebar.spaces.remote_archived_banner = None;
                        })
                        .child(icons::x(13.0, t.fg_tertiary)),
                ),
        );

        return Some(
            row()
                .key("sidebar/spaces/archived-banner-wrap")
                .pin(Some(0.0), Some(8.0), Some(0.0), None)
                .justify_center()
                .hover_passes_below()
                .child(pill),
        );
    }

    if let Some(notice) = s.sidebar.spaces.remote_notice.clone() {
        let pill = apply_shadow_md(
            row()
                .key("sidebar/spaces/remote-notice-pill")
                .role("status")
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(t.popover)
                .border(1.0, t.border)
                .child(
                    el().size(16.0, 16.0)
                        .center()
                        .a11y_hidden()
                        .child(icons::info(14.0, t.fg_secondary)),
                )
                .child(
                    text(notice)
                        .font(theme::text_xs(weight::MEDIUM))
                        .color(t.popover_foreground),
                )
                .child(
                    el().key("sidebar/spaces/remote-notice-dismiss")
                        .role("button")
                        .label("Dismiss notice")
                        .size(22.0, 22.0)
                        .center()
                        .radius(5.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.accent)
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.sidebar.spaces.remote_notice = None;
                        })
                        .child(icons::x(13.0, t.fg_tertiary)),
                ),
        );

        return Some(
            row()
                .key("sidebar/spaces/remote-notice-wrap")
                .pin(Some(0.0), Some(8.0), Some(0.0), None)
                .justify_center()
                .hover_passes_below()
                .child(pill),
        );
    }

    None
}

// ---------------------------------------------------------------------------
// `WorkspaceSwitcherDialog` modal
// ---------------------------------------------------------------------------

fn lens_matches_query(lens: &Lens, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    if lens.name.to_ascii_lowercase().contains(query_lower) {
        return true;
    }
    if let Some(projects) = &lens.projects {
        if projects
            .iter()
            .any(|p| p.to_ascii_lowercase().contains(query_lower))
        {
            return true;
        }
    }
    false
}

fn lens_subtitle(s: &State, lens: &Lens) -> String {
    if lens.id == MAIN_ID {
        let total = lens_project_count(s, lens);
        return if total == 0 {
            "All chats & projects".to_string()
        } else if total == 1 {
            "All projects (1)".to_string()
        } else {
            format!("All projects ({total})")
        };
    }

    let archived = archived_project_names(&s.pickers.projects);
    let visible: Vec<&str> = lens
        .projects
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(String::as_str)
        .filter(|p| !archived.contains(*p))
        .collect();

    if visible.is_empty() {
        return "Empty".to_string();
    }
    if visible.len() <= 3 {
        visible.join(", ")
    } else {
        let head = visible[..3].join(", ");
        format!("{head} +{}", visible.len() - 3)
    }
}

fn switcher_modal(s: &State, cx: &mut Cx<State>) -> El {
    let open = s.sidebar.spaces.switcher_open;
    if !open {
        return dialog_with(
            cx,
            "sidebar/spaces/switcher-dialog",
            false,
            el(),
            DialogProps::default(),
        );
    }

    let t = tok(cx);
    let active = active_lens(s);
    let query_raw = s.sidebar.spaces.switcher_query.text.trim();
    let query_lower = query_raw.to_ascii_lowercase();
    let busy = s.sidebar.spaces.lifecycle_busy;

    let all_active = active_lenses(s);
    let filtered_active: Vec<(usize, Lens)> = all_active
        .iter()
        .enumerate()
        .filter(|(_, l)| lens_matches_query(l, &query_lower))
        .map(|(slot_idx, l)| (slot_idx, l.clone()))
        .collect();

    let filtered_archived: Vec<Lens> = archived_lenses(s)
        .into_iter()
        .filter(|l| lens_matches_query(l, &query_lower))
        .collect();

    let selectable_ids: Vec<String> = filtered_active
        .iter()
        .map(|(_, l)| l.id.clone())
        .collect();
    // Trailing "New space…" action sits at index `selectable_ids.len()` (matching `WorkspaceSwitcher.tsx`).
    let total_nav_items = selectable_ids.len() + 1;
    let clamped_hi = s.sidebar.spaces.switcher_highlight.min(total_nav_items - 1);
    let new_space_highlighted =
        clamped_hi == selectable_ids.len() && s.sidebar.spaces.renaming_id.is_none();

    // Search header bar
    let selectable_for_keys = selectable_ids.clone();
    let mut search_field = text_input(
        &s.sidebar.spaces.switcher_query,
        theme::text_sm(weight::NORMAL),
    )
    .key("sidebar/spaces/switcher-search")
    .label("Search spaces")
    .single_line()
    .align_y(Align::Center)
    .h(36.0)
    .grow(1.0)
    .min_w(0.0)
    .shrink()
    .color(t.foreground)
    .caret(t.foreground, t.primary.alpha(0.25))
    .placeholder("Switch space…", t.muted_foreground)
    .on_edit(|s: &mut State| &mut s.sidebar.spaces.switcher_query)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        s.sidebar.spaces.switcher_highlight = 0;
    })
    .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
        if s.sidebar.spaces.renaming_id.is_some() {
            return false;
        }
        let len = selectable_for_keys.len() + 1;
        match ev.key {
            Key::Down => {
                s.sidebar.spaces.switcher_highlight =
                    (s.sidebar.spaces.switcher_highlight + 1) % len;
                true
            }
            Key::Up => {
                let cur = s.sidebar.spaces.switcher_highlight.min(len - 1);
                s.sidebar.spaces.switcher_highlight = if cur == 0 { len - 1 } else { cur - 1 };
                true
            }
            Key::Enter => {
                let hi = s.sidebar.spaces.switcher_highlight.min(len - 1);
                if let Some(id) = selectable_for_keys.get(hi) {
                    let target = id.clone();
                    switch_space(s, &target, tx);
                    close_switcher(s);
                } else {
                    open_create_space_editor(s);
                }
                true
            }
            _ => false,
        }
    });

    if s.sidebar.spaces.renaming_id.is_none() {
        search_field = search_field.autofocus();
    }

    let mut search_bar = row()
        .key("sidebar/spaces/switcher-search-bar")
        .w_full()
        .h(46.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            el().size(16.0, 16.0)
                .center()
                .a11y_hidden()
                .child(icons::search(15.0, t.fg_tertiary)),
        )
        .child(search_field);

    if !query_raw.is_empty() {
        search_bar = search_bar.child(
            el().key("sidebar/spaces/switcher-clear-query")
                .role("button")
                .label("Clear search")
                .size(22.0, 22.0)
                .center()
                .radius(5.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.accent)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.sidebar.spaces.switcher_query.clear();
                    s.sidebar.spaces.switcher_highlight = 0;
                })
                .child(icons::x(13.0, t.fg_tertiary)),
        );
    }

    search_bar = search_bar.child(
        el().key("sidebar/spaces/switcher-close")
            .role("button")
            .label("Close")
            .size(24.0, 24.0)
            .center()
            .radius(6.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.accent)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                close_switcher(s);
            })
            .child(icons::x(14.0, t.fg_secondary)),
    );

    // Optional inline remote-archived notice & lifecycle error banner inside switcher
    let mut top_banners = col().w_full();
    if let Some((ref arch_id, ref arch_name)) = s.sidebar.spaces.remote_archived_banner {
        let restore_id = arch_id.clone();
        top_banners = top_banners.child(
            row()
                .key("sidebar/spaces/switcher-archived-callout")
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .items_center()
                .fill(t.warning_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.warning_border.alpha(0.3))
                .child(icons::archive(14.0, t.warning))
                .child(
                    text(format!("Active space \"{arch_name}\" was archived."))
                        .font(theme::text_xs(weight::MEDIUM))
                        .color(t.foreground)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    button_with(
                        cx,
                        "Main",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key("sidebar/spaces/switcher-callout-main"),
                    )
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.sidebar.spaces.remote_archived_banner = None;
                        switch_space(s, MAIN_ID, tx);
                        close_switcher(s);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Restore",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key("sidebar/spaces/switcher-callout-restore")
                            .disabled(busy),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        restore_space_rpc(s, restore_id.clone(), true);
                    }),
                ),
        );
    }

    if let Some(ref err) = s.sidebar.spaces.lifecycle_error {
        top_banners = top_banners.child(error_banner(
            t,
            "sidebar/spaces/switcher-error",
            err.clone(),
        ));
    }

    // Scrollable list of spaces
    let mut list = col()
        .key("sidebar/spaces/switcher-list")
        .w_full()
        .min_h(0.0)
        .max_h(320.0)
        .padding(6.0)
        .gap(2.0)
        .scroll(ScrollSpec::default());

    if filtered_active.is_empty() && filtered_archived.is_empty() {
        list = list.child(
            el().key("sidebar/spaces/switcher-empty")
                .w_full()
                .py(28.0)
                .center()
                .child(
                    text("No matching spaces")
                        .font(theme::text_sm(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else {
        for (list_idx, (slot_idx, lens)) in filtered_active.iter().enumerate() {
            let is_highlighted = list_idx == clamped_hi && s.sidebar.spaces.renaming_id.is_none();
            let is_active = lens.id == active.id;
            list = list.child(switcher_active_row(
                s,
                cx,
                lens,
                *slot_idx,
                is_active,
                is_highlighted,
            ));
        }

        if !filtered_archived.is_empty() {
            list = list.child(
                row()
                    .key("sidebar/spaces/switcher-archived-heading")
                    .w_full()
                    .px(8.0)
                    .pt(10.0)
                    .pb(4.0)
                    .items_center()
                    .child(
                        text("Archived")
                            .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary),
                    ),
            );

            for lens in &filtered_archived {
                list = list.child(switcher_archived_row(s, cx, lens, lens.id == active.id));
            }
        }
    }

    // Footer bar
    let new_btn_el = row()
        .key("sidebar/spaces/switcher-new-btn")
        .role("option")
        .label("New space")
        .items_center()
        .gap(6.0)
        .h(30.0)
        .px(10.0)
        .radius(6.0)
        .fill(if new_space_highlighted {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .unselectable()
        .on_press(|s: &mut State, _tx: &mut Tx| {
            open_create_space_editor(s);
        })
        .child(icons::plus(14.0, t.foreground))
        .child(
            text("New space…")
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.foreground),
        );

    let footer = row()
        .key("sidebar/spaces/switcher-footer")
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .justify_between()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(new_btn_el)
        .child(
            text("↑↓ navigate · ↵ switch · right-click options")
                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );

    let body = col()
        .key("sidebar/spaces/switcher-body")
        .w_full()
        .min_h(0.0)
        .child(search_bar)
        .child(top_banners)
        .child(list)
        .child(footer);

    dialog_with(
        cx,
        "sidebar/spaces/switcher-dialog",
        true,
        body,
        DialogProps::default()
            .max_width(448.0)
            .padding(0.0)
            .gap(0.0)
            .show_close_button(false)
            .a11y_label("Switch space")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                close_switcher(s);
            }),
    )
}

fn switcher_active_row(
    s: &State,
    cx: &mut Cx<State>,
    lens: &Lens,
    slot_idx: usize,
    is_active: bool,
    is_highlighted: bool,
) -> El {
    let t = tok(cx);
    let is_main = lens.id == MAIN_ID;
    let is_renaming = s.sidebar.spaces.renaming_id.as_deref() == Some(lens.id.as_str());
    let busy = s.sidebar.spaces.lifecycle_busy;

    if is_renaming {
        let commit_id = lens.id.clone();
        let commit_id_btn = lens.id.clone();
        let rename_field = input_with(
            cx,
            format!("sidebar/spaces/rename-input/{}", lens.id),
            &s.sidebar.spaces.rename_edit,
            InputProps::default()
                .placeholder("Space name")
                .autofocus(true)
                .disabled(busy)
                .max_len(64),
        )
        .h(28.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.sidebar.spaces.rename_edit)
        .on_submit(move |s: &mut State, _tx: &mut Tx| {
            let trimmed = s.sidebar.spaces.rename_edit.text.trim().to_string();
            if !trimmed.is_empty() {
                update_space_inline(s, commit_id.clone(), Some(trimmed), None);
            }
        })
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == Key::Escape {
                s.sidebar.spaces.renaming_id = None;
                s.sidebar.spaces.rename_edit.clear();
                true
            } else {
                false
            }
        });

        return row()
            .key(format!("sidebar/spaces/sw-rename-row/{}", lens.id))
            .w_full()
            .h(40.0)
            .px(8.0)
            .gap(6.0)
            .items_center()
            .radius(radius::SM)
            .fill(t.accent.alpha(0.55))
            .child(space_marker(lens, t, 18.0))
            .child(rename_field)
            .child(
                el().key(format!("sidebar/spaces/rename-save/{}", lens.id))
                    .role("button")
                    .label("Save name")
                    .size(26.0, 26.0)
                    .center()
                    .radius(6.0)
                    .fill(t.primary)
                    .hover_fill(t.primary.alpha(0.9))
                    .focusable(!busy)
                    .press_on_return()
                    .disabled(busy)
                    .cursor(if busy {
                        Cursor::Default
                    } else {
                        Cursor::Pointer
                    })
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let trimmed = s.sidebar.spaces.rename_edit.text.trim().to_string();
                        if !trimmed.is_empty() {
                            update_space_inline(s, commit_id_btn.clone(), Some(trimmed), None);
                        }
                    })
                    .child(icons::check(13.0, t.primary_foreground)),
            )
            .child(
                el().key(format!("sidebar/spaces/rename-cancel/{}", lens.id))
                    .role("button")
                    .label("Cancel rename")
                    .size(26.0, 26.0)
                    .center()
                    .radius(6.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.bg_layer_2)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.sidebar.spaces.renaming_id = None;
                        s.sidebar.spaces.rename_edit.clear();
                    })
                    .child(icons::x(13.0, t.fg_secondary)),
            );
    }

    let bg = if is_highlighted {
        t.accent
    } else if is_active {
        t.accent.alpha(0.45)
    } else {
        Color::TRANSPARENT
    };

    let subtitle = lens_subtitle(s, lens);
    let id_switch = lens.id.clone();
    let id_ctx = lens.id.clone();

    let main_area = row()
        .key(format!("sidebar/spaces/sw-btn/{}", lens.id))
        .role("option")
        .label(lens.name.clone())
        .focus_selected(is_active)
        .checked(is_active)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(10.0)
        .items_center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .unselectable()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            switch_space(s, &id_switch, tx);
            close_switcher(s);
        })
        .child(space_marker(lens, t, 18.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(lens.name.clone())
                        .font(theme::text_sm(if is_active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(t.foreground)
                        .truncate(),
                )
                .child(
                    text(subtitle)
                        .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate(),
                ),
        );

    let main_area = main_area.on_secondary_press(
        move |s: &mut State, pt: PointerPress, _tx: &mut Tx| {
            s.sidebar.spaces.context_menu = Some((id_ctx.clone(), [pt.x, pt.y, 1.0, 1.0]));
        },
    );

    let mut r = row()
        .key(format!("sidebar/spaces/sw-row/{}", lens.id))
        .w_full()
        .h(44.0)
        .min_w(0.0)
        .px(8.0)
        .gap(4.0)
        .items_center()
        .radius(radius::SM)
        .fill(bg)
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .hover_group()
        .child(main_area);

    if !is_main {
        let id_edit = lens.id.clone();
        let id_rename = lens.id.clone();
        let name_rename = lens.name.clone();
        let id_archive = lens.id.clone();
        let id_delete = lens.id.clone();

        let actions = row()
            .items_center()
            .gap(2.0)
            .group_opacity(0.0, 1.0)
            .child(tooltip_with(
                el().key(format!("sidebar/spaces/sw-edit/{}", lens.id))
                    .role("button")
                    .label(format!("Edit {}", lens.name))
                    .size(24.0, 24.0)
                    .center()
                    .radius(5.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.bg_layer_2)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        open_edit_space_editor(s, &id_edit);
                    })
                    .child(icons::sliders_horizontal(13.0, t.fg_secondary)),
                "Edit space",
                TooltipOptions::default().side(Side::Top),
            ))
            .child(tooltip_with(
                el().key(format!("sidebar/spaces/sw-rename/{}", lens.id))
                    .role("button")
                    .label(format!("Rename {}", lens.name))
                    .size(24.0, 24.0)
                    .center()
                    .radius(5.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.bg_layer_2)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.sidebar.spaces.renaming_id = Some(id_rename.clone());
                        s.sidebar.spaces.rename_edit.replace_text(&name_rename);
                    })
                    .child(icons::pencil(13.0, t.fg_secondary)),
                "Rename",
                TooltipOptions::default().side(Side::Top),
            ))
            .child(tooltip_with(
                el().key(format!("sidebar/spaces/sw-archive/{}", lens.id))
                    .role("button")
                    .label(format!("Archive {}", lens.name))
                    .size(24.0, 24.0)
                    .center()
                    .radius(5.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.bg_layer_2)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        open_archive_confirm(s, &id_archive);
                    })
                    .child(icons::archive(13.0, t.fg_secondary)),
                "Archive space",
                TooltipOptions::default().side(Side::Top),
            ))
            .child(tooltip_with(
                el().key(format!("sidebar/spaces/sw-delete/{}", lens.id))
                    .role("button")
                    .label(format!("Delete {}", lens.name))
                    .size(24.0, 24.0)
                    .center()
                    .radius(5.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.danger_bg)
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        open_delete_confirm(s, &id_delete);
                    })
                    .child(icons::trash_2(13.0, t.destructive)),
                "Delete space",
                TooltipOptions::default().side(Side::Top),
            ));

        r = r.child(actions);
    }

    if let Some(kbd) = shortcut_hint(slot_idx) {
        r = r.child(
            el().px(5.0)
                .py(2.0)
                .radius(4.0)
                .fill(t.muted.alpha(0.8))
                .border(1.0, t.border_subtle)
                .a11y_hidden()
                .child(
                    text(kbd)
                        .font(TextStyle::new(10.5, weight::MEDIUM).lh(12.0).family(font::MONO))
                        .color(t.fg_tertiary),
                ),
        );
    }

    if is_active {
        r = r.child(
            el().size(16.0, 16.0)
                .center()
                .a11y_hidden()
                .child(icons::check(14.0, t.fg_accent)),
        );
    } else {
        r = r.child(el().size(16.0, 16.0).a11y_hidden());
    }

    r
}

fn switcher_archived_row(
    s: &State,
    cx: &mut Cx<State>,
    lens: &Lens,
    is_active: bool,
) -> El {
    let t = tok(cx);
    let busy = s.sidebar.spaces.lifecycle_busy;
    let subtitle = lens_subtitle(s, lens);
    let id_switch = lens.id.clone();
    let id_restore = lens.id.clone();
    let id_delete = lens.id.clone();

    row()
        .key(format!("sidebar/spaces/sw-arch-row/{}", lens.id))
        .w_full()
        .h(40.0)
        .min_w(0.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .radius(radius::SM)
        .fill(if is_active {
            t.accent.alpha(0.45)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .child(
            row()
                .key(format!("sidebar/spaces/sw-arch-btn/{}", lens.id))
                .role("button")
                .label(format!("View archived space {}", lens.name))
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .gap(10.0)
                .items_center()
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .dim(0.7)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    switch_space(s, &id_switch, tx);
                    close_switcher(s);
                })
                .child(space_marker(lens, t, 18.0))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(lens.name.clone())
                                .font(theme::text_sm(weight::NORMAL))
                                .color(t.fg_secondary)
                                .truncate(),
                        )
                        .child(
                            text(subtitle)
                                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .truncate(),
                        ),
                ),
        )
        .child(
            button_with(
                cx,
                vec![
                    icons::rotate_ccw(12.0, t.foreground),
                    text("Restore")
                        .font(theme::text_xs(weight::MEDIUM))
                        .color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("sidebar/spaces/sw-arch-restore/{}", lens.id))
                    .has_svg(true)
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                restore_space_rpc(s, id_restore.clone(), true);
            }),
        )
        .child(tooltip_with(
            el().key(format!("sidebar/spaces/sw-arch-delete/{}", lens.id))
                .role("button")
                .label(format!("Delete {}", lens.name))
                .size(24.0, 24.0)
                .center()
                .radius(5.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.danger_bg)
                .focusable(!busy)
                .press_on_return()
                .disabled(busy)
                .cursor(if busy {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    open_delete_confirm(s, &id_delete);
                })
                .child(icons::trash_2(13.0, t.destructive)),
            "Delete permanently",
            TooltipOptions::default().side(Side::Top),
        ))
}

// ---------------------------------------------------------------------------
// Right-click context menu inside `WorkspaceSwitcherDialog`
// ---------------------------------------------------------------------------

fn on_context_menu_color(s: &mut State, picked: Option<ProjectColorKey>, _tx: &mut Tx) {
    let Some((space_id, _)) = s.sidebar.spaces.context_menu.clone() else {
        return;
    };
    let color_str = picked
        .map(|k| k.as_str().to_string())
        .unwrap_or_default();
    update_space_inline(s, space_id, None, Some(color_str));
}

fn switcher_context_menu_portal(s: &State, cx: &mut Cx<State>) -> El {
    let Some((ref space_id, rect)) = s.sidebar.spaces.context_menu else {
        return popover_portal(
            cx,
            "sidebar/spaces/sw-ctx",
            false,
            el(),
            PopoverProps::default(),
        );
    };
    let Some(lens) = ordered_lenses(s).into_iter().find(|l| l.id == *space_id) else {
        return popover_portal(
            cx,
            "sidebar/spaces/sw-ctx",
            false,
            el(),
            PopoverProps::default(),
        );
    };

    let t = tok(cx);
    let is_main = lens.id == MAIN_ID;
    let busy = s.sidebar.spaces.lifecycle_busy;
    let id_edit = lens.id.clone();
    let id_rename = lens.id.clone();
    let name_rename = lens.name.clone();
    let id_archive = lens.id.clone();
    let id_delete = lens.id.clone();

    let color_block = col()
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(4.0)
        .child(
            text("Colour")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        )
        .child(project_color_picker(
            cx,
            "sidebar/spaces/sw-ctx-colors",
            lens.color.as_deref(),
            true,
            ProjectColorPickerSize::Sm,
            busy,
            on_context_menu_color,
        ));

    let mut content = col()
        .key("sidebar/spaces/sw-ctx-body")
        .w_full()
        .gap(2.0);

    if !is_main {
        content = content.child(
            ctx_menu_item(
                t,
                "sidebar/spaces/sw-ctx-edit",
                icons::sliders_horizontal(14.0, t.fg_secondary),
                "Edit space…",
                false,
                false,
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                open_edit_space_editor(s, &id_edit);
            }),
        );
    }

    let mut rename_item = ctx_menu_item(
        t,
        "sidebar/spaces/sw-ctx-rename",
        icons::pencil(14.0, t.fg_secondary),
        "Rename",
        false,
        is_main,
    );
    if !is_main {
        rename_item = rename_item.on_press(move |s: &mut State, _tx: &mut Tx| {
            s.sidebar.spaces.context_menu = None;
            s.sidebar.spaces.renaming_id = Some(id_rename.clone());
            s.sidebar.spaces.rename_edit.replace_text(&name_rename);
        });
    }
    content = content
        .child(rename_item)
        .child(el().w_full().h(1.0).my(2.0).fill(t.border_subtle).a11y_hidden())
        .child(color_block)
        .child(el().w_full().h(1.0).my(2.0).fill(t.border_subtle).a11y_hidden());

    if !is_main && !lens.archived {
        content = content.child(
            ctx_menu_item(
                t,
                "sidebar/spaces/sw-ctx-archive",
                icons::archive(14.0, t.fg_secondary),
                "Archive…",
                false,
                false,
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                open_archive_confirm(s, &id_archive);
            }),
        );
    }

    let mut delete_item = ctx_menu_item(
        t,
        "sidebar/spaces/sw-ctx-delete",
        icons::trash_2(14.0, t.destructive),
        "Delete…",
        true,
        is_main,
    );
    if !is_main {
        delete_item = delete_item.on_press(move |s: &mut State, _tx: &mut Tx| {
            open_delete_confirm(s, &id_delete);
        });
    }
    content = content.child(delete_item);

    popover_portal(
        cx,
        "sidebar/spaces/sw-ctx",
        true,
        content,
        PopoverProps::default()
            .anchor(PopoverAnchor::Rect(rect))
            .side(Side::Right)
            .align(Align::Start)
            .side_offset(4.0)
            .width(Some(212.0))
            .padding(4.0)
            .radius(12.0)
            .a11y_label(format!("{} options", lens.name))
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.spaces.context_menu = None;
            }),
    )
}

fn ctx_menu_item(
    t: &Tok,
    key: &'static str,
    icon: El,
    label: &'static str,
    destructive: bool,
    disabled: bool,
) -> El {
    let ink = if destructive {
        t.destructive
    } else {
        t.popover_foreground
    };
    let hover = if destructive { t.danger_bg } else { t.accent };

    let mut r = row()
        .key(key)
        .role("menuitem")
        .label(label)
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .items_center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .unselectable()
        .child(el().size(14.0, 14.0).center().a11y_hidden().child(icon))
        .child(
            text(label)
                .font(theme::text_px(13.0, 18.0, weight::NORMAL))
                .color(ink),
        );

    if disabled {
        r = r.disabled(true).dim(0.45);
    } else {
        r = r
            .hover_fill(hover)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer);
    }
    r
}

// ---------------------------------------------------------------------------
// `SpaceEditorDialog` (Create & Edit modes + `SpaceIconPicker` + `ProjectMultiSelect` + `SpaceEnvironmentsSection`)
// ---------------------------------------------------------------------------

fn on_editor_color_change(s: &mut State, picked: Option<ProjectColorKey>, _tx: &mut Tx) {
    s.sidebar.spaces.editor_color = picked;
}

fn editor_modal(s: &State, cx: &mut Cx<State>) -> El {
    if !s.sidebar.spaces.editor_open {
        return dialog_with(
            cx,
            "sidebar/spaces/editor-dialog",
            false,
            el(),
            DialogProps::default(),
        );
    }

    let t = tok(cx);
    let (_, win_h) = cx.window_size();
    let is_edit = s.sidebar.spaces.editor_id.is_some();
    let edit_id = s.sidebar.spaces.editor_id.clone();
    let editing_lens = edit_id
        .as_deref()
        .and_then(|id| s.pickers.lenses.iter().find(|l| l.id == id));
    let editing_name = editing_lens
        .map(|l| l.name.as_str())
        .unwrap_or("this space");
    let editing_archived = editing_lens.is_some_and(|l| l.archived);
    let busy = s.sidebar.spaces.editor_busy;
    let name_trimmed = s.sidebar.spaces.editor_name.text.trim();
    let color_str = s.sidebar.spaces.editor_color.map(ProjectColorKey::as_str);
    let icon_val = s.sidebar.spaces.editor_icon.as_deref();

    let title_str = if is_edit { "Edit space" } else { "New space" };
    let desc_str = if is_edit {
        format!("Choose which projects and default environments belong to {editing_name}.")
    } else {
        "Group related projects into a focused sidebar lens.".to_string()
    };

    let header = dialog_header(vec![
        dialog_title(cx, Some("sidebar/spaces/editor-title"), title_str),
        dialog_description(cx, Some("sidebar/spaces/editor-desc"), desc_str),
    ]);

    // 1. Name field
    let name_section = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Name")
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(
            input_with(
                cx,
                "sidebar/spaces/editor-name",
                &s.sidebar.spaces.editor_name,
                InputProps::default()
                    .placeholder("e.g. Work, Personal, Infra")
                    .autofocus(true)
                    .disabled(busy)
                    .max_len(64)
                    .a11y_label("Space name"),
            )
            .on_edit(|s: &mut State| &mut s.sidebar.spaces.editor_name)
            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                if s.sidebar.spaces.editor_error.is_some() {
                    s.sidebar.spaces.editor_error = None;
                }
            })
            .on_submit(|s: &mut State, tx: &mut Tx| {
                submit_space_editor(s, tx);
            }),
        );

    // 2. Mineral colour picker
    let color_section = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Colour")
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(project_color_picker(
            cx,
            "sidebar/spaces/editor-colors",
            color_str,
            true,
            ProjectColorPickerSize::Md,
            busy,
            on_editor_color_change,
        ));

    // 3. Space icon picker (None "×" + 24 allow-listed Lucide icons, 8 columns)
    let icon_section = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Icon")
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(space_icon_picker(cx, icon_val, color_str, busy));

    // 4. Project multi-select checkboxes
    let projects_section = project_multi_select(s, cx, edit_id.as_deref(), busy);

    // Scrollable body (`max-h-[85vh]` minus header & footer, preventing dialog overflow)
    let form_max_h = ((win_h * 0.85) - 130.0).clamp(260.0, 640.0);
    let mut form = col()
        .key("sidebar/spaces/editor-form")
        .w_full()
        .min_h(0.0)
        .max_h(form_max_h)
        .gap(12.0)
        .scroll(ScrollSpec::default())
        .child(name_section)
        .child(color_section)
        .child(icon_section)
        .child(projects_section);

    // 5. Environments section (Edit mode only, matching `SpaceEditorDialog.tsx:131-135`)
    if let Some(ref id) = edit_id {
        form = form.child(space_environments_section(s, cx, id, busy));
    }

    // 6. Optional shortcut slot hint (create mode only)
    if !is_edit {
        let next_slot = active_lenses(s).len();
        if let Some(kbd) = shortcut_hint(next_slot) {
            form = form.child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::info(13.0, t.fg_tertiary))
                    .child(
                        text(format!("Quick-switch shortcut: {kbd}"))
                            .font(theme::text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        }
    }

    if let Some(ref err) = s.sidebar.spaces.editor_error {
        form = form.child(error_banner(
            t,
            "sidebar/spaces/editor-error",
            err.clone(),
        ));
    }

    // Footer: edit mode has left-aligned Archive / Delete actions + right-aligned Cancel / Save
    let mut left_actions = row().items_center().gap(6.0);
    if let Some(ref id) = edit_id {
        if !editing_archived {
            let id_arch = id.clone();
            left_actions = left_actions.child(
                button_with(
                    cx,
                    vec![
                        icons::archive(14.0, t.foreground),
                        text("Archive…")
                            .font(theme::text_xs(weight::MEDIUM))
                            .color(t.foreground),
                    ],
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key("sidebar/spaces/editor-archive-btn")
                        .has_svg(true)
                        .disabled(busy),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    open_archive_confirm(s, &id_arch);
                }),
            );
        }
        let id_del = id.clone();
        left_actions = left_actions.child(
            button_with(
                cx,
                vec![
                    icons::trash_2(14.0, t.danger),
                    text("Delete…")
                        .font(theme::text_xs(weight::MEDIUM))
                        .color(t.danger),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key("sidebar/spaces/editor-delete-btn")
                    .has_svg(true)
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                open_delete_confirm(s, &id_del);
            }),
        );
    }

    let submit_label = if busy {
        if is_edit { "Saving…" } else { "Creating…" }
    } else if is_edit {
        "Save"
    } else {
        "Create space"
    };
    let submit_disabled = busy || name_trimmed.is_empty();

    let right_actions = row()
        .items_center()
        .gap(8.0)
        .child(
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key("sidebar/spaces/editor-cancel-btn")
                    .disabled(busy),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                close_space_editor(s);
            }),
        )
        .child(
            button_with(
                cx,
                submit_label,
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key("sidebar/spaces/editor-submit-btn")
                    .default_button(true)
                    .disabled(submit_disabled),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                submit_space_editor(s, tx);
            }),
        );

    let footer = row()
        .key("sidebar/spaces/editor-footer")
        .w_full()
        .mt(4.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(left_actions)
        .child(right_actions);

    let content = col()
        .key("sidebar/spaces/editor-body")
        .w_full()
        .gap(14.0)
        .child(header)
        .child(form)
        .child(footer);

    dialog_with(
        cx,
        "sidebar/spaces/editor-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(if is_edit { 448.0 } else { 408.0 })
            .title_key("sidebar/spaces/editor-title")
            .description_key("sidebar/spaces/editor-desc")
            .close_on_outside_click(!busy)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                close_space_editor(s);
            }),
    )
}

/// Allow-listed Lucide icon picker with an explicit `"×"` (No icon) slot (`SpaceIconPicker.tsx`).
fn space_icon_picker(
    cx: &mut Cx<State>,
    value: Option<&str>,
    _color: Option<&str>,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let r_md = (t.radius - 2.0).max(4.0);

    let mut grid = el()
        .key("sidebar/spaces/editor-icons")
        .role("radiogroup")
        .label("Icon")
        .focus_group()
        .equal_columns(8)
        .gap(4.0)
        .w_fit();

    // First cell: "×" (No icon — uses mineral colour dot instead)
    let none_selected = value.is_none();
    let mut none_btn = el()
        .key("sidebar/spaces/editor-icons/none")
        .role("radio")
        .label("No icon")
        .checked(none_selected)
        .help("Default icon")
        .size(28.0, 28.0)
        .center()
        .radius(r_md)
        .fill(if none_selected {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if none_selected {
                t.border
            } else {
                Color::TRANSPARENT
            },
        )
        .focusable(!disabled)
        .focus_ring(2.0, 0.0, t.ring)
        .press_on_return()
        .child(
            text("×")
                .font(TextStyle::new(11.0, weight::MEDIUM).lh(11.0))
                .color(if none_selected {
                    t.foreground
                } else {
                    t.fg_tertiary
                }),
        );

    if disabled {
        none_btn = none_btn.disabled(true).dim(0.5);
    } else {
        none_btn = none_btn
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent)
            .press_fill(t.bg_layer_3)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.spaces.editor_icon = None;
            });
    }
    grid = grid.child(none_btn);

    for name in PROJECT_ICON_NAMES {
        let selected = value == Some(name);
        let glyph_color = if selected {
            t.foreground
        } else {
            t.fg_secondary
        };
        let mut btn = el()
            .key(format!("sidebar/spaces/editor-icons/{name}"))
            .role("radio")
            .label(name)
            .checked(selected)
            .help(name)
            .size(28.0, 28.0)
            .center()
            .radius(r_md)
            .fill(if selected {
                t.accent
            } else {
                Color::TRANSPARENT
            })
            .border(1.0, if selected { t.border } else { Color::TRANSPARENT })
            .focusable(!disabled)
            .focus_ring(2.0, 0.0, t.ring)
            .press_on_return()
            .child(render_project_glyph(Some(name), 14.0, glyph_color));

        if disabled {
            btn = btn.disabled(true).dim(0.5);
        } else {
            btn = btn
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent)
                .press_fill(t.bg_layer_3)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.sidebar.spaces.editor_icon = Some(name.to_string());
                });
        }
        grid = grid.child(btn);
    }

    grid
}

/// Project multi-select checklist with search filter and `"also in …"` badges (`ProjectMultiSelect.tsx`).
fn project_multi_select(
    s: &State,
    cx: &mut Cx<State>,
    editing_space_id: Option<&str>,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let lenses = ordered_lenses(s);
    // Include both known active projects and any currently attached project labels.
    let mut project_set: BTreeSet<String> = s.pickers.known_projects().into_iter().collect();
    for p in &s.sidebar.spaces.editor_projects {
        project_set.insert(p.clone());
    }
    let all_projects: Vec<String> = project_set.into_iter().collect();
    let selected_count = s.sidebar.spaces.editor_projects.len();
    let filter_lower = s
        .sidebar
        .spaces
        .editor_project_filter
        .text
        .trim()
        .to_ascii_lowercase();

    let mut header_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            text("Projects")
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        );

    if selected_count > 0 {
        header_row = header_row.child(
            text(format!("{selected_count} selected"))
                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    let mut section = col().w_full().gap(6.0).child(header_row);

    if editing_space_id.is_some() {
        section = section.child(
            text("Checked projects belong to this space. Uncheck to remove one.")
                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }

    if all_projects.is_empty() {
        return section.child(
            el().key("sidebar/spaces/editor-projects-empty")
                .w_full()
                .padding(12.0)
                .radius(radius::MD)
                .border(1.0, t.border)
                .border_dash(4.0, 3.0)
                .center()
                .child(
                    text("No projects yet. You can add projects to this space at any time.")
                        .font(theme::text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    }

    if all_projects.len() > 5 {
        section = section.child(
            input_with(
                cx,
                "sidebar/spaces/editor-projects-filter",
                &s.sidebar.spaces.editor_project_filter,
                InputProps::default()
                    .placeholder("Filter projects…")
                    .disabled(disabled)
                    .a11y_label("Filter projects"),
            )
            .h(30.0)
            .on_edit(|s: &mut State| &mut s.sidebar.spaces.editor_project_filter),
        );
    }

    let visible: Vec<&String> = all_projects
        .iter()
        .filter(|name| {
            filter_lower.is_empty() || name.to_ascii_lowercase().contains(&filter_lower)
        })
        .collect();

    let mut checklist = col()
        .key("sidebar/spaces/editor-projects-list")
        .w_full()
        .min_h(0.0)
        .max_h(168.0)
        .padding(4.0)
        .gap(2.0)
        .radius(radius::MD)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.5))
        .scroll(ScrollSpec::default());

    if visible.is_empty() {
        checklist = checklist.child(
            el().w_full().py(12.0).center().child(
                text("No matching projects")
                    .font(theme::text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
        );
    } else {
        for proj in visible {
            let checked = s.sidebar.spaces.editor_projects.contains(proj);
            let style = s.pickers.project_styles.get(proj);
            let p_icon = style.and_then(|st| st.icon.as_deref());
            let p_color = color_for(style.and_then(|st| st.color.as_deref()), t);
            let others = other_spaces_for_project(&lenses, editing_space_id, proj);
            let proj_toggle = proj.clone();

            let checkbox = if checked {
                el().size(15.0, 15.0)
                    .center()
                    .radius(4.0)
                    .fill(t.primary)
                    .a11y_hidden()
                    .child(icons::check(11.0, t.primary_foreground))
            } else {
                el().size(15.0, 15.0)
                    .radius(4.0)
                    .border(1.5, t.border_strong)
                    .fill(Color::TRANSPARENT)
                    .a11y_hidden()
            };

            let mut item = row()
                .key(format!("sidebar/spaces/editor-proj/{proj}"))
                .role("checkbox")
                .label(proj.clone())
                .checked(checked)
                .w_full()
                .h(30.0)
                .min_w(0.0)
                .px(8.0)
                .gap(8.0)
                .items_center()
                .radius(6.0)
                .fill(if checked {
                    t.accent.alpha(0.45)
                } else {
                    Color::TRANSPARENT
                })
                .focusable(!disabled)
                .press_on_return()
                .unselectable()
                .child(checkbox)
                .child(
                    el().size(14.0, 14.0)
                        .center()
                        .a11y_hidden()
                        .child(render_project_glyph(p_icon, 14.0, p_color)),
                )
                .child(
                    text(proj.clone())
                        .font(theme::text_px(
                            13.0,
                            18.0,
                            if checked {
                                weight::MEDIUM
                            } else {
                                weight::NORMAL
                            },
                        ))
                        .color(t.foreground)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                );

            if !others.is_empty() {
                let badge_label = if others.len() == 1 {
                    format!("also in {}", others[0])
                } else {
                    format!("also in {} +{}", others[0], others.len() - 1)
                };
                item = item.child(
                    el().px(6.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(t.muted.alpha(0.75))
                        .child(
                            text(badge_label)
                                .font(theme::text_px(10.5, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .max_w(120.0)
                                .truncate(),
                        ),
                );
            }

            if disabled {
                item = item.disabled(true).dim(0.5);
            } else {
                item = item
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        toggle_editor_project(s, proj_toggle.clone());
                    });
            }

            checklist = checklist.child(item);
        }
    }

    section.child(checklist)
}

/// Environments section inside `SpaceEditorDialog` (`SpaceEnvironmentsSection.tsx`).
///
/// Lists `get_workspace_environments`, toggles `on` / `available` via `set_workspace_environments`,
/// removes attached environments, and lets the user attach an environment by slug.
fn space_environments_section(
    s: &State,
    cx: &mut Cx<State>,
    space_id: &str,
    parent_busy: bool,
) -> El {
    let t = tok(cx);
    let busy = parent_busy || s.sidebar.spaces.editor_env_busy;
    let entries = &s.sidebar.spaces.editor_envs;
    let new_mode_is_avail = s.sidebar.spaces.editor_env_mode == "available";
    let add_disabled = busy || s.sidebar.spaces.editor_env_input.text.trim().is_empty();

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            text("Environments")
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(
            text("Defaults for new chats in this space")
                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );

    let mut section = col()
        .key("sidebar/spaces/editor-envs")
        .w_full()
        .gap(8.0)
        .child(header);

    if entries.is_empty() {
        let empty_msg = if s.sidebar.spaces.editor_envs_loading {
            "Loading environments…"
        } else {
            "No default environments attached."
        };
        section = section.child(
            el().key("sidebar/spaces/editor-envs-empty")
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(radius::MD)
                .border(1.0, t.border)
                .border_dash(4.0, 3.0)
                .child(
                    text(empty_msg)
                        .font(theme::text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else {
        let mut list = col()
            .key("sidebar/spaces/editor-envs-list")
            .w_full()
            .padding(4.0)
            .gap(4.0)
            .radius(radius::MD)
            .border(1.0, t.border)
            .fill(t.background.alpha(0.5));

        for entry in entries {
            let is_avail = entry.mode == "available";
            let env_on = entry.env.clone();
            let env_avail = entry.env.clone();
            let env_rm = entry.env.clone();
            let sid_on = space_id.to_string();
            let sid_avail = space_id.to_string();
            let sid_rm = space_id.to_string();

            let mut on_btn = el()
                .key(format!("sidebar/spaces/env-on/{}", entry.env))
                .role("button")
                .label(format!("Set {} to On", entry.env))
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(if !is_avail {
                    t.background
                } else {
                    Color::TRANSPARENT
                })
                .focusable(!busy)
                .press_on_return()
                .unselectable()
                .child(
                    text("On")
                        .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if !is_avail {
                            t.foreground
                        } else {
                            t.fg_tertiary
                        }),
                );

            let mut avail_btn = el()
                .key(format!("sidebar/spaces/env-avail/{}", entry.env))
                .role("button")
                .label(format!("Set {} to Available", entry.env))
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(if is_avail {
                    t.background
                } else {
                    Color::TRANSPARENT
                })
                .focusable(!busy)
                .press_on_return()
                .unselectable()
                .child(
                    text("Available")
                        .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if is_avail {
                            t.foreground
                        } else {
                            t.fg_tertiary
                        }),
                );

            let mut rm_btn = el()
                .key(format!("sidebar/spaces/env-rm/{}", entry.env))
                .role("button")
                .label(format!("Remove environment {}", entry.env))
                .size(22.0, 22.0)
                .center()
                .radius(4.0)
                .fill(Color::TRANSPARENT)
                .focusable(!busy)
                .press_on_return()
                .child(icons::x(14.0, t.fg_tertiary));

            if busy {
                on_btn = on_btn.disabled(true).dim(0.5);
                avail_btn = avail_btn.disabled(true).dim(0.5);
                rm_btn = rm_btn.disabled(true).dim(0.5);
            } else {
                on_btn = on_btn
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        apply_editor_env(
                            s,
                            sid_on.clone(),
                            env_on.clone(),
                            true,
                            Some("on".to_string()),
                        );
                    });
                avail_btn = avail_btn
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        apply_editor_env(
                            s,
                            sid_avail.clone(),
                            env_avail.clone(),
                            true,
                            Some("available".to_string()),
                        );
                    });
                rm_btn = rm_btn
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        apply_editor_env(s, sid_rm.clone(), env_rm.clone(), false, None);
                    });
            }

            let mode_group = row()
                .role("group")
                .label(format!("Mode for {}", entry.env))
                .items_center()
                .padding(2.0)
                .radius(6.0)
                .fill(t.muted)
                .border(1.0, t.border)
                .child(on_btn)
                .child(avail_btn);

            let env_row = row()
                .key(format!("sidebar/spaces/env-row/{}", entry.env))
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(4.0)
                .gap(8.0)
                .items_center()
                .radius(6.0)
                .child(
                    text(entry.env.clone())
                        .font(TextStyle::new(12.0, weight::NORMAL).lh(16.0).family(font::MONO))
                        .color(t.foreground)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(mode_group)
                .child(rm_btn);

            list = list.child(env_row);
        }

        section = section.child(list);
    }

    // Add environment row: input + mode toggle + "+ Add" button
    let env_input = input_with(
        cx,
        "sidebar/spaces/editor-env-input",
        &s.sidebar.spaces.editor_env_input,
        InputProps::default()
            .placeholder("Add environment name…")
            .disabled(busy)
            .max_len(48)
            .a11y_label("Add environment"),
    )
    .h(28.0)
    .grow(1.0)
    .min_w(0.0)
    .on_edit(|s: &mut State| &mut s.sidebar.spaces.editor_env_input)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        if s.sidebar.spaces.editor_env_error.is_some() {
            s.sidebar.spaces.editor_env_error = None;
        }
    })
    .on_submit(|s: &mut State, _tx: &mut Tx| {
        add_editor_env(s);
    });

    let mut mode_cycle = row()
        .key("sidebar/spaces/editor-env-mode")
        .role("button")
        .label("Environment default mode")
        .h(28.0)
        .px(8.0)
        .gap(4.0)
        .items_center()
        .radius(6.0)
        .fill(t.background)
        .border(1.0, t.border)
        .focusable(!busy)
        .press_on_return()
        .unselectable()
        .child(
            text(if new_mode_is_avail { "Available" } else { "On" })
                .font(theme::text_xs(weight::NORMAL))
                .color(t.foreground),
        )
        .child(icons::chevron_down(12.0, t.fg_tertiary));

    if busy {
        mode_cycle = mode_cycle.disabled(true).dim(0.5);
    } else {
        mode_cycle = mode_cycle
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                if s.sidebar.spaces.editor_env_mode == "available" {
                    s.sidebar.spaces.editor_env_mode = "on".to_string();
                } else {
                    s.sidebar.spaces.editor_env_mode = "available".to_string();
                }
            });
    }

    let add_btn = button_with(
        cx,
        vec![
            icons::plus(12.0, t.foreground),
            text("Add")
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.foreground),
        ],
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key("sidebar/spaces/editor-env-add")
            .has_svg(true)
            .disabled(add_disabled),
    )
    .h(28.0)
    .on_press(|s: &mut State, _tx: &mut Tx| {
        add_editor_env(s);
    });

    section = section.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .child(env_input)
            .child(mode_cycle)
            .child(add_btn),
    );

    if let Some(ref err) = s.sidebar.spaces.editor_env_error {
        section = section.child(
            text(err.clone())
                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                .color(t.danger)
                .wrap(),
        );
    }

    section
}

// ---------------------------------------------------------------------------
// `ArchiveSpaceDialog` confirmation (sole-projects default ON, sole-environments default OFF)
// ---------------------------------------------------------------------------

fn archive_confirm_modal(s: &State, cx: &mut Cx<State>) -> El {
    let Some(ref target_id) = s.sidebar.spaces.archive_confirm_id else {
        return dialog_with(
            cx,
            "sidebar/spaces/archive-dialog",
            false,
            el(),
            DialogProps::default(),
        );
    };

    let t = tok(cx);
    let busy = s.sidebar.spaces.lifecycle_busy;
    let space_name = s
        .pickers
        .lenses
        .iter()
        .find(|l| l.id == *target_id)
        .map(|l| l.name.clone())
        .unwrap_or_else(|| "Space".to_string());
    let sole_projects = sole_projects_of_space(s, target_id);
    let sole_envs = &s.sidebar.spaces.archive_sole_envs;

    let header = dialog_header(vec![
        dialog_title(
            cx,
            Some("sidebar/spaces/archive-title"),
            format!("Archive “{space_name}”?"),
        ),
        dialog_description(
            cx,
            Some("sidebar/spaces/archive-desc"),
            format!(
                "Archive “{space_name}”? The space leaves ⌘1–9 and moves to Archived. Nothing is deleted and nothing stops running."
            ),
        ),
    ]);

    let mut content = col()
        .key("sidebar/spaces/archive-body")
        .w_full()
        .gap(14.0)
        .child(header);

    if !sole_projects.is_empty() {
        let mut list = col()
            .key("sidebar/spaces/archive-sole-list")
            .w_full()
            .min_h(0.0)
            .max_h(160.0)
            .padding(4.0)
            .gap(2.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1.alpha(0.5))
            .scroll(ScrollSpec::default());

        for proj in &sole_projects {
            let checked = s.sidebar.spaces.archive_sole_checked.contains(proj);
            let proj_toggle = proj.clone();
            let style = s.pickers.project_styles.get(proj);
            let p_icon = style.and_then(|st| st.icon.as_deref());
            let p_color = color_for(style.and_then(|st| st.color.as_deref()), t);

            let checkbox = if checked {
                el().size(15.0, 15.0)
                    .center()
                    .radius(4.0)
                    .fill(t.primary)
                    .a11y_hidden()
                    .child(icons::check(11.0, t.primary_foreground))
            } else {
                el().size(15.0, 15.0)
                    .radius(4.0)
                    .border(1.5, t.border_strong)
                    .fill(Color::TRANSPARENT)
                    .a11y_hidden()
            };

            let mut item = row()
                .key(format!("sidebar/spaces/archive-sole/{proj}"))
                .role("checkbox")
                .label(proj.clone())
                .checked(checked)
                .w_full()
                .h(28.0)
                .min_w(0.0)
                .px(8.0)
                .gap(8.0)
                .items_center()
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .focusable(!busy)
                .press_on_return()
                .unselectable()
                .child(checkbox)
                .child(
                    el().size(14.0, 14.0)
                        .center()
                        .a11y_hidden()
                        .child(render_project_glyph(p_icon, 14.0, p_color)),
                )
                .child(
                    text(proj.clone())
                        .font(theme::text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.foreground)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                );

            if busy {
                item = item.disabled(true).dim(0.5);
            } else {
                item = item
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        if !s.sidebar.spaces.archive_sole_checked.remove(&proj_toggle) {
                            s.sidebar
                                .spaces
                                .archive_sole_checked
                                .insert(proj_toggle.clone());
                        }
                    });
            }
            list = list.child(item);
        }

        content = content.child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text(format!("Also archive projects used only by {space_name}:"))
                        .font(theme::text_xs(weight::MEDIUM))
                        .color(t.fg_secondary)
                        .wrap(),
                )
                .child(list),
        );
    }

    if !sole_envs.is_empty() {
        let mut env_list = col()
            .key("sidebar/spaces/archive-sole-envs-list")
            .w_full()
            .min_h(0.0)
            .max_h(140.0)
            .padding(4.0)
            .gap(2.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1.alpha(0.5))
            .scroll(ScrollSpec::default());

        for env in sole_envs {
            let checked = s
                .sidebar
                .spaces
                .archive_sole_envs_checked
                .contains(&env.name);
            let env_toggle = env.name.clone();

            let checkbox = if checked {
                el().size(15.0, 15.0)
                    .center()
                    .radius(4.0)
                    .fill(t.primary)
                    .a11y_hidden()
                    .child(icons::check(11.0, t.primary_foreground))
            } else {
                el().size(15.0, 15.0)
                    .radius(4.0)
                    .border(1.5, t.border_strong)
                    .fill(Color::TRANSPARENT)
                    .a11y_hidden()
            };

            let mut item = row()
                .key(format!("sidebar/spaces/archive-env/{}", env.name))
                .role("checkbox")
                .label(env.title.clone())
                .checked(checked)
                .w_full()
                .h(28.0)
                .min_w(0.0)
                .px(8.0)
                .gap(8.0)
                .items_center()
                .radius(6.0)
                .fill(Color::TRANSPARENT)
                .focusable(!busy)
                .press_on_return()
                .unselectable()
                .child(checkbox)
                .child(
                    text(env.title.clone())
                        .font(theme::text_xs(weight::NORMAL))
                        .color(t.foreground)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                );

            if env.active_sessions > 0 {
                item = item.child(
                    text(format!("pauses {} active", env.active_sessions))
                        .font(theme::text_px(10.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }

            if busy {
                item = item.disabled(true).dim(0.5);
            } else {
                item = item
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.accent)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        if !s
                            .sidebar
                            .spaces
                            .archive_sole_envs_checked
                            .remove(&env_toggle)
                        {
                            s.sidebar
                                .spaces
                                .archive_sole_envs_checked
                                .insert(env_toggle.clone());
                        }
                    });
            }

            env_list = env_list.child(item);
        }

        content = content.child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text(format!(
                        "Also archive environments used only by {space_name}:"
                    ))
                    .font(theme::text_xs(weight::MEDIUM))
                    .color(t.fg_secondary)
                    .wrap(),
                )
                .child(env_list),
        );
    }

    if let Some(ref err) = s.sidebar.spaces.lifecycle_error {
        content = content.child(error_banner(
            t,
            "sidebar/spaces/archive-error",
            err.clone(),
        ));
    }

    let footer = row()
        .key("sidebar/spaces/archive-footer")
        .w_full()
        .mt(4.0)
        .items_center()
        .justify_end()
        .gap(8.0)
        .child(
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key("sidebar/spaces/archive-cancel")
                    .disabled(busy),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.spaces.archive_confirm_id = None;
                s.sidebar.spaces.archive_sole_envs.clear();
                s.sidebar.spaces.archive_sole_envs_checked.clear();
                s.sidebar.spaces.lifecycle_error = None;
            }),
        )
        .child(
            button_with(
                cx,
                if busy { "Archiving…" } else { "Archive" },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key("sidebar/spaces/archive-confirm")
                    .default_button(true)
                    .disabled(busy),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                confirm_archive_space(s);
            }),
        );

    content = content.child(footer);

    dialog_with(
        cx,
        "sidebar/spaces/archive-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(400.0)
            .title_key("sidebar/spaces/archive-title")
            .description_key("sidebar/spaces/archive-desc")
            .close_on_outside_click(!busy)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if !s.sidebar.spaces.lifecycle_busy {
                    s.sidebar.spaces.archive_confirm_id = None;
                    s.sidebar.spaces.archive_sole_envs.clear();
                    s.sidebar.spaces.archive_sole_envs_checked.clear();
                    s.sidebar.spaces.lifecycle_error = None;
                }
            }),
    )
}

// ---------------------------------------------------------------------------
// `DeleteSpaceDialog` confirmation
// ---------------------------------------------------------------------------

fn delete_confirm_modal(s: &State, cx: &mut Cx<State>) -> El {
    let Some(ref target_id) = s.sidebar.spaces.delete_confirm_id else {
        return dialog_with(
            cx,
            "sidebar/spaces/delete-dialog",
            false,
            el(),
            DialogProps::default(),
        );
    };

    let t = tok(cx);
    let busy = s.sidebar.spaces.lifecycle_busy;
    let space_name = s
        .pickers
        .lenses
        .iter()
        .find(|l| l.id == *target_id)
        .map(|l| l.name.clone())
        .unwrap_or_else(|| "Space".to_string());

    let header = dialog_header(vec![
        dialog_title(
            cx,
            Some("sidebar/spaces/delete-title"),
            format!("Delete \"{space_name}\"?"),
        ),
        dialog_description(
            cx,
            Some("sidebar/spaces/delete-desc"),
            "This permanently removes the space. Your projects and conversations are kept and remain accessible in Main.",
        ),
    ]);

    let mut content = col()
        .key("sidebar/spaces/delete-body")
        .w_full()
        .gap(14.0)
        .child(header);

    if let Some(ref err) = s.sidebar.spaces.lifecycle_error {
        content = content.child(error_banner(
            t,
            "sidebar/spaces/delete-error",
            err.clone(),
        ));
    }

    let footer = row()
        .key("sidebar/spaces/delete-footer")
        .w_full()
        .mt(4.0)
        .items_center()
        .justify_end()
        .gap(8.0)
        .child(
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key("sidebar/spaces/delete-cancel")
                    .disabled(busy),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.spaces.delete_confirm_id = None;
                s.sidebar.spaces.lifecycle_error = None;
            }),
        )
        .child(
            button_with(
                cx,
                if busy { "Deleting…" } else { "Delete space" },
                ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                    .key("sidebar/spaces/delete-confirm")
                    .default_button(true)
                    .disabled(busy),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                confirm_delete_space(s);
            }),
        );

    content = content.child(footer);

    dialog_with(
        cx,
        "sidebar/spaces/delete-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(384.0)
            .title_key("sidebar/spaces/delete-title")
            .description_key("sidebar/spaces/delete-desc")
            .close_on_outside_click(!busy)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if !s.sidebar.spaces.lifecycle_busy {
                    s.sidebar.spaces.delete_confirm_id = None;
                    s.sidebar.spaces.lifecycle_error = None;
                }
            }),
    )
}

// ---------------------------------------------------------------------------
// Shared alert helper
// ---------------------------------------------------------------------------

fn error_banner(t: &Tok, key: &'static str, message: String) -> El {
    row()
        .key(key)
        .role("alert")
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .radius(radius::SM)
        .fill(t.danger_bg)
        .border(1.0, t.danger_border.alpha(0.4))
        .child(
            el().size(14.0, 14.0)
                .center()
                .a11y_hidden()
                .child(icons::alert_triangle(14.0, t.danger)),
        )
        .child(
            text(message)
                .font(theme::text_xs(weight::MEDIUM))
                .color(t.danger)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}
