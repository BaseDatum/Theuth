//! Whiteboards index list (`/whiteboards`).
//!
//! Owned by lane `whiteboard-chrome`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _host: &ViewHost) -> El {
    todo!("lane whiteboard-chrome: WhiteboardsList")
}
