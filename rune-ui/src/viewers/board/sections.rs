//! Board section parser & outline structure from Yjs blocks.
//!
//! Owned by lane `viewer-board`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Debug)]
pub struct BoardSection {
    pub id: String,
    pub title: String,
    pub level: u8,
}
