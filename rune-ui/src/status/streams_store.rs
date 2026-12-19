//! Parallel streams store, geometry helpers, and live event reducer for both
//! `SessionStreamsState` and `SessionTrayState`.
//!
//! Ported from `crates/desktop/ui/src/lib/streams.ts`.

use std::collections::BTreeMap;

use rune::{Color, Tx};

use crate::app::State;
use crate::session;
use crate::status::{HeldMessage, StreamSummary, SubagentPill};
use crate::theme::Tok;
use crate::wire::Event;
use crate::wire::methods;
use crate::wire::types::{AdvisorState, AgentEvent};

/// Default trunk X coordinate in the `StreamRail` canvas.
pub const RAIL_TRUNK_X: f32 = 12.0;
/// Horizontal spacing between adjacent parallel stream lanes.
pub const RAIL_LANE_STEP: f32 = 14.0;
/// Right margin beyond the rightmost lane.
pub const RAIL_PAD_RIGHT: f32 = 12.0;
/// Minimum vertical span for a single lane segment.
pub const RAIL_MIN_LANE_LEN: f32 = 44.0;
/// Curve drop height for fork-out and done-join cubic Beziers.
pub const RAIL_CURVE_DY: f32 = 18.0;

/// Extract the numeric index from a stream label (`"s0"` -> `0`, `"s1"` -> `1`).
pub fn stream_number(label: &str) -> u32 {
    label
        .trim()
        .strip_prefix('s')
        .or_else(|| label.trim().strip_prefix('S'))
        .and_then(|rest| rest.parse::<u32>().ok())
        .unwrap_or(1)
}

/// Deterministic mineral palette color for a stream label (`lib/streams.ts`).
/// `"s0"` uses the primary accent; `"s1"`, `"s2"`, … cycle `chart_1..=chart_8`.
pub fn stream_color(t: &Tok, label: &str) -> Color {
    let n = stream_number(label);
    if n == 0 {
        return t.fg_accent;
    }
    match (n - 1) % 8 {
        0 => t.chart_1,
        1 => t.chart_2,
        2 => t.chart_3,
        3 => t.chart_4,
        4 => t.chart_5,
        5 => t.chart_6,
        6 => t.chart_7,
        _ => t.chart_8,
    }
}

/// Whether a `StreamSummary` represents a live/running parallel stream.
pub fn is_stream_running(st: &StreamSummary) -> bool {
    matches!(
        st.status.to_ascii_lowercase().as_str(),
        "running" | "live" | "working" | "thinking" | "streaming"
    )
}

/// Human-readable task label for a stream pill or drawer header.
pub fn stream_task_label(st: &StreamSummary, slice_title: Option<&str>) -> String {
    if let Some(title) = slice_title {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if !st.label.is_empty() {
        format!("Stream {}", st.label)
    } else {
        st.stream_id.clone()
    }
}

/// Check if forking a parallel stream is disallowed on `session_id` (`lib/streams.ts`).
pub fn parallel_stream_refusal(s: &State, session_id: &str) -> Option<&'static str> {
    if let Some(sl) = s.session.slices.get(session_id) {
        if sl.read_only {
            return Some("Read-only session cannot fork parallel streams");
        }
        if sl.unreachable {
            return Some("Session owner is unreachable");
        }
    }
    if let Some(meta) = s.meta.sessions.get(session_id)
        && meta.watching
    {
        return Some("Observed session cannot fork parallel streams");
    }
    None
}

// ---------------------------------------------------------------------------
// StreamRail layout geometry (`StreamRail.tsx`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct RailLane {
    pub stream_id: String,
    pub label: String,
    pub running: bool,
    pub unread: usize,
    pub lane_index: usize,
    pub x: f32,
    pub fork_y: f32,
    pub tip_y: f32,
    pub done_y: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RailGeometry {
    pub trunk_x: f32,
    pub width: f32,
    pub height: f32,
    pub lanes: Vec<RailLane>,
}

