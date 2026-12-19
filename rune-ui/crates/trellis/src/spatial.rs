//! Spatial navigation, framing, and drop-seam geometry mirroring `src/model/spatial.ts` 1:1.
//! Owned by lane `trellis-model`.

use std::collections::{HashMap, HashSet};

use crate::layout::{Entry, LayoutMetrics, layout_rects};
use crate::model::{Axis, Edge, LayoutNode, Point, Rect, SplitNode, StageNode};
use crate::tree::{edge_axis, insert_beside, normalize, sum};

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
    let mut out = Vec::new();
    collect_leaf_ids(node, &mut out);
    out
}

fn collect_leaf_ids(node: Option<&LayoutNode>, out: &mut Vec<String>) {
    let Some(node) = node else {
        return;
    };
    match node {
        LayoutNode::Panel(panel) => out.push(panel.id.clone()),
        LayoutNode::Stage(stage) => {
            if let Some(child) = stage.child.as_deref() {
                collect_leaf_ids(Some(child), out);
            } else {
                out.push(stage.id.clone());
            }
        }
        LayoutNode::Split(split) => {
            for child in &split.children {
                collect_leaf_ids(Some(child), out);
            }
        }
    }
}

fn range_id(split_id: &str, children: &[LayoutNode]) -> String {
    let mut ids = Vec::with_capacity(children.len() + 1);
    ids.push(split_id);
    for child in children {
        ids.push(child.id());
    }
    let encoded = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
    format!("range:{encoded}")
}

/// Like `layout_rects`, plus virtual range splits for every contiguous subset of >= 2 children
/// inside any split with >= 3 children.
pub fn focus_layout(
    root: Option<&LayoutNode>,
    metrics: Option<&LayoutMetrics>,
) -> HashMap<String, Entry> {
    let mut entries = layout_rects(root, metrics);
    let splits: Vec<SplitNode> = entries
        .values()
        .filter_map(|e| match &e.node {
            LayoutNode::Split(s) if s.children.len() >= 3 => Some(s.clone()),
            _ => None,
        })
        .collect();

    for split in splits {
        let len = split.children.len();
        for start in 0..(len - 1) {
            for end in (start + 2)..=len {
                if start == 0 && end == len {
                    continue;
                }
                let children = split.children[start..end].to_vec();
                let Some(first_entry) = entries.get(children[0].id()) else {
                    continue;
                };
                let Some(last_entry) = entries.get(children[children.len() - 1].id()) else {
                    continue;
                };
                let first = first_entry.rect;
                let last = last_entry.rect;
                let id = range_id(&split.id, &children);
                let slice_weights = if end <= split.weights.len() {
                    split.weights[start..end].to_vec()
                } else {
                    vec![1.0; children.len()]
                };
                let total = sum(&slice_weights);
                let norm_weights: Vec<f64> = if total > 0.0 && total.is_finite() {
                    slice_weights.iter().map(|&w| w / total).collect()
                } else {
                    vec![1.0 / children.len() as f64; children.len()]
                };
                entries.insert(
                    id.clone(),
                    Entry {
                        node: LayoutNode::Split(SplitNode {
                            id: id.clone(),
                            axis: split.axis,
                            children,
                            weights: norm_weights,
                        }),
                        rect: Rect {
                            x: first.x,
                            y: first.y,
                            w: last.x + last.w - first.x,
                            h: last.y + last.h - first.y,
                        },
                        parent: Some(split.id.clone()),
                        scale: None,
                        is_virtual: true,
                    },
                );
            }
        }
    }

    entries
}

pub fn nav_parent(entries: &HashMap<String, Entry>, id: &str) -> Option<String> {
    let entry = entries.get(id)?;
    let mut at = entry.parent.as_deref();
    while let Some(parent_id) = at {
        let parent = entries.get(parent_id)?;
        if !same_rect(parent.rect, entry.rect) {
            return Some(parent_id.to_string());
        }
        at = parent.parent.as_deref();
    }
    None
}

pub fn nav_node(entries: &HashMap<String, Entry>, id: &str) -> String {
    let mut node = entries.get(id).map(|e| &e.node);
    while let Some(LayoutNode::Stage(stage)) = node {
        let Some(child) = stage.child.as_deref() else {
            break;
        };
        node = Some(child);
    }
    node.map(|n| n.id().to_string())
        .unwrap_or_else(|| id.to_string())
}

pub fn same_rect(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() < 1e-9
        && (a.y - b.y).abs() < 1e-9
        && (a.w - b.w).abs() < 1e-9
        && (a.h - b.h).abs() < 1e-9
}

