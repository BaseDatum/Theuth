//! Pure tree operations mirroring `@danfessler/trellis` `src/model/tree.ts` 1:1.
//! Owned by lane `trellis-model`.

use crate::model::{Axis, Edge, LayoutNode, PanelNode, Rect, SplitNode, StageNode};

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
    match axis {
        Axis::X => Rect {
            x: rect.x + offset * rect.w,
            y: rect.y,
            w: rect.w * share,
            h: rect.h,
        },
        Axis::Y => Rect {
            x: rect.x,
            y: rect.y + offset * rect.h,
            w: rect.w,
            h: rect.h * share,
        },
    }
}

pub fn sum(values: &[f64]) -> f64 {
    values.iter().copied().sum()
}

/// Normalize weights to strictly positive finite numbers summing to `1.0`.
pub fn normalize_weights(weights: &[f64]) -> Vec<f64> {
    if weights.is_empty() {
        return Vec::new();
    }
    let clean: Vec<f64> = weights
        .iter()
        .map(|&w| if w.is_finite() && w > 0.0 { w } else { 1e-3 })
        .collect();
    let total = sum(&clean);
    if total > 0.0 && total.is_finite() {
        clean.into_iter().map(|w| w / total).collect()
    } else {
        vec![1.0 / clean.len() as f64; clean.len()]
    }
}

pub fn find_node<'a>(node: Option<&'a LayoutNode>, id: &str) -> Option<&'a LayoutNode> {
    let node = node?;
    if node.id() == id {
        return Some(node);
    }
    match node {
        LayoutNode::Panel(_) => None,
        LayoutNode::Stage(stage) => find_node(stage.child.as_deref(), id),
        LayoutNode::Split(split) => {
            for child in &split.children {
                if let Some(found) = find_node(Some(child), id) {
                    return Some(found);
                }
            }
            None
        }
    }
}

pub fn find_panel<'a>(node: Option<&'a LayoutNode>, id: &str) -> Option<&'a PanelNode> {
    match find_node(node, id) {
        Some(LayoutNode::Panel(panel)) => Some(panel),
        _ => None,
    }
}

pub fn find_view_panel<'a>(node: Option<&'a LayoutNode>, view_id: &str) -> Option<&'a PanelNode> {
    let node = node?;
    match node {
        LayoutNode::Panel(panel) => panel.views.iter().any(|v| v == view_id).then_some(panel),
        LayoutNode::Stage(stage) => find_view_panel(stage.child.as_deref(), view_id),
        LayoutNode::Split(split) => {
            for child in &split.children {
                if let Some(found) = find_view_panel(Some(child), view_id) {
                    return Some(found);
                }
            }
            None
        }
    }
}

pub fn panels_of(node: Option<&LayoutNode>) -> Vec<PanelNode> {
    let mut out = Vec::new();
    collect_panels(node, &mut out);
    out
}

fn collect_panels(node: Option<&LayoutNode>, out: &mut Vec<PanelNode>) {
    let Some(node) = node else {
        return;
    };
    match node {
        LayoutNode::Panel(panel) => out.push(panel.clone()),
        LayoutNode::Stage(stage) => collect_panels(stage.child.as_deref(), out),
        LayoutNode::Split(split) => {
            for child in &split.children {
                collect_panels(Some(child), out);
            }
        }
    }
}

pub fn find_stage<'a>(node: Option<&'a LayoutNode>) -> Option<&'a StageNode> {
    let node = node?;
    match node {
        LayoutNode::Stage(stage) => Some(stage),
        LayoutNode::Panel(_) => None,
        LayoutNode::Split(split) => {
            for child in &split.children {
                if let Some(stage) = find_stage(Some(child)) {
                    return Some(stage);
                }
            }
            None
        }
    }
}

