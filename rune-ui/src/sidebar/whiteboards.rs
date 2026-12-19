//! Whiteboard row helpers, `WhiteboardsMenu` (with `+ New`, click/split/popout, drag-to-pane,
//! inline rename, pin/unpin, delete confirmation), and `methods::WhiteboardCreate` action for
//! `LibraryPopover`.
//!
//! Ports `components/sidebar/Whiteboards.tsx` + Surface 4 Library parity (`CONTRACT.md` §L.8).
//! Owned by the `sidebar-library-parity` lane.

#![allow(dead_code)]

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, Mods, ScrollSpec, Side, TextEdit, Tx,
    col, el, row, text, text_input,
};

use crate::app::State;
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::panes::DragPayload;
use crate::sidebar::library_popover::{
    DropPlacement, LibraryItemKind, OpenMode, attach_deferred_create_drag, attach_payload_drag,
    default_project_for_new, open_library_target, refresh_docs, view_target, whiteboard_target,
};
use crate::theme::{self, radius, tok, weight};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps,
    dropdown_menu_item, dropdown_menu_with,
};
use crate::wire::methods;
use crate::wire::types::{DocKind, DocSummary};

/// Re-export `create_note` from `library_popover` so callers importing it from either module resolve
/// cleanly.
pub use crate::sidebar::library_popover::create_note;

/// Create a new whiteboard via `methods::WhiteboardCreate` and open it in the active pane / route.
pub fn create_whiteboard(s: &mut State, project: Option<String>, tx: &mut Tx) {
    create_whiteboard_with_placement(s, project, OpenMode::Tab, None, tx);
}

/// Create a new whiteboard with an explicit target [`OpenMode`].
pub fn create_whiteboard_with_mode(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    tx: &mut Tx,
) {
    create_whiteboard_with_placement(s, project, mode, None, tx);
}

/// Create a new whiteboard with an explicit [`OpenMode`] or drag [`DropPlacement`].
pub fn create_whiteboard_with_placement(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    _tx: &mut Tx,
) {
    if s.sidebar.library.creating {
        return;
    }
    let resolved_project = project.or_else(|| default_project_for_new(s));
    s.sidebar.library.creating = true;
    s.sidebar.library.error = None;
    s.sidebar
        .library
        .set_pending_new(Some(LibraryItemKind::Whiteboard));

    s.rpc.call::<methods::WhiteboardCreate>(
        (None, resolved_project),
        move |s, res, tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.set_pending_new(None);
            match res {
                Ok(created) => {
                    s.sidebar.library.error = None;
                    refresh_docs(s);
                    let label = if created.title.trim().is_empty() {
                        "Untitled whiteboard"
                    } else {
                        created.title.as_str()
                    };
                    let target = whiteboard_target(&created.doc, label);
                    open_library_target(s, target, mode, placement.clone(), tx);
                }
                Err(err) => {
                    s.sidebar.library.error = Some(if err.message.is_empty() {
                        "Failed to create whiteboard".to_owned()
                    } else {
                        err.message
                    });
                }
            }
        },
    );
}

/// Rename a whiteboard document via `methods::DocRename` and refresh `s.sidebar.library.docs`.
pub fn rename_whiteboard(s: &mut State, doc_id: String, new_title: String) {
    let trimmed = new_title.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    s.rpc
        .call::<methods::DocRename>((doc_id, trimmed), |s, res, _tx| match res {
            Ok(()) => {
                s.sidebar.library.error = None;
                refresh_docs(s);
            }
            Err(err) => {
                s.sidebar.library.error = Some(if err.message.is_empty() {
                    "Failed to rename whiteboard".to_owned()
                } else {
                    err.message
                });
            }
        });
}

