//! World/screen geometry, hit-testing, Bezier routing, snap guides, stroke anchoring,
//! and reading-order row layout (`canvas/geom.ts`, `canvas/rows.ts`, `canvas/beside.ts`,
//! `ink/anchor.ts`).
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use super::model::{Board, BoxRect, Card, Frame, InkStroke, Link, Port, Viewport, WbStroke};

/// Minimum fraction of a stroke's length inside a card to anchor to it (`anchor.ts` `ANCHOR_SHARE`).
pub const ANCHOR_SHARE: f64 = 0.6;

/// Default grid step in world pixels for snap-to-grid.
pub const DEFAULT_GRID_STEP: f64 = 16.0;

/// Default screen-space hit tolerance (px) for links, strokes, ports, and resize handles.
pub const HIT_TOLERANCE_PX: f64 = 8.0;

/// Minimum zoom clamp (10%).
pub const MIN_ZOOM: f64 = 0.1;
/// Maximum zoom clamp (400%).
pub const MAX_ZOOM: f64 = 4.0;

// ============================================================================
// World <-> Screen transforms (frozen signatures preserved verbatim)
// ============================================================================

pub fn screen_to_world(vp: Viewport, sx: f64, sy: f64) -> (f64, f64) {
    let z = vp.zoom.max(1e-6);
    ((sx - vp.x) / z, (sy - vp.y) / z)
}

pub fn world_to_screen(vp: Viewport, wx: f64, wy: f64) -> (f64, f64) {
    (wx * vp.zoom + vp.x, wy * vp.zoom + vp.y)
}

/// Convert a screen-space rectangle `(sx, sy, sw, sh)` to a world-space [`BoxRect`].
pub fn screen_rect_to_world(vp: Viewport, sx: f64, sy: f64, sw: f64, sh: f64) -> BoxRect {
    let z = vp.zoom.max(1e-6);
    [(sx - vp.x) / z, (sy - vp.y) / z, sw / z, sh / z]
}

/// Convert a world-space [`BoxRect`] to screen-space `[x, y, w, h]`.
pub fn world_rect_to_screen(vp: Viewport, b: BoxRect) -> BoxRect {
    [
        b[0] * vp.zoom + vp.x,
        b[1] * vp.zoom + vp.y,
        b[2] * vp.zoom,
        b[3] * vp.zoom,
    ]
}

/// World-space rectangle visible in a viewport of pixel dimensions `(view_w, view_h)`.
pub fn viewport_world_bounds(vp: Viewport, view_w: f64, view_h: f64) -> BoxRect {
    screen_rect_to_world(vp, 0.0, 0.0, view_w.max(0.0), view_h.max(0.0))
}

/// Zoom `vp` by `factor` around screen point `(screen_x, screen_y)`, clamped to `[min_zoom, max_zoom]`.
pub fn zoom_at_point(
    vp: Viewport,
    factor: f64,
    screen_x: f64,
    screen_y: f64,
    min_zoom: f64,
    max_zoom: f64,
) -> Viewport {
    let old_z = vp.zoom.max(1e-6);
    let new_z = (old_z * factor).clamp(min_zoom, max_zoom);
    let (wx, wy) = ((screen_x - vp.x) / old_z, (screen_y - vp.y) / old_z);
    Viewport {
        x: screen_x - wx * new_z,
        y: screen_y - wy * new_z,
        zoom: new_z,
    }
}

// ============================================================================
// Box primitives (`canvas/geom.ts` 1:1 port)
// ============================================================================

#[inline]
pub fn right(b: BoxRect) -> f64 {
    b[0] + b[2]
}

#[inline]
pub fn bottom(b: BoxRect) -> f64 {
    b[1] + b[3]
}

#[inline]
pub fn card_box(c: &Card) -> BoxRect {
    [c.x, c.y, c.w, c.h]
}

#[inline]
pub fn frame_box(f: &Frame) -> BoxRect {
    [f.x, f.y, f.w, f.h]
}

#[inline]
pub fn intersects(a: BoxRect, b: BoxRect) -> bool {
    a[0] <= right(b) && b[0] <= right(a) && a[1] <= bottom(b) && b[1] <= bottom(a)
}

#[inline]
pub fn contains(outer: BoxRect, inner: BoxRect) -> bool {
    inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && right(inner) <= right(outer)
        && bottom(inner) <= bottom(outer)
}

