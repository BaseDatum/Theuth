//! Single source card inside `SourcesColumn`.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::wire::types::RpcComposeSource;

pub fn view(_s: &State, _cx: &mut Cx<State>, _source: &RpcComposeSource) -> El {
    todo!("lane viewer-sources: SourceCard")
}
