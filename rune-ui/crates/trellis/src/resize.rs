//! Split divider push-constraint resize (`drag_boundary`, `reweigh`, `equalize_split`) and
//! 8-direction floating panel resize mirroring `src/model/resize.ts` + `workspace.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::{HashMap, VecDeque};

use crate::layout::{Entry, LayoutMetrics, layout_rects};
use crate::model::{Axis, LayoutNode, Point, Rect, SplitNode, StageNode};
use crate::tree::{replace_node, sum};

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
    pub fn solve_to(
        &self,
        current_root: &LayoutNode,
        metrics: &LayoutMetrics<'_>,
        target: f64,
    ) -> LayoutNode {
        if !target.is_finite() {
            return current_root.clone();
        }
        let solver = ConstraintSolver::build(current_root, metrics, &self.split_id, self.index)
            .or_else(|| {
                ConstraintSolver::build(&self.origin_root, metrics, &self.split_id, self.index)
            });
        let Some(solver) = solver else {
            return current_root.clone();
        };
        solver.solve_to(metrics, target)
    }
}

pub fn drag_boundary(
    root: &LayoutNode,
    metrics: &LayoutMetrics<'_>,
    split_id: &str,
    index: usize,
) -> Option<BoundaryDrag> {
    let solver = ConstraintSolver::build(root, metrics, split_id, index)?;
    Some(BoundaryDrag {
        split_id: split_id.to_string(),
        index,
        axis: solver.axis,
        start: solver.start,
        min: solver.min,
        max: solver.max,
        reach_min: solver.reach_min,
        reach_max: solver.reach_max,
        grab_world: solver.start,
        origin_root: root.clone(),
    })
}

pub fn reweigh(node: &LayoutNode, weights: &HashMap<String, Vec<f64>>) -> LayoutNode {
    match node {
        LayoutNode::Panel(_) => node.clone(),
        LayoutNode::Stage(stage) => match &stage.child {
            None => node.clone(),
            Some(child) => {
                let next_child = reweigh(child, weights);
                if &next_child == child.as_ref() {
                    node.clone()
                } else {
                    LayoutNode::Stage(StageNode {
                        id: stage.id.clone(),
                        child: Some(Box::new(next_child)),
                    })
                }
            }
        },
        LayoutNode::Split(split) => {
            let children: Vec<LayoutNode> =
                split.children.iter().map(|c| reweigh(c, weights)).collect();
            let next_weights = weights.get(&split.id);
            if next_weights.is_none() && children == split.children {
                return node.clone();
            }
            LayoutNode::Split(SplitNode {
                id: split.id.clone(),
                axis: split.axis,
                weights: next_weights.cloned().unwrap_or_else(|| split.weights.clone()),
                children,
            })
        }
    }
}

/// Double-click on divider `(split_id, index)` equalizes the two adjacent weights.
pub fn equalize_split(root: &LayoutNode, split_id: &str, index: usize) -> Option<LayoutNode> {
    let entries = layout_rects(Some(root), None);
    let entry = entries.get(split_id)?;
    let LayoutNode::Split(split) = &entry.node else {
        return None;
    };
    if index + 1 >= split.weights.len() || index + 1 >= split.children.len() {
        return None;
    }
    let mut weights = split.weights.clone();
    let pair = weights[index] + weights[index + 1];
    if !pair.is_finite() || pair <= 0.0 {
        return None;
    }
    weights[index] = pair * 0.5;
    weights[index + 1] = pair * 0.5;
    let updated = LayoutNode::Split(SplitNode {
        id: split.id.clone(),
        axis: split.axis,
        weights,
        children: split.children.clone(),
    });
    replace_node(Some(root.clone()), split_id, updated)
}