#[inline]
pub fn contains_point(b: BoxRect, x: f64, y: f64) -> bool {
    x >= b[0] && x <= right(b) && y >= b[1] && y <= bottom(b)
}

/// Union of an optional existing box and `b` (`geom.ts` `union`).
pub fn union(a: Option<BoxRect>, b: BoxRect) -> BoxRect {
    match a {
        None => b,
        Some(a) => {
            let x = a[0].min(b[0]);
            let y = a[1].min(b[1]);
            [x, y, right(a).max(right(b)) - x, bottom(a).max(bottom(b)) - y]
        }
    }
}

/// Union of a slice of boxes; `None` if empty.
pub fn union_all(boxes: &[BoxRect]) -> Option<BoxRect> {
    boxes.iter().copied().fold(None, |acc, b| Some(union(acc, b)))
}

/// Euclidean gap between two boxes (0 when they touch or overlap) (`geom.ts` `gap`).
pub fn gap(a: BoxRect, b: BoxRect) -> f64 {
    let dx = 0.0f64.max(b[0] - right(a)).max(a[0] - right(b));
    let dy = 0.0f64.max(b[1] - bottom(a)).max(a[1] - bottom(b));
    dx.hypot(dy)
}

/// Expand box outward by `p` on all four sides (`geom.ts` `pad`).
#[inline]
pub fn pad(b: BoxRect, p: f64) -> BoxRect {
    [b[0] - p, b[1] - p, b[2] + 2.0 * p, b[3] + 2.0 * p]
}

/// Ensure box is at least `w × h`, grown around its centre (`geom.ts` `atLeast`).
pub fn at_least(b: BoxRect, w: f64, h: f64) -> BoxRect {
    let nw = b[2].max(w);
    let nh = b[3].max(h);
    [b[0] - (nw - b[2]) * 0.5, b[1] - (nh - b[3]) * 0.5, nw, nh]
}

/// Normalize a possibly inverted drag marquee rectangle `(x0, y0) -> (x1, y1)`.
pub fn rect_from_points(x0: f64, y0: f64, x1: f64, y1: f64) -> BoxRect {
    let x = x0.min(x1);
    let y = y0.min(y1);
    [x, y, (x1 - x0).abs(), (y1 - y0).abs()]
}

/// Render scale of an anchored stroke (`geom.ts` `scaleOf`): current card size / capture card size.
pub fn scale_of(capture_size: Option<[f64; 2]>, card_w: f64, card_h: f64) -> (f64, f64) {
    match capture_size {
        Some([cw, ch]) if cw > 0.0 && ch > 0.0 => (card_w / cw, card_h / ch),
        _ => (1.0, 1.0),
    }
}

/// Card-local (at capture size) -> world box for an anchored stroke; free stroke box is world already.
pub fn stroke_world_box(stroke: &WbStroke, cards: &BTreeMap<String, Card>) -> Option<BoxRect> {
    let Some(card_id) = stroke.card.as_deref() else {
        return Some(stroke.bb);
    };
    let card = cards.get(card_id)?;
    let (sx, sy) = scale_of(stroke.cs, card.w, card.h);
    Some([
        card.x + stroke.bb[0] * sx,
        card.y + stroke.bb[1] * sy,
        stroke.bb[2] * sx,
        stroke.bb[3] * sy,
    ])
}

/// Cards currently drawn on the canvas (`geom.ts` `shownCards`).
pub fn shown_cards(board: &Board) -> Vec<&Card> {
    board.cards.values().collect()
}

/// Bounding box of all visible items (cards, frames, ink strokes) on `board`.
pub fn board_bounds(board: &Board) -> Option<BoxRect> {
    let mut acc: Option<BoxRect> = None;
    for c in board.cards.values() {
        acc = Some(union(acc, card_box(c)));
    }
    for f in board.frames.values() {
        acc = Some(union(acc, frame_box(f)));
    }
    for s in board.ink.values() {
        if !s.points.is_empty() {
            acc = Some(union(acc, s.bbox()));
        }
    }
    acc
}

