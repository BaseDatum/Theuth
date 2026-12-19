//! Deck status dot, row helpers, `DecksMenu` (with `+ New`, starter templates, click/split/popout,
//! drag-to-pane, inline rename, pin/unpin, delete confirmation), and `methods::DeckCreate` action
//! for `LibraryPopover` & `PinnedDecks`.
//!
//! Ports `components/sidebar/Decks.tsx` + Surface 4 Library parity (`CONTRACT.md` §L.8).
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
use crate::sidebar::desks;
use crate::sidebar::library_popover::{
    DropPlacement, LibraryItemKind, OpenMode, attach_deferred_create_drag, attach_payload_drag,
    deck_target, default_project_for_new, open_library_target, view_target,
};
use crate::theme::{self, Tok, radius, tok, weight};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps,
    dropdown_menu_item, dropdown_menu_with,
};
use crate::wire::methods;
use crate::wire::types::{DeckSummary, DecksRuntimeState};

/// Built-in starter templates matching `Decks.tsx` (`DECK_TEMPLATES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeckTemplate {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
}

/// Starter deck templates in display order (`Decks.tsx`).
pub const DECK_TEMPLATES: &[DeckTemplate] = &[
    DeckTemplate {
        id: "blank",
        title: "Blank deck",
        description: "Empty starter deck",
    },
    DeckTemplate {
        id: "front-page",
        title: "Front page",
        description: "Daily editorial briefing from your sources",
    },
    DeckTemplate {
        id: "ops-health",
        title: "Ops Health",
        description: "Service latency, error rate & incidents",
    },
    DeckTemplate {
        id: "sprint-radar",
        title: "Sprint Radar",
        description: "Delivery velocity, blockers & queue",
    },
    DeckTemplate {
        id: "metric-watch",
        title: "Metric Watch",
        description: "KPI trend watch with threshold alerts",
    },
    DeckTemplate {
        id: "daily-brief",
        title: "Daily Brief",
        description: "Morning rollup of priorities & tasks",
    },
];

/// Map `DecksRuntimeState` to its semantic sidebar status dot colour.
///
/// Matches `Decks.tsx`:
/// - `Error` -> `status_danger_fg` (`text-status-danger-fg`)
/// - `Streaming | Starting | ScheduledIdle` -> `status_success_fg` (`text-status-success-fg`)
/// - `WaitingApproval` -> `status_warning_fg` (`text-status-warning-fg`)
/// - `Stopped | Paused` -> `fg_tertiary` (neutral / idle)
pub fn deck_status_dot(t: Tok, state: DecksRuntimeState) -> Color {
    match state {
        DecksRuntimeState::Error => t.status_danger_fg,
        DecksRuntimeState::Streaming
        | DecksRuntimeState::Starting
        | DecksRuntimeState::ScheduledIdle => t.status_success_fg,
        DecksRuntimeState::WaitingApproval => t.status_warning_fg,
        DecksRuntimeState::Stopped | DecksRuntimeState::Paused => t.fg_tertiary,
    }
}

/// Optional live status dot `(color, tooltip_label)` for a deck row, matching `Decks.tsx`
/// `deckStatusDot(d)`: returns `None` when the deck is idle/stopped with no pending revision.
pub fn deck_live_dot(t: Tok, d: &DeckSummary) -> Option<(Color, &'static str)> {
    match d.state {
        DecksRuntimeState::Error => Some((deck_status_dot(t, d.state), "runtime error")),
        DecksRuntimeState::Streaming
        | DecksRuntimeState::Starting
        | DecksRuntimeState::ScheduledIdle => Some((deck_status_dot(t, d.state), "live")),
        DecksRuntimeState::WaitingApproval => {
            Some((deck_status_dot(t, d.state), "awaiting approval"))
        }
        DecksRuntimeState::Stopped | DecksRuntimeState::Paused => {
            if d.pending_rev.is_some() && d.active_rev.is_none() {
                Some((t.status_warning_fg, "awaiting approval"))
            } else {
                None
            }
        }
    }
}

/// Extract a deck id from a `/decks/<id>` pathname (`Decks.tsx` `deckIdFromPath`).
pub fn deck_id_from_path(pathname: &str) -> Option<&str> {
    let rest = pathname.strip_prefix("/decks/")?;
    let id = rest.split(['/', '?', '#']).next()?;
    if id.is_empty() { None } else { Some(id) }
}

