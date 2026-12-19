//! Primary Yjs rich block editor component.
//!
//! Owned by lane `viewer-editor-core`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _editable: bool) -> El {
    todo!("lane viewer-editor-core: Editor (single focused block TextArea + lightweight inactive blocks)")
}