/// Bounding box of the currently selected cards and frames.
pub fn selection_bounds(
    board: &Board,
    selected_cards: &BTreeSet<String>,
    selected_frames: &BTreeSet<String>,
) -> Option<BoxRect> {
    let mut acc: Option<BoxRect> = None;
    for id in selected_cards {
        if let Some(c) = board.cards.get(id) {
            acc = Some(union(acc, card_box(c)));
        }
    }
    for id in selected_frames {
        if let Some(f) = board.frames.get(id) {
            acc = Some(union(acc, frame_box(f)));
        }
    }
    acc
}

// ============================================================================
// Port geometry, smart auto-routing, and Bezier link curves
// ============================================================================

/// World coordinates of a cardinal [`Port`] on `rect`.
pub fn port_position(rect: BoxRect, port: Port) -> (f64, f64) {
    match port {
        Port::North => (rect[0] + rect[2] * 0.5, rect[1]),
        Port::East => (rect[0] + rect[2], rect[1] + rect[3] * 0.5),
        Port::South => (rect[0] + rect[2] * 0.5, rect[1] + rect[3]),
        Port::West => (rect[0], rect[1] + rect[3] * 0.5),
    }
}

/// Unit outward normal vector for a cardinal [`Port`].
pub fn port_normal(port: Port) -> (f64, f64) {
    match port {
        Port::North => (0.0, -1.0),
        Port::East => (1.0, 0.0),
        Port::South => (0.0, 1.0),
        Port::West => (-1.0, 0.0),
    }
}

/// The sides two rectangles face each other with (`binding.ts` `facing`).
pub fn facing_ports_rect(a: BoxRect, b: BoxRect) -> (Port, Port) {
    let dx = (b[0] + b[2] * 0.5) - (a[0] + a[2] * 0.5);
    let dy = (b[1] + b[3] * 0.5) - (a[1] + a[3] * 0.5);
    if dx.abs() >= dy.abs() {
        if dx >= 0.0 {
            (Port::East, Port::West)
        } else {
            (Port::West, Port::East)
        }
    } else if dy >= 0.0 {
        (Port::South, Port::North)
    } else {
        (Port::North, Port::South)
    }
}

/// Smart port auto-routing between two cards (`binding.ts` `facing`).
pub fn facing_ports(a: &Card, b: &Card) -> (Port, Port) {
    facing_ports_rect(card_box(a), card_box(b))
}

/// Cubic Bezier control points `[p0, c1, c2, p3]` for a link connecting two card ports.
pub fn link_bezier(a: BoxRect, from_port: Port, b: BoxRect, to_port: Port) -> [(f64, f64); 4] {
    let p0 = port_position(a, from_port);
    let p3 = port_position(b, to_port);
    let dist = (p3.0 - p0.0).hypot(p3.1 - p0.1);
    let handle = (dist * 0.35).clamp(32.0, 180.0);
    let (nx0, ny0) = port_normal(from_port);
    let (nx3, ny3) = port_normal(to_port);
    let c1 = (p0.0 + nx0 * handle, p0.1 + ny0 * handle);
    let c2 = (p3.0 + nx3 * handle, p3.1 + ny3 * handle);
    [p0, c1, c2, p3]
}

/// Evaluate cubic Bezier `[p0, c1, c2, p3]` at `t` in `0.0..=1.0`.
pub fn eval_cubic_bezier(pts: [(f64, f64); 4], t: f64) -> (f64, f64) {
    let u = 1.0 - t;
    let uu = u * u;
    let tt = t * t;
    let uuu = uu * u;
    let ttt = tt * t;
    let x = uuu * pts[0].0
        + 3.0 * uu * t * pts[1].0
        + 3.0 * u * tt * pts[2].0
        + ttt * pts[3].0;
    let y = uuu * pts[0].1
        + 3.0 * uu * t * pts[1].1
        + 3.0 * u * tt * pts[2].1
        + ttt * pts[3].1;
    (x, y)
}

/// Derivative (tangent vector) of cubic Bezier `[p0, c1, c2, p3]` at `t`.
pub fn cubic_bezier_tangent(pts: [(f64, f64); 4], t: f64) -> (f64, f64) {
    let u = 1.0 - t;
    let dx = 3.0 * u * u * (pts[1].0 - pts[0].0)
        + 6.0 * u * t * (pts[2].0 - pts[1].0)
        + 3.0 * t * t * (pts[3].0 - pts[2].0);
    let dy = 3.0 * u * u * (pts[1].1 - pts[0].1)
        + 6.0 * u * t * (pts[2].1 - pts[1].1)
        + 3.0 * t * t * (pts[3].1 - pts[2].1);
    (dx, dy)
}

