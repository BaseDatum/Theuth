//! Drag-and-drop state machine, inline tab-strip sorting, hit-testing priority cascade,
//! live layout reflow (`DROP_SLOT` / `SOURCE_SLOT`), and lifted-panel compacting mirroring
//! `@danfessler/trellis` `src/runtime/drag.ts` 1:1.
//! Owned by lane `trellis-dnd`.

use std::collections::HashMap;

use crate::layout::Entry;
use crate::model::{FloatingLayer, LayoutDocument, PanelNode, Point, Rect};
use crate::spatial::DockSpec;
use crate::workspace::Workspace;

pub const DROP_SLOT: &str = "__trellis-drop-slot";
pub const SOURCE_SLOT: &str = "__trellis-source-slot";
pub const THRESHOLD: f64 = 6.0;
pub const SETTLE_MS: f64 = 150.0;
pub const PICKUP_MS: f64 = 280.0;
pub const COMPACT_W: f64 = 380.0;
pub const COMPACT_H: f64 = 260.0;
pub const DESKTOP_SPLIT_MAX_PX: f64 = 64.0;
pub const MIN_SEAM_HIT_WIDTH: f64 = 8.0;
pub const OVERLAY_EDGE_BAND: f64 = 0.14;
pub const CLICK_SUPPRESS_MS: f64 = 350.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropTarget {
    Tab { panel: String, index: Option<usize> },
    Stage { stage: String },
    Dock { spec: DockSpec },
    Float,
}

#[derive(Clone, Debug)]
pub struct TabSortItem {
    pub view_id: String,
    pub x: f64,
    pub width: f64,
}

#[derive(Clone, Debug)]
pub struct TabSortState {
    pub row: Rect,
    pub items: Vec<TabSortItem>,
    pub order: Vec<String>,
    pub grab_offset: f64,
    pub started: bool,
    pub dragged_left: f64,
}

#[derive(Clone, Debug)]
pub struct DragSession {
    pub start_screen: Point,
    pub active: bool,
    pub origin: LayoutDocument,
    pub lifted: PanelNode,
    pub in_doc: bool,
    pub pending_tab: Option<String>,
    pub tab_sort: Option<TabSortState>,
    pub excluded_host: Option<String>,
    pub tab_origin: Option<Rect>,
    pub tab_rollback: bool,
    pub from_float: Option<FloatingLayer>,
    pub from_frame: bool,
    pub base: HashMap<String, Rect>,
    pub source_screen: Rect,
    pub pdoc: LayoutDocument,
    pub drop_base: HashMap<String, Entry>,
    pub collapsed: bool,
    pub layout_targets: HashMap<String, Rect>,
    pub floating_rect: Rect,
    pub pickup_at_ms: f64,
    pub compact_from: f64,
    pub compact_to: f64,
    pub compact_amount: f64,
    pub desktop_amount: f64,
    pub size_tick_ms: f64,
    pub pointer: Point,
    pub grab_x: f64,
    pub grab_y: f64,
    pub target: Option<DropTarget>,
    pub candidate: Option<DropTarget>,
    pub candidate_since_ms: Option<f64>,
    pub drop_label: String,
}

#[derive(Clone, Debug, Default)]
pub struct DragController {
    pub session: Option<DragSession>,
    pub suppress_clicks_until_ms: f64,
}

impl DragController {
    pub fn active(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.active)
    }

    pub fn suppress_clicks(&self, now_ms: f64) -> bool {
        now_ms < self.suppress_clicks_until_ms
    }

    pub fn lifted_panel(&self) -> Option<&PanelNode> {
        self.session.as_ref().filter(|s| s.active).map(|s| &s.lifted)
    }

    pub fn layout_targets(&self) -> Option<&HashMap<String, Rect>> {
        self.session.as_ref().filter(|s| s.active).map(|s| &s.layout_targets)
    }

    pub fn drop_label(&self) -> &str {
        self.session.as_ref().map_or("", |s| s.drop_label.as_str())
    }
}

pub fn same_target(a: Option<&DropTarget>, b: Option<&DropTarget>) -> bool {
    todo!("trellis-dnd: same_target")
}

/// Start a pointer drag from a panel's tab bar (whole panel when `view_id` is `None`, or a
/// single tab eligible for inline sort + detach when `panel.views.len() > 1`).
pub fn begin_drag(
    ws: &mut Workspace,
    panel_id: &str,
    view_id: Option<&str>,
    pointer_local: Point,
    tab_sort: Option<TabSortState>,
    now_ms: f64,
) {
    todo!("trellis-dnd: begin_drag")
}

/// Advance pointer movement during an active or pending drag (threshold 6 px, inline tab sort
/// while pointer stays in tab-bar row, detach + retarget + `SETTLE_MS = 150` hysteresis).
pub fn move_drag(ws: &mut Workspace, pointer_local: Point, now_ms: f64) {
    todo!("trellis-dnd: move_drag")
}

/// Poll the 150 ms target settle hysteresis timer and lifted-panel compacting interpolation.
/// Returns `true` if layout targets or lifted rect changed.
pub fn tick_drag(ws: &mut Workspace, now_ms: f64) -> bool {
    todo!("trellis-dnd: tick_drag")
}

/// Finish (`commit = true`) or cancel (`commit = false`, e.g. `Escape`) the current drag.
pub fn end_drag(ws: &mut Workspace, commit: bool, now_ms: f64) {
    todo!("trellis-dnd: end_drag")
}

/// Compute the retargeted [`DropTarget`] for `pointer_local` following the exact upstream priority:
/// 1. overlay floats (top z-order first) -> tab or center tab
/// 2. docked panel / collapsed LOD group -> tab bar / edge band / center tab (or float if floatMove)
/// 3. split seams within `max(inset, MIN_SEAM_HIT_WIDTH / 2)`
/// 4. empty stage edge band `min(64px, dim * 0.28)` vs desktop float / stage fill
/// 5. stage floats (when empty stage desktop)
/// 6. outer frame edge band `max(inset * 2, MIN_SEAM_HIT_WIDTH)`
/// 7. `excluded_host` & `allow` region filtering
pub fn retarget(ws: &Workspace, session: &DragSession) -> Option<DropTarget> {
    todo!("trellis-dnd: retarget")
}
