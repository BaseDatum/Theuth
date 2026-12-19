//! Collapsible `ProjectHeader` row (rendered inside `El::virtual_rows`) and shared
//! `ProjectMenu` dropdown portal (edit style, new chat in project, add/remove space).
//!
//! Ports `ProjectHeader` and `ProjectMenu` from `components/sidebar/SessionList.tsx`.
//! Owned by the `sidebar-list` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::theme::Tok;

/// Anchor target for the shared `ProjectMenu` portal outside `El::virtual_rows`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMenuTarget {
    pub name: String,
    pub anchor_key: String,
}

/// Render a collapsible project bucket header (`name = None` for `Ungrouped`) inside `virtual_rows`.
pub fn project_header_row(
    s: &State,
    t: Tok,
    dark: bool,
    name: Option<&str>,
    count: usize,
    running: usize,
    collapsed: bool,
) -> El {
    todo!("sidebar-list: project_header_row")
}

/// Single shared `ProjectMenu` portal mounted outside `El::virtual_rows`.
pub fn project_menu_portal(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-list: project_menu_portal")
}