/// Delete a whiteboard document via `methods::DocDelete` and refresh `s.sidebar.library.docs`.
pub fn delete_whiteboard(s: &mut State, doc_id: String) {
    s.sidebar.library.set_confirm_delete_doc_id(None);
    s.rpc
        .call::<methods::DocDelete>((doc_id,), |s, res, _tx| match res {
            Ok(()) => {
                s.sidebar.library.error = None;
                refresh_docs(s);
            }
            Err(err) => {
                s.sidebar.library.error = Some(if err.message.is_empty() {
                    "Failed to delete whiteboard".to_owned()
                } else {
                    err.message
                });
            }
        });
}

/// Toggle client-side pin state for a whiteboard inside the Whiteboards sidebar section.
pub fn toggle_whiteboard_pin(s: &mut State, doc_id: &str) {
    s.sidebar.library.toggle_whiteboard_pin(doc_id);
}

fn whiteboard_rename_key(doc_id: &str) -> String {
    format!("sidebar/whiteboards/rename/{doc_id}")
}

fn start_whiteboard_rename(s: &mut State, doc_id: &str, current_title: &str, tx: &mut Tx) {
    s.sidebar.library.begin_doc_rename(doc_id, current_title);
    tx.focus_when_shown(whiteboard_rename_key(doc_id), true);
}

fn commit_whiteboard_rename(s: &mut State) {
    let Some((id, next, orig)) = s.sidebar.library.finish_doc_rename() else {
        return;
    };
    if !next.is_empty() && next != orig {
        rename_whiteboard(s, id, next);
    }
}