/// Equalize using effective resolved split weights from `entries` (mirroring `workspace.ts:4862`).
pub fn equalize_split_with_entries(
    root: &LayoutNode,
    entries: &HashMap<String, Entry>,
    split_id: &str,
    index: usize,
) -> Option<LayoutNode> {
    let entry = entries.get(split_id)?;
    let LayoutNode::Split(split) = &entry.node else {
        return None;
    };
    if index + 1 >= split.weights.len() || index + 1 >= split.children.len() {
        return None;
    }
    let mut weights = split.weights.clone();
    let pair = weights[index] + weights[index + 1];
    if !pair.is_finite() || pair <= 0.0 {
        return None;
    }
    weights[index] = pair * 0.5;
    weights[index + 1] = pair * 0.5;
    let updated = LayoutNode::Split(SplitNode {
        id: split.id.clone(),
        axis: split.axis,
        weights,
        children: split.children.clone(),
    });
    replace_node(Some(root.clone()), split_id, updated)
}

/// Keyboard resize step on a focused split divider (`0.02` normal, `0.10` with Shift).
pub fn keyboard_resize_step(
    root: &LayoutNode,
    metrics: &LayoutMetrics<'_>,
    split_id: &str,
    index: usize,
    increase: bool,
    large_step: bool,
) -> Option<LayoutNode> {
    let entries = layout_rects(Some(root), Some(metrics));
    let entry = entries.get(split_id)?;
    let LayoutNode::Split(split) = &entry.node else {
        return None;
    };
    let drag = drag_boundary(root, metrics, split_id, index)?;
    let span = if split.axis == Axis::X { entry.rect.w } else { entry.rect.h };
    let step = (if large_step { 0.1 } else { 0.02 }) * span;
    let delta = if increase { step } else { -step };
    let next = drag.solve_to(root, metrics, drag.start + delta);
    if &next == root { None } else { Some(next) }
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

    #[inline]
    pub fn has_east(self) -> bool {
        matches!(self, Self::E | Self::NE | Self::SE)
    }

    #[inline]
    pub fn has_west(self) -> bool {
        matches!(self, Self::W | Self::NW | Self::SW)
    }

    #[inline]
    pub fn has_south(self) -> bool {
        matches!(self, Self::S | Self::SE | Self::SW)
    }

    #[inline]
    pub fn has_north(self) -> bool {
        matches!(self, Self::N | Self::NE | Self::NW)
    }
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
    let min_w = 160.0_f64;
    let min_h = (if tabbar_height.is_finite() && tabbar_height >= 0.0 {
        tabbar_height
    } else {
        0.0
    }) + 60.0;

    let dx = if pointer.x.is_finite() { pointer.x - session.start_pointer.x } else { 0.0 };
    let dy = if pointer.y.is_finite() { pointer.y - session.start_pointer.y } else { 0.0 };

    let mut rect = session.start_rect_screen;
    if session.dir.has_east() {
        rect.w = (session.start_rect_screen.w + dx).max(min_w);
    }
    if session.dir.has_south() {
        rect.h = (session.start_rect_screen.h + dy).max(min_h);
    }
    if session.dir.has_west() {
        let w = (session.start_rect_screen.w - dx).max(min_w);
        rect.x = session.start_rect_screen.x + (session.start_rect_screen.w - w);
        rect.w = w;
    }
    if session.dir.has_north() {
        let h = (session.start_rect_screen.h - dy).max(min_h);
        rect.y = session.start_rect_screen.y + (session.start_rect_screen.h - h);
        rect.h = h;
    }
    rect
}

// ---------------------------------------------------------------------------
// Internal push-constraint DAG solver (`src/model/resize.ts` 1:1)
// ---------------------------------------------------------------------------

struct ConstraintGroup {
    id: String,
    ids: Vec<usize>,
    cramped: bool,
}

struct ConstraintSolver {
    root: LayoutNode,
    axis: Axis,
    beside_id: String,
    pos: Vec<f64>,
    ahead: Vec<f64>,
    behind: Vec<f64>,
    handle: usize,
    start: f64,
    reach_min: f64,
    reach_max: f64,
    min: f64,
    max: f64,
    groups: Vec<ConstraintGroup>,
}

