//! Document page wrapper combining editor, formatting toolbar, find bar, and lightbox.
//!
//! Owned by lane `viewer-editor-core`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-editor-core: DocumentPage")
}
