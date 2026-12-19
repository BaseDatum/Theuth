//! Live sync & peer/agent presence chip for a note.
//!
//! Owned by lane `viewer-notes`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str) -> El {
    todo!("lane viewer-notes: ServerChip")
}