impl ConstraintSolver {
    fn build(
        root: &LayoutNode,
        metrics: &LayoutMetrics<'_>,
        split_id: &str,
        index: usize,
    ) -> Option<Self> {
        let entries = layout_rects(Some(root), Some(metrics));
        let dragged = match &entries.get(split_id)?.node {
            LayoutNode::Split(s) => s,
            _ => return None,
        };
        if index + 1 >= dragged.children.len() {
            return None;
        }
        let axis = dragged.axis;
        let pixels = if axis == Axis::X { metrics.width } else { metrics.height };
        if !pixels.is_finite() || pixels <= 0.0 {
            return None;
        }
        let beside_id = dragged.children[index + 1].id().to_string();

        let mut pos: Vec<f64> = Vec::new();
        let mut next: Vec<Vec<(usize, f64)>> = Vec::new();
        let mut prev: Vec<Vec<(usize, f64)>> = Vec::new();
        let mut groups: Vec<ConstraintGroup> = Vec::new();
        let mut group_index: HashMap<String, usize> = HashMap::new();

        let root_rect = entries.get(root.id())?.rect;
        let first = add_position(&mut pos, &mut next, &mut prev, rect_lo(root_rect, axis));
        let last = add_position(
            &mut pos,
            &mut next,
            &mut prev,
            rect_lo(root_rect, axis) + rect_len(root_rect, axis),
        );

        walk_constraints(
            root,
            first,
            last,
            axis,
            pixels,
            &entries,
            metrics,
            &mut pos,
            &mut next,
            &mut prev,
            &mut groups,
            &mut group_index,
        );

        let split_group = groups.get(*group_index.get(split_id)?)?;
        let handle = *split_group.ids.get(index + 1)?;
        let order = topological(&next);

        let mut ahead = vec![f64::NEG_INFINITY; pos.len()];
        ahead[handle] = 0.0;
        for &u in &order {
            if ahead[u] > f64::NEG_INFINITY {
                for &(to, gap) in &next[u] {
                    let cand = ahead[u] + gap;
                    if cand > ahead[to] {
                        ahead[to] = cand;
                    }
                }
            }
        }

        let mut behind = vec![f64::NEG_INFINITY; pos.len()];
        behind[handle] = 0.0;
        for &u in order.iter().rev() {
            if behind[u] > f64::NEG_INFINITY {
                for &(from, gap) in &prev[u] {
                    let cand = behind[u] + gap;
                    if cand > behind[from] {
                        behind[from] = cand;
                    }
                }
            }
        }

        let start = pos[handle];
        let reach_max = if ahead[last].is_finite() {
            start.max(pos[last] - ahead[last])
        } else {
            pos[last]
        };
        let reach_min = if behind[first].is_finite() {
            start.min(pos[first] + behind[first])
        } else {
            pos[first]
        };

        let mut solver = Self {
            root: root.clone(),
            axis,
            beside_id,
            pos,
            ahead,
            behind,
            handle,
            start,
            reach_min,
            reach_max,
            min: start,
            max: start,
            groups,
        };

        solver.min = if (reach_min - start).abs() == 0.0 {
            start
        } else {
            start.min(solver.landed(&solver.solve(reach_min), metrics))
        };
        solver.max = if (reach_max - start).abs() == 0.0 {
            start
        } else {
            start.max(solver.landed(&solver.solve(reach_max), metrics))
        };

        Some(solver)
    }

