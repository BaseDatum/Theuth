//! Syntax-highlighted code block using `rune_kit::CodeEditor`.
//!
//! Owned by lane `viewer-editor-core`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;
use super::blocks::DocBlock;

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str, _block: &DocBlock, _editable: bool) -> El {
    todo!("lane viewer-editor-core: CodeBlock")
}