/// Shortest Euclidean distance from point `(px, py)` to segment `(ax, ay)-(bx, by)`.
pub fn distance_to_segment(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-12 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0);
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    (px - cx).hypot(py - cy)
}

/// Approximate shortest Euclidean distance from `(px, py)` to a cubic Bezier sampled in `steps`.
pub fn distance_to_cubic_bezier(
    px: f64,
    py: f64,
    pts: [(f64, f64); 4],
    steps: usize,
) -> f64 {
    let n = steps.max(4);
    let mut best = f64::INFINITY;
    let mut prev = pts[0];
    for i in 1..=n {
        let t = i as f64 / n as f64;
        let cur = eval_cubic_bezier(pts, t);
        let d = distance_to_segment(px, py, prev.0, prev.1, cur.0, cur.1);
        if d < best {
            best = d;
        }
        prev = cur;
    }
    best
}

// ============================================================================
// Hit-testing (cards, frames, links, ports, resize handles, ink strokes)
// ============================================================================

/// Eight resize handles around a card or frame rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResizeHandle {
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
    NW,
}

impl ResizeHandle {
    pub const ALL: [Self; 8] = [
        Self::NW,
        Self::N,
        Self::NE,
        Self::E,
        Self::SE,
        Self::S,
        Self::SW,
        Self::W,
    ];

    /// World position of this handle on `rect`.
    pub fn position(self, rect: BoxRect) -> (f64, f64) {
        let [x, y, w, h] = rect;
        match self {
            Self::NW => (x, y),
            Self::N => (x + w * 0.5, y),
            Self::NE => (x + w, y),
            Self::E => (x + w, y + h * 0.5),
            Self::SE => (x + w, y + h),
            Self::S => (x + w * 0.5, y + h),
            Self::SW => (x, y + h),
            Self::W => (x, y + h * 0.5),
        }
    }
}

/// Apply a drag delta `(dx, dy)` on `handle` to `rect`, enforcing `(min_w, min_h)`.
pub fn apply_resize(
    rect: BoxRect,
    handle: ResizeHandle,
    dx: f64,
    dy: f64,
    min_w: f64,
    min_h: f64,
) -> BoxRect {
    let [mut x, mut y, mut w, mut h] = rect;
    let r = x + w;
    let b = y + h;
    match handle {
        ResizeHandle::N => {
            y = (y + dy).min(b - min_h);
            h = b - y;
        }
        ResizeHandle::S => {
            h = (h + dy).max(min_h);
        }
        ResizeHandle::E => {
            w = (w + dx).max(min_w);
        }
        ResizeHandle::W => {
            x = (x + dx).min(r - min_w);
            w = r - x;
        }
        ResizeHandle::NE => {
            y = (y + dy).min(b - min_h);
            h = b - y;
            w = (w + dx).max(min_w);
        }
        ResizeHandle::SE => {
            w = (w + dx).max(min_w);
            h = (h + dy).max(min_h);
        }
        ResizeHandle::SW => {
            x = (x + dx).min(r - min_w);
            w = r - x;
            h = (h + dy).max(min_h);
        }
        ResizeHandle::NW => {
            x = (x + dx).min(r - min_w);
            w = r - x;
            y = (y + dy).min(b - min_h);
            h = b - y;
        }
    }
    [x, y, w, h]
}

/// Topmost entity hit at a world point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HitTarget {
    CardResize { card_id: String, handle: ResizeHandle },
    FrameResize { frame_id: String, handle: ResizeHandle },
    Port { card_id: String, port: Port },
    Card(String),
    Link(String),
    Frame(String),
    Stroke(String),
    Canvas,
}

/// Hit-test the 8 resize handles of `rect` within `tolerance_world`.
pub fn hit_test_resize_handle(
    rect: BoxRect,
    wx: f64,
    wy: f64,
    tolerance_world: f64,
) -> Option<ResizeHandle> {
    // Prefer corners over edge midpoints when rects are small.
    let order = [
        ResizeHandle::NW,
        ResizeHandle::NE,
        ResizeHandle::SE,
        ResizeHandle::SW,
        ResizeHandle::N,
        ResizeHandle::E,
        ResizeHandle::S,
        ResizeHandle::W,
    ];
    for h in order {
        let (hx, hy) = h.position(rect);
        if (wx - hx).abs() <= tolerance_world && (wy - hy).abs() <= tolerance_world {
            return Some(h);
        }
    }
    None
}