/// Single `deck_pin_set` order update produced by [`compute_pin_move_updates`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinMoveUpdate {
    pub deck_id: String,
    pub icon: String,
    pub color: Option<String>,
    pub label: Option<String>,
    pub order: i64,
}

/// Pure reorder computation for moving a pinned deck up/down (`Decks.tsx` `movePin`).
pub fn compute_pin_move_updates(
    pinned: &[DeckSummary],
    deck_id: &str,
    delta: isize,
) -> Vec<PinMoveUpdate> {
    let Some(idx) = pinned.iter().position(|d| d.id == deck_id) else {
        return Vec::new();
    };
    let next = idx as isize + delta;
    if next < 0 || (next as usize) >= pinned.len() {
        return Vec::new();
    }
    let next = next as usize;
    let mut reordered: Vec<&DeckSummary> = pinned.iter().collect();
    let moved = reordered.remove(idx);
    reordered.insert(next, moved);

    reordered
        .into_iter()
        .enumerate()
        .filter_map(|(i, deck)| {
            let pin = deck.pin.as_ref()?;
            let order = i as i64;
            if pin.order == order {
                return None;
            }
            Some(PinMoveUpdate {
                deck_id: deck.id.clone(),
                icon: pin.icon.clone(),
                color: pin.color.clone(),
                label: pin.label.clone(),
                order,
            })
        })
        .collect()
}

/// Create a new deck via `methods::DeckCreate` and open it in the active pane / route.
pub fn create_deck(s: &mut State, project: Option<String>, tx: &mut Tx) {
    create_deck_with_placement(s, None, None, project, OpenMode::Tab, None, tx);
}

/// Create a new deck with optional title, starter template id, project, and target [`OpenMode`].
pub fn create_deck_with_options(
    s: &mut State,
    title: Option<String>,
    template: Option<String>,
    project: Option<String>,
    mode: OpenMode,
    tx: &mut Tx,
) {
    create_deck_with_placement(s, title, template, project, mode, None, tx);
}

/// Create a new deck with optional title, starter template, project, [`OpenMode`], or drag [`DropPlacement`].
pub fn create_deck_with_placement(
    s: &mut State,
    title: Option<String>,
    template: Option<String>,
    project: Option<String>,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    tx: &mut Tx,
) {
    create_deck_inner(s, title, template, false, project, mode, placement, tx);
}

/// Create the bundled example deck (`Workspace Pulse (Example)` in `Decks.tsx`).
pub fn create_example_deck(
    s: &mut State,
    project: Option<String>,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    tx: &mut Tx,
) {
    create_deck_inner(s, None, None, true, project, mode, placement, tx);
}

#[allow(clippy::too_many_arguments)]
fn create_deck_inner(
    s: &mut State,
    title: Option<String>,
    template: Option<String>,
    example: bool,
    project: Option<String>,
    mode: OpenMode,
    placement: Option<DropPlacement>,
    _tx: &mut Tx,
) {
    if s.sidebar.library.creating {
        return;
    }
    let resolved_project = project.or_else(|| default_project_for_new(s));
    let example_arg = if example { Some(true) } else { None };
    s.sidebar.library.creating = true;
    s.sidebar.library.error = None;
    s.sidebar.library.set_pending_new(Some(LibraryItemKind::Deck));

    s.rpc.call::<methods::DeckCreate>(
        (title, None, example_arg, resolved_project, template),
        move |s, res, tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.set_pending_new(None);
            match res {
                Ok(detail) => {
                    s.sidebar.library.error = None;
                    desks::refresh_decks(s);
                    let label = if detail.doc.title.trim().is_empty() {
                        "Untitled deck"
                    } else {
                        detail.doc.title.as_str()
                    };
                    let target = deck_target(&detail.doc.doc_id, label);
                    open_library_target(s, target, mode, placement.clone(), tx);
                }
                Err(err) => {
                    s.sidebar.library.error = Some(if err.message.is_empty() {
                        "Failed to create deck".to_owned()
                    } else {
                        err.message
                    });
                }
            }
        },
    );
}

/// Rename a deck document via `methods::DocRename` and refresh `s.sidebar.desks.decks`.
pub fn rename_deck(s: &mut State, deck_id: String, new_title: String) {
    let trimmed = new_title.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    s.rpc
        .call::<methods::DocRename>((deck_id, trimmed), |s, res, _tx| match res {
            Ok(()) => {
                s.sidebar.library.error = None;
                desks::refresh_decks(s);
            }
            Err(err) => {
                s.sidebar.library.error = Some(if err.message.is_empty() {
                    "Failed to rename deck".to_owned()
                } else {
                    err.message
                });
            }
        });
}

