//! `LibraryPopover` (search, New Note/Deck/Whiteboard/Terminal, Recent items, `OpenModeMenu`),
//! expanded Library row, and collapsed rail Library icon trigger.
//!
//! Ports `components/sidebar/LibraryPopover.tsx`.
//! Owned by the `sidebar-library` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, TextEdit, Tx};

use crate::app::State;
use crate::wire::Event;
use crate::wire::types::DocSummary;

/// Active view inside `LibraryPopover`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibrarySubView {
    #[default]
    Main,
    CreateTerminal,
}

/// User-created terminal session remembered by the Library popover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserTerminalItem {
    pub shell: String,
    pub engine: String,
    pub name: String,
    pub created_ms: u64,
}

/// State owned by the `sidebar-library` lane (`State::sidebar.library`).
#[derive(Default)]
pub struct LibraryState {
    pub open: bool,
    pub query: TextEdit,
    pub subview: LibrarySubView,
    pub docs: Vec<DocSummary>,
    pub loading_docs: bool,
    pub user_terminals: Vec<UserTerminalItem>,
    pub creating: bool,
    pub error: Option<String>,
}

/// Kick off initial `doc_list` fetch for Library recent notes & whiteboards.
pub fn start(s: &mut State) {
    todo!("sidebar-library: start")
}

/// Refresh `docs` on `Event::DocumentChanged`.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    todo!("sidebar-library: on_event")
}

/// Expanded sidebar `Library` nav row + anchored `LibraryPopover`.
pub fn library_row(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-library: library_row")
}

/// Collapsed 56 pt rail `Library` icon button + anchored `LibraryPopover`.
pub fn library_rail(s: &State, cx: &mut Cx<State>) -> El {
    todo!("sidebar-library: library_rail")
}

/// Create a free-standing note via `methods::DocCreate` and set status notice (Notes view is unported).
pub fn create_note(s: &mut State, project: Option<String>, tx: &mut Tx) {
    todo!("sidebar-library: create_note")
}
