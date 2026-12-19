//! Collapsed 56 pt icon rail section icons (`RailSections`, `RailDesks`).
//!
//! Ports `components/sidebar/Rail.tsx` (rail icon column + hover-dwell state).
//! Owned by the `sidebar-rail` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

/// Identifies which section popover is open beside the collapsed 56 pt icon rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailPopoverKind {
    Active,
    Pinned,
    /// `None` = Ungrouped bucket.
    Project(Option<String>),
    RunningElsewhere,
    /// Roster agent name for `PopDesk`.
    Desk(String),
}

/// State owned by the `sidebar-rail` lane (`State::sidebar.rail`).
#[derive(Default)]
pub struct RailState {
    pub open_popover: Option<RailPopoverKind>,
    pub hover_candidate: Option<RailPopoverKind>,
    pub hover_since_ms: u64,
    pub show_all_projects: bool,
    pub tip_text: Option<String>,
}

/// Render the rail's Active, Pinned, per-project, Ungrouped, and RunningElsewhere section icons.
pub fn rail_sections(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-rail: rail_sections")
}

/// Render the rail's roster-agent desk icons (`None` when no roster agents exist).
pub fn rail_desks(s: &State, cx: &mut Cx<State>) -> Option<El> {
    todo!("sidebar-rail: rail_desks")
}

/// Tick the 120 ms hover-dwell timer so hovering a rail section opens its popover smoothly.
pub fn poll(s: &mut State, now_ms: u64) -> bool {
    todo!("sidebar-rail: poll")
}

/// Close any open rail popover and clear pending hover state.
pub fn close_popover(s: &mut State) {
    s.sidebar.rail.open_popover = None;
    s.sidebar.rail.hover_candidate = None;
}
