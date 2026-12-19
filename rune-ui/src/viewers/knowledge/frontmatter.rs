//! YAML frontmatter parser & tag badge strip for Knowledge docs.
//!
//! Owned by lane `viewer-knowledge`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _raw: &str) -> Option<El> {
    None
}