/// Flatten nested same-axis splits, drop empty panels/splits, unwrap 1-child splits,
/// and normalize split weights to sum to 1.0 (stage nodes never collapse).
pub fn normalize(node: LayoutNode) -> Option<LayoutNode> {
    match node {
        LayoutNode::Panel(panel) => {
            if panel.views.is_empty() {
                None
            } else {
                Some(LayoutNode::Panel(panel))
            }
        }
        LayoutNode::Stage(stage) => {
            let child = stage.child.and_then(|c| normalize(*c)).map(Box::new);
            Some(LayoutNode::Stage(StageNode { id: stage.id, child }))
        }
        LayoutNode::Split(split) => {
            let orig_len = split.children.len();
            let mut children = Vec::with_capacity(orig_len);
            let mut weights = Vec::with_capacity(orig_len);
            let mut flattened = false;

            for (i, child) in split.children.into_iter().enumerate() {
                let raw = split.weights.get(i).copied();
                let weight = match raw {
                    Some(w) if w.is_finite() && w > 0.0 => w,
                    _ => 1e-3,
                };
                let Some(next) = normalize(child) else {
                    flattened = true;
                    continue;
                };
                match next {
                    LayoutNode::Split(next_split) if next_split.axis == split.axis => {
                        flattened = true;
                        let total2 = sum(&next_split.weights);
                        let fallback_share = if next_split.children.is_empty() {
                            0.0
                        } else {
                            1.0 / next_split.children.len() as f64
                        };
                        for (j, grandchild) in next_split.children.into_iter().enumerate() {
                            let gw = next_split.weights.get(j).copied().unwrap_or(1e-3);
                            let ratio = if total2 > 0.0 && total2.is_finite() {
                                gw / total2
                            } else {
                                fallback_share
                            };
                            children.push(grandchild);
                            weights.push(weight * ratio);
                        }
                    }
                    other => {
                        children.push(other);
                        weights.push(weight);
                    }
                }
            }

            if children.is_empty() {
                return None;
            }
            if children.len() == 1 {
                return children.into_iter().next();
            }

            let total = sum(&weights);
            let normalized: Vec<f64> = if total > 0.0 && total.is_finite() {
                weights.iter().map(|&w| w / total).collect()
            } else {
                vec![1.0 / children.len() as f64; children.len()]
            };

            let final_weights = if !flattened
                && split.weights.len() == normalized.len()
                && split
                    .weights
                    .iter()
                    .zip(&normalized)
                    .all(|(orig, norm)| orig.is_finite() && (*orig - *norm).abs() < 1e-12)
            {
                split.weights
            } else {
                normalized
            };

            Some(LayoutNode::Split(SplitNode {
                id: split.id,
                axis: split.axis,
                weights: final_weights,
                children,
            }))
        }
    }
}

/// Remove `id` from `root` (stage nodes cannot be removed), redistributing its weight to
/// its next sibling (or previous sibling if last) and normalizing.
pub fn remove_node(root: Option<LayoutNode>, id: &str) -> Option<LayoutNode> {
    let root = root?;
    remove_node_inner(root, id).0
}

fn remove_node_inner(root: LayoutNode, id: &str) -> (Option<LayoutNode>, bool) {
    if root.id() == id {
        return if root.is_stage() {
            (Some(root), false)
        } else {
            (None, true)
        };
    }

    match root {
        LayoutNode::Panel(panel) => (Some(LayoutNode::Panel(panel)), false),
        LayoutNode::Stage(stage) => {
            let Some(child) = stage.child else {
                return (Some(LayoutNode::Stage(stage)), false);
            };
            if child.id() == id {
                if child.is_stage() {
                    return (
                        Some(LayoutNode::Stage(StageNode { id: stage.id, child: Some(child) })),
                        false,
                    );
                }
                return (Some(LayoutNode::Stage(StageNode { id: stage.id, child: None })), true);
            }
            let (next_child, changed) = remove_node_inner(*child, id);
            (
                Some(LayoutNode::Stage(StageNode {
                    id: stage.id,
                    child: next_child.map(Box::new),
                })),
                changed,
            )
        }
        LayoutNode::Split(mut split) => {
            if let Some(index) = split.children.iter().position(|c| c.id() == id) {
                if split.children[index].is_stage() {
                    return (Some(LayoutNode::Split(split)), false);
                }
                split.children.remove(index);
                let removed = if index < split.weights.len() {
                    split.weights.remove(index)
                } else {
                    0.0
                };
                if split.children.is_empty() {
                    return (None, true);
                }
                if !split.weights.is_empty() {
                    let target = index.min(split.weights.len() - 1);
                    split.weights[target] += removed;
                }
                return (normalize(LayoutNode::Split(split)), true);
            }

            let mut changed = false;
            let mut children = Vec::with_capacity(split.children.len());
            let mut weights = Vec::with_capacity(split.children.len());

            for (i, child) in split.children.into_iter().enumerate() {
                let w = split.weights.get(i).copied().unwrap_or(1e-3);
                let (next, child_changed) = remove_node_inner(child, id);
                if child_changed {
                    changed = true;
                }
                if let Some(node) = next {
                    children.push(node);
                    weights.push(w);
                } else if let Some(last_w) = weights.last_mut() {
                    *last_w += w;
                }
            }

            if !changed {
                return (
                    Some(LayoutNode::Split(SplitNode {
                        id: split.id,
                        axis: split.axis,
                        weights: split.weights,
                        children,
                    })),
                    false,
                );
            }
            if children.is_empty() {
                return (None, true);
            }
            (
                normalize(LayoutNode::Split(SplitNode {
                    id: split.id,
                    axis: split.axis,
                    weights,
                    children,
                })),
                true,
            )
        }
    }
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
    let Some(root) = root else {
        return Some(incoming);
    };
    let clamped_share = if share.is_finite() {
        share.clamp(0.1, 0.9)
    } else {
        0.5
    };
    let mut incoming_slot = Some(incoming);
    let mut split_id_slot = Some(split_id);
    insert_beside_inner(
        root,
        target_id,
        &mut incoming_slot,
        edge,
        &mut split_id_slot,
        clamped_share,
    )
    .0
}