/// Hit-test the 4 link connector ports of `rect` within `radius_world`.
pub fn hit_test_port(rect: BoxRect, wx: f64, wy: f64, radius_world: f64) -> Option<Port> {
    let mut best: Option<(Port, f64)> = None;
    for port in Port::ALL {
        let (px, py) = port_position(rect, port);
        let d = (wx - px).hypot(wy - py);
        if d <= radius_world && best.map(|(_, bd)| d < bd).unwrap_or(true) {
            best = Some((port, d));
        }
    }
    best.map(|(p, _)| p)
}

/// Hit-test cards (top-most by `z`, tie-break by lexicographically larger `id`).
pub fn hit_test_card(board: &Board, wx: f64, wy: f64) -> Option<&Card> {
    board
        .cards
        .values()
        .filter(|c| contains_point(card_box(c), wx, wy))
        .max_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)))
}

/// Hit-test frames (smallest area wins when frames nest, matching `binding.ts` `frameAt`).
pub fn hit_test_frame(board: &Board, wx: f64, wy: f64) -> Option<&Frame> {
    board
        .frames
        .values()
        .filter(|f| contains_point(frame_box(f), wx, wy))
        .min_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)).then_with(|| a.id.cmp(&b.id)))
}

/// Hit-test links within `tolerance_world` of their Bezier curve.
pub fn hit_test_link(board: &Board, wx: f64, wy: f64, tolerance_world: f64) -> Option<&Link> {
    let mut best: Option<(&Link, f64)> = None;
    for link in board.links.values() {
        let (Some(a), Some(b)) = (board.cards.get(&link.from_id), board.cards.get(&link.to_id)) else {
            continue;
        };
        let curve = link_bezier(card_box(a), link.from_port, card_box(b), link.to_port);
        let d = distance_to_cubic_bezier(wx, wy, curve, 20);
        if d <= tolerance_world && best.map(|(_, bd)| d < bd).unwrap_or(true) {
            best = Some((link, d));
        }
    }
    best.map(|(l, _)| l)
}

/// Hit-test ink strokes within `tolerance_world` + stroke half-width.
pub fn hit_test_stroke(
    board: &Board,
    wx: f64,
    wy: f64,
    tolerance_world: f64,
) -> Option<&InkStroke> {
    let mut best: Option<(&InkStroke, f64)> = None;
    for stroke in board.ink.values() {
        if stroke.points.is_empty() {
            continue;
        }
        let tol = tolerance_world + stroke.width * 0.5;
        let bb = pad(stroke.bbox(), tolerance_world);
        if !contains_point(bb, wx, wy) {
            continue;
        }
        let d = if stroke.points.len() == 1 {
            let p = stroke.points[0];
            (wx - p[0]).hypot(wy - p[1])
        } else {
            let mut min_d = f64::INFINITY;
            for seg in stroke.points.windows(2) {
                let sd = distance_to_segment(wx, wy, seg[0][0], seg[0][1], seg[1][0], seg[1][1]);
                if sd < min_d {
                    min_d = sd;
                }
            }
            min_d
        };
        if d <= tol && best.map(|(_, bd)| d < bd).unwrap_or(true) {
            best = Some((stroke, d));
        }
    }
    best.map(|(s, _)| s)
}

