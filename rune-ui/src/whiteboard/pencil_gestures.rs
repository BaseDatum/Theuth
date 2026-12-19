//! Pencil gesture recognizers (circle-to-select, scratch-out-to-erase, hold-to-line).
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PencilGesture {
    None,
    CircleSelect,
    ScratchOut,
    StraightLine,
}

pub fn classify_stroke(_pts: &[[f64; 3]]) -> PencilGesture {
    PencilGesture::None
}
