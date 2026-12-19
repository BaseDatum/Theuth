//! Pure tree operations mirroring `@danfessler/trellis` `src/model/tree.ts` 1:1.
//! Owned by lane `trellis-model`.

use crate::model::{Axis, Edge, LayoutNode, PanelNode, Rect, StageNode};

#[inline]
pub fn edge_axis(edge: Edge) -> Axis {
    match edge {
        Edge::Left | Edge::Right => Axis::X,
        Edge::Top | Edge::Bottom => Axis::Y,
    }
}

#[inline]
pub fn edge_before(edge: Edge) -> bool {
    matches!(edge, Edge::Left | Edge::Top)
}

pub fn slice(rect: Rect, axis: Axis, offset: f64, share: f64) -> Rect {
    todo!("trellis-model: slice")
}

pub fn sum(values: &[f64]) -> f64 {
    values.iter().copied().sum()
}

pub fn find_node<'a>(node: Option<&'a LayoutNode>, id: &str) -> Option<&'a LayoutNode> {
    todo!("trellis-model: find_node")
}

pub fn panels_of(node: Option<&LayoutNode>) -> Vec<PanelNode> {
    todo!("trellis-model: panels_of")
}

pub fn find_stage<'a>(node: Option<&'a LayoutNode>) -> Option<&'a StageNode> {
    todo!("trellis-model: find_stage")
}

/// Flatten nested same-axis splits, drop empty panels/splits, unwrap 1-child splits,
/// and normalize split weights to sum to 1.0 (stage nodes never collapse).
pub fn normalize(node: LayoutNode) -> Option<LayoutNode> {
    todo!("trellis-model: normalize")
}

/// Remove `id` from `root` (stage nodes cannot be removed), redistributing its weight to
/// its next sibling (or previous sibling if last) and normalizing.
pub fn remove_node(root: Option<LayoutNode>, id: &str) -> Option<LayoutNode> {
    todo!("trellis-model: remove_node")
}

/// Insert `incoming` beside `target_id` on `edge` with `share` clamped to `0.1..=0.9`,
/// then normalize (which flattens into the parent split when axes match).
pub fn insert_beside(
    root: Option<LayoutNode>,
    target_id: &str,
    incoming: LayoutNode,
    edge: Edge,
    split_id: String,
    share: f64,
) -> Option<LayoutNode> {
    todo!("trellis-model: insert_beside")
}

pub fn replace_node(
    root: Option<LayoutNode>,
    id: &str,
    replacement: LayoutNode,
) -> Option<LayoutNode> {
    todo!("trellis-model: replace_node")
}
