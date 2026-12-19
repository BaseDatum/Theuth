//! Brief summary card component.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::wire::types::Brief;

pub fn view(_s: &State, _cx: &mut Cx<State>, _brief: &Brief) -> El {
    todo!("lane viewer-meetings: BriefCard")
}
