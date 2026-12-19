//! `SessionItem` row rendering (1-row & 2-row), activity/pending/subagent badges,
//! mesh/machine chips, and inline `SessionEdit` rename input.
//!
//! Ports `components/sidebar/SessionItem.tsx` (excluding `SessionMenu` / `Delete` dialog).
//! Owned by the `sidebar-item` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{El, TextEdit, Tx};

use crate::app::State;
use crate::theme::Tok;

/// State owned by the `sidebar-item` lane (`State::sidebar.item`).
#[derive(Default)]
pub struct ItemState {
    /// Session id currently undergoing inline title rename (`SessionEdit`).
    pub editing_id: Option<String>,
    pub edit_title: TextEdit,
}

/// Render one session row inside `El::virtual_rows` (receives `Tok` + `dark`, no `Cx`).
pub fn session_item_row(
    s: &State,
    t: Tok,
    dark: bool,
    session_id: &str,
    in_active: bool,
    lingering: bool,
) -> El {
    todo!("sidebar-item: session_item_row")
}

/// Begin inline rename for `session_id`, seeding `edit_title` and focusing the input.
pub fn start_rename(s: &mut State, session_id: &str, current_title: &str, tx: &mut Tx) {
    todo!("sidebar-item: start_rename")
}

/// Commit the active inline rename via `methods::RenameSession` and exit edit mode.
pub fn commit_rename(s: &mut State, tx: &mut Tx) {
    todo!("sidebar-item: commit_rename")
}

/// Cancel the active inline rename without saving.
pub fn cancel_rename(s: &mut State) {
    todo!("sidebar-item: cancel_rename")
}
