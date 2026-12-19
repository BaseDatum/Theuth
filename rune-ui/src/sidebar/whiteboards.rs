//! Whiteboard row helpers and `methods::WhiteboardCreate` action for `LibraryPopover`.
//!
//! Ports `components/sidebar/Whiteboards.tsx`.
//! Owned by the `sidebar-library` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

/// Create a new whiteboard via `methods::WhiteboardCreate` and record a status notice
/// (Whiteboard canvas view is unported).
pub fn create_whiteboard(s: &mut State, project: Option<String>, tx: &mut Tx) {
    todo!("sidebar-library: create_whiteboard")
}
