//! Multi-select action bar pinned below `SessionList` and bulk-delete confirmation dialog.
//!
//! Ports `SelectBar` and bulk archive/delete confirm dialog from `SessionList.tsx`.
//! Owned by the `sidebar-list` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

/// Pinned footer bar shown when `s.sidebar.list.selected_ids` is non-empty (`N selected`, Clear, Archive/Unarchive, Delete).
pub fn select_bar(s: &State, cx: &mut Cx<State>) -> Option<El> {
    todo!("sidebar-list: select_bar")
}

/// Confirmation dialog for bulk-deleting `selected_ids`.
pub fn bulk_delete_dialog(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-list: bulk_delete_dialog")
}
