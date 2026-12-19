//! Meeting Control Center (live recording + completed review dispatcher, `/meetings/:id`).
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _meeting_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-meetings: ControlCenter")
}
