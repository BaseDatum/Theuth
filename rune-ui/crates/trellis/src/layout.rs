//! Geometry computation (`layout_rects`, `layout_by_weights`, `layout_with_minimums`,
//! `distribute`) mirroring `@danfessler/trellis` `src/model/tree.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::HashMap;

use crate::model::{Axis, LayoutNode, Rect, SplitNode};
use crate::tree::{slice, sum};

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
    let mut out = HashMap::new();
    let Some(root) = node else {
        return out;
    };
    if let Some(m) = metrics {
        if m.width.is_finite() && m.height.is_finite() && m.width > 0.0 && m.height > 0.0 {
            layout_with_minimums(root, Rect::UNIT, (m.width, m.height), 1.0, None, m, &mut out);
            return out;
        }
    }
    layout_by_weights(root, Rect::UNIT, None, &mut out);
    out
}

pub fn layout_by_weights(
    node: &LayoutNode,
    rect: Rect,
    parent: Option<String>,
    out: &mut HashMap<String, Entry>,
) {
    out.insert(
        node.id().to_string(),
        Entry {
            node: node.clone(),
            rect,
            parent,
            scale: None,
            is_virtual: false,
        },
    );

    match node {
        LayoutNode::Stage(stage) => {
            if let Some(child) = &stage.child {
                layout_by_weights(child, rect, Some(stage.id.clone()), out);
            }
        }
        LayoutNode::Split(split) => {
            let n = split.children.len();
            if n == 0 {
                return;
            }
            let total: f64 = split
                .weights
                .iter()
                .take(n)
                .copied()
                .filter(|w| w.is_finite() && *w > 0.0)
                .sum();
            let use_weights = total.is_finite() && total > 0.0;
            let equal = 1.0 / (n as f64);
            let mut offset = 0.0;
            for (i, child) in split.children.iter().enumerate() {
                let share = if use_weights {
                    let w = split.weights.get(i).copied().unwrap_or(0.0);
                    if w.is_finite() && w > 0.0 { w / total } else { 0.0 }
                } else {
                    equal
                };
                let child_rect = slice(rect, split.axis, offset, share);
                layout_by_weights(child, child_rect, Some(split.id.clone()), out);
                offset += share;
            }
        }
        LayoutNode::Panel(_) => {}
    }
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
    match node {
        LayoutNode::Stage(stage) => {
            out.insert(
                stage.id.clone(),
                Entry {
                    node: node.clone(),
                    rect,
                    parent,
                    scale: Some(scale),
                    is_virtual: false,
                },
            );
            if let Some(child) = &stage.child {
                layout_with_minimums(child, rect, size, scale, Some(stage.id.clone()), metrics, out);
            }
        }
        LayoutNode::Panel(panel) => {
            out.insert(
                panel.id.clone(),
                Entry {
                    node: node.clone(),
                    rect,
                    parent,
                    scale: Some(scale),
                    is_virtual: false,
                },
            );
        }
        LayoutNode::Split(split) => {
            let n = split.children.len();
            if n == 0 {
                out.insert(
                    split.id.clone(),
                    Entry {
                        node: node.clone(),
                        rect,
                        parent,
                        scale: Some(scale),
                        is_virtual: false,
                    },
                );
                return;
            }

            let along = split.axis;
            let across = match along {
                Axis::X => Axis::Y,
                Axis::Y => Axis::X,
            };

            let mins: Vec<f64> = split
                .children
                .iter()
                .map(|c| {
                    let v = (metrics.min)(c, along);
                    if v.is_finite() && v > 0.0 { v } else { 0.0 }
                })
                .collect();
            let need_along = sum(&mins);
            let need_across = split
                .children
                .iter()
                .map(|c| {
                    let v = (metrics.min)(c, across);
                    if v.is_finite() && v > 0.0 { v } else { 0.0 }
                })
                .fold(0.0_f64, f64::max);

            let size_along = if along == Axis::X { size.0 } else { size.1 };
            let size_across = if across == Axis::X { size.0 } else { size.1 };

            let s_along = if need_along > 0.0 { size_along / need_along } else { 1.0 };
            let s_across = if need_across > 0.0 { size_across / need_across } else { 1.0 };
            let s = 1.0_f64.min(s_along).min(s_across);

            if !s.is_finite() || s <= 1e-9 || size_along <= 0.0 || size_across <= 0.0 {
                // Degenerate zero-sized container: fall back to normalized weights without NaNs.
                let total: f64 = split
                    .weights
                    .iter()
                    .take(n)
                    .copied()
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .sum();
                let equal = 1.0 / (n as f64);
                let fractions: Vec<f64> = (0..n)
                    .map(|i| {
                        if total > 0.0 && total.is_finite() {
                            let w = split.weights.get(i).copied().unwrap_or(0.0);
                            if w.is_finite() && w > 0.0 { w / total } else { 0.0 }
                        } else {
                            equal
                        }
                    })
                    .collect();
                let resolved = SplitNode {
                    id: split.id.clone(),
                    axis: split.axis,
                    weights: fractions.clone(),
                    children: split.children.clone(),
                };
                out.insert(
                    split.id.clone(),
                    Entry {
                        node: LayoutNode::Split(resolved),
                        rect,
                        parent,
                        scale: Some(scale),
                        is_virtual: false,
                    },
                );
                let mut offset = 0.0;
                for (i, child) in split.children.iter().enumerate() {
                    let share = fractions[i];
                    let child_size = if along == Axis::X {
                        (size.0 * share, size.1)
                    } else {
                        (size.0, size.1 * share)
                    };
                    let child_rect = slice(rect, along, offset, share);
                    layout_with_minimums(
                        child,
                        child_rect,
                        child_size,
                        scale,
                        Some(split.id.clone()),
                        metrics,
                        out,
                    );
                    offset += share;
                }
                return;
            }

            let natural = (size.0 / s, size.1 / s);
            let natural_along = if along == Axis::X { natural.0 } else { natural.1 };
            let extents = distribute(natural_along, &split.weights, &mins);
            let fractions: Vec<f64> = if natural_along > 0.0 && natural_along.is_finite() {
                extents.iter().map(|&e| (e / natural_along).max(0.0)).collect()
            } else {
                vec![1.0 / (n as f64); n]
            };

            let resolved = SplitNode {
                id: split.id.clone(),
                axis: split.axis,
                weights: fractions.clone(),
                children: split.children.clone(),
            };
            out.insert(
                split.id.clone(),
                Entry {
                    node: LayoutNode::Split(resolved),
                    rect,
                    parent,
                    scale: Some(scale),
                    is_virtual: false,
                },
            );

            let mut offset = 0.0;
            let child_scale = scale * s;
            for (i, child) in split.children.iter().enumerate() {
                let share = fractions[i];
                let child_size = if along == Axis::X {
                    (extents[i], natural.1)
                } else {
                    (natural.0, extents[i])
                };
                let child_rect = slice(rect, along, offset, share);
                layout_with_minimums(
                    child,
                    child_rect,
                    child_size,
                    child_scale,
                    Some(split.id.clone()),
                    metrics,
                    out,
                );
                offset += share;
            }
        }
    }
}

