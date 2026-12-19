//! Board reading unit / tour step grouping helpers.
//!
//! Owned by lane `viewer-board`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Debug)]
pub struct BoardUnit {
    pub id: String,
    pub title: String,
}
