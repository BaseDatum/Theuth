//! Single indented subagent row (`SubagentRow` in `components/sidebar/AgentTree.tsx`).
//!
//! Renders `8 + depth * 12` pt indent, live status dot / indicator, truncated peer name,
//! observed source tag (`ACP` / `opencode` / `omp task`) or stream tag (`s1`), short model,
//! `cost_short`, and `ago` age.
//! Owned by the `sidebar-tree` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::El;

use crate::app::State;
use crate::theme::Tok;
use crate::wire::types::{AgentInfo, CostBucket};

/// Render one indented `SubagentRow` (`h-7` = 28 pt) inside `AgentTree`.
pub fn subagent_row(
    s: &State,
    t: Tok,
    dark: bool,
    agent: &AgentInfo,
    cost: Option<&CostBucket>,
    depth: usize,
) -> El {
    todo!("sidebar-tree: subagent_row")
}