fn insert_beside_inner(
    root: LayoutNode,
    target_id: &str,
    incoming: &mut Option<LayoutNode>,
    edge: Edge,
    split_id: &mut Option<String>,
    share: f64,
) -> (Option<LayoutNode>, bool) {
    if root.id() == target_id {
        if let (Some(inc), Some(sid)) = (incoming.take(), split_id.take()) {
            let before = edge_before(edge);
            let (weights, children) = if before {
                (vec![share, 1.0 - share], vec![inc, root])
            } else {
                (vec![1.0 - share, share], vec![root, inc])
            };
            let wrapped = LayoutNode::Split(SplitNode {
                id: sid,
                axis: edge_axis(edge),
                weights,
                children,
            });
            return (normalize(wrapped), true);
        }
        return (Some(root), false);
    }

    match root {
        LayoutNode::Panel(panel) => (Some(LayoutNode::Panel(panel)), false),
        LayoutNode::Stage(stage) => {
            let Some(child) = stage.child else {
                return (Some(LayoutNode::Stage(stage)), false);
            };
            let (next_child, changed) =
                insert_beside_inner(*child, target_id, incoming, edge, split_id, share);
            (
                Some(LayoutNode::Stage(StageNode {
                    id: stage.id,
                    child: next_child.map(Box::new),
                })),
                changed,
            )
        }
        LayoutNode::Split(split) => {
            let mut changed = false;
            let mut children = Vec::with_capacity(split.children.len());
            for child in split.children {
                let (next, child_changed) =
                    insert_beside_inner(child, target_id, incoming, edge, split_id, share);
                if child_changed {
                    changed = true;
                }
                if let Some(node) = next {
                    children.push(node);
                }
            }
            let rebuilt = LayoutNode::Split(SplitNode {
                id: split.id,
                axis: split.axis,
                weights: split.weights,
                children,
            });
            if changed {
                (normalize(rebuilt), true)
            } else {
                (Some(rebuilt), false)
            }
        }
    }
}

pub fn replace_node(
    root: Option<LayoutNode>,
    id: &str,
    replacement: LayoutNode,
) -> Option<LayoutNode> {
    let root = root?;
    let mut replacement_slot = Some(replacement);
    Some(replace_node_inner(root, id, &mut replacement_slot).0)
}

fn replace_node_inner(
    root: LayoutNode,
    id: &str,
    replacement: &mut Option<LayoutNode>,
) -> (LayoutNode, bool) {
    if root.id() == id {
        if let Some(rep) = replacement.take() {
            return (rep, true);
        }
        return (root, false);
    }

    match root {
        LayoutNode::Panel(panel) => (LayoutNode::Panel(panel), false),
        LayoutNode::Stage(stage) => {
            let Some(child) = stage.child else {
                return (LayoutNode::Stage(stage), false);
            };
            let (next_child, changed) = replace_node_inner(*child, id, replacement);
            (
                LayoutNode::Stage(StageNode {
                    id: stage.id,
                    child: Some(Box::new(next_child)),
                }),
                changed,
            )
        }
        LayoutNode::Split(split) => {
            let mut changed = false;
            let mut children = Vec::with_capacity(split.children.len());
            for child in split.children {
                let (next, child_changed) = replace_node_inner(child, id, replacement);
                if child_changed {
                    changed = true;
                }
                children.push(next);
            }
            (
                LayoutNode::Split(SplitNode {
                    id: split.id,
                    axis: split.axis,
                    weights: split.weights,
                    children,
                }),
                changed,
            )
        }
    }
}
