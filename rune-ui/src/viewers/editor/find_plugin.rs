//! Document block search matcher & replace engine.
//!
//! Owned by lane `viewer-editor-chrome`.

#![allow(dead_code, unused_imports, unused_variables)]

use super::blocks::DocBlock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindMatch {
    pub block_id: String,
    pub start: usize,
    pub end: usize,
}

pub fn find_matches(
    _blocks: &[DocBlock],
    _query: &str,
    _case_sensitive: bool,
    _whole_word: bool,
) -> Vec<FindMatch> {
    todo!("lane viewer-editor-chrome: findPlugin")
}