pub fn contains_node(node: &LayoutNode, id: &str) -> bool {
    if node.id() == id {
        return true;
    }
    match node {
        LayoutNode::Panel(_) => false,
        LayoutNode::Stage(stage) => stage
            .child
            .as_deref()
            .is_some_and(|c| contains_node(c, id)),
        LayoutNode::Split(split) => split.children.iter().any(|c| contains_node(c, id)),
    }
}

pub fn best_fit(camera: Rect, entries: &HashMap<String, Entry>) -> String {
    if camera.w <= 0.0 || camera.h <= 0.0 {
        return String::new();
    }
    let mut best = String::new();
    let mut score = f64::INFINITY;
    for (id, entry) in entries {
        if let LayoutNode::Stage(stage) = &entry.node {
            if stage.child.is_some() {
                continue;
            }
        }
        let r = entry.rect;
        if r.w <= 0.0 || r.h <= 0.0 {
            continue;
        }
        let size = (r.w / camera.w).ln().abs() + (r.h / camera.h).ln().abs();
        let distance = ((r.x + r.w / 2.0 - camera.x - camera.w / 2.0) / camera.w)
            .hypot((r.y + r.h / 2.0 - camera.y - camera.h / 2.0) / camera.h);
        let next = size + distance * 2.5;
        if next < score || (next == score && (best.is_empty() || id.as_str() < best.as_str())) {
            best = id.clone();
            score = next;
        }
    }
    best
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
    let id = nav_node(entries, focused);
    let Some(entry) = entries.get(&id) else {
        return focused.to_string();
    };
    if direction == HierarchyDirection::Out {
        return nav_parent(entries, &id).unwrap_or(id);
    }
    let LayoutNode::Split(ref split) = entry.node else {
        return id;
    };
    if split.children.is_empty() {
        return id;
    }
    let coordinate = match split.axis {
        Axis::X => point.x,
        Axis::Y => point.y,
    };
    for child in &split.children[..split.children.len() - 1] {
        if let Some(child_entry) = entries.get(child.id()) {
            let r = child_entry.rect;
            let bound = match split.axis {
                Axis::X => r.x + r.w,
                Axis::Y => r.y + r.h,
            };
            if coordinate < bound {
                return nav_node(entries, child.id());
            }
        }
    }
    nav_node(entries, split.children[split.children.len() - 1].id())
}

pub fn frame_leaves(root: Option<&LayoutNode>, ids: &[String]) -> Option<String> {
    let root = root?;
    let entries = focus_layout(Some(root), None);
    let wanted: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| entries.contains_key(*id))
        .collect();
    let mut best = entries.get(root.id())?;
    let mut best_area = best.rect.w * best.rect.h;
    for entry in entries.values() {
        if let LayoutNode::Stage(stage) = &entry.node {
            if stage.child.is_some() {
                continue;
            }
        }
        let area = entry.rect.w * entry.rect.h;
        if area < best_area && wanted.iter().all(|id| contains_node(&entry.node, id)) {
            best = entry;
            best_area = area;
        }
    }
    Some(best.node.id().to_string())
}

