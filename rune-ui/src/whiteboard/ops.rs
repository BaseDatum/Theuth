//! Atomic Whiteboard board mutation operations & Yjs commit helpers.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;
use super::model::{Card, Frame, InkStroke, Link};

pub fn add_card(_s: &mut State, _doc_id: &str, _card: Card, _tx: &mut Tx) {
    todo!("lane whiteboard-model: ops::add_card")
}

pub fn move_cards(_s: &mut State, _doc_id: &str, _ids: &[String], _dx: f64, _dy: f64, _tx: &mut Tx) {
    todo!("lane whiteboard-model: ops::move_cards")
}

pub fn delete_selection(_s: &mut State, _doc_id: &str, _tx: &mut Tx) {
    todo!("lane whiteboard-model: ops::delete_selection")
}

pub fn add_frame(_s: &mut State, _doc_id: &str, _frame: Frame, _tx: &mut Tx) {
    todo!("lane whiteboard-model: ops::add_frame")
}

pub fn add_link(_s: &mut State, _doc_id: &str, _link: Link, _tx: &mut Tx) {
    todo!("lane whiteboard-model: ops::add_link")
}

pub fn add_ink_stroke(_s: &mut State, _doc_id: &str, _stroke: InkStroke, _tx: &mut Tx) {
    todo!("lane whiteboard-model: ops::add_ink_stroke")
}
