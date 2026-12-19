//! Pure session tree, remote-root mirror folding, machine placement, and row-bucketing algorithms.
//!
//! Ports `lib/session-tree.ts`, `lib/remote-roots.ts`, and `lib/session-location.ts`.
//! Owned by the `sidebar-store` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use crate::new_chat::pickers::Lens;
use crate::sidebar::store::{LiveActivity, PendingCounts};
use crate::wire::types::{MeshStatus, Project, SessionSummary};

/// One flattened virtualized row in `SessionList`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Header {
        key: String,
        label: String,
    },
    Project {
        key: String,
        name: Option<String>,
        count: usize,
        running: usize,
        collapsed: bool,
    },
    Session {
        key: String,
        id: String,
        in_active: bool,
        lingering: bool,
    },
    AgentTree {
        key: String,
        root_id: String,
    },
    ArchivedToggle {
        key: String,
        count: usize,
        open: bool,
    },
}

/// True when `sess` is a top-level chat (no parent, not a desk, not a mirrored remote root).
pub fn is_root_chat(sess: &SessionSummary, sessions: &[SessionSummary]) -> bool {
    todo!("sidebar-store: is_root_chat")
}

/// Session id to open when clicking `id` (resolves proxy rows to their mirrored remote root).
pub fn open_target<'a>(id: &'a str, sessions: &'a [SessionSummary]) -> &'a str {
    todo!("sidebar-store: open_target")
}

/// Walk parent links (including mirrored proxies) to find the root chat id of `id`.
pub fn root_of<'a>(id: &'a str, sessions: &'a [SessionSummary]) -> &'a str {
    todo!("sidebar-store: root_of")
}

/// Map each root session id to its non-advisor, non-archived descendant session ids.
pub fn subtrees(sessions: &[SessionSummary]) -> BTreeMap<String, Vec<String>> {
    todo!("sidebar-store: subtrees")
}

/// Root session ids that are currently active (running, waiting, or with live jobs/PTYs/reminders/children).
pub fn active_roots(
    sessions: &[SessionSummary],
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> BTreeSet<String> {
    todo!("sidebar-store: active_roots")
}

/// Whether `sess` itself is actively running or holding live work.
pub fn is_session_running(
    sess: &SessionSummary,
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> bool {
    todo!("sidebar-store: is_session_running")
}

/// Count of non-archived finished subagents under `root_id` eligible for `archive_finished_subagents`.
pub fn finished_subagent_count(
    root_id: &str,
    sessions: &[SessionSummary],
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> usize {
    todo!("sidebar-store: finished_subagent_count")
}

/// Machine badge name for a sidebar row when connected to a multi-machine mesh (`lib/session-location.ts`).
pub fn row_machine_name(sess: &SessionSummary, mesh: Option<&MeshStatus>) -> Option<String> {
    todo!("sidebar-store: row_machine_name")
}

/// Build the flattened `Vec<Row>` for `SessionList` and the `running_elsewhere` count outside `active_lens`.
#[allow(clippy::too_many_arguments)]
pub fn build_rows(
    sessions: &[SessionSummary],
    projects: &[Project],
    active_lens: &Lens,
    collapsed_projects: &BTreeSet<String>,
    archived_open: bool,
    expanded_trees: &BTreeSet<String>,
    active_ids: &BTreeSet<String>,
    lingering: &BTreeMap<String, u64>,
    now_ms: u64,
) -> (Vec<Row>, usize) {
    todo!("sidebar-store: build_rows")
}
