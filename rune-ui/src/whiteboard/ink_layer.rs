//! Whiteboard `rune::Canvas` ink layer (committed strokes + live stroke overlay).
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use super::model::Viewport;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _vp: Viewport) -> El {
    todo!("lane whiteboard-ink-send: InkLayer")
}
