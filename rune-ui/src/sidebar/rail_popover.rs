//! Collapsed rail hover/click popover (`RailPopover`, `PopHeader`, `PopChat`, `PopSubagent`,
//! `PopDesk`, `RailTip`).
//!
//! Ports popover surfaces from `components/sidebar/Rail.tsx`.
//! Owned by the `sidebar-rail` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

/// Single shared `RailPopover` portal mounted by `app_sidebar` beside the collapsed 56 pt rail.
pub fn rail_popover_portal(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-rail: rail_popover_portal")
}