pub fn rectangle_camera(a: Point, b: Point, viewport: Rect, camera: Rect) -> Rect {
    let clamp01 = |value: f64| {
        if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let ax = if viewport.w > 0.0 {
        clamp01((a.x - viewport.x) / viewport.w)
    } else {
        0.0
    };
    let ay = if viewport.h > 0.0 {
        clamp01((a.y - viewport.y) / viewport.h)
    } else {
        0.0
    };
    let bx = if viewport.w > 0.0 {
        clamp01((b.x - viewport.x) / viewport.w)
    } else {
        0.0
    };
    let by = if viewport.h > 0.0 {
        clamp01((b.y - viewport.y) / viewport.h)
    } else {
        0.0
    };
    Rect {
        x: camera.x + ax.min(bx) * camera.w,
        y: camera.y + ay.min(by) * camera.h,
        w: (bx - ax).abs() * camera.w,
        h: (by - ay).abs() * camera.h,
    }
}

pub fn record_visit(mut visits: Vec<Visit>, index: usize, visit: Visit) -> (Vec<Visit>, usize) {
    if let Some(previous) = visits.get(index) {
        if previous.id == visit.id && previous.leaves.join("|") == visit.leaves.join("|") {
            return (visits, index);
        }
    }
    let keep = (index + 1).min(visits.len());
    visits.truncate(keep);
    visits.push(visit);
    let next_index = visits.len() - 1;
    (visits, next_index)
}

pub fn saved_frame_destination(root: Option<&LayoutNode>, leaves: &[String]) -> Option<String> {
    let entries = layout_rects(root, None);
    let surviving: Vec<String> = leaves
        .iter()
        .filter(|id| entries.contains_key(id.as_str()))
        .cloned()
        .collect();
    if surviving.is_empty() {
        None
    } else {
        frame_leaves(root, &surviving)
    }
}

pub fn maximize_transition(
    entries: &HashMap<String, Entry>,
    root_id: &str,
    focused: &str,
    id: &str,
    session: Option<MaximizeSession>,
) -> (String, Option<MaximizeSession>) {
    if focused == id {
        let destination = if session.as_ref().is_some_and(|s| s.id == id) {
            session
                .as_ref()
                .and_then(|s| {
                    s.return_path
                        .iter()
                        .find(|key| key.as_str() != id && entries.contains_key(key.as_str()))
                        .cloned()
                })
                .unwrap_or_else(|| root_id.to_string())
        } else {
            nav_parent(entries, id).unwrap_or_else(|| root_id.to_string())
        };
        return (destination, None);
    }

    let mut return_path = Vec::new();
    let mut at: Option<&str> = Some(focused);
    while let Some(cur) = at {
        return_path.push(cur.to_string());
        at = entries.get(cur).and_then(|e| e.parent.as_deref());
    }
    (
        id.to_string(),
        Some(MaximizeSession { id: id.to_string(), return_path }),
    )
}

/// Returns the edge within the 28% band (`<= 0.28`), or `None` for the center tab zone.
pub fn drop_edge(point: Point, rect: Rect) -> Option<Edge> {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return None;
    }
    let x = (point.x - rect.x) / rect.w;
    let y = (point.y - rect.y) / rect.h;
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return None;
    }
    let mut edges = [
        (Edge::Left, x),
        (Edge::Right, 1.0 - x),
        (Edge::Top, y),
        (Edge::Bottom, 1.0 - y),
    ];
    edges.sort_by(|a, b| a.1.total_cmp(&b.1));
    if edges[0].1 <= 0.28 {
        Some(edges[0].0)
    } else {
        None
    }
}

pub fn drop_rects(rect: Rect, edge: Edge) -> DropRects {
    let mut slot = rect;
    let mut remaining = rect;
    let mut collapsed = rect;
    match edge {
        Edge::Left | Edge::Right => {
            slot.w = rect.w / 2.0;
            remaining.w = slot.w;
            collapsed.w = 0.0;
            if edge == Edge::Left {
                remaining.x += slot.w;
            } else {
                slot.x += slot.w;
                collapsed.x += rect.w;
            }
        }
        Edge::Top | Edge::Bottom => {
            slot.h = rect.h / 2.0;
            remaining.h = slot.h;
            collapsed.h = 0.0;
            if edge == Edge::Top {
                remaining.y += slot.h;
            } else {
                slot.y += slot.h;
                collapsed.y += rect.h;
            }
        }
    }
    DropRects { slot, remaining, collapsed }
}

pub fn seam_target(group: &SplitNode, boundary: usize) -> DockSpec {
    let clamped = boundary.min(group.children.len());
    let group_node = LayoutNode::Split(group.clone());
    let before = group.children[..clamped]
        .iter()
        .flat_map(|c| leaf_ids(Some(c)))
        .collect();
    DockSpec {
        id: group.id.clone(),
        edge: match group.axis {
            Axis::X => Edge::Left,
            Axis::Y => Edge::Top,
        },
        boundary: Some(boundary),
        seam: Some(SeamSpec {
            axis: group.axis,
            leaves: leaf_ids(Some(&group_node)),
            before,
        }),
    }
}

pub fn tile_drop_target(entries: &HashMap<String, Entry>, id: &str, edge: Edge) -> DockSpec {
    let parent_node = entries
        .get(id)
        .and_then(|e| e.parent.as_deref())
        .and_then(|pid| entries.get(pid))
        .map(|e| &e.node);
    if let Some(LayoutNode::Split(parent)) = parent_node {
        if parent.axis == edge_axis(edge) {
            if let Some(index) = parent.children.iter().position(|child| child.id() == id) {
                let offset = usize::from(matches!(edge, Edge::Right | Edge::Bottom));
                return seam_target(parent, index + offset);
            }
        }
    }
    DockSpec {
        id: id.to_string(),
        edge,
        boundary: None,
        seam: None,
    }
}

