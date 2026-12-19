//! Shared `SessionMenu` dropdown portal (with `Move to project` and `Move to space` submenus),
//! `Delete chat?` confirmation AlertDialog, and session mutation RPC helpers.
//!
//! Ports `SessionMenu`, `ProjectItems`, `SpaceItems`, `DeleteConfirm`, and `useSessionActions`
//! from `components/sidebar/SessionItem.tsx`.
//! Owned by the `sidebar-menu` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, Tx};

use crate::app::State;

/// Identifies which session row opened the shared `SessionMenu` portal.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionMenuTarget {
    pub session_id: String,
    pub anchor_key: String,
    /// Window-point rect `[x, y, 1, 1]` when opened via right-click (`on_secondary_press`).
    pub pointer_rect: Option<[f32; 4]>,
}

/// State owned by the `sidebar-menu` lane (`State::sidebar.menu`).
#[derive(Default)]
pub struct MenuState {
    pub open_target: Option<SessionMenuTarget>,
    pub delete_confirm_id: Option<String>,
    pub busy: bool,
}

/// Open the shared session context/ellipsis menu for `target`.
pub fn open_session_menu(s: &mut State, target: SessionMenuTarget) {
    s.sidebar.menu.open_target = Some(target);
}

/// Close the shared session menu if open.
pub fn close_session_menu(s: &mut State) {
    s.sidebar.menu.open_target = None;
}

/// Single shared `SessionMenu` portal mounted outside `El::virtual_rows`.
pub fn session_menu_portal(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-menu: session_menu_portal")
}

/// `Delete chat?` confirmation dialog mounted at sidebar root.
pub fn delete_session_dialog(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-menu: delete_session_dialog")
}

/// Pin or unpin a session via `methods::PinSession` (with optimistic update).
pub fn toggle_pin_session(s: &mut State, id: String, pinned: bool) {
    todo!("sidebar-menu: toggle_pin_session")
}

/// Archive or unarchive a session via `methods::ArchiveSession` (with optimistic update).
pub fn toggle_archive_session(s: &mut State, id: String, archived: bool) {
    todo!("sidebar-menu: toggle_archive_session")
}

/// Permanently delete a session via `methods::DeleteSession` and navigate away if currently open.
pub fn delete_session_now(s: &mut State, id: String, tx: &mut Tx) {
    todo!("sidebar-menu: delete_session_now")
}

/// Move a session to `project` (`None` = Ungrouped) via `methods::SetSessionProject`.
pub fn move_session_to_project(s: &mut State, id: String, project: Option<String>) {
    todo!("sidebar-menu: move_session_to_project")
}

/// Archive finished subagents under `root_id` via `methods::ArchiveFinishedSubagents`.
pub fn archive_finished_subagents(s: &mut State, root_id: String) {
    todo!("sidebar-menu: archive_finished_subagents")
}

/// Take ownership of a remote-owned session via `methods::SessionTake`.
pub fn take_session(s: &mut State, id: String) {
    todo!("sidebar-menu: take_session")
}
