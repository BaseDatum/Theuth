//! Port of `crates/desktop/ui/src/lib/panes.ts` (2,890 lines):
//! theuth layout store wrapping `trellis::Workspace`, Space layout memory (`theuth.panes`,
//! `theuth.workspaces`, `theuth.workspaceLayouts.v2`), same-kind tab grouping (`group_of`),
//! sidebar drag-to-split/tab (`target_at`, `zone`), closed-tile undo stack (`CLOSED_MAX = 10`),
//! web view placement, `serialize_layout`, and `apply_layout_op`.
//! Owned by lane `panes-adapter-core`.

use rune::{KeyEvent, Tx};
use serde::{Deserialize, Serialize};
use trellis::{Edge, LayoutDocument, Rect};

use crate::app::State;
use crate::panes::{
    DragPayload, DropEdge, DropPlacement, LeafId, SidebarDragTarget, WorkspaceSpaceRecord,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanePlacement {
    Beside,
    Left,
    Right,
    Top,
    Bottom,
    Tab,
    Replace,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LayoutOp {
    OpenView {
        path: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        placement: Option<PanePlacement>,
        #[serde(default)]
        calling_session: Option<String>,
    },
    Close {
        pane_id: String,
    },
    Focus {
        pane_id: String,
    },
    Move {
        pane_id: String,
        target_pane_id: String,
        edge: PanePlacement,
    },
    Resize {
        pane_id: String,
        share: f64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayoutCommandAnswer {
    pub ok: bool,
    pub error: Option<String>,
    pub layout: serde_json::Value,
}

pub fn is_draft(leaf: &str) -> bool {
    leaf.starts_with("draft:")
}

pub fn is_tile(leaf: &str) -> bool {
    leaf.starts_with("tile:")
}

pub fn is_web(leaf: &str) -> bool {
    leaf.starts_with("web:")
}

pub fn tile_leaf(tile_id: &str) -> LeafId {
    format!("tile:{tile_id}")
}

pub fn tile_of(leaf: &str) -> Option<&str> {
    leaf.strip_prefix("tile:")
}

pub fn start(s: &mut State) {
    todo!("panes-adapter-core: lib_panes::start")
}

pub fn poll(s: &mut State, now_ms: f64, tx: &mut Tx) -> bool {
    todo!("panes-adapter-core: lib_panes::poll")
}

pub fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    todo!("panes-adapter-core: lib_panes::on_key")
}

pub fn open_chat(s: &mut State, session_id: String, tx: &mut Tx) {
    todo!("panes-adapter-core: lib_panes::open_chat")
}

pub fn open_tab_in_active_pane(s: &mut State, payload: DragPayload, tx: &mut Tx) -> Option<LeafId> {
    todo!("panes-adapter-core: lib_panes::open_tab_in_active_pane")
}

pub fn place_view(
    s: &mut State,
    target: &str,
    leaf: LeafId,
    edge: DropEdge,
    view_type: &str,
    params: trellis::Params,
    title: Option<String>,
) -> bool {
    todo!("panes-adapter-core: lib_panes::place_view")
}

/// Group same-kind agent surfaces into the most recently used panel holding that kind.
pub fn group_view(
    s: &mut State,
    leaf: LeafId,
    view_type: &str,
    params: trellis::Params,
    title: Option<String>,
) -> bool {
    todo!("panes-adapter-core: lib_panes::group_view")
}

pub fn reveal_view(s: &mut State, leaf: &str) {
    todo!("panes-adapter-core: lib_panes::reveal_view")
}

pub fn close_leaves(s: &mut State, ids: &[LeafId], remember: bool, by_layout: bool) {
    todo!("panes-adapter-core: lib_panes::close_leaves")
}

pub fn close_focused_view(s: &mut State) -> bool {
    todo!("panes-adapter-core: lib_panes::close_focused_view")
}

pub fn reopen_closed(s: &mut State, leaf: Option<&str>) -> Option<LeafId> {
    todo!("panes-adapter-core: lib_panes::reopen_closed")
}

pub fn start_payload_drag(s: &mut State, payload: DragPayload, label: String, x: f64, y: f64) {
    todo!("panes-adapter-core: lib_panes::start_payload_drag")
}

pub fn move_drag(s: &mut State, x: f64, y: f64) {
    todo!("panes-adapter-core: lib_panes::move_drag")
}

pub fn end_drag(s: &mut State, commit: bool, tx: &mut Tx) -> Option<LeafId> {
    todo!("panes-adapter-core: lib_panes::end_drag")
}

pub fn target_at(s: &State, x: f64, y: f64) -> Option<SidebarDragTarget> {
    todo!("panes-adapter-core: lib_panes::target_at")
}

pub fn zone(target: &SidebarDragTarget) -> Rect {
    todo!("panes-adapter-core: lib_panes::zone")
}

pub fn switch_space(s: &mut State, space_id: &str, tx: &mut Tx) {
    todo!("panes-adapter-core: lib_panes::switch_space")
}

pub fn hydrate_workspaces(s: &mut State) {
    todo!("panes-adapter-core: lib_panes::hydrate_workspaces")
}

pub fn save_active_workspace_layout(s: &mut State) {
    todo!("panes-adapter-core: lib_panes::save_active_workspace_layout")
}

pub fn prune_session_from_all_workspaces(s: &mut State, session_id: &str) {
    todo!("panes-adapter-core: lib_panes::prune_session_from_all_workspaces")
}

pub fn place_web(s: &mut State, session: &str, web_id: &str) -> bool {
    todo!("panes-adapter-core: lib_panes::place_web")
}

pub fn close_web(s: &mut State, web_id: &str) {
    todo!("panes-adapter-core: lib_panes::close_web")
}

pub fn serialize_layout(s: &State, active_route: &str) -> serde_json::Value {
    todo!("panes-adapter-core: lib_panes::serialize_layout")
}

pub fn apply_layout_op(s: &mut State, op: LayoutOp, tx: &mut Tx) -> LayoutCommandAnswer {
    todo!("panes-adapter-core: lib_panes::apply_layout_op")
}

pub fn mirror_from_workspace(s: &mut State) {
    todo!("panes-adapter-core: lib_panes::mirror_from_workspace")
}

pub fn active_workspace_layout(s: &State) -> Option<LayoutDocument> {
    todo!("panes-adapter-core: lib_panes::active_workspace_layout")
}

pub fn placement_to_edge(p: Option<PanePlacement>) -> DropEdge {
    match p {
        Some(PanePlacement::Left) => DropEdge::Left,
        Some(PanePlacement::Top) => DropEdge::Top,
        Some(PanePlacement::Bottom) => DropEdge::Bottom,
        Some(PanePlacement::Tab) => DropEdge::Tab,
        _ => DropEdge::Right,
    }
}

pub fn drop_edge_to_trellis(edge: DropEdge) -> Option<Edge> {
    match edge {
        DropEdge::Left => Some(Edge::Left),
        DropEdge::Right => Some(Edge::Right),
        DropEdge::Top => Some(Edge::Top),
        DropEdge::Bottom => Some(Edge::Bottom),
        DropEdge::Tab => None,
    }
}
