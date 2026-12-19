//! Export menu for notes (Markdown, HTML, PDF, Copy).
//!
//! Owned by lane `viewer-notes`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str) -> El {
    todo!("lane viewer-notes: ExportMenu")
}
