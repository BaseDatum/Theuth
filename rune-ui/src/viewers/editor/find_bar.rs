//! In-document Find & Replace bar (`⌘F` / `⌘⌥F`).
//!
//! Owned by lane `viewer-editor-chrome`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use super::find_plugin::FindMatch;

#[derive(Default)]
pub struct FindBarState {
    pub open: bool,
    pub replace_open: bool,
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub matches: Vec<FindMatch>,
    pub active_index: usize,
    pub dirty: bool,
}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}

pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(_s: &State, _cx: &mut Cx<State>, _doc_id: &str) -> Option<El> {
    None
}
