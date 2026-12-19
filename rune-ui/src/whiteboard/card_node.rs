//! Whiteboard card node chrome (selection ring, 8 resize handles, 4 ports, shimmer).
//!
//! Owned by lane `whiteboard-canvas`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use super::lod::LodLevel;
use super::model::Card;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _card: &Card, _lod: LodLevel) -> El {
    todo!("lane whiteboard-canvas: CardNode")
}