    fn solve(&self, p: f64) -> LayoutNode {
        let mut moved: Vec<f64> = self
            .pos
            .iter()
            .enumerate()
            .map(|(v, &at)| {
                if p >= self.start {
                    if self.ahead[v] > f64::NEG_INFINITY {
                        at.max(p + self.ahead[v])
                    } else {
                        at
                    }
                } else if self.behind[v] > f64::NEG_INFINITY {
                    at.min(p - self.behind[v])
                } else {
                    at
                }
            })
            .collect();
        moved[self.handle] = p;

        let mut weights: HashMap<String, Vec<f64>> = HashMap::new();
        for group in &self.groups {
            if group.ids.len() < 2 {
                continue;
            }
            let before: Vec<f64> =
                group.ids.windows(2).map(|w| self.pos[w[1]] - self.pos[w[0]]).collect();
            let after: Vec<f64> =
                group.ids.windows(2).map(|w| (moved[w[1]] - moved[w[0]]).max(0.0)).collect();
            let total = sum(&after);
            let was = sum(&before);
            if !total.is_finite() || total <= 1e-12 || !was.is_finite() || was <= 1e-12 {
                continue;
            }
            let unchanged = after
                .iter()
                .zip(before.iter())
                .all(|(&a, &b)| ((a / total) - (b / was)).abs() < 1e-12);
            if unchanged {
                continue;
            }
            if group.cramped
                && group.ids[1..group.ids.len() - 1]
                    .iter()
                    .all(|&id| (moved[id] - self.pos[id]).abs() == 0.0)
            {
                continue;
            }
            let normalized: Vec<f64> = after.into_iter().map(|a| a / total).collect();
            if normalized.iter().all(|w| w.is_finite() && *w >= 0.0) {
                weights.insert(group.id.clone(), normalized);
            }
        }

        if weights.is_empty() {
            self.root.clone()
        } else {
            reweigh(&self.root, &weights)
        }
    }

    fn landed(&self, layout: &LayoutNode, metrics: &LayoutMetrics<'_>) -> f64 {
        if layout == &self.root {
            return self.start;
        }
        let next_entries = layout_rects(Some(layout), Some(metrics));
        next_entries
            .get(&self.beside_id)
            .map(|e| rect_lo(e.rect, self.axis))
            .unwrap_or(self.start)
    }

    fn solve_to(&self, metrics: &LayoutMetrics<'_>, target: f64) -> LayoutNode {
        let p = target.clamp(self.min, self.max);
        let clamped_guess = p.clamp(self.reach_min, self.reach_max);
        let guess = self.solve(clamped_guess);
        if (self.landed(&guess, metrics) - p).abs() < 1e-9 {
            return guess;
        }
        let (mut below, mut above) = if p >= self.start {
            (self.start, self.reach_max)
        } else {
            (self.reach_min, self.start)
        };
        for _ in 0..50 {
            if above - below <= 1e-12 {
                break;
            }
            let mid = (below + above) * 0.5;
            if self.landed(&self.solve(mid), metrics) < p {
                below = mid;
            } else {
                above = mid;
            }
        }
        self.solve(if p >= self.start { above } else { below })
    }
}

#[inline]
fn rect_lo(rect: Rect, axis: Axis) -> f64 {
    match axis {
        Axis::X => rect.x,
        Axis::Y => rect.y,
    }
}

#[inline]
fn rect_len(rect: Rect, axis: Axis) -> f64 {
    match axis {
        Axis::X => rect.w,
        Axis::Y => rect.h,
    }
}

fn add_position(
    pos: &mut Vec<f64>,
    next: &mut Vec<Vec<(usize, f64)>>,
    prev: &mut Vec<Vec<(usize, f64)>>,
    at: f64,
) -> usize {
    pos.push(at);
    next.push(Vec::new());
    prev.push(Vec::new());
    pos.len() - 1
}

fn at_least(
    next: &mut [Vec<(usize, f64)>],
    prev: &mut [Vec<(usize, f64)>],
    from: usize,
    to: usize,
    gap: f64,
) {
    let safe_gap = if gap.is_finite() && gap > 0.0 { gap } else { 0.0 };
    next[from].push((to, safe_gap));
    prev[to].push((from, safe_gap));
}

