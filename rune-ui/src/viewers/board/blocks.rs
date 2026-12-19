//! Rich Board block renderer (prose, wide diagrams, callouts, surfaces).
//!
//! Owned by lane `viewer-board`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_blocks(_s: &State, _cx: &mut Cx<State>, _doc_id: &str) -> El {
    todo!("lane viewer-board: blocks")
}
