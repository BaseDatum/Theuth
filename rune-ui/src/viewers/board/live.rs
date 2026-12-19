//! Live agent editing status & presence badge for Boards.
//!
//! Owned by lane `viewer-board`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_live_pill(_s: &State, _cx: &mut Cx<State>, _doc_id: &str) -> Option<El> {
    None
}
