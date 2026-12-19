//! Whiteboard keyboard & pointer input controller.
//!
//! Owned by lane `whiteboard-canvas`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{KeyEvent, Tx};

use crate::app::State;

pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}
