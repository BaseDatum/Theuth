//! Whiteboard coloured frame container node.
//!
//! Owned by lane `whiteboard-canvas`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use super::model::Frame;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _frame: &Frame) -> El {
    todo!("lane whiteboard-canvas: FrameNode")
}