/// Delete a deck document via `methods::DocDelete` and refresh `s.sidebar.desks.decks`.
pub fn delete_deck(s: &mut State, deck_id: String) {
    s.sidebar.library.set_confirm_delete_doc_id(None);
    s.rpc
        .call::<methods::DocDelete>((deck_id,), |s, res, _tx| match res {
            Ok(()) => {
                s.sidebar.library.error = None;
                desks::refresh_decks(s);
            }
            Err(err) => {
                s.sidebar.library.error = Some(if err.message.is_empty() {
                    "Failed to delete deck".to_owned()
                } else {
                    err.message
                });
            }
        });
}

fn deck_rename_key(deck_id: &str) -> String {
    format!("sidebar/decks/rename/{deck_id}")
}

fn start_deck_rename(s: &mut State, deck_id: &str, current_title: &str, tx: &mut Tx) {
    s.sidebar.library.begin_doc_rename(deck_id, current_title);
    tx.focus_when_shown(deck_rename_key(deck_id), true);
}

fn commit_deck_rename(s: &mut State) {
    let Some((id, next, orig)) = s.sidebar.library.finish_doc_rename() else {
        return;
    };
    if !next.is_empty() && next != orig {
        rename_deck(s, id, next);
    }
}

/// Pin or unpin a deck in the sidebar via `methods::DeckPinSet` and refresh `s.sidebar.desks.decks`.
pub fn toggle_deck_pin(s: &mut State, deck: &DeckSummary, _tx: &mut Tx) {
    let next_pinned = deck.pin.is_none();
    let deck_id = deck.id.clone();
    let icon = if next_pinned {
        Some(
            deck.pin
                .as_ref()
                .map(|p| p.icon.clone())
                .unwrap_or_else(|| "layers".to_owned()),
        )
    } else {
        None
    };
    let color = if next_pinned {
        deck.pin.as_ref().and_then(|p| p.color.clone())
    } else {
        None
    };
    let label = if next_pinned {
        deck.pin.as_ref().and_then(|p| p.label.clone())
    } else {
        None
    };
    let order = if next_pinned {
        let count = s
            .sidebar
            .desks
            .decks
            .iter()
            .filter(|d| d.pin.is_some())
            .count() as i64;
        Some(deck.pin.as_ref().map(|p| p.order).unwrap_or(count))
    } else {
        None
    };

    s.rpc.call::<methods::DeckPinSet>(
        (deck_id, next_pinned, icon, color, label, order),
        move |s, res, _tx| match res {
            Ok(_) => {
                desks::refresh_decks(s);
            }
            Err(err) => {
                s.sidebar.library.error = Some(if err.message.is_empty() {
                    "Failed to update deck pin".to_owned()
                } else {
                    err.message
                });
            }
        },
    );
}

/// Standalone Deck row item (`Decks.tsx` `DeckMenuItem`).
/// Supports click to open in active pane, `⌘+Click` / `⌥+Click` / middle-click split,
/// `⇧+Click` popout, hover Split/Popout/Pin buttons, and pointer drag-to-pane.
pub fn deck_menu_item(
    cx: &Cx<State>,
    key_prefix: &str,
    deck: &DeckSummary,
    active: bool,
    on_close_menu: bool,
) -> El {
    let t = tok(cx);
    let pinned = deck.pin.is_some();
    let dot = deck_live_dot(*t, deck);
    let title = if deck.title.trim().is_empty() {
        "Untitled deck"
    } else {
        deck.title.as_str()
    };
    let can_popout = crate::panes::lib_popout::can_popout();
    let target = deck_target(&deck.id, title);

    let t_tab = target.clone();
    let t_cmd = target.clone();
    let t_ctrl = target.clone();
    let t_alt = target.clone();
    let t_shift = target.clone();
    let t_mid = target.clone();
    let t_split = target.clone();
    let t_win = target.clone();
    let deck_for_pin = deck.clone();

    let mut label_row = row()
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
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if !on_close_menu {
                // `open_library_target` closes popover cleanly when open.
            }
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
        });

    if let Some((dot_color, dot_title)) = dot {
        label_row = label_row.child(
            el().key(format!("{key_prefix}/dot"))
                .size(6.0, 6.0)
                .radius(radius::FULL)
                .fill(dot_color)
                .help(dot_title),
        );
    }

    label_row = label_row.child(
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
    );

    let label_row = attach_payload_drag(label_row, target.payload, title.to_owned());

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

    let pin_btn = el()
        .key(format!("{key_prefix}/pin"))
        .role("button")
        .label(if pinned {
            "Unpin from sidebar"
        } else {
            "Pin to sidebar"
        })
        .help(if pinned {
            "Unpin from sidebar"
        } else {
            "Pin to sidebar"
        })
        .size(20.0, 20.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .hover_fill(t.sidebar_accent)
        .group_opacity(if pinned { 1.0 } else { 0.0 }, 1.0)
        .child(if pinned {
            icons::pin_off(12.0, t.fg_primary)
        } else {
            icons::pin(12.0, t.fg_tertiary)
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_deck_pin(s, &deck_for_pin, tx);
        });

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
        .child(pin_btn)
}

