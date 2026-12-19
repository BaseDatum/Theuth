//! Notes list, Note page chrome, version history, outline, note chat, export, move, and stats.
//!
//! Ports `crates/desktop/ui/src/components/notes/*` and `routes/notes*.tsx`.
//! Delegates block editing to `crate::viewers::editor` and board reading to `crate::viewers::board`.
//!
//! Owned by lane `viewer-notes`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod chat_picker;
pub mod create;
pub mod export_menu;
pub mod groups;
pub mod move_note;
pub mod note_chat;
pub mod note_outline;
pub mod note_page;
pub mod notes_list;
pub mod server_chip;
pub mod stats;
pub mod wide_layout;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{DocSummary, SnapshotInfo};

#[derive(Default)]
pub struct NoteViewUi {
    pub editing_board: bool,
    pub outline_open: bool,
    pub history_open: bool,
    pub chat_open: bool,
    pub wide_layout: bool,
    pub title_draft: Option<String>,
    pub snapshots: Vec<SnapshotInfo>,
    pub preview_snapshot_id: Option<String>,
    pub preview_markdown: Option<String>,
    pub export_menu_open: bool,
    pub move_dialog_open: bool,
    pub delete_confirm: bool,
}

#[derive(Default)]
pub struct NotesState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list_error: Option<String>,
    pub docs: Vec<DocSummary>,
    pub list_query: String,
    pub by_id: BTreeMap<String, NoteViewUi>,
}

pub fn start(_s: &mut State) {}
pub fn ensure_list_loaded(_s: &mut State) {
    todo!("lane viewer-notes: methods::DocList")
}
pub fn ensure_loaded(_s: &mut State, _doc_id: &str, _tx: &mut Tx) {
    todo!("lane viewer-notes: doc_sync::ensure_open + doc_snapshots")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    notes_list::view(s, cx, host)
}
pub fn view_detail(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    edit: bool,
    notebook_id: Option<&str>,
    host: &ViewHost,
) -> El {
    note_page::view(s, cx, doc_id, edit, notebook_id, host)
}