/// Single whiteboard row item (`Whiteboards.tsx` `WhiteboardMenuItem`).
/// Supports click to open in active pane, `⌘+Click` / `⌥+Click` / middle-click split,
/// `⇧+Click` popout, hover Split/Popout buttons, and pointer drag-to-pane.
pub fn whiteboard_menu_item(
    cx: &Cx<State>,
    key_prefix: &str,
    doc: &DocSummary,
    active: bool,
    on_close_menu: bool,
) -> El {
    let t = tok(cx);
    let title = if doc.title.trim().is_empty() {
        "Untitled whiteboard"
    } else {
        doc.title.as_str()
    };
    let can_popout = crate::panes::lib_popout::can_popout();
    let target = whiteboard_target(&doc.id, title);

    let t_tab = target.clone();
    let t_cmd = target.clone();
    let t_ctrl = target.clone();
    let t_alt = target.clone();
    let t_shift = target.clone();
    let t_mid = target.clone();
    let t_split = target.clone();
    let t_win = target.clone();

    let label_row = attach_payload_drag(
        row()
            .key(format!("{key_prefix}/open"))
            .role("button")
            .label(title)
            .grow(1.0)
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(icons::presentation(
                14.0,
                if active {
                    t.sidebar_accent_foreground
                } else {
                    t.fg_tertiary
                },
            ))
            .child(
                text(title)
                    .key(format!("{key_prefix}/title"))
                    .font(theme::text_sm(weight::NORMAL))
                    .color(if active {
                        t.sidebar_accent_foreground
                    } else {
                        t.fg_primary
                    })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0)
                    .help_when_truncated(title),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let _ = on_close_menu;
                open_library_target(s, t_tab.clone(), OpenMode::Tab, None, tx);
            })
            .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_cmd.clone(), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_ctrl.clone(), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_alt.clone(), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_shift.clone(), OpenMode::Window, None, tx);
            })
            .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_mid.clone(), OpenMode::Pane, None, tx);
            }),
        target.payload,
        title.to_owned(),
    );

    let mut hover_btns = row()
        .key(format!("{key_prefix}/hover-btns"))
        .items_center()
        .gap(2.0)
        .group_opacity(0.0, 1.0)
        .child(
            el().key(format!("{key_prefix}/split"))
                .role("button")
                .label("Open in split pane")
                .help("Open in split pane (⌘ click)")
                .size(20.0, 20.0)
                .center()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .hover_fill(t.sidebar_accent)
                .child(icons::columns_2(12.0, t.fg_secondary))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    open_library_target(s, t_split.clone(), OpenMode::Pane, None, tx);
                }),
        );

    if can_popout {
        hover_btns = hover_btns.child(
            el().key(format!("{key_prefix}/win"))
                .role("button")
                .label("Open in new window")
                .help("Open in new window (⇧ click)")
                .size(20.0, 20.0)
                .center()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .hover_fill(t.sidebar_accent)
                .child(icons::app_window(12.0, t.fg_secondary))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    open_library_target(s, t_win.clone(), OpenMode::Window, None, tx);
                }),
        );
    }

    row()
        .key(key_prefix.to_owned())
        .hover_group()
        .w_full()
        .items_center()
        .gap(4.0)
        .radius(radius::SM)
        .px(8.0)
        .py(6.0)
        .fill(if active {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .child(label_row)
        .child(hover_btns)
}

/// Stateful Whiteboard row with inline Rename, two-step Delete confirm, pin indicator, and full
/// `⋯` / right-click context menu (Open, Split, Popout, Rename, Pin/Unpin, Delete).
fn whiteboard_menu_item_full(
    s: &State,
    cx: &Cx<State>,
    key_prefix: &str,
    doc: &DocSummary,
    active: bool,
    now: u64,
) -> El {
    let t = tok(cx);
    let title = if doc.title.trim().is_empty() {
        "Untitled whiteboard"
    } else {
        doc.title.as_str()
    };

    // Inline rename mode.
    if s.sidebar.library.renaming_doc_id() == Some(doc.id.as_str()) {
        return row()
            .key(format!("{key_prefix}/rename-row"))
            .w_full()
            .items_center()
            .gap(6.0)
            .px(6.0)
            .py(3.0)
            .radius(radius::SM)
            .fill(t.sidebar_accent.alpha(0.4))
            .child(icons::presentation(13.0, t.fg_tertiary))
            .child(
                text_input(
                    s.sidebar.library.rename_input(),
                    theme::text_px(12.5, 18.0, weight::NORMAL),
                )
                .key(whiteboard_rename_key(&doc.id))
                .label("Rename whiteboard")
                .single_line()
                .autofocus()
                .grow(1.0)
                .min_w(0.0)
                .h(26.0)
                .px(6.0)
                .radius(radius::SM)
                .fill(t.background)
                .border(1.0, t.ring)
                .color(t.fg_primary)
                .on_edit(|s: &mut State| -> &mut TextEdit { s.sidebar.library.rename_input_mut() })
                .on_submit(|s: &mut State, _tx: &mut Tx| {
                    commit_whiteboard_rename(s);
                })
                .on_input_key(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
                    if ev.key == Key::Escape {
                        s.sidebar.library.cancel_doc_rename();
                        true
                    } else {
                        false
                    }
                })
                .on_focus_change(|s: &mut State, focused: bool, _tx: &mut Tx| {
                    if !focused && s.sidebar.library.renaming_doc_id().is_some() {
                        commit_whiteboard_rename(s);
                    }
                }),
            );
    }

    // Inline delete confirmation mode.
    if s.sidebar.library.confirm_delete_doc_id() == Some(doc.id.as_str()) {
        let del_id = doc.id.clone();
        return row()
            .key(format!("{key_prefix}/confirm-delete"))
            .w_full()
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(5.0)
            .radius(radius::SM)
            .fill(t.status_danger_bg)
            .border(1.0, t.status_danger_border.alpha(0.4))
            .child(
                text(format!("Delete \"{title}\"?"))
                    .font(theme::text_xs(weight::MEDIUM))
                    .color(t.status_danger_fg)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                el().key(format!("{key_prefix}/confirm-yes"))
                    .role("button")
                    .label("Confirm delete whiteboard")
                    .px(7.0)
                    .py(3.0)
                    .radius(radius::SM)
                    .fill(t.status_danger_fg)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .child(
                        text("Delete")
                            .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.background),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        delete_whiteboard(s, del_id.clone());
                    }),
            )
            .child(
                el().key(format!("{key_prefix}/confirm-no"))
                    .role("button")
                    .label("Cancel delete")
                    .px(6.0)
                    .py(3.0)
                    .radius(radius::SM)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .hover_fill(t.sidebar_accent)
                    .child(
                        text("Cancel")
                            .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_secondary),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.sidebar.library.set_confirm_delete_doc_id(None);
                    }),
            );
    }

    let pinned = s.sidebar.library.is_whiteboard_pinned(&doc.id);
    let can_popout = crate::panes::lib_popout::can_popout() || s.new_chat.can_popout;
    let target = whiteboard_target(&doc.id, title);
    let menu_id = format!("wb-ctx-{}", doc.id);
    let menu_open = s.sidebar.library.open_row_menu() == Some(menu_id.as_str());
    let rel_time = u64::try_from(doc.updated_ms)
        .ok()
        .filter(|&ms| ms > 0)
        .map(|ms| ago(ms, now))
        .unwrap_or_default();

    let t_tab = target.clone();
    let t_cmd = target.clone();
    let t_ctrl = target.clone();
    let t_alt = target.clone();
    let t_shift = target.clone();
    let t_mid = target.clone();
    let t_split = target.clone();
    let t_win = target.clone();
    let menu_id_sec = menu_id.clone();

    let label_row = attach_payload_drag(
        row()
            .key(format!("{key_prefix}/open"))
            .role("button")
            .label(title)
            .grow(1.0)
            .min_w(0.0)
            .items_center()
            .gap(7.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(icons::presentation(
                13.0,
                if active {
                    t.sidebar_accent_foreground
                } else {
                    t.fg_tertiary
                },
            ))
            .child(
                text(title)
                    .key(format!("{key_prefix}/title"))
                    .font(theme::text_px(12.5, 18.0, weight::NORMAL))
                    .color(if active {
                        t.sidebar_accent_foreground
                    } else {
                        t.fg_primary
                    })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0)
                    .help_when_truncated(title),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_tab.clone(), OpenMode::Tab, None, tx);
            })
            .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_cmd.clone(), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_ctrl.clone(), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_alt.clone(), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_shift.clone(), OpenMode::Window, None, tx);
            })
            .on_middle_press(move |s: &mut State, tx: &mut Tx| {
                open_library_target(s, t_mid.clone(), OpenMode::Pane, None, tx);
            })
            .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                s.sidebar.library.set_open_row_menu(Some(menu_id_sec.clone()));
            }),
        target.payload.clone(),
        title.to_owned(),
    );

    let mut hover_btns = row()
        .key(format!("{key_prefix}/hover-btns"))
        .items_center()
        .gap(2.0)
        .group_opacity(0.0, 1.0)
        .child(
            el().key(format!("{key_prefix}/split"))
                .role("button")
                .label("Open in split pane")
                .help("Open in split pane (⌘ click)")
                .size(20.0, 20.0)
                .center()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .hover_fill(t.sidebar_accent)
                .child(icons::columns_2(12.0, t.fg_secondary))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    open_library_target(s, t_split.clone(), OpenMode::Pane, None, tx);
                }),
        );

    if can_popout {
        hover_btns = hover_btns.child(
            el().key(format!("{key_prefix}/win"))
                .role("button")
                .label("Open in new window")
                .help("Open in new window (⇧ click)")
                .size(20.0, 20.0)
                .center()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .hover_fill(t.sidebar_accent)
                .child(icons::app_window(12.0, t.fg_secondary))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    open_library_target(s, t_win.clone(), OpenMode::Window, None, tx);
                }),
        );
    }

    // Context menu (`⋯` trigger + dropdown: Open, Split, Popout, Rename, Pin/Unpin, Delete).
    let menu_key = format!("{key_prefix}/ctx");
    let menu_id_toggle = menu_id.clone();
    let menu_id_close = menu_id.clone();
    let ctx_trigger = el()
        .key(format!("{menu_key}/trigger"))
        .role("button")
        .label("Whiteboard actions")
        .help("Whiteboard actions")
        .size(20.0, 20.0)
        .center()
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .fill(if menu_open {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent)
        .group_opacity(if menu_open { 1.0 } else { 0.0 }, 1.0)
        .child(icons::more_horizontal(12.0, t.fg_secondary))
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if s.sidebar.library.open_row_menu() == Some(menu_id_toggle.as_str()) {
                s.sidebar.library.set_open_row_menu(None);
            } else {
                s.sidebar.library.set_open_row_menu(Some(menu_id_toggle.clone()));
            }
        });

    let m_open = target.clone();
    let m_split = target.clone();
    let m_win = target;
    let rename_id = doc.id.clone();
    let rename_title = title.to_owned();
    let pin_id = doc.id.clone();
    let delete_id = doc.id.clone();

    let mut entries: Vec<DropdownEntry> = vec![
        dropdown_menu_item(
            cx,
            &menu_key,
            "open",
            "Open",
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.set_open_row_menu(None);
                open_library_target(s, m_open.clone(), OpenMode::Tab, None, tx);
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            &menu_key,
            "split",
            "Open in split pane",
            DropdownMenuItemProps::default()
                .icon(icons::columns_2(14.0, t.fg_secondary))
                .shortcut("⌘"),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.set_open_row_menu(None);
                open_library_target(s, m_split.clone(), OpenMode::Pane, None, tx);
            },
        )
        .into(),
    ];

    if can_popout {
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "window",
                "Open in new window",
                DropdownMenuItemProps::default()
                    .icon(icons::app_window(14.0, t.fg_secondary))
                    .shortcut("⇧"),
                move |s: &mut State, tx: &mut Tx| {
                    s.sidebar.library.set_open_row_menu(None);
                    open_library_target(s, m_win.clone(), OpenMode::Window, None, tx);
                },
            )
            .into(),
        );
    }

    entries.push(DropdownEntry::Separator);
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "rename",
            "Rename",
            DropdownMenuItemProps::default().icon(icons::pencil(14.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                start_whiteboard_rename(s, &rename_id, &rename_title, tx);
            },
        )
        .into(),
    );
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "pin",
            if pinned { "Unpin" } else { "Pin" },
            DropdownMenuItemProps::default().icon(if pinned {
                icons::pin_off(14.0, t.fg_secondary)
            } else {
                icons::pin(14.0, t.fg_secondary)
            }),
            move |s: &mut State, _tx: &mut Tx| {
                s.sidebar.library.set_open_row_menu(None);
                toggle_whiteboard_pin(s, &pin_id);
            },
        )
        .into(),
    );
    entries.push(DropdownEntry::Separator);
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "delete",
            "Delete",
            DropdownMenuItemProps::default()
                .variant(DropdownItemVariant::Destructive)
                .icon(icons::trash_2(14.0, t.status_danger_fg)),
            move |s: &mut State, _tx: &mut Tx| {
                s.sidebar.library.set_open_row_menu(None);
                s.sidebar.library.set_confirm_delete_doc_id(Some(delete_id.clone()));
            },
        )
        .into(),
    );

    let ctx_menu = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        ctx_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Right)
            .align(Align::Start)
            .side_offset(6.0)
            .collision_padding(8.0)
            .min_width(176.0)
            .a11y_label("Whiteboard actions")
            .wire_trigger_toggle(false)
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                if s.sidebar.library.open_row_menu() == Some(menu_id_close.as_str()) {
                    s.sidebar.library.set_open_row_menu(None);
                }
            }),
    );

    let mut r = row()
        .key(key_prefix.to_owned())
        .hover_group()
        .w_full()
        .min_h(30.0)
        .items_center()
        .gap(4.0)
        .radius(radius::SM)
        .px(8.0)
        .py(4.0)
        .fill(if active {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .child(label_row);

    if pinned {
        r = r.child(
            el().key(format!("{key_prefix}/pin-badge"))
                .help("Pinned whiteboard")
                .child(icons::pin(11.0, t.fg_tertiary))
                .group_opacity(1.0, 0.0),
        );
    } else if !rel_time.is_empty() {
        r = r.child(
            text(rel_time)
                .key(format!("{key_prefix}/ago"))
                .font(theme::text_px(11.0, 14.0, weight::NORMAL).features("'tnum' 1"))
                .color(t.fg_tertiary)
                .group_opacity(1.0, 0.0),
        );
    }

    r.child(hover_btns).child(ctx_menu)
}

/// Standalone `WhiteboardsMenu` popover / sidebar section (`Whiteboards.tsx` `WhiteboardsMenu`).
///
/// Renders header with `+ New`, whiteboard list sorted with pinned items first (click, `⌘+Click`
/// split, popout, drag-to-pane, Rename/Pin/Delete context menu), `"New whiteboard"` button, and
/// `"All whiteboards →"` link to `/whiteboards`.
pub fn whiteboards_menu(s: &State, cx: &Cx<State>, active_whiteboard_id: Option<&str>) -> El {
    let t = tok(cx);
    let creating = s.sidebar.library.creating;
    let pending_wb = s.sidebar.library.pending_new() == Some(LibraryItemKind::Whiteboard);
    let now = if s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        now_ms()
    };

    let mut boards: Vec<&DocSummary> = s
        .sidebar
        .library
        .docs
        .iter()
        .filter(|d| d.kind == DocKind::Whiteboard)
        .collect();
    boards.sort_by(|a, b| {
        let a_pin = s.sidebar.library.is_whiteboard_pinned(&a.id);
        let b_pin = s.sidebar.library.is_whiteboard_pinned(&b.id);
        b_pin
            .cmp(&a_pin)
            .then_with(|| b.updated_ms.cmp(&a.updated_ms))
            .then_with(|| a.id.cmp(&b.id))
    });

    // Header with inline `+ New` button (click creates, ⌘+Click splits, drag-to-create).
    let mut header_new_btn = row()
        .key("sidebar/whiteboards/header-new")
        .role("button")
        .label("New whiteboard")
        .help("New whiteboard (⌘ click for split)")
        .items_center()
        .gap(4.0)
        .h(22.0)
        .px(6.0)
        .radius(radius::SM)
        .cursor(if creating {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(creating)
        .dim(if creating { 0.5 } else { 1.0 })
        .focusable(!creating)
        .press_on_return()
        .hover_fill(t.sidebar_accent)
        .child(if pending_wb {
            icons::loader_2(12.0, t.fg_tertiary)
                .looping(LoopSpec::rotation(1.0).essential(true))
        } else {
            icons::plus(12.0, t.fg_secondary)
        })
        .child(
            text("New")
                .font(theme::text_px(11.5, 14.0, weight::MEDIUM))
                .color(t.fg_secondary),
        );

    if !creating {
        header_new_btn = header_new_btn
            .on_press(|s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Tab, tx);
            })
            .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::CTRL, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::ALT, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Window, tx);
            });
        header_new_btn = attach_deferred_create_drag(
            header_new_btn,
            "New whiteboard".to_owned(),
            |s, placement, tx| {
                create_whiteboard_with_placement(s, None, OpenMode::Tab, Some(placement), tx);
            },
        );
    }

    let header = row()
        .key("sidebar/whiteboards/header")
        .w_full()
        .items_center()
        .px(8.0)
        .pt(4.0)
        .pb(2.0)
        .child(
            text("Whiteboards")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(header_new_btn);

    let mut list_col = col()
        .key("sidebar/whiteboards/list")
        .w_full()
        .max_h(288.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .gap(2.0);

    if boards.is_empty() {
        list_col = list_col.child(
            text("No whiteboards yet.")
                .key("sidebar/whiteboards/empty")
                .font(theme::text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .px(8.0)
                .py(10.0),
        );
    } else {
        for (idx, doc) in boards.iter().enumerate() {
            let is_active = active_whiteboard_id == Some(doc.id.as_str());
            list_col = list_col.child(whiteboard_menu_item_full(
                s,
                cx,
                &format!("sidebar/whiteboards/item/{idx}/{}", doc.id),
                doc,
                is_active,
                now,
            ));
        }
    }

    let mut new_btn = row()
        .key("sidebar/whiteboards/new")
        .role("button")
        .label("New whiteboard")
        .w_full()
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::SM)
        .cursor(if creating {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .disabled(creating)
        .dim(if creating { 0.5 } else { 1.0 })
        .focusable(!creating)
        .press_on_return()
        .hover_fill(t.sidebar_accent.alpha(0.6))
        .child(if pending_wb {
            icons::loader_2(14.0, t.fg_tertiary)
                .looping(LoopSpec::rotation(1.0).essential(true))
        } else {
            icons::plus(14.0, t.fg_tertiary)
        })
        .child(
            text("New whiteboard")
                .font(theme::text_px(12.5, 18.0, weight::NORMAL))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if !creating {
        new_btn = new_btn
            .on_press(|s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Tab, tx);
            })
            .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::CTRL, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::ALT, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                create_whiteboard_with_mode(s, None, OpenMode::Window, tx);
            });
        new_btn = attach_deferred_create_drag(
            new_btn,
            "New whiteboard".to_owned(),
            |s, placement, tx| {
                create_whiteboard_with_placement(s, None, OpenMode::Tab, Some(placement), tx);
            },
        );
    }

    let all_btn = attach_payload_drag(
        row()
            .key("sidebar/whiteboards/all")
            .role("button")
            .label("All whiteboards")
            .w_full()
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(6.0)
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .hover_fill(t.sidebar_accent.alpha(0.6))
            .child(icons::presentation(14.0, t.fg_tertiary))
            .child(
                text("All whiteboards →")
                    .font(theme::text_px(12.5, 18.0, weight::MEDIUM))
                    .color(t.fg_secondary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                open_library_target(
                    s,
                    view_target("/whiteboards", "Whiteboards"),
                    OpenMode::Tab,
                    None,
                    tx,
                );
            })
            .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                open_library_target(
                    s,
                    view_target("/whiteboards", "Whiteboards"),
                    OpenMode::Pane,
                    None,
                    tx,
                );
            })
            .on_press_with(Mods::CTRL, |s: &mut State, tx: &mut Tx| {
                open_library_target(
                    s,
                    view_target("/whiteboards", "Whiteboards"),
                    OpenMode::Pane,
                    None,
                    tx,
                );
            })
            .on_press_with(Mods::ALT, |s: &mut State, tx: &mut Tx| {
                open_library_target(
                    s,
                    view_target("/whiteboards", "Whiteboards"),
                    OpenMode::Pane,
                    None,
                    tx,
                );
            })
            .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                open_library_target(
                    s,
                    view_target("/whiteboards", "Whiteboards"),
                    OpenMode::Window,
                    None,
                    tx,
                );
            })
            .on_middle_press(|s: &mut State, tx: &mut Tx| {
                open_library_target(
                    s,
                    view_target("/whiteboards", "Whiteboards"),
                    OpenMode::Pane,
                    None,
                    tx,
                );
            }),
        DragPayload::View {
            path: "/whiteboards".to_owned(),
            title: "Whiteboards".to_owned(),
        },
        "Whiteboards".to_owned(),
    );

    col()
        .key("sidebar/whiteboards/menu")
        .w_full()
        .gap(4.0)
        .child(header)
        .child(list_col)
        .child(
            el().key("sidebar/whiteboards/sep")
                .w_full()
                .h(1.0)
                .fill(t.border_subtle),
        )
        .child(new_btn)
        .child(all_btn)
}