/// Build vertical geometry for `StreamRail` aligning each stream fork node to
/// `row_y_offsets` (with clean fallback spacing when offsets are not yet measured).
pub fn build_rail_geometry(
    streams: &[StreamSummary],
    row_y_offsets: &BTreeMap<String, f32>,
    min_height: f32,
) -> RailGeometry {
    let mut lanes = Vec::with_capacity(streams.len());
    let mut max_y = min_height.max(120.0);

    for (idx, st) in streams.iter().enumerate() {
        let x = RAIL_TRUNK_X + ((idx + 1) as f32) * RAIL_LANE_STEP;
        let anchor_y = st
            .anchor_entry_id
            .as_deref()
            .and_then(|key| row_y_offsets.get(key).copied())
            .unwrap_or_else(|| 28.0 + (idx as f32) * 56.0);
        let fork_y = anchor_y.max(12.0);
        let running = is_stream_running(st);
        let tip_y = fork_y + RAIL_MIN_LANE_LEN;
        let done_y = if running {
            None
        } else {
            Some(tip_y + RAIL_CURVE_DY)
        };
        let end_y = done_y.unwrap_or(tip_y) + 20.0;
        if end_y > max_y {
            max_y = end_y;
        }
        lanes.push(RailLane {
            stream_id: st.stream_id.clone(),
            label: if st.label.is_empty() {
                format!("s{}", idx + 1)
            } else {
                st.label.clone()
            },
            running,
            unread: st.unread,
            lane_index: idx,
            x,
            fork_y,
            tip_y,
            done_y,
        });
    }

    let width = (RAIL_TRUNK_X + (streams.len() as f32) * RAIL_LANE_STEP + RAIL_PAD_RIGHT).max(36.0);
    RailGeometry {
        trunk_x: RAIL_TRUNK_X,
        width,
        height: max_y,
        lanes,
    }
}

// ---------------------------------------------------------------------------
// State mutations for StreamDrawer / StreamHeaderPills / StreamRail
// ---------------------------------------------------------------------------

/// Toggle selection of a stream in `StreamDrawer`. Opening a stream clears its unread count
/// and ensures its transcript is loaded read-only via `session::ensure_loaded` / `LoadSession`.
pub fn toggle_stream(s: &mut State, desk_id: &str, stream_id: &str) {
    let st = s.status.streams.entry(desk_id.to_string()).or_default();
    let already_open = st.open_stream_id.as_deref() == Some(stream_id);
    if already_open {
        st.open_stream_id = None;
        return;
    }

    st.open_stream_id = Some(stream_id.to_string());
    if let Some(entry) = st.streams.iter_mut().find(|x| x.stream_id == stream_id) {
        entry.unread = 0;
    }

    // Ensure the selected stream slice is loaded for read-only transcript viewing.
    let already_loaded = s
        .session
        .slices
        .get(stream_id)
        .is_some_and(|sl| sl.loaded || !sl.entries.is_empty());
    session::ensure_loaded(s, stream_id);
    if !already_loaded && !rune::is_headless() {
        let sid = stream_id.to_string();
        s.rpc
            .call::<methods::LoadSession>((sid.clone(), None, Some(100), Some(false)), move |s, res, _tx| {
                if let Ok(loaded) = res {
                    let sl = s.session.slices.entry(sid.clone()).or_default();
                    sl.id = sid;
                    sl.loaded = true;
                    sl.read_only = true;
                    sl.has_more = loaded.more;
                }
            });
    }
}

/// Close the `StreamDrawer` for `desk_id`.
pub fn close_stream(s: &mut State, desk_id: &str) {
    if let Some(st) = s.status.streams.get_mut(desk_id) {
        st.open_stream_id = None;
    }
}

/// Toggle docked vs overlay preference for `StreamDrawer` on `desk_id`.
pub fn toggle_docked(s: &mut State, desk_id: &str) {
    let st = s.status.streams.entry(desk_id.to_string()).or_default();
    st.docked = !st.docked;
}

/// Record transcript row Y offsets so `StreamRail` aligns fork markers accurately.
pub fn set_row_y_offsets(s: &mut State, desk_id: &str, offsets: BTreeMap<String, f32>) {
    s.status
        .streams
        .entry(desk_id.to_string())
        .or_default()
        .row_y_offsets = offsets;
}

// ---------------------------------------------------------------------------
// Frozen entrypoint: on_event
// ---------------------------------------------------------------------------

