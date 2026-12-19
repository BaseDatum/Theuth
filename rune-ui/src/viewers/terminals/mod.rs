//! Terminal viewers — `/terminals`, `/terminals/:id`, `/terminal/:engine/:shell`, and live PTY
//! tiles (`TileKind::Terminals`).
//!
//! Frozen seam consumed by `crate::viewers::mod`, `crate::library::router`, and
//! `crate::panes::tiles::kinds::terminals`.
//!
//! Owned by lane `viewer-terminals`.

pub mod composer_model;
pub mod format;
pub mod node_terminal;
pub mod store;
pub mod terminal_composer;
pub mod terminal_history_viewer;
pub mod terminals_list;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rune::{Cx, El, Key, KeyEvent, TextEdit, Tx};

use crate::app::{Route, State};
use crate::bg::wake_keys;
use crate::composer_meta::money::now_ms;
use crate::library::router::{LibraryRoute, ViewHost, parse_view_path};
use crate::wire;
use crate::wire::types::{
    ReadStream, TerminalCommand, TerminalEvent, TerminalInfo, TerminalReadPage, TerminalRecord,
    TerminalState,
};

/// Active tab inside [`terminal_history_viewer`].
///
/// Frozen enum kept verbatim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryTab {
    #[default]
    Transcript,
    Commands,
    Timeline,
}

/// Per-record viewer state for `/terminals/:id`.
///
/// All frozen `pub` fields are preserved verbatim.
#[derive(Clone, Debug)]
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

    // Extended interactive viewer state (all defaulted cleanly in `Default`).
    pub stream: ReadStream,
    pub offset: Option<u64>,
    pub command_filter: Option<u32>,
    pub grep_input: TextEdit,
    pub grep_applied: String,
    pub read_page: Option<TerminalReadPage>,
    pub read_loading: bool,
    pub read_error: Option<String>,
    pub commands_loading: bool,
    pub commands_error: Option<String>,
    pub events_loading: bool,
    pub events_error: Option<String>,
    pub events_remote_offline: bool,
    pub highlight_line: Option<u32>,
    pub highlight_cmd: Option<u32>,
    pub applied_hash: Option<String>,
    pub pin_busy: bool,
    pub delete_busy: bool,
    pub copied_link_until_ms: Option<u64>,
    pub copied_transcript_until_ms: Option<u64>,
    pub now_ms: i64,
}

impl Default for HistoryRecordState {
    fn default() -> Self {
        Self {
            record: None,
            loading: false,
            error: None,
            active_tab: HistoryTab::Transcript,
            transcript_text: String::new(),
            commands: Vec::new(),
            events: Vec::new(),
            search_query: String::new(),
            selected_command_seq: None,
            stream: ReadStream::Plain,
            offset: None,
            command_filter: None,
            grep_input: TextEdit::default(),
            grep_applied: String::new(),
            read_page: None,
            read_loading: false,
            read_error: None,
            commands_loading: false,
            commands_error: None,
            events_loading: false,
            events_error: None,
            events_remote_offline: false,
            highlight_line: None,
            highlight_cmd: None,
            applied_hash: None,
            pin_busy: false,
            delete_busy: false,
            copied_link_until_ms: None,
            copied_transcript_until_ms: None,
            now_ms: 0,
        }
    }
}

/// Top-level state for all terminal views (`State::viewers.terminals`).
///
/// All frozen `pub` fields are preserved verbatim.
#[derive(Clone, Debug, Default)]
pub struct TerminalsState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub live_terminals: Vec<TerminalInfo>,
    pub history_records: Vec<TerminalRecord>,
    pub history_open: BTreeMap<String, HistoryRecordState>,
    pub composer_draft: String,
    pub active_stream_handles: BTreeMap<String, u64>,

    // Extended list, live terminal, and docked composer state.
    pub list_error: Option<String>,
    pub history_list_loaded: bool,
    pub history_list_loading: bool,
    pub history_list_error: Option<String>,
    pub launch_pending_node: Option<String>,
    pub launch_error: Option<String>,
    pub confirm_end: Option<store::UserTerminal>,
    pub ending_keys: BTreeSet<String>,
    pub user_terminals: Vec<store::UserTerminal>,
    pub terminal_prefs: BTreeMap<String, store::TerminalSessionPrefs>,
    pub live_nodes: BTreeMap<String, node_terminal::LiveTerminalEntry>,
    pub composer_editors: BTreeMap<String, TextEdit>,
    pub composer_histories: BTreeMap<String, composer_model::ComposerHistory>,
    pub composer_busy: BTreeSet<String>,
    pub composer_reply: BTreeMap<String, terminal_composer::ComposerReply>,
    pub composer_session_menu: Option<String>,
    pub list_filter: terminals_list::ListFilterTab,
}

