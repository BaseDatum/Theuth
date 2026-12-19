//! Reusable "Add to Whiteboard" destination modal dialog.
//!
//! Owned by lane `whiteboard-chrome`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_dialog(_s: &State, _cx: &mut Cx<State>) -> Option<El> {
    None
}
