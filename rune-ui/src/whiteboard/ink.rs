//! Whiteboard ink engine state & active stroke capture.
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code, unused_imports, unused_variables)]

use super::model::{InkColour, InkStroke, InkTool};

pub fn simplify_points(_pts: &[[f64; 3]], _epsilon: f64) -> Vec<[f64; 3]> {
    todo!("lane whiteboard-ink-send: ink::simplify_points")
}
