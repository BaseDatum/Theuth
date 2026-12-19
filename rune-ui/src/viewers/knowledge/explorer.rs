//! Knowledge Explorer 2-pane screen (`/knowledge`, `/knowledge/*`).
//!
//! Owned by lane `viewer-knowledge`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _path: Option<&str>, _host: &ViewHost) -> El {
    todo!("lane viewer-knowledge: KnowledgeExplorer")
}