/// Water-filling distribution enforcing `mins[i]` for every child while distributing remaining
/// extent proportionally to `weights`.
pub fn distribute(total: f64, weights: &[f64], mins: &[f64]) -> Vec<f64> {
    let n = weights.len().max(mins.len());
    if n == 0 {
        return Vec::new();
    }
    let mut out = vec![0.0; n];
    let mut free: Vec<usize> = (0..n).collect();
    let mut remaining = if total.is_finite() { total.max(0.0) } else { 0.0 };

    while !free.is_empty() {
        let w_sum: f64 = free
            .iter()
            .map(|&i| {
                let w = weights.get(i).copied().unwrap_or(0.0);
                if w.is_finite() && w > 0.0 { w } else { 0.0 }
            })
            .sum();
        let mut clamped = false;
        let mut next_free = Vec::with_capacity(free.len());

        for &i in &free {
            let w = weights.get(i).copied().unwrap_or(0.0);
            let safe_w = if w.is_finite() && w > 0.0 { w } else { 0.0 };
            let share = if w_sum > 0.0 && w_sum.is_finite() {
                remaining * (safe_w / w_sum)
            } else {
                remaining / (free.len() as f64)
            };
            let min_i = mins.get(i).copied().unwrap_or(0.0);
            let safe_min = if min_i.is_finite() && min_i > 0.0 { min_i } else { 0.0 };
            if share < safe_min {
                out[i] = safe_min;
                remaining = (remaining - safe_min).max(0.0);
                clamped = true;
            } else {
                out[i] = share;
                next_free.push(i);
            }
        }

        if !clamped {
            break;
        }
        free = next_free;
    }

    out
}
