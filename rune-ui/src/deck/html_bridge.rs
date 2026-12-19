//! JS <-> Rust `postMessage` bridge for interactive HTML Deck sections.
//!
//! Owned by lane `deck-sections`.

#![allow(dead_code, unused_imports, unused_variables)]

pub const BRIDGE_BOOTSTRAP_JS: &str = "window.theuth = window.theuth || {};";
