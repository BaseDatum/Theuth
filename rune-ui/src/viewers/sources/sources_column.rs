//! Notebook Sources left column (`280px`).
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _notebook_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-sources: SourcesColumn")
}
