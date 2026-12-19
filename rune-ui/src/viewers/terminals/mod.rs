//! Terminals list (`/terminals`), Terminal History viewer (`/terminals/$id`), and live Node
//! Terminal (`/terminal/$engine/$shell` + `TileKind::Terminals`).
//!
//! Ports `crates/desktop/ui/src/components/cloud/{TerminalsList,TerminalHistoryViewer,NodeTerminal,
//! TerminalComposer,terminal-composer-model,format}.ts(x)`.
//! Reuses `crate::term` (`ghostty-term` / `libghostty-vt`) for live PTY/shell rendering and
//! `rune_kit::ansi_log` for recorded history transcript rendering.
//!
//! Owned by lane `viewer-terminals`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod composer_model;
pub mod format;
pub mod node_terminal;
pub mod store;
pub mod terminal_composer;
pub mod terminal_history_viewer;
pub mod terminals_list;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{
    TerminalCommand, TerminalEvent, TerminalInfo, TerminalRecord,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryTab {
    #[default]
    Transcript,
    Commands,
    Timeline,
}

#[derive(Default)]
pub struct HistoryRecordState {
    pub record: Option<TerminalRecord>,
    pub loading: bool,
    pub error: Option<String>,
    pub active_tab: HistoryTab,
    pub transcript_text: String,
    pub commands: Vec<TerminalCommand>,
    pub events: Vec<TerminalEvent>,
    pub search_query: String,
    pub selected_command_seq: Option<u32>,
}

#[derive(Default)]
pub struct TerminalsState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub live_terminals: Vec<TerminalInfo>,
    pub history_records: Vec<TerminalRecord>,
    pub history_open: BTreeMap<String, HistoryRecordState>,
    pub composer_draft: String,
    pub active_stream_handles: BTreeMap<String, u64>,
}

pub fn start(_s: &mut State) {}
pub fn ensure_list_loaded(_s: &mut State) {
    todo!("lane viewer-terminals: methods::TerminalsList + TerminalHistoryList")
}
pub fn ensure_history_loaded(_s: &mut State, _record_id: &str) {
    todo!("lane viewer-terminals: methods::TerminalHistoryGet + Read + Commands + Events")
}
pub fn ensure_node_terminal(_s: &mut State, _engine: &str, _shell: &str, _tx: &mut Tx) {
    todo!("lane viewer-terminals: subscribe_shell / subscribe_pty + crate::term")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    terminals_list::view(s, cx, host)
}
pub fn view_history(
    s: &State,
    cx: &mut Cx<State>,
    record_id: &str,
    hash: Option<&str>,
    host: &ViewHost,
) -> El {
    terminal_history_viewer::view(s, cx, record_id, hash, host)
}
pub fn view_node_terminal(
    s: &State,
    cx: &mut Cx<State>,
    engine: &str,
    shell: &str,
    host: &ViewHost,
) -> El {
    node_terminal::view(s, cx, engine, shell, host)
}
pub fn view_pty_tile(s: &State, cx: &mut Cx<State>, pty_id: &str, host: &ViewHost) -> El {
    node_terminal::view_pty(s, cx, pty_id, host)
}
