//! Split divider push-constraint resize (`drag_boundary`, `reweigh`, `equalize_split`) and
//! 8-direction floating panel resize mirroring `src/model/resize.ts` + `workspace.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::HashMap;

use crate::layout::LayoutMetrics;
use crate::model::{Axis, LayoutNode, Point, Rect};

/// Active split-divider push solver built by [`drag_boundary`].
/// Preserves upstream constraint DAG push semantics + 50-step binary search for cramped splits.
#[derive(Clone, Debug)]
pub struct BoundaryDrag {
    pub split_id: String,
    pub index: usize,
    pub axis: Axis,
    pub start: f64,
    pub min: f64,
    pub max: f64,
    pub reach_min: f64,
    pub reach_max: f64,
    pub grab_world: f64,
    pub origin_root: LayoutNode,
}

impl BoundaryDrag {
    /// Solve for the new `LayoutNode` tree when the handle moves to `target` (world fraction).
    pub fn solve_to(&self, current_root: &LayoutNode, metrics: &LayoutMetrics<'_>, target: f64) -> LayoutNode {
        todo!("trellis-layout-resize: BoundaryDrag::solve_to")
    }
}

pub fn drag_boundary(
    root: &LayoutNode,
    metrics: &LayoutMetrics<'_>,
    split_id: &str,
    index: usize,
) -> Option<BoundaryDrag> {
    todo!("trellis-layout-resize: drag_boundary")
}

pub fn reweigh(node: &LayoutNode, weights: &HashMap<String, Vec<f64>>) -> LayoutNode {
    todo!("trellis-layout-resize: reweigh")
}

/// Double-click on divider `(split_id, index)` equalizes the two adjacent weights.
pub fn equalize_split(root: &LayoutNode, split_id: &str, index: usize) -> Option<LayoutNode> {
    todo!("trellis-layout-resize: equalize_split")
}

/// 8-direction floating window resize handle (`n`, `s`, `e`, `w`, `ne`, `nw`, `se`, `sw`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatResizeDir {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl FloatResizeDir {
    pub const ALL: [Self; 8] = [
        Self::N,
        Self::S,
        Self::E,
        Self::W,
        Self::NE,
        Self::NW,
        Self::SE,
        Self::SW,
    ];
}

#[derive(Clone, Debug)]
pub struct FloatResizeSession {
    pub panel_id: String,
    pub dir: FloatResizeDir,
    pub start_rect_screen: Rect,
    pub start_pointer: Point,
}

/// Compute updated floating panel screen rect obeying `min_w = 160`, `min_h = tabbar_height + 60`.
pub fn apply_float_resize(
    session: &FloatResizeSession,
    pointer: Point,
    tabbar_height: f64,
) -> Rect {
    todo!("trellis-layout-resize: apply_float_resize")
}