pub fn frame_drop_target(
    group: &LayoutNode,
    point: Point,
    width: f64,
    height: f64,
    radius: f64,
) -> Option<DockSpec> {
    if point.x < 0.0 || point.y < 0.0 || point.x > width || point.y > height {
        return None;
    }
    let mut distances = [
        (Edge::Left, point.x),
        (Edge::Right, width - point.x),
        (Edge::Top, point.y),
        (Edge::Bottom, height - point.y),
    ];
    distances.sort_by(|a, b| a.1.total_cmp(&b.1));
    let (edge, distance) = distances[0];
    if distance > radius {
        return None;
    }
    let axis = edge_axis(edge);
    let after = matches!(edge, Edge::Right | Edge::Bottom);
    let inner = match group {
        LayoutNode::Stage(stage) => stage.child.as_deref().unwrap_or(group),
        other => other,
    };
    if let LayoutNode::Split(split) = inner {
        if split.axis == axis {
            let boundary = if after { split.children.len() } else { 0 };
            return Some(seam_target(split, boundary));
        }
    }
    let leaves = leaf_ids(Some(group));
    let before = if after { leaves.clone() } else { Vec::new() };
    Some(DockSpec {
        id: group.id().to_string(),
        edge,
        boundary: None,
        seam: Some(SeamSpec { axis, leaves, before }),
    })
}

pub fn insert_at_seam(
    root: LayoutNode,
    seam: &SeamSpec,
    incoming: LayoutNode,
    split_id: String,
) -> LayoutNode {
    let surviving: HashSet<String> = leaf_ids(Some(&root))
        .into_iter()
        .filter(|id| seam.leaves.iter().any(|l| l == id))
        .collect();
    if surviving.is_empty() {
        return root;
    }
    let backup = root.clone();
    let inserted = insert_at_seam_inner(root, &surviving, seam, incoming, split_id);
    normalize(inserted).unwrap_or(backup)
}

fn insert_at_seam_inner(
    node: LayoutNode,
    surviving: &HashSet<String>,
    seam: &SeamSpec,
    incoming: LayoutNode,
    split_id: String,
) -> LayoutNode {
    match node {
        LayoutNode::Stage(stage) => {
            if let Some(child) = stage.child {
                let ids: HashSet<String> = leaf_ids(Some(child.as_ref())).into_iter().collect();
                if surviving.iter().all(|id| ids.contains(id)) && !surviving.contains(&stage.id) {
                    let next_child =
                        insert_at_seam_inner(*child, surviving, seam, incoming, split_id);
                    return LayoutNode::Stage(StageNode {
                        id: stage.id,
                        child: Some(Box::new(next_child)),
                    });
                }
                let reconstructed =
                    LayoutNode::Stage(StageNode { id: stage.id, child: Some(child) });
                return insert_at_seam_fallback(reconstructed, surviving, seam, incoming, split_id);
            }
            insert_at_seam_fallback(LayoutNode::Stage(stage), surviving, seam, incoming, split_id)
        }
        LayoutNode::Split(mut split) => {
            let container = split.children.iter().position(|child| {
                let ids: HashSet<String> = leaf_ids(Some(child)).into_iter().collect();
                surviving.iter().all(|id| ids.contains(id))
            });
            if let Some(ci) = container {
                let mut children = Vec::with_capacity(split.children.len());
                let mut incoming_slot = Some(incoming);
                let mut split_id_slot = Some(split_id);
                for (i, child) in split.children.into_iter().enumerate() {
                    if i == ci {
                        let inc = incoming_slot.take().unwrap();
                        let sid = split_id_slot.take().unwrap();
                        children.push(insert_at_seam_inner(child, surviving, seam, inc, sid));
                    } else {
                        children.push(child);
                    }
                }
                return LayoutNode::Split(SplitNode {
                    id: split.id,
                    axis: split.axis,
                    weights: split.weights,
                    children,
                });
            }
            if split.axis == seam.axis {
                let index = split.children.iter().position(|child| {
                    leaf_ids(Some(child))
                        .iter()
                        .any(|id| !seam.before.iter().any(|b| b == id))
                });
                let pos = index.unwrap_or(split.children.len());
                let total = sum(&split.weights);
                let share = 1.0 / (split.children.len() + 1) as f64;
                let mut weights: Vec<f64> = if total > 0.0 && total.is_finite() {
                    split
                        .weights
                        .iter()
                        .map(|&w| w / total * (1.0 - share))
                        .collect()
                } else {
                    let each = (1.0 - share) / split.children.len().max(1) as f64;
                    vec![each; split.children.len()]
                };
                split.children.insert(pos, incoming);
                let w_pos = pos.min(weights.len());
                weights.insert(w_pos, share);
                return LayoutNode::Split(SplitNode {
                    id: split.id,
                    axis: split.axis,
                    weights,
                    children: split.children,
                });
            }
            insert_at_seam_fallback(LayoutNode::Split(split), surviving, seam, incoming, split_id)
        }
        other => insert_at_seam_fallback(other, surviving, seam, incoming, split_id),
    }
}

