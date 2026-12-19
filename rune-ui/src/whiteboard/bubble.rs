//! Contextual floating selection action bubble above selected Whiteboard cards.
//!
//! Owned by lane `whiteboard-chrome`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str) -> Option<El> {
    None
}
