//! Infinite Whiteboard Canvas (`/whiteboards`, `/whiteboards/$id`, `TileKind::Whiteboard`).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/*` (75 React files) split across 5 lanes:
//! - `whiteboard-model`: Yjs 7-map board model, ops, transactions, undo, geometry, fit, LOD, wire
//! - `whiteboard-canvas`: infinite pan/zoom canvas (`rune_kit::zoom_pan`/`node_graph`), cards,
//!   frames, links, overlays, selection, marquee, lasso, drag/resize
//! - `whiteboard-cards`: all card kinds (sticky, markdown, code, image, diagram, page, task, view,
//!   live web via `crate::web`)
//! - `whiteboard-ink-send`: freehand pencil ink strokes, anchoring, packed wire format, gestures,
//!   context-budgeted send to chat
//! - `whiteboard-chrome`: WhiteboardView shell, toolbar, floating cluster, outline drawer, card
//!   inspector sheet, composer, pickers, WhiteboardsList

#![allow(dead_code, unused_imports, unused_variables)]

// Owned by lane `whiteboard-model`
pub mod binding;
pub mod fit;
pub mod geom;
pub mod lod;
pub mod model;
pub mod ops;
pub mod store;
pub mod undo;
pub mod wire;

// Owned by lane `whiteboard-canvas`
pub mod canvas;
pub mod card_node;
pub mod frame_node;
pub mod input;
pub mod lasso;
pub mod link_edge;
pub mod overlays;

// Owned by lane `whiteboard-cards`
pub mod cards;

// Owned by lane `whiteboard-ink-send`
pub mod ink;
pub mod ink_layer;
pub mod ink_pack;
pub mod ink_stroke;
pub mod pencil_gestures;
pub mod send;
pub mod send_budget;

// Owned by lane `whiteboard-chrome`
pub mod add_to_whiteboard;
pub mod bubble;
pub mod card_sheet;
pub mod cluster;
pub mod composer;
pub mod outline_view;
pub mod tasks_picker;
pub mod view_picker;
pub mod whiteboard_view;
pub mod whiteboards_list;

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire as rpc_wire;
use crate::wire::types::{DocSummary, WhiteboardSession};

pub use model::{Board, Card, CardKind, CardState, Frame, FrameColour, InkColour, InkStroke, InkTool, Link, Port, Viewport};

/// Active whiteboard interaction tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WhiteboardTool {
    #[default]
    Select,
    Hand,
    Lasso,
    Pen,
    FineLiner,
    Marker,
    Eraser,
    Frame,
    Link,
}

/// Per-open-board runtime state.
#[derive(Default)]
pub struct OpenBoardState {
    pub doc_id: String,
    pub board: Board,
    pub yjs_revision: u64,
    pub viewport: Viewport,
    pub tool: WhiteboardTool,
    pub ink_colour: InkColour,
    pub ink_size: f32,
    pub selected_cards: BTreeSet<String>,
    pub selected_frames: BTreeSet<String>,
    pub selected_links: BTreeSet<String>,
    pub hovered_card: Option<String>,
    pub outline_open: bool,
    pub inspector_card: Option<String>,
    pub composer_open: bool,
    pub composer_draft: String,
    pub tasks_picker_open: bool,
    pub view_picker_open: bool,
    pub bound_sessions: Vec<WhiteboardSession>,
    pub active_session: Option<String>,
    pub undo_stack: undo::UndoHistory,
    pub lasso_points: Vec<(f32, f32)>,
    pub active_stroke: Option<InkStroke>,
    pub blob_cache: BTreeMap<String, Vec<u8>>,
}

#[derive(Default)]
pub struct WhiteboardState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list: Vec<DocSummary>,
    pub open: BTreeMap<String, OpenBoardState>,
}

pub fn start(_s: &mut State) {}
pub fn ensure_list_loaded(s: &mut State) {
    store::ensure_list_loaded(s);
}
pub fn ensure_loaded(s: &mut State, doc_id: &str, tx: &mut Tx) {
    store::ensure_loaded(s, doc_id, tx);
}
pub fn on_event(s: &mut State, ev: &rpc_wire::Event, tx: &mut Tx) {
    store::on_event(s, ev, tx);
}
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    store::poll(s, now, tx)
}
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    input::on_key(s, k, tx)
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    whiteboards_list::view(s, cx, host)
}
pub fn view_detail(s: &State, cx: &mut Cx<State>, doc_id: &str, host: &ViewHost) -> El {
    whiteboard_view::view(s, cx, doc_id, host)
}
