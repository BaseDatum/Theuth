//! Nested subagent tree rendered beneath expanded root chats (`AgentTree.tsx`).
//!
//! Fetches `methods::ListAgents` + `methods::SessionCost` per expanded root and caps visible
//! rows at `TREE_CAP = 5` with `Show more (N)` / `Show less`.
//! Owned by the `sidebar-tree` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{El, Tx};

use crate::app::State;
use crate::theme::Tok;
use crate::wire::Event;
use crate::wire::types::{AgentInfo, SessionCost};

/// Default visible subagent row cap before "Show more (N)".
pub const TREE_CAP: usize = 5;

/// State owned by the `sidebar-tree` lane (`State::sidebar.tree`).
#[derive(Default)]
pub struct TreeState {
    pub expanded_roots: BTreeSet<String>,
    pub show_all_roots: BTreeSet<String>,
    pub agents_by_root: BTreeMap<String, Vec<AgentInfo>>,
    pub costs_by_root: BTreeMap<String, SessionCost>,
    pub loading_roots: BTreeSet<String>,
}

/// Toggle expansion of `root_id`'s subagent tree, triggering `fetch_tree` on open and rebuilding rows.
pub fn toggle_tree(s: &mut State, root_id: &str) {
    todo!("sidebar-tree: toggle_tree")
}

/// Fetch `list_agents(root_id)` and `session_cost(root_id)` for an expanded root.
pub fn fetch_tree(s: &mut State, root_id: String) {
    todo!("sidebar-tree: fetch_tree")
}

/// Refresh expanded subagent trees on relevant `AgentEvent` updates.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("sidebar-tree: on_event")
}

/// Periodic tick (every ~15 s while any tree is expanded) to refresh relative `ago` labels.
pub fn poll(s: &mut State, now_ms: u64) -> bool {
    todo!("sidebar-tree: poll")
}

/// Render the nested `AgentTree` block inside `El::virtual_rows` (receives `Tok` + `dark`, no `Cx`).
pub fn agent_tree_row(s: &State, t: Tok, dark: bool, root_id: &str) -> El {
    todo!("sidebar-tree: agent_tree_row")
}
