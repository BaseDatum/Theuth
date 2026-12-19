//! Notebook Ask result detail viewer (`/notebooks/:id/asks/:askId`).
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _session_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-notebooks: AskView")
}
