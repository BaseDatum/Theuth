//! Card kind body dispatcher (Sticky, Text, Image, Page, Task, View, Web).
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::Card;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _card: &Card, _lod: LodLevel) -> El {
    todo!("lane whiteboard-cards: bodies::view")
}
