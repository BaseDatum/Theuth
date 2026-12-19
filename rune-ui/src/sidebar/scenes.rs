//! Headless inspection scene fixtures for Surface 2 (left sidebar).
//!
//! Registered in `crate::scenes::SCENES` as `sidebar-open`, `sidebar-open-dark`, and `sidebar-rail`.
//! Owned by the `sidebar-shell` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use crate::app::State;

/// Light-mode desktop scene with the expanded left sidebar populated with sample sessions,
/// projects, active/running + pinned rows, an expanded subagent tree, desks, pinned decks,
/// spaces, attention count, and archived bucket.
pub fn scene_sidebar_open(s: &mut State) {
    todo!("sidebar-shell: scene_sidebar_open")
}

/// Dark-mode counterpart of `scene_sidebar_open`.
pub fn scene_sidebar_open_dark(s: &mut State) {
    todo!("sidebar-shell: scene_sidebar_open_dark")
}

/// Light-mode desktop scene with the sidebar collapsed into the 56 pt icon rail.
pub fn scene_sidebar_rail(s: &mut State) {
    todo!("sidebar-shell: scene_sidebar_rail")
}
