//! Notebook workbench page (`/notebooks/$id`, `NotebookPage.tsx`).
//!
//! Renders:
//! - Guest mode delegation (`notebook_guest::view_with_host`) when viewing a shared notebook as a guest
//! - `OriginBack` band (`crate::library::origin::origin_back_band`)
//! - Header bar: back-to-notebooks button (unless popped out), inline editable `TitleInput`,
//!   truncated 1-line description, `project · <name>` blue chip, `shared · N members · live`
//!   emerald chip, `NotebookHeaderActions`, and Sources / Notes collapse toggle buttons
//! - 3-column desktop workbench:
//!   1. Left (`320px` or `12px` rail): `SourcesColumn` (delegated to `viewer-sources`)
//!   2. Center (`grow(1.0).min_w(0.0).min_h(0.0)`): `ChatColumn`
//!   3. Right (draggable `notes_width` or `12px` rail): `NotesColumn` + `OverviewsSection`, or
//!      inline `NotePane` (delegating to `viewer-editor-core`)
//! - `AskDialog` modal overlay when open
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{
    Align, Color, Cursor, Cx, Drag, El, Key, KeyEvent, Phase, Side, Tx, col, el, row, text,
    text_input,
};

use crate::app::State;
use crate::doc_sync::provider::DocConnectionState;
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::lib_popout;
use crate::theme::{radius, text_base, text_px, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::viewers::notebooks::{
    ask_dialog, chat_column, header_actions, note_pane, notebook_guest, notes_column, store,
};
use crate::viewers::sources::sources_column;
use crate::wire::types::ItemKind;

const HEADER_TITLE_KEY: &str = "notebooks/detail/header-title-input";

/// Frozen contract signature: renders the `/notebooks/$id` workbench.
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str, host: &ViewHost) -> El {
    // Guest surface takes over when viewing a shared notebook as a guest.
    if let Some(guest_view) = notebook_guest::view_with_host(s, cx, notebook_id, host) {
        return guest_view;
    }

    let t = tok(cx);
    let nb = &s.viewers.notebooks;
    let nb_id = notebook_id.to_owned();
    let is_popout = lib_popout::is_popout_window(cx);
    let (win_w, _win_h) = cx.window_size();
    let page_w = win_w.max(960.0);

    let nb_row = store::notebook_row(s, notebook_id);
    let title = nb_row
        .map(|n| n.doc.title.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Untitled notebook".to_owned());
    let description = nb
        .descriptions
        .get(notebook_id)
        .filter(|d| !d.trim().is_empty())
        .cloned();
    let project_name = nb_row.and_then(|n| n.project.clone());

    // Live shared indicator from doc_sync channel (when remote peers are present)
    let shared_peers = s
        .doc_sync
        .channels
        .get(notebook_id)
        .filter(|ch| ch.conn == DocConnectionState::Synced)
        .map(|ch| ch.awareness.peers.len())
        .unwrap_or(0);

    // ---- Header row ----
    let mut header = row()
        .key(format!("notebooks/{notebook_id}/header"))
        .w_full()
        .min_h(50.0)
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if !is_popout {
        let host_back = host.clone();
        header = header.child(tooltip_with(
            button_with(
                cx,
                icons::arrow_left(15.0, t.fg_secondary),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                    .key(format!("notebooks/{notebook_id}/header/back"))
                    .a11y_label("All notebooks"),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                navigate_in_host(st, &host_back, "/notebooks", tx);
            }),
            "All notebooks",
            TooltipOptions::default().side(Side::Bottom),
        ));
    }

    // Inline editable TitleInput + optional 1-line description
    let editing_title = nb.header_title_editing_id.as_deref() == Some(notebook_id);
    let title_control = if editing_title {
        let nb_commit = nb_id.clone();
        let nb_blur = nb_id.clone();
        let orig = title.clone();
        let orig_blur = title.clone();
        text_input(&nb.header_title_edit, text_base(weight::SEMIBOLD))
            .key(HEADER_TITLE_KEY)
            .single_line()
            .align_y(Align::Center)
            .w_full()
            .max_w(420.0)
            .min_w(120.0)
            .h(28.0)
            .px(6.0)
            .radius(radius::SM)
            .fill(t.layer_2)
            .border(1.0, t.border_strong)
            .color(t.fg_primary)
            .caret(t.fg_primary, t.primary.alpha(0.25))
            .on_edit(|st: &mut State| &mut st.viewers.notebooks.header_title_edit)
            .on_submit(move |st: &mut State, _tx: &mut Tx| {
                let next = st
                    .viewers
                    .notebooks
                    .header_title_edit
                    .text
                    .trim()
                    .to_owned();
                st.viewers.notebooks.header_title_editing_id = None;
                if !next.is_empty() && next != orig {
                    store::rename_notebook(st, nb_commit.clone(), next);
                }
            })
            .on_focus_change(move |st: &mut State, focused: bool, _tx: &mut Tx| {
                if !focused
                    && st.viewers.notebooks.header_title_editing_id.as_deref() == Some(&nb_blur)
                {
                    let next = st
                        .viewers
                        .notebooks
                        .header_title_edit
                        .text
                        .trim()
                        .to_owned();
                    st.viewers.notebooks.header_title_editing_id = None;
                    if !next.is_empty() && next != orig_blur {
                        store::rename_notebook(st, nb_blur.clone(), next);
                    }
                }
            })
            .on_input_key(|st: &mut State, k: &KeyEvent, _tx: &mut Tx| {
                if k.key == Key::Escape {
                    st.viewers.notebooks.header_title_editing_id = None;
                    return true;
                }
                false
            })
    } else {
        let nb_edit = nb_id.clone();
        let seed = title.clone();
        row()
            .key(format!("notebooks/{notebook_id}/header/title-btn"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .px(6.0)
            .py(2.0)
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .hover_fill(t.layer_2)
            .child(
                text(title)
                    .font(text_base(weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                let nb_st = &mut st.viewers.notebooks;
                nb_st.header_title_editing_id = Some(nb_edit.clone());
                nb_st.header_title_edit.replace_text(&seed);
                nb_st.header_title_edit.set_selection(0, seed.len());
                tx.focus_when_shown(HEADER_TITLE_KEY, true);
            })
    };

    let mut title_stack = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(title_control);
    if let Some(desc) = description {
        title_stack = title_stack.child(
            text(desc)
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .max_w(520.0)
                .min_w(0.0)
                .px(6.0)
                .truncate(),
        );
    }

    header = header.child(title_stack);

    // Project chip
    if let Some(proj) = project_name {
        header = header.child(
            row()
                .min_w(0.0)
                .max_w(140.0)
                .px(8.0)
                .py(2.5)
                .radius(radius::FULL)
                .fill(t.project_lapis.alpha(0.14))
                .border(1.0, t.project_lapis.alpha(0.28))
                .child(
                    text(format!("project · {proj}"))
                        .font(text_px(11.0, 15.4, weight::MEDIUM))
                        .color(t.project_lapis)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    // Live shared chip
    if shared_peers > 0 {
        let members = shared_peers + 1;
        header = header.child(
            row()
                .min_w(0.0)
                .max_w(170.0)
                .items_center()
                .gap(5.0)
                .px(8.0)
                .py(2.5)
                .radius(radius::FULL)
                .fill(t.project_malachite.alpha(0.14))
                .border(1.0, t.project_malachite.alpha(0.3))
                .child(icons::users(12.0, t.project_malachite).shrink_by(0.0))
                .child(
                    text(format!("shared · {members} members · live"))
                        .font(text_px(11.0, 15.4, weight::MEDIUM))
                        .color(t.project_malachite)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    // Header actions cluster
    header = header.child(header_actions::view_with_host(s, cx, notebook_id, host));

    // Left / Right column collapse buttons
    let left_toggle = tooltip_with(
        button_with(
            cx,
            icons::panel_left_close(15.0, if nb.collapsed_sources {
                t.fg_tertiary
            } else {
                t.fg_secondary
            }),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("notebooks/{notebook_id}/header/toggle-sources"))
                .a11y_label(if nb.collapsed_sources {
                    "Show sources"
                } else {
                    "Hide sources"
                }),
        )
        .on_press(|st: &mut State, _tx: &mut Tx| {
            st.viewers.notebooks.collapsed_sources = !st.viewers.notebooks.collapsed_sources;
        }),
        if nb.collapsed_sources {
            "Show sources"
        } else {
            "Hide sources"
        },
        TooltipOptions::default().side(Side::Bottom),
    );

    let right_toggle = tooltip_with(
        button_with(
            cx,
            icons::panel_right_close(15.0, if nb.collapsed_notes {
                t.fg_tertiary
            } else {
                t.fg_secondary
            }),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("notebooks/{notebook_id}/header/toggle-notes"))
                .a11y_label(if nb.collapsed_notes {
                    "Show notes"
                } else {
                    "Hide notes"
                }),
        )
        .on_press(|st: &mut State, _tx: &mut Tx| {
            st.viewers.notebooks.collapsed_notes = !st.viewers.notebooks.collapsed_notes;
        }),
        if nb.collapsed_notes {
            "Show notes"
        } else {
            "Hide notes"
        },
        TooltipOptions::default().side(Side::Bottom),
    );

    header = header.child(
        row()
            .items_center()
            .gap(2.0)
            .shrink_by(0.0)
            .child(left_toggle)
            .child(right_toggle),
    );

    // ---- 3-column workbench ----
    let sources_w = if nb.collapsed_sources {
        store::RAIL_PX
    } else {
        store::SIDE_PX
    };

    // Column 1: Left SourcesColumn (320px or 12px collapsed rail)
    let left_col = if nb.collapsed_sources {
        tooltip_with(
            el()
                .key(format!("notebooks/{notebook_id}/sources-rail"))
                .w(store::RAIL_PX)
                .h_full()
                .shrink_by(0.0)
                .min_h(0.0)
                .cursor(Cursor::Pointer)
                .fill(t.layer_1)
                .hover_fill(t.layer_2)
                .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.viewers.notebooks.collapsed_sources = false;
                }),
            "Show sources",
            TooltipOptions::default().side(Side::Right),
        )
    } else {
        col()
            .key(format!("notebooks/{notebook_id}/sources-col"))
            .w(store::SIDE_PX)
            .shrink_by(0.0)
            .min_w(0.0)
            .min_h(0.0)
            .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
            .child(sources_column::view(s, cx, notebook_id, host))
    };

    // Column 2: Center ChatColumn (`grow(1.0).min_w(0.0).min_h(0.0)`)
    let center_col = col()
        .key(format!("notebooks/{notebook_id}/center-col"))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(chat_column::view_with_host(s, cx, notebook_id, host));

    // Column 3: Right NotesColumn / NotePane (resizable width or 12px collapsed rail)
    let right_pane = if nb.collapsed_notes {
        tooltip_with(
            el()
                .key(format!("notebooks/{notebook_id}/notes-rail"))
                .w(store::RAIL_PX)
                .h_full()
                .shrink_by(0.0)
                .min_h(0.0)
                .cursor(Cursor::Pointer)
                .fill(t.layer_1)
                .hover_fill(t.layer_2)
                .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.viewers.notebooks.collapsed_notes = false;
                }),
            "Show notes",
            TooltipOptions::default().side(Side::Left),
        )
    } else {
        let clamped_w = store::clamp_notes_width(nb.notes_width, page_w, sources_w);

        // Left-edge drag ResizeHandle
        let drag_handle = el()
            .key(format!("notebooks/{notebook_id}/notes-resize"))
            .w(5.0)
            .h_full()
            .shrink_by(0.0)
            .min_h(0.0)
            .cursor(Cursor::ResizeColumn)
            .fill(if nb.notes_dragging {
                t.primary.alpha(0.35)
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.primary.alpha(0.22))
            .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
            .on_drag(move |st: &mut State, d: &mut Drag, _tx: &mut Tx| {
                let nb_st = &mut st.viewers.notebooks;
                match d.phase {
                    Phase::Down => {
                        nb_st.notes_dragging = true;
                        nb_st.notes_drag_start_width = nb_st.notes_width;
                    }
                    Phase::Move => {
                        let raw = nb_st.notes_drag_start_width - d.dx;
                        nb_st.notes_width = store::clamp_notes_width(raw, page_w, sources_w);
                    }
                    Phase::Up => {
                        nb_st.notes_dragging = false;
                    }
                }
            });

        // Decide NotesColumn vs inline NotePane using pure `pane_mode`
        let active_note = nb
            .active_note_by_notebook
            .get(notebook_id)
            .map(String::as_str);
        let member_doc_ids: Option<Vec<String>> = nb.items_by_notebook.get(notebook_id).map(|items| {
            items
                .iter()
                .filter(|it| it.kind == ItemKind::Note && it.removed_ms.is_none())
                .map(|it| it.item.clone())
                .collect()
        });
        let mode = store::pane_mode(
            active_note,
            member_doc_ids.as_deref(),
            nb.fresh_note_id.as_deref(),
        );

        let right_content = match mode {
            store::PaneMode::Note(doc_id) => {
                note_pane::view_in_notebook(s, cx, notebook_id, &doc_id, host)
            }
            store::PaneMode::List => notes_column::view_with_host(s, cx, notebook_id, host),
        };

        row()
            .key(format!("notebooks/{notebook_id}/right-wrap"))
            .shrink_by(0.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(drag_handle)
            .child(
                col()
                    .key(format!("notebooks/{notebook_id}/right-col"))
                    .w(clamped_w)
                    .shrink_by(0.0)
                    .min_w(0.0)
                    .min_h(0.0)
                    .child(right_content),
            )
    };

    let split = row()
        .key(format!("notebooks/{notebook_id}/split"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(left_col)
        .child(center_col)
        .child(right_pane);

    let mut page = col()
        .key(format!("notebooks/{notebook_id}/page"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.background);

    if let Some(band) = origin_back_band(s, cx, host) {
        page = page.child(band);
    }

    page = page.child(header);

    if let Some(err_msg) = nb.details_error.get(notebook_id) {
        page = page.child(
            row()
                .w_full()
                .px(14.0)
                .py(8.0)
                .shrink_by(0.0)
                .fill(t.danger_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.danger_border)
                .child(text(err_msg.clone()).font(text_xs(crate::theme::weight::NORMAL)).color(t.danger).wrap()),
        );
    }

    page = page.child(split);

    if let Some(dialog) = ask_dialog::view_with_host(s, cx, Some(notebook_id), host) {
        page = page.child(dialog);
    }

    page
}
