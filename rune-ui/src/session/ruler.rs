//! Right-edge Grok-style turn ruler (`Transcript.tsx`: `Ruler`).
//!
//! Renders vertical turn ticks along the right edge of the transcript when there are at least
//! 2 user turns, with hover-revealed prev/next chevron buttons, active vs inactive tick
//! widths, turn preview tooltips, and click-to-jump navigation.
//!
//! Lane: `session-transcript-messages`.
//! React source: `crates/desktop/ui/src/components/chat/Transcript.tsx` (`Ruler`).

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, Tx, col, el};

use crate::app::State;
use crate::icons;
use crate::session::{EntryKind, Row, describe, scroll};
use crate::theme::{radius, tok};

struct TurnTick {
    row_index: usize,
    entry_id: String,
    row_key: String,
    preview: String,
}

fn collect_turns(s: &State, session_id: &str) -> Vec<TurnTick> {
    let Some(slice) = s.session.slices.get(session_id) else {
        return Vec::new();
    };
    let mut turns = Vec::new();
    for (row_index, row_item) in slice.rows.iter().enumerate() {
        let Row::Entry { key, entry_idx, .. } = row_item else {
            continue;
        };
        let Some(entry) = slice.entries.get(*entry_idx) else {
            continue;
        };
        if entry.removed {
            continue;
        }
        if matches!(entry.kind, EntryKind::User { .. }) {
            let mut preview = describe::entry_preview(entry);
            if preview.trim().is_empty() {
                preview = format!("Turn {}", turns.len() + 1);
            }
            turns.push(TurnTick {
                row_index,
                entry_id: entry.id.clone(),
                row_key: key.clone(),
                preview,
            });
        }
    }
    turns
}

/// Renders the right-edge turn ruler overlay (`right: 16px`, `w: 24px`) for `session_id`.
/// Hidden when there are fewer than 2 user turns.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let turns = collect_turns(s, session_id);
    if turns.len() < 2 {
        return el().key(format!("session/{session_id}/ruler-empty"));
    }

    let t = tok(cx);
    let active_row = s
        .session
        .slices
        .get(session_id)
        .map(|sl| sl.scroll.active_row)
        .unwrap_or(0);

    // Active turn is the last turn whose row_index <= active_row (or the last turn when pinned).
    let pinned_bottom = s
        .session
        .slices
        .get(session_id)
        .is_some_and(|sl| sl.scroll.pinned_bottom);

    let active_turn_idx = if pinned_bottom {
        turns.len() - 1
    } else {
        turns
            .iter()
            .rposition(|tk| tk.row_index <= active_row)
            .unwrap_or(0)
    };

    let scroll_key = format!("session/{session_id}/transcript/scroll");
    let prev_target = if active_turn_idx > 0 {
        Some(&turns[active_turn_idx - 1])
    } else {
        None
    };
    let next_target = if active_turn_idx + 1 < turns.len() {
        Some(&turns[active_turn_idx + 1])
    } else {
        None
    };

    let mut rail = col()
        .key(format!("session/{session_id}/ruler"))
        .w(24.0)
        .items_center()
        .gap(4.0)
        .py(6.0)
        .hover_group();

    // Previous turn chevron (hover-revealed)
    {
        let mut btn = el()
            .key(format!("session/{session_id}/ruler/prev"))
            .role("button")
            .label("Previous turn")
            .size(20.0, 20.0)
            .center()
            .radius(radius::SM)
            .group_opacity(0.0, 1.0)
            .help("Previous turn")
            .child(icons::chevron_up(
                13.0,
                if prev_target.is_some() {
                    t.fg_secondary
                } else {
                    t.fg_tertiary.alpha(0.35)
                },
            ));

        if let Some(target) = prev_target {
            let sid = session_id.to_string();
            let eid = target.entry_id.clone();
            let rkey = target.row_key.clone();
            let ridx = target.row_index;
            let skey = scroll_key.clone();
            btn = btn
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    jump_to_turn(st, &sid, &skey, &eid, &rkey, ridx, tx);
                });
        }
        rail = rail.child(btn);
    }

    // Individual turn ticks (downsample only if an extreme number of turns exists)
    let max_ticks = 40usize;
    let step = if turns.len() > max_ticks {
        (turns.len() + max_ticks - 1) / max_ticks
    } else {
        1
    };

    for (idx, turn) in turns.iter().enumerate() {
        if step > 1 && idx % step != 0 && idx != active_turn_idx && idx + 1 != turns.len() {
            continue;
        }
        let is_active = idx == active_turn_idx;
        let tick_w = if is_active { 16.0 } else { 10.0 };
        let tick_color = if is_active {
            t.fg_primary
        } else {
            t.fg_tertiary.alpha(0.5)
        };

        let sid = session_id.to_string();
        let eid = turn.entry_id.clone();
        let rkey = turn.row_key.clone();
        let ridx = turn.row_index;
        let skey = scroll_key.clone();
        let tip = format!("Turn {} · {}", idx + 1, turn.preview);

        rail = rail.child(
            el()
                .key(format!("session/{session_id}/ruler/tick/{idx}"))
                .role("button")
                .label(tip.clone())
                .size(22.0, 10.0)
                .center()
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .help(tip)
                .child(
                    el()
                        .size(tick_w, 2.0)
                        .radius(radius::FULL)
                        .fill(tick_color),
                )
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    jump_to_turn(st, &sid, &skey, &eid, &rkey, ridx, tx);
                }),
        );
    }

    // Next turn chevron (hover-revealed)
    {
        let mut btn = el()
            .key(format!("session/{session_id}/ruler/next"))
            .role("button")
            .label("Next turn")
            .size(20.0, 20.0)
            .center()
            .radius(radius::SM)
            .group_opacity(0.0, 1.0)
            .help("Next turn")
            .child(icons::chevron_down(
                13.0,
                if next_target.is_some() {
                    t.fg_secondary
                } else {
                    t.fg_tertiary.alpha(0.35)
                },
            ));

        if let Some(target) = next_target {
            let sid = session_id.to_string();
            let eid = target.entry_id.clone();
            let rkey = target.row_key.clone();
            let ridx = target.row_index;
            let skey = scroll_key.clone();
            btn = btn
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    jump_to_turn(st, &sid, &skey, &eid, &rkey, ridx, tx);
                });
        }
        rail = rail.child(btn);
    }

    rail
}

fn jump_to_turn(
    s: &mut State,
    session_id: &str,
    scroll_key: &str,
    entry_id: &str,
    row_key: &str,
    row_index: usize,
    tx: &mut Tx,
) {
    tx.release_stick_bottom(scroll_key);
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        slice.scroll.pinned_bottom = false;
        slice.scroll.active_row = row_index;
    }
    scroll::request_jump(s, session_id, entry_id.to_owned(), tx);
    tx.scroll_key_to(row_key, 24.0);
}
