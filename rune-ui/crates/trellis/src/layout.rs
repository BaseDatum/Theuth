//! Geometry computation (`layout_rects`, `layout_by_weights`, `layout_with_minimums`,
//! `distribute`) mirroring `@danfessler/trellis` `src/model/tree.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::HashMap;

use crate::model::{Axis, LayoutNode, Rect};

#[derive(Clone, Debug)]
pub struct Entry {
    pub node: LayoutNode,
    pub rect: Rect,
    pub parent: Option<String>,
    /// Scale factor applied when cramped groups scale down (`1.0` = unscaled).
    pub scale: Option<f64>,
    /// True for virtual contiguous-range split entries created by `focus_layout`.
    pub is_virtual: bool,
}

/// Pixel dimensions and per-node minimum callback used by `layout_rects` and `drag_boundary`.
pub struct LayoutMetrics<'a> {
    pub width: f64,
    pub height: f64,
    pub min: &'a dyn Fn(&LayoutNode, Axis) -> f64,
}

/// World geometry of every node, as fractions of the whole layout (`0.0..=1.0`).
/// With `metrics`, each split keeps its children at their minimums and scales down when cramped.
pub fn layout_rects(
    node: Option<&LayoutNode>,
    metrics: Option<&LayoutMetrics<'_>>,
) -> HashMap<String, Entry> {
    todo!("trellis-layout-resize: layout_rects")
}

pub fn layout_by_weights(
    node: &LayoutNode,
    rect: Rect,
    parent: Option<String>,
    out: &mut HashMap<String, Entry>,
) {
    todo!("trellis-layout-resize: layout_by_weights")
}

pub fn layout_with_minimums(
    node: &LayoutNode,
    rect: Rect,
    size: (f64, f64),
    scale: f64,
    parent: Option<String>,
    metrics: &LayoutMetrics<'_>,
    out: &mut HashMap<String, Entry>,
) {
    todo!("trellis-layout-resize: layout_with_minimums")
}

/// Water-filling distribution enforcing `mins[i]` for every child while distributing remaining
/// extent proportionally to `weights`.
pub fn distribute(total: f64, weights: &[f64], mins: &[f64]) -> Vec<f64> {
    todo!("trellis-layout-resize: distribute")
}