/// Full canvas hit-test priority order:
/// 1. Resize handles of selected cards (top-most first)
/// 2. Connector ports of selected cards (or hovered/top card)
/// 3. Cards (top-most by `z`)
/// 4. Links (Bezier distance)
/// 5. Resize handles of selected frames
/// 6. Frames (smallest area first)
/// 7. Ink strokes
/// 8. Empty canvas
pub fn hit_test(
    board: &Board,
    wx: f64,
    wy: f64,
    zoom: f64,
    selected_cards: &BTreeSet<String>,
    selected_frames: &BTreeSet<String>,
) -> HitTarget {
    let tol = HIT_TOLERANCE_PX / zoom.max(1e-3);

    // 1 & 2: Selected cards' resize handles & ports (top-most by z first).
    let mut sel_cards: Vec<&Card> = selected_cards
        .iter()
        .filter_map(|id| board.cards.get(id))
        .collect();
    sel_cards.sort_by(|a, b| b.z.cmp(&a.z).then_with(|| b.id.cmp(&a.id)));

    for c in &sel_cards {
        if let Some(handle) = hit_test_resize_handle(card_box(c), wx, wy, tol) {
            return HitTarget::CardResize {
                card_id: c.id.clone(),
                handle,
            };
        }
    }
    for c in &sel_cards {
        if let Some(port) = hit_test_port(card_box(c), wx, wy, tol * 1.15) {
            return HitTarget::Port {
                card_id: c.id.clone(),
                port,
            };
        }
    }

    // 3: Cards.
    if let Some(c) = hit_test_card(board, wx, wy) {
        return HitTarget::Card(c.id.clone());
    }

    // 4: Links.
    if let Some(l) = hit_test_link(board, wx, wy, tol) {
        return HitTarget::Link(l.id.clone());
    }

    // 5: Selected frames' resize handles.
    for id in selected_frames {
        if let Some(f) = board.frames.get(id) {
            if let Some(handle) = hit_test_resize_handle(frame_box(f), wx, wy, tol) {
                return HitTarget::FrameResize {
                    frame_id: f.id.clone(),
                    handle,
                };
            }
        }
    }

    // 6: Frames.
    if let Some(f) = hit_test_frame(board, wx, wy) {
        return HitTarget::Frame(f.id.clone());
    }

    // 7: Ink strokes.
    if let Some(s) = hit_test_stroke(board, wx, wy, tol) {
        return HitTarget::Stroke(s.id.clone());
    }

    HitTarget::Canvas
}

// ============================================================================
// Snap-to-grid and smart alignment guides
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideAxis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapGuide {
    pub axis: GuideAxis,
    /// X coordinate for vertical guide, Y coordinate for horizontal guide.
    pub pos: f64,
    /// Span start along the perpendicular axis.
    pub from: f64,
    /// Span end along the perpendicular axis.
    pub to: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapResult {
    pub x: f64,
    pub y: f64,
    pub dx: f64,
    pub dy: f64,
    pub guides: Vec<SnapGuide>,
}

/// Round a world coordinate to the nearest grid multiple.
pub fn snap_to_grid(val: f64, grid: f64) -> f64 {
    if grid <= 0.0 {
        val
    } else {
        (val / grid).round() * grid
    }
}

/// Snap a moving rectangle `[x, y, w, h]` to other cards/frames (left, center, right; top, middle,
/// bottom edges) within `threshold_world`, optionally falling back to `grid`.
pub fn snap_rect_to_board(
    moving: BoxRect,
    board: &Board,
    exclude_ids: &BTreeSet<String>,
    threshold_world: f64,
    grid: Option<f64>,
) -> SnapResult {
    let [mx, my, mw, mh] = moving;
    let m_xs = [mx, mx + mw * 0.5, mx + mw];
    let m_ys = [my, my + mh * 0.5, my + mh];

    let mut best_dx: Option<(f64, f64, f64, f64)> = None; // (abs_err, dx, guide_x, target_y_min..max)
    let mut best_dy: Option<(f64, f64, f64, f64)> = None;

    let mut target_rects: Vec<BoxRect> = Vec::with_capacity(board.cards.len() + board.frames.len());
    for c in board.cards.values() {
        if !exclude_ids.contains(&c.id) {
            target_rects.push(card_box(c));
        }
    }
    for f in board.frames.values() {
        if !exclude_ids.contains(&f.id) {
            target_rects.push(frame_box(f));
        }
    }

    let mut guides = Vec::new();
    let mut best_x_span = (my, my + mh);
    let mut best_y_span = (mx, mx + mw);

    for r in &target_rects {
        let t_xs = [r[0], r[0] + r[2] * 0.5, r[0] + r[2]];
        let t_ys = [r[1], r[1] + r[3] * 0.5, r[1] + r[3]];

        for &mx_pt in &m_xs {
            for &tx_pt in &t_xs {
                let d = tx_pt - mx_pt;
                let err = d.abs();
                if err <= threshold_world && best_dx.map(|b| err < b.0).unwrap_or(true) {
                    best_dx = Some((err, d, tx_pt, 0.0));
                    best_x_span = (my.min(r[1]), (my + mh).max(r[1] + r[3]));
                }
            }
        }
        for &my_pt in &m_ys {
            for &ty_pt in &t_ys {
                let d = ty_pt - my_pt;
                let err = d.abs();
                if err <= threshold_world && best_dy.map(|b| err < b.0).unwrap_or(true) {
                    best_dy = Some((err, d, ty_pt, 0.0));
                    best_y_span = (mx.min(r[0]), (mx + mw).max(r[0] + r[2]));
                }
            }
        }
    }

    let dx = match best_dx {
        Some((_, d, gx, _)) => {
            guides.push(SnapGuide {
                axis: GuideAxis::Vertical,
                pos: gx,
                from: best_x_span.0,
                to: best_x_span.1,
            });
            d
        }
        None => match grid {
            Some(g) if g > 0.0 => snap_to_grid(mx, g) - mx,
            _ => 0.0,
        },
    };

    let dy = match best_dy {
        Some((_, d, gy, _)) => {
            guides.push(SnapGuide {
                axis: GuideAxis::Horizontal,
                pos: gy,
                from: best_y_span.0,
                to: best_y_span.1,
            });
            d
        }
        None => match grid {
            Some(g) if g > 0.0 => snap_to_grid(my, g) - my,
            _ => 0.0,
        },
    };

    SnapResult {
        x: mx + dx,
        y: my + dy,
        dx,
        dy,
        guides,
    }
}

// ============================================================================
// Stroke anchoring & riders (`ink/anchor.ts` 1:1 port)
// ============================================================================

/// Length of segment `(ax, ay) -> (bx, by)` clipped inside box `r` (Liang–Barsky).
pub fn clipped_length(ax: f64, ay: f64, bx: f64, by: f64, r: BoxRect) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let edges = [
        (-dx, ax - r[0]),
        (dx, r[0] + r[2] - ax),
        (-dy, ay - r[1]),
        (dy, r[1] + r[3] - ay),
    ];
    for (p, q) in edges {
        if p == 0.0 {
            if q < 0.0 {
                return 0.0;
            }
            continue;
        }
        let t = q / p;
        if p < 0.0 {
            if t > t1 {
                return 0.0;
            }
            if t > t0 {
                t0 = t;
            }
        } else {
            if t < t0 {
                return 0.0;
            }
            if t < t1 {
                t1 = t;
            }
        }
    }
    dx.hypot(dy) * (t1 - t0).max(0.0)
}

