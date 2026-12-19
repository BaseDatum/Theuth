//! Block editor keyboard shortcuts (bold/italic/code/indent/undo/redo/slash).
//!
//! Owned by lane `viewer-editor-core`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{KeyEvent, Tx};

use crate::app::State;

pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}
