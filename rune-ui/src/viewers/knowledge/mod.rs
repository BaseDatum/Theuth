//! Knowledge Explorer (`/knowledge`, `/knowledge/$`): tree sidebar (`rune_kit::Tree`), markdown
//! document viewer, frontmatter, editor (`rune_kit::CodeEditor`), history diff, backlinks, search.
//!
//! Ports `crates/desktop/ui/src/components/knowledge/*` and `routes/knowledge*.tsx`.
//!
//! Owned by lane `viewer-knowledge`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod backlinks;
pub mod document;
pub mod editor;
pub mod explorer;
pub mod frontmatter;
pub mod history;
pub mod new_doc_dialog;
pub mod search_box;
pub mod status;
pub mod tree;

use std::collections::BTreeSet;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{Concept, Hit, Revision};

#[derive(Default)]
pub struct KnowledgeState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list_error: Option<String>,
    pub docs: Vec<Concept>,
    pub expanded_dirs: BTreeSet<String>,
    pub selected_path: Option<String>,
    pub current_doc: Option<Concept>,
    pub doc_loading: bool,
    pub editing: bool,
    pub editor_draft: String,
    pub dirty: bool,
    pub saving: bool,
    pub history_open: bool,
    pub history: Vec<Revision>,
    pub selected_revision: Option<String>,
    pub backlinks_open: bool,
    pub search_query: String,
    pub search_hits: Vec<Hit>,
    pub searching: bool,
    pub syncing: bool,
    pub new_dialog_open: bool,
    pub new_path_draft: String,
    pub new_title_draft: String,
}

pub fn start(_s: &mut State) {}
pub fn ensure_loaded(_s: &mut State, _path: Option<&str>) {
    todo!("lane viewer-knowledge: methods::KnowledgeList + KnowledgeGet")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(s: &State, cx: &mut Cx<State>, path: Option<&str>, host: &ViewHost) -> El {
    explorer::view(s, cx, path, host)
}
