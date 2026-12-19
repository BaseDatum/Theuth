//! Sidebar session list, live counts, attention cache, and `subscribe_events` reducer.
//!
//! Owned by the `sidebar-store` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use rune::Tx;

use crate::app::State;
use crate::sidebar::session_tree::Row;
use crate::wire::Event;
use crate::wire::types::{AttentionItem, SessionSummary};

/// Live per-session streaming/thinking activity displayed as the leading sidebar glyph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LiveActivity {
    #[default]
    Idle,
    Thinking,
    Reasoning,
    Streaming,
    Tool,
    Harvesting,
    Waiting,
}

/// Live pending counts attached to a session (jobs, PTYs, reminders, approvals, asks).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingCounts {
    pub jobs: usize,
    pub ptys: usize,
    pub reminders: usize,
    pub approvals: usize,
    pub asks: usize,
}

/// State owned by the `sidebar-store` lane (`State::sidebar.store`).
#[derive(Default)]
pub struct StoreState {
    pub sessions: Vec<SessionSummary>,
    pub loading: bool,
    pub error: Option<String>,
    pub activities: BTreeMap<String, LiveActivity>,
    pub pending: BTreeMap<String, PendingCounts>,
    pub unread: BTreeSet<String>,
    /// Root session id -> Unix epoch ms when its lingering highlight in `Active` expires.
    pub lingering: BTreeMap<String, u64>,
    pub attention: Vec<AttentionItem>,
    /// Flattened virtualized row model rendered by `session_list.rs` (`El::virtual_rows`).
    pub rows: Vec<Row>,
    /// Monotonic version counter passed to `El::virtual_rows_version`.
    pub rows_version: u64,
    /// Running chats outside the active Space lens ("N running elsewhere").
    pub running_elsewhere: usize,
    pub now_ms: u64,
}

/// Kick off initial `list_sessions`, `list_live_counts`, and `attention_list` RPC fetches.
pub fn start(s: &mut State) {
    todo!("sidebar-store: start")
}

/// Fetch `list_sessions` and rebuild the flattened sidebar row list.
pub fn refresh_sessions(s: &mut State) {
    todo!("sidebar-store: refresh_sessions")
}

/// Fetch `list_live_counts` (jobs, PTYs, reminders per session).
pub fn refresh_live_counts(s: &mut State) {
    todo!("sidebar-store: refresh_live_counts")
}

/// Fetch `attention_list` for `AttentionBadge` and pending approval/ask indicators.
pub fn refresh_attention(s: &mut State) {
    todo!("sidebar-store: refresh_attention")
}

/// Reduce incoming `subscribe_events` notifications into `StoreState`.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("sidebar-store: on_event")
}

/// Prune expired lingering rows; returns `true` when `rows` changed.
pub fn poll(s: &mut State, now_ms: u64) -> bool {
    todo!("sidebar-store: poll")
}

/// Recompute `s.sidebar.store.rows`, `running_elsewhere`, and bump `rows_version`.
pub fn rebuild_rows(s: &mut State) {
    todo!("sidebar-store: rebuild_rows")
}
