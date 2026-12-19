//! Top-level Whiteboard view shell (canvas + floating header, tool dock, selection bubble, composer).
//!
//! Owned by lane `whiteboard-chrome`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _host: &ViewHost) -> El {
    todo!("lane whiteboard-chrome: WhiteboardView")
}