fn insert_at_seam_fallback(
    node: LayoutNode,
    surviving: &HashSet<String>,
    seam: &SeamSpec,
    incoming: LayoutNode,
    split_id: String,
) -> LayoutNode {
    let before = !surviving
        .iter()
        .any(|id| seam.before.iter().any(|b| b == id));
    let edge = match (seam.axis, before) {
        (Axis::X, true) => Edge::Left,
        (Axis::X, false) => Edge::Right,
        (Axis::Y, true) => Edge::Top,
        (Axis::Y, false) => Edge::Bottom,
    };
    let node_id = node.id().to_string();
    let backup = node.clone();
    insert_beside(Some(node), &node_id, incoming, edge, split_id, 0.5).unwrap_or(backup)
}

pub fn apply_dock_target(
    root: Option<LayoutNode>,
    target: &DockSpec,
    incoming: LayoutNode,
    split_id: String,
) -> LayoutNode {
    let Some(root) = root else {
        return incoming;
    };
    if let Some(ref seam) = target.seam {
        return insert_at_seam(root, seam, incoming, split_id);
    }
    let backup = root.clone();
    insert_beside(Some(root), &target.id, incoming, target.edge, split_id, 0.5).unwrap_or(backup)
}

/// Directional neighbor search across docked panel rects in `entries` using 2D overlap
/// and center-to-center distance scoring.
pub fn find_neighbor(
    entries: &HashMap<String, Entry>,
    id: &str,
    direction: Edge,
) -> Option<String> {
    let origin = entries.get(id)?.rect;
    let origin_center = origin.center();
    let eps = 1e-6;

    let mut best_id: Option<String> = None;
    let mut best_score = f64::INFINITY;

    for (cand_id, entry) in entries {
        if cand_id == id || !entry.node.is_panel() {
            continue;
        }
        let r = entry.rect;
        let cand_center = r.center();

        let (primary_gap, overlap, cross_dist) = match direction {
            Edge::Left => {
                if cand_center.x >= origin_center.x - eps {
                    continue;
                }
                let gap = (origin.x - r.right()).max(0.0);
                let ov = (origin.bottom().min(r.bottom()) - origin.y.max(r.y)).max(0.0);
                (gap, ov, (cand_center.y - origin_center.y).abs())
            }
            Edge::Right => {
                if cand_center.x <= origin_center.x + eps {
                    continue;
                }
                let gap = (r.x - origin.right()).max(0.0);
                let ov = (origin.bottom().min(r.bottom()) - origin.y.max(r.y)).max(0.0);
                (gap, ov, (cand_center.y - origin_center.y).abs())
            }
            Edge::Top => {
                if cand_center.y >= origin_center.y - eps {
                    continue;
                }
                let gap = (origin.y - r.bottom()).max(0.0);
                let ov = (origin.right().min(r.right()) - origin.x.max(r.x)).max(0.0);
                (gap, ov, (cand_center.x - origin_center.x).abs())
            }
            Edge::Bottom => {
                if cand_center.y <= origin_center.y + eps {
                    continue;
                }
                let gap = (r.y - origin.bottom()).max(0.0);
                let ov = (origin.right().min(r.right()) - origin.x.max(r.x)).max(0.0);
                (gap, ov, (cand_center.x - origin_center.x).abs())
            }
        };

        let center_dist =
            (cand_center.x - origin_center.x).hypot(cand_center.y - origin_center.y);
        // Strongly prefer candidates that share an orthogonal band with the origin.
        let overlap_penalty = if overlap > eps { 0.0 } else { 10.0 + cross_dist * 4.0 };
        let score = primary_gap * 4.0 + center_dist + overlap_penalty;

        let is_better = score < best_score
            || (score == best_score
                && best_id.as_deref().is_none_or(|b| cand_id.as_str() < b));
        if is_better {
            best_score = score;
            best_id = Some(cand_id.clone());
        }
    }

    best_id
}
