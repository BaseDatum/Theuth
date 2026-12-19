//! Word count, character count, and reading time helpers for notes.
//!
//! Owned by lane `viewer-notes`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Copy, Debug, Default)]
pub struct NoteStats {
    pub words: usize,
    pub chars: usize,
    pub read_minutes: usize,
}