/// Share (0..=1) of polyline `pts` length inside box `r`; a zero-length dot counts as 1 or 0.
pub fn share_inside(pts: &[[f64; 3]], r: BoxRect) -> f64 {
    let mut total = 0.0;
    let mut inside = 0.0;
    for w in pts.windows(2) {
        let (ax, ay) = (w[0][0], w[0][1]);
        let (bx, by) = (w[1][0], w[1][1]);
        total += (bx - ax).hypot(by - ay);
        inside += clipped_length(ax, ay, bx, by, r);
    }
    if total == 0.0 {
        return match pts.first() {
            Some(&[x, y, _]) if contains_point(r, x, y) => 1.0,
            _ => 0.0,
        };
    }
    inside / total
}

/// The card a stroke (world points) anchors to (`>= 60%` of length, highest `z` wins), or `None`.
pub fn anchor_card_of<'a>(pts: &[[f64; 3]], cards: impl IntoIterator<Item = &'a Card>) -> Option<&'a Card> {
    let mut best: Option<&'a Card> = None;
    for c in cards {
        if share_inside(pts, card_box(c)) < ANCHOR_SHARE {
            continue;
        }
        if best.map(|b| c.z > b.z).unwrap_or(true) {
            best = Some(c);
        }
    }
    best
}

