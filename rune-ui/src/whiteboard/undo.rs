//! Local Whiteboard undo/redo history stack.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Debug, Default)]
pub struct UndoHistory {
    pub undo_snapshots: Vec<Vec<u8>>,
    pub redo_snapshots: Vec<Vec<u8>>,
}
