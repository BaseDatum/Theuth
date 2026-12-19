//! Deck status dot, row helpers, `DecksMenu`, and `methods::DeckCreate` action for
//! `LibraryPopover` & `PinnedDecks`.
//!
//! Ports `components/sidebar/Decks.tsx`.
//! Owned by the `sidebar-library` lane.

#![allow(dead_code)]

use rune::{Color, Cursor, Cx, El, LoopSpec, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::sidebar::desks;
use crate::sidebar::library_popover::{
    LibraryItemKind, OpenMode, default_project_for_new, open_unported_notice,
};
use crate::theme::{self, Tok, radius, tok, weight};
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

/// Create a new deck via `methods::DeckCreate` and record a status notice (Decks view is unported).
pub fn create_deck(s: &mut State, project: Option<String>, tx: &mut Tx) {
    create_deck_with_options(s, None, None, project, OpenMode::Tab, tx);
}

/// Create a new deck with optional title, starter template id, project, and target [`OpenMode`].
pub fn create_deck_with_options(
    s: &mut State,
    title: Option<String>,
    template: Option<String>,
    project: Option<String>,
    mode: OpenMode,
    _tx: &mut Tx,
) {
    if s.sidebar.library.creating {
        return;
    }
    let resolved_project = project.or_else(|| default_project_for_new(s));
    s.sidebar.library.creating = true;
    s.sidebar.library.error = None;
    s.sidebar.library.set_pending_new(Some(LibraryItemKind::Deck));

    s.rpc.call::<methods::DeckCreate>(
        (title, None, None, resolved_project, template),
        move |s, res, _tx| {
            s.sidebar.library.creating = false;
            s.sidebar.library.set_pending_new(None);
            match res {
                Ok(detail) => {
                    s.sidebar.library.error = None;
                    desks::refresh_decks(s);
                    s.sidebar.library.close_reset();
                    let label = if detail.doc.title.trim().is_empty() {
                        "Untitled deck".to_owned()
                    } else {
                        detail.doc.title.clone()
                    };
                    open_unported_notice(s, "deck", &detail.doc.doc_id, Some(&label), mode);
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

/// Standalone Deck row item inside `DecksMenu` (`Decks.tsx` `DeckMenuItem`).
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

    let deck_id_open = deck.id.clone();
    let deck_title_open = title.to_owned();
    let deck_for_pin = deck.clone();

    let mut label_row = row()
        .key(format!("{key_prefix}/open"))
        .role("button")
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if on_close_menu {
                s.sidebar.library.close_reset();
            }
            open_unported_notice(
                s,
                "deck",
                &deck_id_open,
                Some(&deck_title_open),
                OpenMode::Tab,
            );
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
        .child(pin_btn)
}

/// Standalone `DecksMenu` popover body (`Decks.tsx` `DecksMenu`).
///
/// Renders recent decks from `s.sidebar.desks.decks`, quick `"New deck"` + starter templates,
/// and `"All decks"` link.
pub fn decks_menu(s: &State, cx: &Cx<State>, active_deck_id: Option<&str>) -> El {
    let t = tok(cx);
    let decks = &s.sidebar.desks.decks;
    let creating = s.sidebar.library.creating;
    let pending_deck = s.sidebar.library.pending_new() == Some(LibraryItemKind::Deck);

    let mut list_col = col()
        .key("sidebar/decks/menu-list")
        .w_full()
        .max_h(288.0)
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
                .py(12.0),
        );
    } else {
        for (idx, deck) in decks.iter().enumerate() {
            let is_active = active_deck_id == Some(deck.id.as_str());
            list_col = list_col.child(deck_menu_item(
                cx,
                &format!("sidebar/decks/item/{idx}/{}", deck.id),
                deck,
                is_active,
                true,
            ));
        }
    }

    let mut templates_col = col()
        .key("sidebar/decks/templates")
        .w_full()
        .gap(1.0)
        .pt(4.0);

    for tpl in DECK_TEMPLATES {
        let tpl_id = tpl.id;
        let tpl_title = tpl.title;
        let is_blank = tpl_id == "blank";
        templates_col = templates_col.child(
            row()
                .key(format!("sidebar/decks/tpl/{tpl_id}"))
                .role("button")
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
                .child(if pending_deck && is_blank {
                    icons::loader_2(14.0, t.fg_tertiary)
                        .looping(LoopSpec::rotation(1.0).essential(true))
                } else {
                    icons::plus(14.0, t.fg_tertiary)
                })
                .child(
                    col()
                        .key(format!("sidebar/decks/tpl/{tpl_id}/copy"))
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(tpl_title)
                                .font(theme::text_sm(weight::NORMAL))
                                .color(t.fg_primary)
                                .truncate(),
                        )
                        .child(
                            text(tpl.description)
                                .font(theme::text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .truncate(),
                        ),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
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
                    create_deck_with_options(s, title_arg, template_arg, None, OpenMode::Tab, tx);
                }),
        );
    }

    let all_decks_row = row()
        .key("sidebar/decks/all")
        .role("button")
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
            text("All decks")
                .font(theme::text_sm(weight::NORMAL))
                .color(t.fg_secondary),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.sidebar.library.close_reset();
            s.new_chat.status_notice = Some("TODO: open /decks".to_owned());
        });

    col()
        .key("sidebar/decks/menu")
        .w_full()
        .gap(4.0)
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
