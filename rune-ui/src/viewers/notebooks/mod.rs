//! Notebooks (`/notebooks`, `/notebooks/$id`, `/ask/$session`): 3-column workbench (Sources, Chat,
//! Notes / NotePane), overviews, Ask dialog & streaming AskView, guest view, header actions, and
//! live RPC/event store.
//!
//! Ports `crates/desktop/ui/src/components/notebooks/*` and
//! `crates/desktop/ui/src/routes/{notebooks,notebooks_.$id,ask_.$session}.tsx`.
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

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, KeyEvent, TextEdit, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{
    AgentEndlessConfig, AgentSource, Artifact, AskBranch, AskHit, AskSummary, BlockHit,
    ContextEstimate, ContextLevel, DeletePreview, DocSummary, ItemKind, MemoryMode, Notebook,
    NotebookDetail, NotebookItem, Overview, Role, SessionSummary,
};

/// Active tab on `/notebooks` (`Notebooks` vs `Ask`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotebooksListTab {
    #[default]
    Notebooks,
    Ask,
}

/// Device-remembered dial override for one `(notebook, item)` pair (`lib/notebook-context.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RememberedContext {
    pub kind: ItemKind,
    pub level: ContextLevel,
}

/// Live streamed state of one `/ask/$session` run (`lib/ask-rpc.ts` `AskState`).
#[derive(Clone, Debug, Default)]
pub struct AskRunState {
    pub plan: Option<Vec<AskBranch>>,
    pub hits: BTreeMap<u8, Vec<AskHit>>,
    pub partial: BTreeMap<u8, String>,
    pub answer: Option<String>,
    pub done: Option<(bool, Option<String>)>,
}

/// Guest view state when viewing a shared notebook as a guest (`NotebookGuest.tsx`).
#[derive(Clone, Debug)]
pub struct GuestNotebookState {
    pub role: Role,
    pub open_item: Option<GuestOpenItem>,
    pub sources: BTreeMap<String, AgentSource>,
    pub promoted_info: BTreeMap<String, (bool, usize)>,
}

