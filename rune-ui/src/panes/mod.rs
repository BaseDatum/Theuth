//! Theuth adapter layer over the standalone [`trellis`] layout crate.
//!
//! Mirrors the React adapter files 1-to-1 (`lib/panes.ts`, `lib/tiles.ts`, `lib/tile-arrival.ts`,
//! `lib/tile-shell.ts`, `lib/layout-agent.ts`, `lib/popout.ts`, `components/chat/Panes.tsx`,
//! `pane-leaf.tsx`, `PopoutButton.tsx`, `WebFrame.tsx`, `web-native-frame.ts`,
//! `components/tiles/*`, `components/chat/floating/*`).
//!
//! # Architecture invariant
//! - [`trellis`] is standalone and content-agnostic (zero imports from `theuth-rune`).
//! - [`crate::session`] is pure session content rendered inside a Trellis view via
//!   [`pane_leaf::render_pane_leaf`] and NEVER imports `trellis`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, HashMap, VecDeque};

use rune::{Cx, El, KeyEvent, Tx};
use serde::{Deserialize, Serialize};
use trellis::{LayoutDocument, Rect, Workspace};

use crate::app::State;
use crate::wire;

// Owned by lane `panes-adapter-core`
pub mod lib_layout_agent;
pub mod lib_panes;
pub mod lib_tile_arrival;
pub mod lib_tile_shell;
pub mod lib_tiles;
pub mod pane_leaf;
pub mod panes;

// Owned by lane `panes-adapter-tiles`
pub mod floating;
pub mod lib_popout;
pub mod popout_button;
pub mod tiles;
pub mod web_frame;
pub mod web_native_frame;

// Alias kept for `app.rs` secondary pop-out window routing
pub use lib_popout as popout;

// Owned by lane `s3-scenes`
pub mod scenes;

// Owned by lane `panes-adapter-core` (headless tests pinning all 9 theuth Trellis test suites)
#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// Frozen adapter seam types shared across lanes
// ---------------------------------------------------------------------------

pub const CHAT_TYPE: &str = "chat";
pub const DRAFT_TYPE: &str = "draft";
pub const WEB_TYPE: &str = "web";
pub const CLOSED_MAX: usize = 10;
pub const STORAGE_KEY: &str = "theuth.panes";
pub const WORKSPACES_STORAGE_KEY: &str = "theuth.workspaces";
pub const WORKSPACE_LAYOUTS_V2_KEY: &str = "theuth.workspaceLayouts.v2";
pub const INSET_TARGET: &str = "__inset__";

pub type LeafId = String;
pub type TileId = String;

/// All 24 theuth tile kinds mapped onto Trellis view types (`tile:<kind>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TileKind {
    Artifact,
    Diff,
    File,
    Media,
    Diagram,
    Context,
    Jobs,
    View,
    Note,
    Whiteboard,
    Terminals,
    Browser,
    Vm,
    Codemap,
    TasksGraph,
    Archive,
    Memory,
    Plugin,
    Prompt,
    Skill,
    Window,
    NewTask,
    Deck,
    Settings,
}

