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

const RULER_TICK_HEIGHT_PX: f32 = 10.0;
const RULER_TICK_GAP_PX: f32 = 4.0;
const RULER_TICK_PITCH_PX: f32 = RULER_TICK_HEIGHT_PX + RULER_TICK_GAP_PX;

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

    // Individual turn ticks (downsample only if an extreme number of turns exists)
    let max_ticks = 40usize;
    let step = if turns.len() > max_ticks {
        (turns.len() + max_ticks - 1) / max_ticks
    } else {
        1
    };

    let displayed: Vec<(usize, &TurnTick)> = turns
        .iter()
        .enumerate()
        .filter(|(idx, _)| {
            step == 1 || idx % step == 0 || *idx == active_turn_idx || idx + 1 == turns.len()
        })
        .collect();
    let tick_count = displayed.len();
    let active_tick_pos = displayed
        .iter()
        .position(|(idx, _)| *idx == active_turn_idx)
        .unwrap_or(0);

    // Drive the active pill from live scroll progress so scrolling incurs zero view commits.
    let live_offset = scroll::sync_ruler_metrics(
        session_id,
        tick_count,
        active_tick_pos,
        RULER_TICK_PITCH_PX,
    );

    let scroll_key = scroll::transcript_scroll_key(session_id);
    let prev_target = if active_turn_idx > 0 {
        let prev_idx = active_turn_idx - 1;
        let prev_pos = displayed
            .iter()
            .rposition(|(idx, _)| *idx <= prev_idx)
            .unwrap_or(0);
        Some((prev_pos, &turns[prev_idx]))
    } else {
        None
    };
    let next_target = if active_turn_idx + 1 < turns.len() {
        let next_idx = active_turn_idx + 1;
        let next_pos = displayed
            .iter()
            .position(|(idx, _)| *idx >= next_idx)
            .unwrap_or(tick_count.saturating_sub(1));
        Some((next_pos, &turns[next_idx]))
    } else {
        None
    };

    let mut rail = col()
        .key(format!("session/{session_id}/ruler"))
        .w(24.0)
        .items_center()
        .gap(RULER_TICK_GAP_PX)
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

        if let Some((target_pos, target)) = prev_target {
            let sid = session_id.to_string();
            let eid = target.entry_id.clone();
            let ridx = target.row_index;
            let skey = scroll_key.clone();
            btn = btn
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    jump_to_turn(st, &sid, &skey, &eid, ridx, target_pos, tick_count, tx);
                });
        }
        rail = rail.child(btn);
    }

    let mut ticks_col = col()
        .key(format!("session/{session_id}/ruler/ticks"))
        .w(22.0)
        .items_center()
        .gap(RULER_TICK_GAP_PX);

    for (tick_pos, (idx, turn)) in displayed.iter().enumerate() {
        let sid = session_id.to_string();
        let eid = turn.entry_id.clone();
        let ridx = turn.row_index;
        let skey = scroll_key.clone();
        let tip = format!("Turn {} · {}", idx + 1, turn.preview);

        ticks_col = ticks_col.child(
            el()
                .key(format!("session/{session_id}/ruler/tick/{idx}"))
                .role("button")
                .label(tip.clone())
                .size(22.0, RULER_TICK_HEIGHT_PX)
                .center()
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .help(tip)
                .child(
                    el()
                        .size(10.0, 2.0)
                        .radius(radius::FULL)
                        .fill(t.fg_tertiary.alpha(0.5)),
                )
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    jump_to_turn(st, &sid, &skey, &eid, ridx, tick_pos, tick_count, tx);
                }),
        );
    }

    // Active indicator pill overlaid on the tick rail, gliding at display rate via `Live<[f32; 2]>`.
    ticks_col = ticks_col.child(
        el()
            .key(format!("session/{session_id}/ruler/active-pill"))
            .pin(Some(3.0), Some(4.0), None, None)
            .size(16.0, 2.0)
            .radius(radius::FULL)
            .fill(t.fg_primary)
            .inert()
            .live_offset(&live_offset),
    );
    rail = rail.child(ticks_col);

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

        if let Some((target_pos, target)) = next_target {
            let sid = session_id.to_string();
            let eid = target.entry_id.clone();
            let ridx = target.row_index;
            let skey = scroll_key.clone();
            btn = btn
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    jump_to_turn(st, &sid, &skey, &eid, ridx, target_pos, tick_count, tx);
                });
        }
        rail = rail.child(btn);
    }

    rail
}

#[allow(clippy::too_many_arguments)]
fn jump_to_turn(
    s: &mut State,
    session_id: &str,
    scroll_key: &str,
    entry_id: &str,
    row_index: usize,
    tick_pos: usize,
    tick_count: usize,
    tx: &mut Tx,
) {
    tx.release_stick_bottom(scroll_key);
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        slice.scroll.pinned_bottom = false;
        slice.scroll.active_row = row_index;
    }
    scroll::set_ruler_active(session_id, tick_pos, tick_count, RULER_TICK_PITCH_PX);
    scroll::request_jump(s, session_id, entry_id.to_owned(), tx);
}