/// Lifecycle startup hook (`crate::viewers::start`).
pub fn start(_s: &mut State) {}

/// Ensure `/terminals` list data (live + history) is loaded.
pub fn ensure_list_loaded(s: &mut State) {
    if !s.viewers.terminals.list_loaded && !s.viewers.terminals.list_loading {
        store::refresh(s);
    } else if !s.viewers.terminals.list_loading {
        // Refresh live status on re-entry so running/exited badges stay current.
        store::refresh_live_only(s);
    }
}

/// Ensure `/terminals/:id` history viewer data is loaded.
pub fn ensure_history_loaded(s: &mut State, record_id: &str) {
    if record_id.trim().is_empty() {
        return;
    }
    let needs_load = match s.viewers.terminals.history_open.get(record_id) {
        None => true,
        Some(st) => st.record.is_none() && !st.loading && st.error.is_none(),
    };
    if needs_load {
        store::fetch_history_all(s, record_id);
    }
}

/// Ensure `/terminal/:engine/:shell` live terminal stream is subscribed.
pub fn ensure_node_terminal(s: &mut State, engine: &str, shell: &str, tx: &mut Tx) {
    node_terminal::ensure_node_terminal(s, engine, shell, tx);
}

/// Handle global RPC events relevant to terminals (`ArtifactPtyViewOpened`, `RpcStream`).
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    match ev {
        wire::Event::ArtifactPtyViewOpened(opened) => {
            // Refresh live terminal inventory whenever a new PTY view opens.
            if s.viewers.terminals.list_loaded {
                store::refresh_live_only(s);
            }
            if opened.owner_terminal.unwrap_or(false) && !opened.job.is_empty() {
                let engine = opened.engine.as_deref().unwrap_or("");
                let key = store::terminal_key(engine, &opened.job);
                if !s
                    .viewers
                    .terminals
                    .user_terminals
                    .iter()
                    .any(|t| store::terminal_key(&t.engine, &t.shell) == key)
                {
                    let eng_name = store::node_display_name(s, engine);
                    s.viewers.terminals.user_terminals.insert(
                        0,
                        store::UserTerminal {
                            engine: engine.to_owned(),
                            engine_name: eng_name,
                            shell: opened.job.clone(),
                            name: opened
                                .name
                                .clone()
                                .filter(|n| !n.trim().is_empty())
                                .unwrap_or_else(|| opened.title.clone()),
                            created_at: now_ms(),
                            state: if opened.running {
                                "running".to_owned()
                            } else {
                                "settled".to_owned()
                            },
                            cwd: String::new(),
                            command: String::new(),
                            secs: 0,
                            exit_code: None,
                            live: opened.running,
                        },
                    );
                }
            }
            tx.instant();
        }
        wire::Event::AgentEvents(wire::types::AgentEvent::TurnFinished { session, .. }) => {
            terminal_composer::on_turn_finished(s, session);
        }
        wire::Event::AgentEvents(wire::types::AgentEvent::TextDelta { session, text, .. }) => {
            terminal_composer::on_text_delta(s, session, text);
        }
        _ => {}
    }
}

