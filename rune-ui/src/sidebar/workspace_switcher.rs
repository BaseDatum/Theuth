//! `WorkspaceSwitcherDialog` and `SpaceEditorDialog` (create/edit/archive/restore/delete Space).
//!
//! Ports `components/sidebar/WorkspaceSwitcher.tsx`.
//! Owned by the `sidebar-spaces` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

/// Space switcher modal dialog (`WorkspaceSwitcherDialog`).
pub fn workspace_switcher_dialog(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-spaces: workspace_switcher_dialog")
}

/// Create / edit Space modal dialog (name, mineral colour, icon, project checkboxes, archive/delete).
pub fn space_editor_dialog(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-spaces: space_editor_dialog")
}
