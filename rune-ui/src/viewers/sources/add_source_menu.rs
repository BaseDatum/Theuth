//! Add Source popover/modal (URL, Paste Text, Existing Note/Artifact, Local File).
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _notebook_id: &str) -> Option<El> {
    None
}
