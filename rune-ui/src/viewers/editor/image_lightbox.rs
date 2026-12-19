//! Fullscreen image lightbox for document image blocks.
//!
//! Owned by lane `viewer-editor-chrome`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

#[derive(Default)]
pub struct ImageLightboxState {
    pub open: bool,
    pub images: Vec<(String, String)>,
    pub index: usize,
}

pub fn view(_s: &State, _cx: &mut Cx<State>) -> Option<El> {
    None
}
