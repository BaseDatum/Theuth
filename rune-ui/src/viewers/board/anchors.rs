//! Board excerpt anchor pills & deep-link builder.
//!
//! Owned by lane `viewer-board`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Debug)]
pub struct BoardAnchor {
    pub id: String,
    pub label: String,
    pub excerpt: String,
}
