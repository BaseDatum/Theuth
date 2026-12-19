//! Note/Board detail page shell (header, outline, chat panel, editor/board switch).
//!
//! Owned by lane `viewer-notes`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use crate::library::router::ViewHost;

pub fn view(
    _s: &State,
    _cx: &mut Cx<State>,
    _doc_id: &str,
    _edit: bool,
    _notebook_id: Option<&str>,
    _host: &ViewHost,
) -> El {
    todo!("lane viewer-notes: NotePage")
}
