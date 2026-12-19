//! Artifact list & detail viewer (delegates content rendering to existing session renderers).
//!
//! Owned by lane `viewer-artifacts`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view_list(_s: &State, _cx: &mut Cx<State>, _host: &ViewHost) -> El {
    todo!("lane viewer-artifacts: Artifacts list view")
}

pub fn view_detail(_s: &State, _cx: &mut Cx<State>, _call_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-artifacts: Artifact detail viewer reusing session/typst/3d/web renderers")
}