#[allow(clippy::too_many_arguments)]
fn walk_constraints(
    node: &LayoutNode,
    a: usize,
    b: usize,
    axis: Axis,
    pixels: f64,
    entries: &HashMap<String, Entry>,
    metrics: &LayoutMetrics<'_>,
    pos: &mut Vec<f64>,
    next: &mut Vec<Vec<(usize, f64)>>,
    prev: &mut Vec<Vec<(usize, f64)>>,
    groups: &mut Vec<ConstraintGroup>,
    group_index: &mut HashMap<String, usize>,
) {
    let scale_of = |id: &str| entries.get(id).and_then(|e| e.scale).unwrap_or(1.0);
    let min_of = |n: &LayoutNode| {
        let raw = (metrics.min)(n, axis);
        if raw.is_finite() && raw > 0.0 { raw * scale_of(n.id()) / pixels } else { 0.0 }
    };

    match node {
        LayoutNode::Panel(_) => {
            at_least(next, prev, a, b, min_of(node));
        }
        LayoutNode::Stage(stage) => match &stage.child {
            Some(child) => walk_constraints(
                child,
                a,
                b,
                axis,
                pixels,
                entries,
                metrics,
                pos,
                next,
                prev,
                groups,
                group_index,
            ),
            None => at_least(next, prev, a, b, min_of(node)),
        },
        LayoutNode::Split(split) => {
            if split.axis != axis {
                for child in &split.children {
                    walk_constraints(
                        child,
                        a,
                        b,
                        axis,
                        pixels,
                        entries,
                        metrics,
                        pos,
                        next,
                        prev,
                        groups,
                        group_index,
                    );
                }
                return;
            }

            let mut ids = Vec::with_capacity(split.children.len() + 1);
            ids.push(a);
            for child in split.children.iter().skip(1) {
                let child_rect = entries.get(child.id()).map(|e| e.rect).unwrap_or(Rect::ZERO);
                ids.push(add_position(pos, next, prev, rect_lo(child_rect, axis)));
            }
            ids.push(b);

            let cramped = cramped_along(split, axis, pixels, entries, metrics);
            let idx = groups.len();
            groups.push(ConstraintGroup { id: split.id.clone(), ids: ids.clone(), cramped });
            group_index.insert(split.id.clone(), idx);

            for (i, child) in split.children.iter().enumerate() {
                walk_constraints(
                    child,
                    ids[i],
                    ids[i + 1],
                    axis,
                    pixels,
                    entries,
                    metrics,
                    pos,
                    next,
                    prev,
                    groups,
                    group_index,
                );
            }
        }
    }
}

fn cramped_along(
    split: &SplitNode,
    axis: Axis,
    pixels: f64,
    entries: &HashMap<String, Entry>,
    metrics: &LayoutMetrics<'_>,
) -> bool {
    let Some(first_child) = split.children.first() else {
        return false;
    };
    let own = entries.get(&split.id).and_then(|e| e.scale).unwrap_or(1.0);
    if !own.is_finite() || own <= 1e-9 {
        return false;
    }
    let child_scale = entries.get(first_child.id()).and_then(|e| e.scale).unwrap_or(1.0);
    let factor = child_scale / own;
    if factor >= 1.0 - 1e-9 {
        return false;
    }
    let Some(entry) = entries.get(&split.id) else {
        return false;
    };
    let size = rect_len(entry.rect, axis) * pixels / own;
    let need: f64 = split
        .children
        .iter()
        .map(|c| {
            let v = (metrics.min)(c, axis);
            if v.is_finite() && v > 0.0 { v } else { 0.0 }
        })
        .sum();
    if need <= 0.0 {
        return false;
    }
    size / need <= factor + 1e-9
}

fn topological(next: &[Vec<(usize, f64)>]) -> Vec<usize> {
    let mut incoming = vec![0usize; next.len()];
    for edges in next {
        for &(to, _) in edges {
            incoming[to] += 1;
        }
    }
    let mut queue: VecDeque<usize> = incoming
        .iter()
        .enumerate()
        .filter_map(|(v, &deg)| (deg == 0).then_some(v))
        .collect();
    let mut order = Vec::with_capacity(next.len());
    while let Some(u) = queue.pop_front() {
        order.push(u);
        for &(to, _) in &next[u] {
            incoming[to] -= 1;
            if incoming[to] == 0 {
                queue.push_back(to);
            }
        }
    }
    order
}
