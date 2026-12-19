//! Terminal command composer history & draft model.
//!
//! Owned by lane `viewer-terminals`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Default)]
pub struct ComposerHistory {
    pub entries: Vec<String>,
    pub cursor: Option<usize>,
}