impl TileKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Artifact => "artifact",
            Self::Diff => "diff",
            Self::File => "file",
            Self::Media => "media",
            Self::Diagram => "diagram",
            Self::Context => "context",
            Self::Jobs => "jobs",
            Self::View => "view",
            Self::Note => "note",
            Self::Whiteboard => "whiteboard",
            Self::Terminals => "terminals",
            Self::Browser => "browser",
            Self::Vm => "vm",
            Self::Codemap => "codemap",
            Self::TasksGraph => "tasksGraph",
            Self::Archive => "archive",
            Self::Memory => "memory",
            Self::Plugin => "plugin",
            Self::Prompt => "prompt",
            Self::Skill => "skill",
            Self::Window => "window",
            Self::NewTask => "newTask",
            Self::Deck => "deck",
            Self::Settings => "settings",
        }
    }

    pub fn trellis_type(&self) -> String {
        format!("tile:{}", self.as_str())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TileRecord {
    pub id: TileId,
    pub kind: TileKind,
    pub host_session: String,
    pub key: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub props: serde_json::Value,
    pub arrived_at_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DropEdge {
    Left,
    Right,
    Top,
    Bottom,
    Tab,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DragPayload {
    Session { session_id: String, title: String },
    NewDraft { draft_id: String, title: String },
    View { path: String, title: String },
    Tile { kind: TileKind, props: serde_json::Value, key: Option<String>, title: String },
    Web { web_id: String, url: String, title: String },
    Deferred { title: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropPlacement {
    pub target: LeafId,
    pub edge: DropEdge,
}

#[derive(Clone, Debug)]
pub struct SidebarDragTarget {
    pub leaf: LeafId,
    pub edge: DropEdge,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct SidebarDragState {
    pub payload: DragPayload,
    pub label: String,
    pub pointer_x: f64,
    pub pointer_y: f64,
    pub target: Option<SidebarDragTarget>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClosedTile {
    pub leaf: LeafId,
    pub view_type: String,
    pub params: trellis::Params,
    pub title: String,
    pub panel_id: String,
    pub index: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WorkspaceSpaceRecord {
    pub id: String,
    pub name: String,
    pub color: Option<String>,
    pub layout: Option<LayoutDocument>,
    pub focused: Option<LeafId>,
    pub selected: Option<LeafId>,
    pub last_project: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PopoutTarget {
    Session(String),
    Tile(TileId),
    Web { id: String, url: String, title: String },
}

#[derive(Clone, Debug, Default)]
pub struct WebViewEntry {
    pub id: String,
    pub session: String,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

#[derive(Clone, Debug, Default)]
pub struct FloatingDockState {
    pub open: bool,
    pub session_id: Option<String>,
    pub draft: String,
    pub minimized: bool,
    pub reply_preview: Option<String>,
    pub active_turn_running: bool,
}

/// Top-level adapter state stored in `crate::app::State::panes`.
/// Wraps a standalone [`trellis::Workspace`] alongside theuth Space layouts, tile store,
/// sidebar drag overlay, closed-tab undo stack, pop-out window map, and floating chat dock.
pub struct PanesState {
    pub ws: Workspace,
    pub leaves: Vec<LeafId>,
    pub first: Option<LeafId>,
    pub focused: Option<LeafId>,
    pub selected: Option<LeafId>,
    pub tiles: BTreeMap<TileId, TileRecord>,
    pub web_views: BTreeMap<String, WebViewEntry>,
    pub web_frame: web_frame::WebFrameState,
    pub spaces: Vec<WorkspaceSpaceRecord>,
    pub active_space_id: String,
    pub sidebar_drag: Option<SidebarDragState>,
    pub pending_drop: Option<(DragPayload, DropPlacement)>,
    pub closed_stack: VecDeque<ClosedTile>,
    pub popouts: HashMap<String, PopoutTarget>,
    pub floating_dock: FloatingDockState,
    pub last_panel_by_kind: HashMap<String, String>,
    pub is_mobile: bool,
    pub space_switch_in_flight: bool,
}

impl Default for PanesState {
    fn default() -> Self {
        Self {
            ws: Workspace::new(trellis::WorkspaceOptions::default(), None),
            leaves: Vec::new(),
            first: None,
            focused: None,
            selected: None,
            tiles: BTreeMap::new(),
            web_views: BTreeMap::new(),
            web_frame: web_frame::WebFrameState::default(),
            spaces: Vec::new(),
            active_space_id: "main".into(),
            sidebar_drag: None,
            pending_drop: None,
            closed_stack: VecDeque::new(),
            popouts: HashMap::new(),
            floating_dock: FloatingDockState::default(),
            last_panel_by_kind: HashMap::new(),
            is_mobile: false,
            space_switch_in_flight: false,
        }
    }
}

// ---------------------------------------------------------------------------
// App-level lifecycle hooks called from `crate::app`
// ---------------------------------------------------------------------------

pub fn start(s: &mut State) {
    lib_panes::start(s);
}

pub fn poll(s: &mut State, now_secs: f64, tx: &mut Tx) -> bool {
    lib_panes::poll(s, now_secs, tx)
}

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    lib_layout_agent::on_event(s, ev, tx);
    web_frame::on_event(s, ev, tx);
    lib_panes::arm_active_wakes(s, tx);
}

pub fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    lib_panes::on_key(s, key, tx)
}

pub fn open_chat(s: &mut State, session_id: String, tx: &mut Tx) {
    lib_panes::open_chat(s, session_id, tx);
}

pub fn open_tile(
    s: &mut State,
    kind: TileKind,
    host_session: String,
    key: Option<String>,
    title: String,
    props: serde_json::Value,
    edge: Option<DropEdge>,
    tx: &mut Tx,
) -> TileId {
    let tid = lib_tiles::open_tile(s, kind, host_session, key, title, props, edge, tx);
    lib_panes::arm_active_wakes(s, tx);
    tid
}

pub fn begin_drag(s: &mut State, payload: DragPayload, label: String, x: f64, y: f64) {
    lib_panes::start_payload_drag(s, payload, label, x, y);
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    panes::view(s, cx)
}
