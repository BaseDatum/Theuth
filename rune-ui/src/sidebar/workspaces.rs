//! Spaces (Workspaces) lens selector row, collapsed rail trigger, popover body, and Space CRUD RPCs.
//!
//! Ports `components/sidebar/Workspaces.tsx` and `lib/lens.ts`.
//! Reads and mutates `s.pickers.lenses` / `s.pickers.active_lens_id` as the single source of truth.
//! Owned by the `sidebar-spaces` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeSet;

use rune::{Cx, El, TextEdit, Tx};

use crate::app::State;
use crate::new_chat::pickers::{Lens, ProjectColorKey};
use crate::wire::Event;

/// State owned by the `sidebar-spaces` lane (`State::sidebar.spaces`).
#[derive(Default)]
pub struct SpacesState {
    pub popover_open: bool,
    pub switcher_open: bool,
    pub editor_open: bool,
    /// `None` = creating a new Space; `Some(id)` = editing an existing Space.
    pub editor_id: Option<String>,
    pub editor_name: TextEdit,
    pub editor_color: Option<ProjectColorKey>,
    pub editor_icon: Option<String>,
    pub editor_projects: BTreeSet<String>,
    pub editor_busy: bool,
    pub editor_error: Option<String>,
    pub show_archived: bool,
    /// Non-`None` when the active space was archived remotely (`(id, name)`).
    pub remote_archived_banner: Option<(String, String)>,
}

/// Kick off initial `workspaces_list(Some(true))` sync if needed.
pub fn start(s: &mut State) {
    todo!("sidebar-spaces: start")
}

/// Handle `Event::AgentWorkspaces` live updates and remote-archived detection.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("sidebar-spaces: on_event")
}

/// Return the currently active `Lens` (falling back to synthesized `Main`).
pub fn active_lens(s: &State) -> Lens {
    todo!("sidebar-spaces: active_lens")
}

/// Switch active Space on this device, fire `methods::WorkspaceFocus`, rebuild session rows,
/// and restore remembered scroll offset for the target Space.
pub fn switch_space(s: &mut State, id: &str, tx: &mut Tx) {
    todo!("sidebar-spaces: switch_space")
}

/// Switch to active Space at `⌘1`..`⌘9` index (`0` = Main, `1..=8` = active custom spaces).
pub fn switch_space_by_index(s: &mut State, index: usize, tx: &mut Tx) -> bool {
    todo!("sidebar-spaces: switch_space_by_index")
}

/// Expanded sidebar Spaces row + `SpacesPopoverBody` popover.
pub fn workspace_row(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-spaces: workspace_row")
}

/// Collapsed 56 pt rail Spaces icon button + popover.
pub fn workspace_rail(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-spaces: workspace_rail")
}
