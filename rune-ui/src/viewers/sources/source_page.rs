//! Standalone source detail viewer (`/sources/:id`).
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _source_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-sources: SourcePage")
}