impl Default for GuestNotebookState {
    fn default() -> Self {
        Self {
            role: Role::Viewer,
            open_item: None,
            sources: BTreeMap::new(),
            promoted_info: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestOpenItem {
    Note(String),
    Source(String),
}

/// Complete state for the Notebooks viewer surface, stored on `State::viewers.notebooks`.
///
/// All frozen `pub` fields from the contract skeleton are preserved verbatim.
pub struct NotebooksState {
    // ---- Frozen skeleton fields ----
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

    // ---- List / archived / Ask tab state ----
    pub list_tab: NotebooksListTab,
    pub show_archived: bool,
    pub archived_list_loaded: bool,
    pub archived_list_loading: bool,
    pub archived_list: Vec<Notebook>,

    // ---- Descriptions, notes catalog & sources cache ----
    pub descriptions: BTreeMap<String, String>,
    pub descriptions_inflight: BTreeSet<String>,
    pub notes_catalog: Vec<DocSummary>,
    pub notes_catalog_loaded: bool,
    pub notes_catalog_loading: bool,
    pub sources_all: Vec<AgentSource>,
    pub sources_all_loaded: bool,
    pub sources_all_loading: bool,

    // ---- Per-notebook items, chats, context estimate & overviews ----
    pub items_by_notebook: BTreeMap<String, Vec<NotebookItem>>,
    pub items_error: BTreeMap<String, String>,
    pub details_loading: BTreeSet<String>,
    pub details_error: BTreeMap<String, String>,
    pub chats_by_notebook: BTreeMap<String, Vec<SessionSummary>>,
    pub chats_loaded: BTreeSet<String>,
    /// Remembered open thread per notebook (`Some(None)` = explicit New chat; absent = newest).
    pub open_thread: BTreeMap<String, Option<String>>,
    /// Per-notebook new-chat context mode choice (memory-only, reset when thread changes).
    pub draft_memory: BTreeMap<String, MemoryMode>,
    pub memory_panel_open: BTreeMap<String, bool>,
    pub endless_settings: Option<AgentEndlessConfig>,
    pub endless_settings_loaded: bool,
    pub estimate_by_notebook: BTreeMap<String, ContextEstimate>,
    pub estimate_error: BTreeMap<String, String>,
    pub context_defaults: BTreeMap<String, BTreeMap<String, RememberedContext>>,
    pub overviews_by_notebook: BTreeMap<String, Vec<Overview>>,
    pub overviews_loaded: BTreeSet<String>,
    pub overviews_error: BTreeMap<String, String>,
    pub overviews_running_mut: bool,
    pub overviews_expanded_versions: BTreeSet<String>,
    pub overview_artifacts: BTreeMap<String, Artifact>,
    pub overview_artifacts_inflight: BTreeSet<String>,

    // ---- Ask across notebooks list, runs & dialog ----
    pub asks_list: Vec<AskSummary>,
    pub asks_loaded: bool,
    pub asks_loading: bool,
    pub asks_error: Option<String>,
    pub ask_runs: BTreeMap<String, AskRunState>,
    pub ask_collapsed_branches: BTreeSet<String>,
    pub ask_retrying: bool,
    pub ask_dialog_current: Option<String>,
    pub ask_dialog_excluded: BTreeSet<String>,
    pub ask_dialog_save_into: Option<String>,
    pub ask_dialog_busy: bool,
    pub ask_draft_edit: TextEdit,

    // ---- 3-column desktop layout & inline NotePane ----
    pub collapsed_sources: bool,
    pub collapsed_notes: bool,
    pub notes_width: f32,
    pub notes_dragging: bool,
    pub notes_drag_start_width: f32,
    pub active_note_by_notebook: BTreeMap<String, String>,
    pub fresh_note_id: Option<String>,
    pub active_notebook_id: Option<String>,
    pub fresh_notebook_id: Option<String>,

    // ---- Inline editors & dialogs ----
    pub renaming_row_id: Option<String>,
    pub renaming_row_edit: TextEdit,
    pub delete_preview_id: Option<String>,
    pub delete_preview_title: String,
    pub delete_preview: Option<DeletePreview>,
    pub delete_busy: bool,
    pub header_title_editing_id: Option<String>,
    pub header_title_edit: TextEdit,
    pub note_pane_title_doc: Option<String>,
    pub note_pane_title_edit: TextEdit,
    pub chat_draft_edit: TextEdit,
    pub chat_sending: bool,
    pub creating_note: bool,

    // ---- Search & Guest mode ----
    pub nb_search_results: BTreeMap<String, Vec<BlockHit>>,
    pub guest_mode: BTreeMap<String, GuestNotebookState>,

    // ---- Polling bookkeeping ----
    pub last_poll_ms: f64,
}

impl Default for NotebooksState {
    fn default() -> Self {
        Self {
            list_loaded: false,
            list_loading: false,
            list_error: None,
            list: Vec::new(),
            details: BTreeMap::new(),
            active_note_id: None,
            ask_dialog_open: false,
            ask_draft: String::new(),
            ask_selected_sources: Vec::new(),
            chat_draft: String::new(),
            creating: false,
            create_title_draft: String::new(),
            list_tab: NotebooksListTab::Notebooks,
            show_archived: false,
            archived_list_loaded: false,
            archived_list_loading: false,
            archived_list: Vec::new(),
            descriptions: BTreeMap::new(),
            descriptions_inflight: BTreeSet::new(),
            notes_catalog: Vec::new(),
            notes_catalog_loaded: false,
            notes_catalog_loading: false,
            sources_all: Vec::new(),
            sources_all_loaded: false,
            sources_all_loading: false,
            items_by_notebook: BTreeMap::new(),
            items_error: BTreeMap::new(),
            details_loading: BTreeSet::new(),
            details_error: BTreeMap::new(),
            chats_by_notebook: BTreeMap::new(),
            chats_loaded: BTreeSet::new(),
            open_thread: BTreeMap::new(),
            draft_memory: BTreeMap::new(),
            memory_panel_open: BTreeMap::new(),
            endless_settings: None,
            endless_settings_loaded: false,
            estimate_by_notebook: BTreeMap::new(),
            estimate_error: BTreeMap::new(),
            context_defaults: BTreeMap::new(),
            overviews_by_notebook: BTreeMap::new(),
            overviews_loaded: BTreeSet::new(),
            overviews_error: BTreeMap::new(),
            overviews_running_mut: false,
            overviews_expanded_versions: BTreeSet::new(),
            overview_artifacts: BTreeMap::new(),
            overview_artifacts_inflight: BTreeSet::new(),
            asks_list: Vec::new(),
            asks_loaded: false,
            asks_loading: false,
            asks_error: None,
            ask_runs: BTreeMap::new(),
            ask_collapsed_branches: BTreeSet::new(),
            ask_retrying: false,
            ask_dialog_current: None,
            ask_dialog_excluded: BTreeSet::new(),
            ask_dialog_save_into: None,
            ask_dialog_busy: false,
            ask_draft_edit: TextEdit::default(),
            collapsed_sources: false,
            collapsed_notes: false,
            notes_width: store::SIDE_PX,
            notes_dragging: false,
            notes_drag_start_width: store::SIDE_PX,
            active_note_by_notebook: BTreeMap::new(),
            fresh_note_id: None,
            active_notebook_id: None,
            fresh_notebook_id: None,
            renaming_row_id: None,
            renaming_row_edit: TextEdit::default(),
            delete_preview_id: None,
            delete_preview_title: String::new(),
            delete_preview: None,
            delete_busy: false,
            header_title_editing_id: None,
            header_title_edit: TextEdit::default(),
            note_pane_title_doc: None,
            note_pane_title_edit: TextEdit::default(),
            chat_draft_edit: TextEdit::default(),
            chat_sending: false,
            creating_note: false,
            nb_search_results: BTreeMap::new(),
            guest_mode: BTreeMap::new(),
            last_poll_ms: 0.0,
        }
    }
}

pub fn start(s: &mut State) {
    store::start(s);
}

pub fn ensure_list_loaded(s: &mut State) {
    store::ensure_list_loaded(s);
}

pub fn ensure_loaded(s: &mut State, notebook_id: &str) {
    store::ensure_loaded(s, notebook_id);
}

pub fn ensure_ask_loaded(s: &mut State, session_id: &str) {
    store::ensure_ask_loaded(s, session_id);
}

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    store::on_event(s, ev, tx);
}

pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    store::poll(s, now, tx)
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if k.key == rune::Key::Escape {
        if s.viewers.notebooks.ask_dialog_open {
            store::close_ask_dialog(s);
            return true;
        }
        if s.viewers.notebooks.delete_preview_id.is_some() {
            s.viewers.notebooks.delete_preview_id = None;
            s.viewers.notebooks.delete_preview = None;
            return true;
        }
        if s.viewers.notebooks.renaming_row_id.is_some() {
            s.viewers.notebooks.renaming_row_id = None;
            return true;
        }
        if s.viewers.notebooks.header_title_editing_id.is_some() {
            s.viewers.notebooks.header_title_editing_id = None;
            return true;
        }
        if s.viewers.notebooks.note_pane_title_doc.is_some() {
            s.viewers.notebooks.note_pane_title_doc = None;
            return true;
        }
    }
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