/// Stateful Deck row with inline Rename, two-step Delete confirm, and full `⋯` / right-click
/// context menu (Open, Split, Popout, Rename, Pin/Unpin, Delete).
fn deck_menu_item_full(
    s: &State,
    cx: &Cx<State>,
    key_prefix: &str,
    deck: &DeckSummary,
    active: bool,
    now: u64,
) -> El {
    let t = tok(cx);
    let title = if deck.title.trim().is_empty() {
        "Untitled deck"
    } else {
        deck.title.as_str()
    };

    // Inline rename input mode.
    if s.sidebar.library.renaming_doc_id() == Some(deck.id.as_str()) {
        return row()
            .key(format!("{key_prefix}/rename-row"))
            .w_full()
            .items_center()
            .gap(6.0)
            .px(6.0)
            .py(3.0)
            .radius(radius::SM)
            .fill(t.sidebar_accent.alpha(0.4))
            .child(icons::layers(13.0, t.fg_tertiary))
            .child(
                text_input(
                    s.sidebar.library.rename_input(),
                    theme::text_px(12.5, 18.0, weight::NORMAL),
                )
                .key(deck_rename_key(&deck.id))
                .label("Rename deck")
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
                    commit_deck_rename(s);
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
                        commit_deck_rename(s);
                    }
                }),
            );
    }

    // Inline delete confirmation mode.
    if s.sidebar.library.confirm_delete_doc_id() == Some(deck.id.as_str()) {
        let del_id = deck.id.clone();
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
                    .label("Confirm delete deck")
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
                        delete_deck(s, del_id.clone());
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

    let pinned = deck.pin.is_some();
    let dot = deck_live_dot(*t, deck);
    let can_popout = crate::panes::lib_popout::can_popout() || s.new_chat.can_popout;
    let target = deck_target(&deck.id, title);
    let menu_id = format!("deck-ctx-{}", deck.id);
    let menu_open = s.sidebar.library.open_row_menu() == Some(menu_id.as_str());
    let rel_time = u64::try_from(deck.updated_ms)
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

    let mut label_row = row()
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
        .child(icons::layers(
            13.0,
            if active {
                t.sidebar_accent_foreground
            } else {
                t.fg_tertiary
            },
        ));

    if let Some((dot_color, dot_title)) = dot {
        label_row = label_row.child(
            el().key(format!("{key_prefix}/dot"))
                .size(6.0, 6.0)
                .radius(radius::FULL)
                .fill(dot_color)
                .help(dot_title),
        );
    }

    label_row = label_row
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
        });

    let label_row = attach_payload_drag(label_row, target.payload.clone(), title.to_owned());

    // Hover Split + Popout buttons.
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
        .label("Deck actions")
        .help("Deck actions")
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
    let rename_id = deck.id.clone();
    let rename_title = title.to_owned();
    let deck_for_pin = deck.clone();
    let delete_id = deck.id.clone();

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
                start_deck_rename(s, &rename_id, &rename_title, tx);
            },
        )
        .into(),
    );
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "pin",
            if pinned {
                "Unpin from sidebar"
            } else {
                "Pin to sidebar"
            },
            DropdownMenuItemProps::default().icon(if pinned {
                icons::pin_off(14.0, t.fg_secondary)
            } else {
                icons::pin(14.0, t.fg_secondary)
            }),
            move |s: &mut State, tx: &mut Tx| {
                s.sidebar.library.set_open_row_menu(None);
                toggle_deck_pin(s, &deck_for_pin, tx);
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
            .a11y_label("Deck actions")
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
                .help("Pinned to sidebar")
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

/// Standalone `DecksMenu` popover / sidebar section (`Decks.tsx` `DecksMenu`).
///
/// Renders header with `+ New`, recent decks from `s.sidebar.desks.decks` (click, `⌘+Click` split,
/// popout, drag-to-pane, Rename/Pin/Delete context menu), starter templates (including `Front page`
/// and `Workspace Pulse (Example)`), and `"All decks →"` link to `/decks`.
pub fn decks_menu(s: &State, cx: &Cx<State>, active_deck_id: Option<&str>) -> El {
    let t = tok(cx);
    let decks = &s.sidebar.desks.decks;
    let creating = s.sidebar.library.creating;
    let pending_deck = s.sidebar.library.pending_new() == Some(LibraryItemKind::Deck);
    let now = if s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        now_ms()
    };

    // Section header with inline `+ New` button (click creates, ⌘+Click splits, drag-to-create).
    let mut header_new_btn = row()
        .key("sidebar/decks/header-new")
        .role("button")
        .label("New deck")
        .help("New deck (⌘ click for split)")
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
        .child(if pending_deck {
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
                create_deck_with_options(s, None, None, None, OpenMode::Tab, tx);
            })
            .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                create_deck_with_options(s, None, None, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::CTRL, |s: &mut State, tx: &mut Tx| {
                create_deck_with_options(s, None, None, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::ALT, |s: &mut State, tx: &mut Tx| {
                create_deck_with_options(s, None, None, None, OpenMode::Pane, tx);
            })
            .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                create_deck_with_options(s, None, None, None, OpenMode::Window, tx);
            });
        header_new_btn = attach_deferred_create_drag(
            header_new_btn,
            "New deck".to_owned(),
            |s, placement, tx| {
                create_deck_with_placement(s, None, None, None, OpenMode::Tab, Some(placement), tx);
            },
        );
    }

    let header = row()
        .key("sidebar/decks/header")
        .w_full()
        .items_center()
        .px(8.0)
        .pt(4.0)
        .pb(2.0)
        .child(
            text("Decks")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(header_new_btn);

    let mut list_col = col()
        .key("sidebar/decks/menu-list")
        .w_full()
        .max_h(264.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .gap(2.0);

    if decks.is_empty() {
        list_col = list_col.child(
            text("No decks yet.")
                .key("sidebar/decks/empty")
                .font(theme::text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .px(8.0)
                .py(10.0),
        );
    } else {
        for (idx, deck) in decks.iter().enumerate() {
            let is_active = active_deck_id == Some(deck.id.as_str());
            list_col = list_col.child(deck_menu_item_full(
                s,
                cx,
                &format!("sidebar/decks/item/{idx}/{}", deck.id),
                deck,
                is_active,
                now,
            ));
        }
    }

    let mut templates_col = col()
        .key("sidebar/decks/templates")
        .w_full()
        .gap(1.0)
        .pt(2.0)
        .child(
            text("Templates")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .px(8.0)
                .py(2.0),
        );

    for tpl in DECK_TEMPLATES {
        let tpl_id = tpl.id;
        let tpl_title = tpl.title;
        let is_blank = tpl_id == "blank";
        let is_front_page = tpl_id == "front-page";

        let leading = if pending_deck && is_blank {
            icons::loader_2(14.0, t.fg_tertiary)
                .looping(LoopSpec::rotation(1.0).essential(true))
        } else if is_front_page {
            icons::newspaper(14.0, t.fg_tertiary)
        } else {
            icons::plus(14.0, t.fg_tertiary)
        };

        let mut tpl_row = row()
            .key(format!("sidebar/decks/tpl/{tpl_id}"))
            .role("button")
            .label(tpl_title)
            .w_full()
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(5.0)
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
            .child(leading)
            .child(
                col()
                    .key(format!("sidebar/decks/tpl/{tpl_id}/copy"))
                    .grow(1.0)
                    .min_w(0.0)
                    .child(
                        text(tpl_title)
                            .font(theme::text_px(12.5, 17.0, weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate(),
                    )
                    .child(
                        text(tpl.description)
                            .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate(),
                    ),
            );

        if !creating {
            let make_args = move || {
                let template_arg = if is_blank {
                    None
                } else {
                    Some(tpl_id.to_owned())
                };
                let title_arg = if is_blank {
                    None
                } else {
                    Some(tpl_title.to_owned())
                };
                (title_arg, template_arg)
            };
            tpl_row = tpl_row
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let (title_arg, template_arg) = make_args();
                    create_deck_with_options(s, title_arg, template_arg, None, OpenMode::Tab, tx);
                })
                .on_press_with(Mods::CMD, move |s: &mut State, tx: &mut Tx| {
                    let (title_arg, template_arg) = make_args();
                    create_deck_with_options(s, title_arg, template_arg, None, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::CTRL, move |s: &mut State, tx: &mut Tx| {
                    let (title_arg, template_arg) = make_args();
                    create_deck_with_options(s, title_arg, template_arg, None, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::ALT, move |s: &mut State, tx: &mut Tx| {
                    let (title_arg, template_arg) = make_args();
                    create_deck_with_options(s, title_arg, template_arg, None, OpenMode::Pane, tx);
                })
                .on_press_with(Mods::SHIFT, move |s: &mut State, tx: &mut Tx| {
                    let (title_arg, template_arg) = make_args();
                    create_deck_with_options(
                        s,
                        title_arg,
                        template_arg,
                        None,
                        OpenMode::Window,
                        tx,
                    );
                });
            tpl_row = attach_deferred_create_drag(
                tpl_row,
                tpl_title.to_owned(),
                move |s, placement, tx| {
                    let (title_arg, template_arg) = make_args();
                    create_deck_with_placement(
                        s,
                        title_arg,
                        template_arg,
                        None,
                        OpenMode::Tab,
                        Some(placement),
                        tx,
                    );
                },
            );
        }

        templates_col = templates_col.child(tpl_row);
    }

    // Bundled example deck (`Workspace Pulse (Example)` in `Decks.tsx`).
    let mut example_row = row()
        .key("sidebar/decks/tpl/example")
        .role("button")
        .label("Workspace Pulse (Example)")
        .w_full()
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(5.0)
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
        .child(icons::sparkles(14.0, t.fg_tertiary))
        .child(
            text("Workspace Pulse (Example)")
                .font(theme::text_px(12.5, 17.0, weight::NORMAL))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if !creating {
        example_row = example_row
            .on_press(|s: &mut State, tx: &mut Tx| {
                create_example_deck(s, None, OpenMode::Tab, None, tx);
            })
            .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                create_example_deck(s, None, OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                create_example_deck(s, None, OpenMode::Window, None, tx);
            });
        example_row = attach_deferred_create_drag(
            example_row,
            "Workspace Pulse (Example)".to_owned(),
            |s, placement, tx| {
                create_example_deck(s, None, OpenMode::Tab, Some(placement), tx);
            },
        );
    }
    templates_col = templates_col.child(example_row);

    let all_decks_row = attach_payload_drag(
        row()
            .key("sidebar/decks/all")
            .role("button")
            .label("All decks")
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
            .child(icons::layers(14.0, t.fg_tertiary))
            .child(
                text("All decks →")
                    .font(theme::text_px(12.5, 18.0, weight::MEDIUM))
                    .color(t.fg_secondary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                open_library_target(s, view_target("/decks", "Decks"), OpenMode::Tab, None, tx);
            })
            .on_press_with(Mods::CMD, |s: &mut State, tx: &mut Tx| {
                open_library_target(s, view_target("/decks", "Decks"), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::CTRL, |s: &mut State, tx: &mut Tx| {
                open_library_target(s, view_target("/decks", "Decks"), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::ALT, |s: &mut State, tx: &mut Tx| {
                open_library_target(s, view_target("/decks", "Decks"), OpenMode::Pane, None, tx);
            })
            .on_press_with(Mods::SHIFT, |s: &mut State, tx: &mut Tx| {
                open_library_target(
                    s,
                    view_target("/decks", "Decks"),
                    OpenMode::Window,
                    None,
                    tx,
                );
            })
            .on_middle_press(|s: &mut State, tx: &mut Tx| {
                open_library_target(s, view_target("/decks", "Decks"), OpenMode::Pane, None, tx);
            }),
        DragPayload::View {
            path: "/decks".to_owned(),
            title: "Decks".to_owned(),
        },
        "Decks".to_owned(),
    );

    col()
        .key("sidebar/decks/menu")
        .w_full()
        .gap(4.0)
        .child(header)
        .child(list_col)
        .child(
            el().key("sidebar/decks/sep-1")
                .w_full()
                .h(1.0)
                .fill(t.border_subtle),
        )
        .child(templates_col)
        .child(
            el().key("sidebar/decks/sep-2")
                .w_full()
                .h(1.0)
                .fill(t.border_subtle),
        )
        .child(all_decks_row)
}
