//! Clickable source session pill for an artifact.
//!
//! Owned by lane `viewer-artifacts`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _session_id: &str) -> El {
    todo!("lane viewer-artifacts: SessionLabel")
}
