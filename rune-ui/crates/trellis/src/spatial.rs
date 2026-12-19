//! Spatial navigation, framing, and drop-seam geometry mirroring `src/model/spatial.ts` 1:1.
//! Owned by lane `trellis-model`.

use std::collections::HashMap;

use crate::layout::{Entry, LayoutMetrics};
use crate::model::{Axis, Edge, LayoutNode, Point, Rect};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub id: String,
    pub leaves: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaximizeSession {
    pub id: String,
    pub return_path: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropRects {
    pub slot: Rect,
    pub remaining: Rect,
    pub collapsed: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeamSpec {
    pub axis: Axis,
    pub leaves: Vec<String>,
    pub before: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockSpec {
    pub id: String,
    pub edge: Edge,
    pub boundary: Option<usize>,
    pub seam: Option<SeamSpec>,
}

pub fn leaf_ids(node: Option<&LayoutNode>) -> Vec<String> {
    todo!("trellis-model: leaf_ids")
}

/// Like `layout_rects`, plus virtual range splits for every contiguous subset of >= 2 children
/// inside any split with >= 3 children.
pub fn focus_layout(
    root: Option<&LayoutNode>,
    metrics: Option<&LayoutMetrics>,
) -> HashMap<String, Entry> {
    todo!("trellis-model: focus_layout")
}

pub fn nav_parent(entries: &HashMap<String, Entry>, id: &str) -> Option<String> {
    todo!("trellis-model: nav_parent")
}

pub fn nav_node(entries: &HashMap<String, Entry>, id: &str) -> String {
    todo!("trellis-model: nav_node")
}

pub fn same_rect(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() < 1e-9
        && (a.y - b.y).abs() < 1e-9
        && (a.w - b.w).abs() < 1e-9
        && (a.h - b.h).abs() < 1e-9
}

pub fn contains_node(node: &LayoutNode, id: &str) -> bool {
    todo!("trellis-model: contains_node")
}

pub fn best_fit(camera: Rect, entries: &HashMap<String, Entry>) -> String {
    todo!("trellis-model: best_fit")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HierarchyDirection {
    In,
    Out,
}

pub fn hierarchy_step(
    entries: &HashMap<String, Entry>,
    focused: &str,
    direction: HierarchyDirection,
    point: Point,
) -> String {
    todo!("trellis-model: hierarchy_step")
}

pub fn frame_leaves(root: Option<&LayoutNode>, ids: &[String]) -> Option<String> {
    todo!("trellis-model: frame_leaves")
}

pub fn rectangle_camera(a: Point, b: Point, viewport: Rect, camera: Rect) -> Rect {
    todo!("trellis-model: rectangle_camera")
}

pub fn record_visit(visits: Vec<Visit>, index: usize, visit: Visit) -> (Vec<Visit>, usize) {
    todo!("trellis-model: record_visit")
}

pub fn saved_frame_destination(root: Option<&LayoutNode>, leaves: &[String]) -> Option<String> {
    todo!("trellis-model: saved_frame_destination")
}

pub fn maximize_transition(
    entries: &HashMap<String, Entry>,
    root_id: &str,
    focused: &str,
    id: &str,
    session: Option<MaximizeSession>,
) -> (String, Option<MaximizeSession>) {
    todo!("trellis-model: maximize_transition")
}

/// Returns the edge within the 28% band (`<= 0.28`), or `None` for the center tab zone.
pub fn drop_edge(point: Point, rect: Rect) -> Option<Edge> {
    todo!("trellis-model: drop_edge")
}

pub fn drop_rects(rect: Rect, edge: Edge) -> DropRects {
    todo!("trellis-model: drop_rects")
}

pub fn seam_target(group: &crate::model::SplitNode, boundary: usize) -> DockSpec {
    todo!("trellis-model: seam_target")
}

pub fn tile_drop_target(entries: &HashMap<String, Entry>, id: &str, edge: Edge) -> DockSpec {
    todo!("trellis-model: tile_drop_target")
}

pub fn frame_drop_target(
    group: &LayoutNode,
    point: Point,
    width: f64,
    height: f64,
    radius: f64,
) -> Option<DockSpec> {
    todo!("trellis-model: frame_drop_target")
}

pub fn insert_at_seam(
    root: LayoutNode,
    seam: &SeamSpec,
    incoming: LayoutNode,
    split_id: String,
) -> LayoutNode {
    todo!("trellis-model: insert_at_seam")
}

pub fn apply_dock_target(
    root: Option<LayoutNode>,
    target: &DockSpec,
    incoming: LayoutNode,
    split_id: String,
) -> LayoutNode {
    todo!("trellis-model: apply_dock_target")
}
