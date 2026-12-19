//! Notebooks (`/notebooks`, `/notebooks/$id`, `/ask/$session`): 3-column workbench (Sources, Notes,
//! Chat), overviews, Ask dialog/view, note pane, guest view, header actions.
//!
//! Ports `crates/desktop/ui/src/components/notebooks/*`.
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod ask_dialog;
pub mod ask_view;
pub mod chat_column;
pub mod header_actions;
pub mod note_pane;
pub mod notebook_guest;
pub mod notebook_page;
pub mod notebooks_list;
pub mod notes_column;
pub mod overviews_section;
pub mod store;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{NotebookDetail, Notebook};

#[derive(Default)]
pub struct NotebooksState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list_error: Option<String>,
    pub list: Vec<Notebook>,
    pub details: BTreeMap<String, NotebookDetail>,
    pub active_note_id: Option<String>,
    pub ask_dialog_open: bool,
    pub ask_draft: String,
    pub ask_selected_sources: Vec<String>,
    pub chat_draft: String,
    pub creating: bool,
    pub create_title_draft: String,
}

pub fn start(_s: &mut State) {}
pub fn ensure_list_loaded(_s: &mut State) {
    todo!("lane viewer-notebooks: methods::NotebookList")
}
pub fn ensure_loaded(_s: &mut State, _notebook_id: &str) {
    todo!("lane viewer-notebooks: methods::NotebookGet")
}
pub fn ensure_ask_loaded(_s: &mut State, _session_id: &str) {
    todo!("lane viewer-notebooks: load ask session")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    notebooks_list::view(s, cx, host)
}
pub fn view_detail(s: &State, cx: &mut Cx<State>, notebook_id: &str, host: &ViewHost) -> El {
    notebook_page::view(s, cx, notebook_id, host)
}
pub fn view_ask(s: &State, cx: &mut Cx<State>, session_id: &str, host: &ViewHost) -> El {
    ask_view::view(s, cx, session_id, host)
}