/// Active polling hook (`crate::viewers::poll`).
///
/// Strictly arms `wake_keys::TERMINAL_POLL` ONLY when:
/// 1. A live terminal has a pending debounced resize (`64ms`) or active periodic cwd check, OR
/// 2. A mounted history record is currently `TerminalState::Running` (1s elapsed duration tick), OR
/// 3. A transient copy-confirmation icon timer is counting down.
///
/// Idle history views NEVER poll: when no deadline is active, `TERMINAL_POLL` is cancelled.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let now = now_ms();
    let mut changed = false;
    let mut next_wake_ms: Option<u64> = None;

    // 1. Flush debounced PTY / shell resizes on live terminals.
    let (resize_changed, resize_next_ms) = node_terminal::poll_resizes(s, now);
    changed |= resize_changed;
    if let Some(ms) = resize_next_ms {
        next_wake_ms = Some(next_wake_ms.map_or(ms, |cur| cur.min(ms)));
    }

    // 2. Check mounted history records (active route or open view tiles) for running tick or
    //    transient copy-feedback expiry.
    let mounted_history_ids = mounted_history_record_ids(s);
    for rid in &mounted_history_ids {
        if let Some(st) = s.viewers.terminals.history_open.get_mut(rid) {
            if let Some(until) = st.copied_link_until_ms {
                if now >= until {
                    st.copied_link_until_ms = None;
                    changed = true;
                } else {
                    let rem = until.saturating_sub(now).max(16);
                    next_wake_ms = Some(next_wake_ms.map_or(rem, |cur| cur.min(rem)));
                }
            }
            if let Some(until) = st.copied_transcript_until_ms {
                if now >= until {
                    st.copied_transcript_until_ms = None;
                    changed = true;
                } else {
                    let rem = until.saturating_sub(now).max(16);
                    next_wake_ms = Some(next_wake_ms.map_or(rem, |cur| cur.min(rem)));
                }
            }
            if st
                .record
                .as_ref()
                .is_some_and(|r| r.state == TerminalState::Running)
            {
                let now_i64 = now as i64;
                if now_i64.saturating_sub(st.now_ms) >= 950 {
                    st.now_ms = now_i64;
                    changed = true;
                }
                next_wake_ms = Some(next_wake_ms.map_or(1_000, |cur| cur.min(1_000)));
            }
        }
    }

    if let Some(ms) = next_wake_ms {
        tx.wake_after_key(wake_keys::TERMINAL_POLL, Duration::from_millis(ms));
    } else {
        tx.cancel_wake(wake_keys::TERMINAL_POLL);
    }

    changed
}

/// Collect history record IDs currently mounted in the main window or in any open Trellis tile.
fn mounted_history_record_ids(s: &State) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    if let Route::View(path) = &s.route
        && let LibraryRoute::TerminalHistory { record_id, .. } = parse_view_path(path)
    {
        ids.insert(record_id);
    }
    for tile in s.panes.tiles.values() {
        if tile.kind == crate::panes::TileKind::View
            && let Some(path) = tile.props.get("path").and_then(|v| v.as_str())
            && let LibraryRoute::TerminalHistory { record_id, .. } = parse_view_path(path)
        {
            ids.insert(record_id);
        }
    }
    ids
}

/// Global keyboard hook (`crate::viewers::on_key`).
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if k.key == Key::Escape {
        if s.viewers.terminals.confirm_end.is_some() {
            s.viewers.terminals.confirm_end = None;
            tx.instant();
            return true;
        }
        if s.viewers.terminals.composer_session_menu.is_some() {
            s.viewers.terminals.composer_session_menu = None;
            tx.instant();
            return true;
        }
    }
    false
}

/// Render `/terminals` (Launch terminal on + Live Terminals + Terminal History).
pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    terminals_list::view(s, cx, host)
}

/// Render `/terminals/:id` (`TerminalHistoryViewer`).
pub fn view_history(
    s: &State,
    cx: &mut Cx<State>,
    record_id: &str,
    hash: Option<&str>,
    host: &ViewHost,
) -> El {
    terminal_history_viewer::view(s, cx, record_id, hash, host)
}

/// Render `/terminal/:engine/:shell` (`NodeTerminal` + docked `TerminalComposer`).
pub fn view_node_terminal(
    s: &State,
    cx: &mut Cx<State>,
    engine: &str,
    shell: &str,
    host: &ViewHost,
) -> El {
    node_terminal::view(s, cx, engine, shell, host)
}

/// Render a live PTY tile (`TileKind::Terminals`).
pub fn view_pty_tile(s: &State, cx: &mut Cx<State>, pty_id: &str, host: &ViewHost) -> El {
    node_terminal::view_pty(s, cx, pty_id, host)
}
