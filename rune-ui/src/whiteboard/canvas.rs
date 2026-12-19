//! Infinite pan/zoom Whiteboard canvas compositor.
//!
//! Owned by lane `whiteboard-canvas`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _host: &ViewHost) -> El {
    todo!("lane whiteboard-canvas: Canvas")
}
