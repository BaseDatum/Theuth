//! Part B — Live session view, virtualized transcript, header/panels/banners, and every card/block/fence.
//!
//! Frozen seams shared across all `session-*` lanes and `s3-scenes`.
//! Do not change public types or signatures here without updating `CONTRACT.md`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, ScrollAnchor, Tx};
use serde::{Deserialize, Serialize};

use crate::app::State;
use crate::wire::Event;

pub mod activity_group_card;
pub mod approval_card;
pub mod approval_group_card;
pub mod approvals_store;
pub mod artifact_card;
pub mod artifact_panel;
pub mod ask_card;
pub mod banners;
pub mod batch_approval_card;
pub mod cells;
pub mod chrome;
pub mod citations;
pub mod code_cards;
pub mod context_view;
pub mod describe;
pub mod diagram_frame;
pub mod element_form_card;
pub mod env_profile_cards;
pub mod error_card;
pub mod harness_cards;
pub mod header;
pub mod header_menu;
pub mod job_card;
pub mod live_session;
pub mod loadout;
pub mod mcp_app_card;
pub mod media_annotations;
pub mod media_compare;
pub mod media_gallery;
pub mod media_image;
pub mod media_player;
pub mod memory_panel;
pub mod mermaid_card;
pub mod message;
pub mod message_assistant;
pub mod message_peer;
pub mod message_reasoning;
pub mod message_simple;
pub mod message_tool;
pub mod message_user;
pub mod misc_cards;
pub mod model3d_card;
pub mod peers;
pub mod reduce;
pub mod rows;
pub mod ruler;
pub mod scenes;
pub mod scroll;
pub mod search_session;
pub mod secret_cards;
pub mod send_card;
pub mod share_chat;
pub mod share_publish_card;
pub mod sheets;
pub mod store;
pub mod surface;
pub mod todo_card;
pub mod tool_run_card;
pub mod transcript;
pub mod typst_card;
pub mod view_cards;
pub mod web_archive_card;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolStatus {
    Running,
    Done,
    Error,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SessionActivity {
    #[default]
    Idle,
    Thinking,
    Streaming,
    ToolRunning,
    WaitingApproval,
    WaitingAsk,
    Compacting,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub name: String,
    pub path: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
}

/// All 28 exact `EntryKind` variants mirroring `store/sessions.ts`.
#[derive(Clone, Debug, PartialEq)]
pub enum EntryKind {
    User {
        text: String,
        attachments: Vec<AttachmentRef>,
        channel: Option<String>,
        edited: bool,
    },
    Assistant {
        text: String,
        streaming: bool,
        model: Option<String>,
        stop_reason: Option<String>,
        usage: Option<TurnUsage>,
        stamp: Option<String>,
    },
    Reasoning {
        text: String,
        streaming: bool,
        duration_ms: Option<u64>,
    },
    Tool {
        call_id: String,
        name: String,
        input: serde_json::Value,
        output: Option<serde_json::Value>,
        status: ToolStatus,
        started_ms: u64,
        ended_ms: Option<u64>,
        meta: serde_json::Value,
    },
    Peer {
        origin_id: String,
        sender: String,
        sender_kind: String,
        text: String,
        guest: bool,
        files: Vec<String>,
    },
    Engine {
        text: String,
        level: String,
    },
    Desk {
        title: String,
        summary: String,
        meta: serde_json::Value,
    },
    Wake {
        reason: String,
        schedule: Option<String>,
    },
    StreamStart {
        stream_id: String,
        label: String,
        model: Option<String>,
    },
    Resume {
        reason: String,
        turn_id: Option<String>,
    },
    Lost {
        child_id: String,
        title: String,
        reason: String,
    },
    Child {
        child_id: String,
        title: String,
        status: String,
        summary: Option<String>,
    },
    Autoresearch {
        status: String,
        iteration: u32,
        metric: Option<String>,
        detail: String,
    },
    Moved {
        from_host: String,
        to_host: String,
    },
    EngineRestart {
        version: Option<String>,
        reason: Option<String>,
    },
    ContactInbox {
        from: String,
        subject: String,
        preview: String,
        mail_id: String,
    },
    ContactMessage {
        from: String,
        text: String,
        direction: String,
        files: Vec<String>,
    },
    File {
        transfer_id: String,
        name: String,
        size: u64,
        mime: Option<String>,
        status: String,
    },
    CellResult {
        run_id: String,
        lang: String,
        status: String,
        outputs: Vec<serde_json::Value>,
        duration_ms: Option<u64>,
    },
    ParentView {
        parent_session: String,
        title: String,
        note: String,
    },
    Vision {
        caption: String,
        image_path: Option<String>,
        mime: Option<String>,
    },
    Info {
        text: String,
        subtle: bool,
    },
    Error {
        message: String,
        code: Option<String>,
        retryable: bool,
        message_file: Option<String>,
    },
    Compacted {
        before_tokens: u64,
        after_tokens: u64,
        summary: Option<String>,
    },
    Interrupted {
        reason: Option<String>,
    },
    Advisory {
        text: String,
        model: Option<String>,
        kind: String,
    },
    SiblingNote {
        from_stream: String,
        text: String,
    },
    StreamDone {
        stream_id: String,
        summary: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub seq: Option<i64>,
    pub ts_ms: u64,
    pub removed: bool,
    pub kind: EntryKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    Approval,
    Ask,
    Secret,
    Unlock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptRef {
    pub kind: PromptKind,
    pub id: String,
    pub call_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ActivityItem {
    Single(usize),
    Run(Vec<usize>),
}

/// All 8 virtualized `Row` variants mirroring `components/chat/rows.ts`.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Entry {
        key: String,
        entry_idx: usize,
        prompts: Vec<PromptRef>,
    },
    Run {
        key: String,
        entry_indices: Vec<usize>,
        prompts: Vec<PromptRef>,
    },
    Activity {
        key: String,
        items: Vec<ActivityItem>,
        prompts: Vec<PromptRef>,
    },
    Prompt {
        key: String,
        prompt: PromptRef,
        from: Option<String>,
    },
    Batch {
        key: String,
        batch_id: String,
    },
    Group {
        key: String,
        group_id: String,
    },
    Form {
        key: String,
        form_id: String,
        from: Option<String>,
    },
    Gap {
        key: String,
        label: String,
    },
}

/// Uniform context passed to every transcript card view function.
#[derive(Clone, Debug)]
pub struct CardCtx<'a> {
    pub session_id: &'a str,
    pub pane_leaf: &'a str,
    pub read_only: bool,
    pub compact: bool,
    pub wide: bool,
    pub pane_width: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingApproval {
    pub id: String,
    pub session_id: String,
    pub call_id: Option<String>,
    pub tool: String,
    pub summary: String,
    pub detail: serde_json::Value,
    pub risk: String,
    pub expires_ms: Option<u64>,
    pub group_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingAsk {
    pub id: String,
    pub session_id: String,
    pub call_id: Option<String>,
    pub questions: Vec<serde_json::Value>,
    pub draft_answers: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingSecret {
    pub id: String,
    pub session_id: String,
    pub call_id: Option<String>,
    pub name: String,
    pub reason: String,
    pub is_unlock: bool,
    pub batch_id: Option<String>,
    pub expires_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingElementForm {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub schema: serde_json::Value,
    pub values: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: String,
    pub priority: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct TranscriptScrollState {
    pub pinned_bottom: bool,
    pub active_row: usize,
    pub saved_anchor: Option<ScrollAnchor>,
    pub jump_target: Option<String>,
    pub flash_key: Option<String>,
    pub flash_until_ms: u64,
    pub entering_keys: BTreeSet<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SessionSlice {
    pub id: String,
    pub title: String,
    pub project: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub loaded: bool,
    pub loading_older: bool,
    pub has_more: bool,
    pub first_seq: Option<i64>,
    pub freshness: u64,
    pub fork_seq: Option<i64>,
    pub running: bool,
    pub activity: SessionActivity,
    pub status_text: Option<String>,
    pub entries: Vec<Entry>,
    pub rows: Vec<Row>,
    pub rows_version: u64,
    pub prefix_version: u64,
    pub expanded_keys: BTreeSet<String>,
    pub todos: Vec<TodoItem>,
    pub next_steps: Vec<String>,
    pub artifact_panel_call_id: Option<String>,
    pub wide: bool,
    pub read_only: bool,
    pub resume_available: bool,
    pub orphans_count: usize,
    pub owner_offline: Option<String>,
    pub shared_guests: usize,
    pub private_locked: bool,
    pub unreachable: bool,
    pub search_open: bool,
    pub search_query: String,
    pub search_match_idx: usize,
    pub scroll: TranscriptScrollState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenSheet {
    HeaderMenu,
    Memory,
    Loadout,
    ContextView,
    Tools,
    Approvals,
    Messaging,
    Jobs,
    ShareChat,
    Broadcast,
}

/// Decoupled request emitted by session cards (e.g. Runbook Note, BoardCard) and drained by
/// `crate::app::poll` into `crate::panes::open_tile`, keeping `crate::session` free of `trellis`/`panes`.
#[derive(Clone, Debug)]
pub struct PaneOpenRequest {
    pub kind: String,
    pub host_session: String,
    pub key: Option<String>,
    pub title: String,
    pub props: serde_json::Value,
}

#[derive(Clone, Default)]
pub struct UserEditDraft {
    pub entry_id: String,
    pub turn: Option<i64>,
    pub edit: rune::TextEdit,
}

#[derive(Clone, Default)]
pub struct SessionEditors {
    pub search: BTreeMap<String, rune::TextEdit>,
    pub user_edit: BTreeMap<String, UserEditDraft>,
    pub access_notes: BTreeMap<String, rune::TextEdit>,
    pub empty_edit: rune::TextEdit,
}

impl std::fmt::Debug for SessionEditors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionEditors")
            .field("search_len", &self.search.len())
            .field("user_edit_len", &self.user_edit.len())
            .field("access_notes_len", &self.access_notes.len())
            .finish()
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionState {
    pub slices: BTreeMap<String, SessionSlice>,
    pub approvals: BTreeMap<String, PendingApproval>,
    pub asks: BTreeMap<String, PendingAsk>,
    pub secrets: BTreeMap<String, PendingSecret>,
    pub forms: BTreeMap<String, PendingElementForm>,
    pub open_sheet: Option<(String, OpenSheet)>,
    pub cells: cells::CellsState,
    pub media_lightboxes: BTreeMap<String, media_gallery::LightboxState>,
    pub pending_pane_requests: Vec<PaneOpenRequest>,
    pub editors: SessionEditors,
    /// `s.ui` keys set open for "Copied" feedback; automatically closed after 1.5 s in `poll`.
    pub copy_resets: BTreeMap<String, f64>,
    pub last_poll_now: f64,
}

/// Record a `s.ui` key to auto-close 1.5 s after copy confirmation.
pub fn schedule_copy_reset(s: &mut State, key: String) {
    let deadline = if s.session.last_poll_now > 0.0 {
        s.session.last_poll_now + 1.5
    } else {
        -1.5
    };
    s.session.copy_resets.insert(key, deadline);
}

/// Private keyed wake slot for `poll_copy_resets` (disjoint from `crate::bg::wake_keys` 1..=26).
const SESSION_COPY_RESET_WAKE: rune::WakeKey = rune::WakeKey::new(1001);

fn poll_copy_resets(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    s.session.last_poll_now = now;
    if s.session.copy_resets.is_empty() {
        tx.cancel_wake(SESSION_COPY_RESET_WAKE);
        return false;
    }
    let mut expired = Vec::new();
    let mut soonest = f64::INFINITY;
    for (k, deadline) in s.session.copy_resets.iter_mut() {
        if *deadline < 0.0 {
            *deadline = now + 1.5;
        }
        if now >= *deadline {
            expired.push(k.clone());
        } else {
            soonest = soonest.min(*deadline);
        }
    }
    let changed = !expired.is_empty();
    for k in expired {
        s.session.copy_resets.remove(&k);
        s.ui.close(&k);
    }
    if soonest.is_finite() {
        let wait = (soonest - now).max(0.05);
        tx.wake_at_key(SESSION_COPY_RESET_WAKE, now + wait);
    } else {
        tx.cancel_wake(SESSION_COPY_RESET_WAKE);
    }
    changed
}

pub fn start(s: &mut State) {
    approvals_store::start(s);
    cells::start(s);
}

pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    reduce::on_event(s, ev, tx);
    scroll::sync_wake(s, tx);
    approvals_store::on_event(s, ev, tx);
    cells::on_event(s, ev, tx);
    diagram_frame::on_event(s, ev, tx);

    match ev {
        Event::WidgetsRenderRequested(req) => {
            surface::widgets::handle_widget_render_requested(s, req);
        }
        Event::MediaControl(req) => {
            media_player::handle_media_control(s, req);
        }
        Event::MediaNotes(mn) => {
            media_annotations::replace_notes(&mn.card, &mn.notes);
            tx.instant();
        }
        Event::ChatshareChanged(c) => {
            share_chat::on_share_changed(c.share.clone());
            tx.instant();
        }
        Event::ChatsharePresence(p) => {
            share_chat::on_presence_event(p.clone());
            tx.instant();
        }
        Event::AgentEvents(crate::wire::types::AgentEvent::ContactFileChanged { file, .. }) => {
            peers::on_contact_file_changed(file.clone());
            tx.instant();
        }
        Event::AgentPeerMessage(pm) => {
            if !pm.session.is_empty() && s.session.slices.contains_key(&pm.session) {
                peers::refresh_peer_messages(s, pm.session.clone(), None, false);
            }
        }
        _ => {}
    }
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let a = scroll::poll(s, now, tx);
    let b = approvals_store::poll(s, now, tx);
    let c = cells::poll(s, now, tx);
    let d = media_player::poll(s, now, tx);
    let e = poll_copy_resets(s, now, tx);
    let f = job_card::poll(s, now, tx);
    let g = citations::poll(s, now, tx);
    let h = mcp_app_card::poll(s, now, tx);
    let i = model3d_card::poll(s, now, tx);
    a || b || c || d || e || f || g || h || i
}

pub fn ensure_loaded(s: &mut State, session_id: &str) {
    store::ensure_loaded(s, session_id);
}

pub fn view_live_session(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    pane_leaf: &str,
    first: bool,
    read_only: bool,
) -> El {
    live_session::view(s, cx, session_id, pane_leaf, first, read_only)
}
