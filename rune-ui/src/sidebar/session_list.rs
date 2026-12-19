//! Virtualized `SessionList` (`El::virtual_rows`), remembered scroll offset per Space, and
//! `"N running elsewhere"` pill.
//!
//! Ports `components/sidebar/SessionList.tsx` and `components/sidebar/useRememberedScroll.ts`.
//! Owned by the `sidebar-list` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, Tx};

use crate::app::State;
use crate::sidebar::project_header::ProjectMenuTarget;

/// Scroll viewport element key used by `Tx::scroll_to_y` for remembered scroll restoration.
pub const SESSION_LIST_SCROLL_KEY: &str = "sidebar/session-list-scroll";

/// State owned by the `sidebar-list` lane (`State::sidebar.list`).
#[derive(Default)]
pub struct ListState {
    /// Collapsed project names (`""` = Ungrouped bucket).
    pub collapsed_projects: BTreeSet<String>,
    pub archived_open: bool,
    pub selected_ids: BTreeSet<String>,
    pub anchor_id: Option<String>,
    pub bulk_delete_open: bool,
    pub bulk_busy: bool,
    /// Remembered vertical scroll offset (`y`) per Space id (`useRememberedScroll.ts`).
    pub scroll_by_space: BTreeMap<String, f32>,
    pub project_menu_target: Option<ProjectMenuTarget>,
}

/// Render the virtualized session list (`El::virtual_rows`), loading/error/empty states,
/// `"N running elsewhere"` banner, and shared `ProjectMenu` / `BulkDelete` portals.
pub fn session_list(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-list: session_list")
}

/// Restore the remembered scroll position for `space_id` (or `0.0` when unseen).
pub fn restore_scroll_for_space(s: &mut State, space_id: &str, tx: &mut Tx) {
    todo!("sidebar-list: restore_scroll_for_space")
}