/// Single-pass free rider stroke lookup for a set of moved card ids (`anchor.ts` `ridersOfMoved`).
/// A free stroke rides with a moved card if its bounding box touches that card and NO other card.
pub fn riders_of_moved(
    board: &Board,
    moved_ids: &BTreeSet<String>,
    anchored_stroke_ids: &BTreeSet<String>,
) -> Vec<(String, String)> {
    if moved_ids.is_empty() {
        return Vec::new();
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut moved_count = 0usize;
    for id in moved_ids {
        if let Some(c) = board.cards.get(id) {
            moved_count += 1;
            min_x = min_x.min(c.x);
            min_y = min_y.min(c.y);
            max_x = max_x.max(c.x + c.w);
            max_y = max_y.max(c.y + c.h);
        }
    }
    if moved_count == 0 {
        return Vec::new();
    }
    let moved_union = [min_x, min_y, max_x - min_x, max_y - min_y];
    let shown: Vec<&Card> = board.cards.values().collect();
    let mut out = Vec::new();

    for stroke in board.ink.values() {
        if anchored_stroke_ids.contains(&stroke.id) {
            continue;
        }
        let bb = stroke.bbox();
        if !intersects(bb, moved_union) {
            continue;
        }
        let mut hit_id: Option<&str> = None;
        let mut multi = false;
        for c in &shown {
            if intersects(bb, card_box(c)) {
                if hit_id.is_some() {
                    multi = true;
                    break;
                }
                hit_id = Some(c.id.as_str());
            }
        }
        if !multi {
            if let Some(cid) = hit_id {
                if moved_ids.contains(cid) {
                    out.push((stroke.id.clone(), cid.to_owned()));
                }
            }
        }
    }
    out
}

// ============================================================================
// Outline reading-order rows (`canvas/rows.ts`) & anchored bubble placement (`canvas/beside.ts`)
// ============================================================================

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutlineFrameGroup {
    pub frame: Frame,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutlineRows {
    pub frames: Vec<OutlineFrameGroup>,
    pub loose: Vec<Vec<String>>,
}

fn rows_in(mut cards: Vec<&Card>) -> Vec<Vec<String>> {
    cards.sort_by(|a, b| {
        a.y.total_cmp(&b.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut rows: Vec<Vec<&Card>> = Vec::new();
    for c in cards {
        let centre = c.y + c.h * 0.5;
        let joins_last = rows
            .last()
            .and_then(|r| r.first())
            .map(|head| centre >= head.y && centre <= head.y + head.h)
            .unwrap_or(false);
        if joins_last {
            if let Some(last) = rows.last_mut() {
                last.push(c);
            }
        } else {
            rows.push(vec![c]);
        }
    }
    rows.into_iter()
        .map(|mut r| {
            r.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.id.cmp(&b.id)));
            r.into_iter().map(|c| c.id.clone()).collect()
        })
        .collect()
}

/// Group frames and loose cards into reading-order rows (`rows.ts` `rowsOf`).
pub fn rows_of(board: &Board) -> OutlineRows {
    let frames = board.frames_in_reading_order();
    let mut members: BTreeMap<&str, Vec<&Card>> = frames
        .iter()
        .map(|f| (f.id.as_str(), Vec::new()))
        .collect();
    let mut loose = Vec::new();

    for c in board.cards.values() {
        if let Some(fid) = c.frame_id.as_deref() {
            if let Some(bucket) = members.get_mut(fid) {
                bucket.push(c);
                continue;
            }
        }
        loose.push(c);
    }

    OutlineRows {
        frames: frames
            .into_iter()
            .map(|f| {
                let cards = members.remove(f.id.as_str()).unwrap_or_default();
                OutlineFrameGroup {
                    frame: f.clone(),
                    rows: rows_in(cards),
                }
            })
            .collect(),
        loose: rows_in(loose),
    }
}

/// Place an anchored overlay (`size = (w, h)`) beside `card` in screen space (`beside.ts` `beside`).
/// Tries right, left, below, above — first inside frame and non-overlapping, else first inside, else right.
pub fn place_beside(
    card: BoxRect,
    size: (f64, f64),
    others: &[BoxRect],
    frame_w: f64,
    frame_h: f64,
    right_margin: f64,
) -> (f64, f64) {
    const GAP: f64 = 12.0;
    let (sw, sh) = size;
    let sides = [
        [card[0] + card[2] + GAP, card[1], sw, sh],
        [card[0] - GAP - sw, card[1], sw, sh],
        [card[0], card[1] + card[3] + GAP, sw, sh],
        [card[0], card[1] - GAP - sh, sw, sh],
    ];
    let overlaps = |a: BoxRect, b: BoxRect| {
        a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
    };
    let inside = |r: BoxRect| {
        r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= frame_w - right_margin && r[1] + r[3] <= frame_h
    };
    let pick = sides
        .iter()
        .copied()
        .find(|&r| inside(r) && !others.iter().any(|&o| overlaps(r, o)))
        .or_else(|| sides.iter().copied().find(|&r| inside(r)))
        .unwrap_or(sides[0]);
    (pick[0], pick[1])
}
