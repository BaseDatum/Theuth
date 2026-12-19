//! 3-column Notebook workspace (`/notebooks/:id`).
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(_s: &State, _cx: &mut Cx<State>, _notebook_id: &str, _host: &ViewHost) -> El {
    todo!("lane viewer-notebooks: NotebookPage (Sources | Notes/NotePane | Chat)")
}
