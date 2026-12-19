//! Meeting header action buttons (Export, Send to chat, Delete).
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _meeting_id: &str) -> El {
    todo!("lane viewer-meetings: Actions")
}
