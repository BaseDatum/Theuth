//! Two-register Board reader shell (TOC, prose/wide sections, tour bar, side pane).
//!
//! Owned by lane `viewer-board`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;

pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str) -> El {
    todo!("lane viewer-board: BoardReader")
}