/// Reduce live wire events into `s.status.streams` and `s.status.trays`.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    let Event::AgentEvents(ae) = ev else {
        return;
    };

    match ae {
        AgentEvent::StreamForked {
            desk,
            fork_seq,
            label,
            stream,
            ..
        } => {
            let st = s.status.streams.entry(desk.clone()).or_default();
            let anchor = fork_seq.map(|q| format!("seq:{q}"));
            if let Some(existing) = st.streams.iter_mut().find(|x| x.stream_id == *stream) {
                existing.label = label.clone();
                existing.status = "running".to_string();
                if anchor.is_some() {
                    existing.anchor_entry_id = anchor;
                }
            } else {
                st.streams.push(StreamSummary {
                    stream_id: stream.clone(),
                    label: label.clone(),
                    status: "running".to_string(),
                    anchor_entry_id: anchor,
                    unread: 0,
                });
            }
        }
        AgentEvent::StreamNote { session, .. } => {
            for st in s.status.streams.values_mut() {
                let is_open = st.open_stream_id.as_deref() == Some(session.as_str());
                if let Some(item) = st.streams.iter_mut().find(|x| x.stream_id == *session)
                    && !is_open
                {
                    item.unread = item.unread.saturating_add(1);
                }
            }
        }
        AgentEvent::TurnStarted { session, .. } => {
            for st in s.status.streams.values_mut() {
                if let Some(item) = st.streams.iter_mut().find(|x| x.stream_id == *session) {
                    item.status = "running".to_string();
                }
            }
            for tr in s.status.trays.values_mut() {
                if let Some(sub) = tr.subagents.iter_mut().find(|p| p.session_id == *session) {
                    sub.running = true;
                    sub.status = "running".to_string();
                }
            }
        }
        AgentEvent::TurnFinished {
            session,
            stop_reason,
            ..
        } => {
            let done_status = if stop_reason.eq_ignore_ascii_case("error") {
                "error"
            } else if stop_reason.eq_ignore_ascii_case("cancelled") {
                "cancelled"
            } else {
                "done"
            };
            for st in s.status.streams.values_mut() {
                let is_open = st.open_stream_id.as_deref() == Some(session.as_str());
                if let Some(item) = st.streams.iter_mut().find(|x| x.stream_id == *session) {
                    item.status = done_status.to_string();
                    if !is_open {
                        item.unread = item.unread.saturating_add(1);
                    }
                }
            }
            for tr in s.status.trays.values_mut() {
                if let Some(sub) = tr.subagents.iter_mut().find(|p| p.session_id == *session) {
                    sub.running = false;
                    sub.status = done_status.to_string();
                    sub.unread = true;
                }
            }
        }
        AgentEvent::SessionDeleted { session } => {
            s.status.streams.remove(session);
            for st in s.status.streams.values_mut() {
                st.streams.retain(|x| x.stream_id != *session);
                if st.open_stream_id.as_deref() == Some(session.as_str()) {
                    st.open_stream_id = None;
                }
            }
            s.status.trays.remove(session);
            for tr in s.status.trays.values_mut() {
                tr.subagents.retain(|p| p.session_id != *session);
            }
        }
        AgentEvent::AdvisorChanged { session, status } => {
            let tr = s.status.trays.entry(session.clone()).or_default();
            tr.advisor_enabled = !matches!(status.state, AdvisorState::Off);
            tr.advisor_model = status.model.clone();
        }
        AgentEvent::QueueHeld { ids, session } => {
            let tr = s.status.trays.entry(session.clone()).or_default();
            for id in ids {
                if !tr.held.iter().any(|h| h.input_id == *id) {
                    tr.held.push(HeldMessage {
                        input_id: id.clone(),
                        preview: "Held queued message".to_string(),
                        deadline_ms: 0,
                    });
                }
            }
        }
        AgentEvent::QueueReleased { ids, session } => {
            if let Some(tr) = s.status.trays.get_mut(session) {
                tr.held.retain(|h| !ids.contains(&h.input_id));
            }
        }
        AgentEvent::SubagentSpawned {
            child,
            name,
            parent,
            ..
        } => {
            let tr = s.status.trays.entry(parent.clone()).or_default();
            if let Some(existing) = tr.subagents.iter_mut().find(|p| p.session_id == *child) {
                existing.title = name.clone();
                existing.running = true;
                existing.status = "running".to_string();
            } else {
                tr.subagents.push(SubagentPill {
                    session_id: child.clone(),
                    title: name.clone(),
                    running: true,
                    unread: false,
                    status: "running".to_string(),
                });
            }
        }
        _ => {}
    }
}
