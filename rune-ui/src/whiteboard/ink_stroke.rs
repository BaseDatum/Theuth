//! Variable-width stroke outline (`perfect-freehand` port), smooth quadratic-midpoint `rune::Path`
//! generation, hit-test geometry for Eraser, and card anchoring / stroke builder (`ink/render.ts`,
//! `ink/stroke.ts`, `ink/anchor.ts`).
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::f64::consts::PI;

use rune::Path;

use super::geom::world_to_screen;
use super::ink_pack::{
    MAX_POINTS, Pt4, RDP_SCREEN_PX, bbox_of, generate_ulid, pack_bytes, rdp, split_points,
};
use super::model::{Board, Card, InkColour, InkStroke, InkTool, Viewport};

/// Minimum share of a stroke's length inside a card to anchor to it (`anchor.ts::ANCHOR_SHARE`).
pub const ANCHOR_SHARE: f64 = 0.6;

/// Default stroke widths per ink tool (`render.ts::DEFAULT_WIDTH`).
pub const DEFAULT_PEN_WIDTH: f64 = 2.8;
pub const DEFAULT_HIGHLIGHTER_WIDTH: f64 = 6.0;
pub const DEFAULT_MONOLINE_WIDTH: f64 = 2.4;

/// `perfect-freehand` stroke options matching `ink/render.ts::freehandOptions`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrokeOptions {
    pub size: f64,
    pub thinning: f64,
    pub smoothing: f64,
    pub streamline: f64,
    pub simulate_pressure: bool,
    pub last: bool,
    pub cap_start: bool,
    pub cap_end: bool,
    pub taper_start: f64,
    pub taper_end: f64,
}

impl Default for StrokeOptions {
    fn default() -> Self {
        Self {
            size: DEFAULT_PEN_WIDTH,
            thinning: 0.6,
            smoothing: 0.5,
            streamline: 0.45,
            simulate_pressure: true,
            last: true,
            cap_start: true,
            cap_end: true,
            taper_start: 0.0,
            taper_end: 0.0,
        }
    }
}

/// Exact `ink/render.ts::freehandOptions` mapping for `model::InkTool`.
pub fn freehand_options(
    tool: InkTool,
    width: f64,
    has_pressure: bool,
    last: bool,
) -> StrokeOptions {
    let w = width.max(0.5);
    match tool {
        InkTool::Pen => StrokeOptions {
            size: w,
            thinning: 0.6,
            smoothing: 0.5,
            streamline: 0.45,
            simulate_pressure: !has_pressure,
            last,
            cap_start: true,
            cap_end: true,
            taper_start: 0.0,
            taper_end: 0.0,
        },
        InkTool::Highlighter => StrokeOptions {
            size: w * 3.0,
            thinning: 0.0,
            smoothing: 0.6,
            streamline: 0.5,
            simulate_pressure: false,
            last,
            cap_start: false,
            cap_end: false,
            taper_start: 0.0,
            taper_end: 0.0,
        },
        _ => StrokeOptions {
            size: w,
            thinning: 0.0,
            smoothing: 0.5,
            streamline: 0.5,
            simulate_pressure: false,
            last,
            cap_start: true,
            cap_end: true,
            taper_start: 0.0,
            taper_end: 0.0,
        },
    }
}

/// Frozen seam: compute a closed variable-width outline polygon for `[x, y, pressure]` points.
pub fn stroke_outline(pts: &[[f64; 3]], width: f64) -> Vec<(f64, f64)> {
    let has_pressure = pts
        .iter()
        .any(|p| p[2].is_finite() && (p[2] - 0.5).abs() > 1e-3 && p[2] > 0.0);
    stroke_outline_with_options(pts, freehand_options(InkTool::Pen, width, has_pressure, true))
}

#[derive(Clone, Copy)]
struct StrokePoint {
    x: f64,
    y: f64,
    pressure: f64,
    vector: (f64, f64),
    distance: f64,
    running_length: f64,
}

#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

#[inline]
fn vec_sub(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 - b.0, a.1 - b.1)
}

#[inline]
fn vec_add(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 + b.0, a.1 + b.1)
}

#[inline]
fn vec_mul(a: (f64, f64), s: f64) -> (f64, f64) {
    (a.0 * s, a.1 * s)
}

#[inline]
fn vec_per(a: (f64, f64)) -> (f64, f64) {
    (a.1, -a.0)
}

#[inline]
fn vec_dpr(a: (f64, f64), b: (f64, f64)) -> f64 {
    a.0 * b.0 + a.1 * b.1
}

#[inline]
fn vec_dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

#[inline]
fn vec_uni(a: (f64, f64)) -> (f64, f64) {
    let l = a.0.hypot(a.1);
    if l <= 1e-9 { (0.0, 0.0) } else { (a.0 / l, a.1 / l) }
}

#[inline]
fn vec_rot_around(a: (f64, f64), c: (f64, f64), r: f64) -> (f64, f64) {
    let (s, cs) = r.sin_cos();
    let px = a.0 - c.0;
    let py = a.1 - c.1;
    (px * cs - py * s + c.0, px * s + py * cs + c.1)
}

#[inline]
fn get_stroke_radius(size: f64, thinning: f64, pressure: f64) -> f64 {
    let p = pressure.clamp(0.0, 1.0);
    let r = size * (0.5 - thinning * (0.5 - p));
    r.max(0.25)
}

fn build_stroke_points(raw: &[[f64; 3]], opts: StrokeOptions) -> Vec<StrokePoint> {
    if raw.is_empty() {
        return Vec::new();
    }
    let t = 0.15 + (1.0 - opts.streamline.clamp(0.0, 1.0)) * 0.85;
    let mut pts: Vec<[f64; 3]> = Vec::with_capacity(raw.len() + 2);
    for &p in raw {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        let pr = if p[2].is_finite() && p[2] > 0.0 {
            p[2].clamp(0.0, 1.0)
        } else {
            0.5
        };
        pts.push([p[0], p[1], pr]);
    }
    if pts.is_empty() {
        return Vec::new();
    }
    if pts.len() == 1 {
        let p = pts[0];
        pts.push([p[0] + 1.0, p[1] + 1.0, p[2]]);
    } else if pts.len() == 2 {
        let a = pts[0];
        let b = pts[1];
        let mut interp = Vec::with_capacity(6);
        interp.push(a);
        for i in 1..5 {
            let f = (i as f64) / 5.0;
            interp.push([lerp(a[0], b[0], f), lerp(a[1], b[1], f), lerp(a[2], b[2], f)]);
        }
        interp.push(b);
        pts = interp;
    }

    let mut out: Vec<StrokePoint> = Vec::with_capacity(pts.len());
    out.push(StrokePoint {
        x: pts[0][0],
        y: pts[0][1],
        pressure: if opts.simulate_pressure { 0.5 } else { pts[0][2] },
        vector: (1.0, 1.0),
        distance: 0.0,
        running_length: 0.0,
    });

    let mut running = 0.0;
    let max_idx = pts.len() - 1;
    for (i, &[px, py, pp]) in pts.iter().enumerate().skip(1) {
        let prev = *out.last().unwrap();
        let (x, y) = if opts.last && i == max_idx {
            (px, py)
        } else {
            (lerp(prev.x, px, t), lerp(prev.y, py, t))
        };
        let dist = vec_dist((x, y), (prev.x, prev.y));
        if dist <= 1e-4 && i != max_idx {
            continue;
        }
        running += dist;
        let vec = vec_uni(vec_sub((prev.x, prev.y), (x, y)));
        out.push(StrokePoint {
            x,
            y,
            pressure: pp,
            vector: if vec == (0.0, 0.0) { prev.vector } else { vec },
            distance: dist,
            running_length: running,
        });
    }

    if out.len() >= 2 {
        out[0].vector = out[1].vector;
    }
    out
}

/// Full `perfect-freehand`-compatible variable-width polygon outline generator.
pub fn stroke_outline_with_options(pts: &[[f64; 3]], opts: StrokeOptions) -> Vec<(f64, f64)> {
    let mut sp = build_stroke_points(pts, opts);
    if sp.is_empty() {
        return Vec::new();
    }

    let total_length = sp.last().map(|p| p.running_length).unwrap_or(0.0);
    let min_distance = (opts.size * opts.smoothing).powi(2);

    // Dot/tap: produce a clean 12-point circle of radius `size / 2`.
    if sp.len() <= 2 && total_length < opts.size * 0.35 {
        let c = (sp[0].x, sp[0].y);
        let r = get_stroke_radius(opts.size, opts.thinning, sp[0].pressure);
        let steps = 12usize;
        let mut dot = Vec::with_capacity(steps);
        for i in 0..steps {
            let angle = (i as f64) * (2.0 * PI / steps as f64);
            dot.push((c.0 + r * angle.cos(), c.1 + r * angle.sin()));
        }
        return dot;
    }

    // Velocity-based simulated pressure (matching `perfect-freehand`).
    let mut prev_pressure = sp[0].pressure;
    if opts.simulate_pressure {
        let mut acc = prev_pressure;
        for pt in &mut sp {
            let speed = (pt.distance / opts.size.max(1.0)).min(1.0);
            let rp = (1.0 - speed).min(1.0);
            acc = (acc + (rp - acc) * (speed * 0.275)).min(1.0);
            pt.pressure = acc;
        }
        // Smooth initial points slightly so stroke start tapers cleanly.
        prev_pressure = sp.iter().take(10).fold(0.5, |acc, p| {
            let sp_v = (p.distance / opts.size.max(1.0)).min(1.0);
            let rp = (1.0 - sp_v).min(1.0);
            (acc + (rp - acc) * (sp_v * 0.275)).min(1.0)
        });
        sp[0].pressure = prev_pressure;
    }

    let mut left_pts: Vec<(f64, f64)> = Vec::with_capacity(sp.len());
    let mut right_pts: Vec<(f64, f64)> = Vec::with_capacity(sp.len());
    let mut prev_vector = sp[0].vector;
    let mut pl = (sp[0].x, sp[0].y);
    let mut pr = (sp[0].x, sp[0].y);
    let mut first_radius = get_stroke_radius(opts.size, opts.thinning, sp[0].pressure);
    let mut last_radius = first_radius;

    let last_idx = sp.len() - 1;
    for i in 0..sp.len() {
        let cur = sp[i];
        let pt = (cur.x, cur.y);
        if i != last_idx && total_length - cur.running_length < 0.5 {
            continue;
        }

        let mut radius = if opts.thinning != 0.0 {
            get_stroke_radius(opts.size, opts.thinning, cur.pressure)
        } else {
            opts.size * 0.5
        };

        // Optional start/end taper.
        if opts.taper_start > 0.0 && cur.running_length < opts.taper_start {
            let ts = (cur.running_length / opts.taper_start).clamp(0.0, 1.0);
            radius *= ts * (2.0 - ts);
        }
        if opts.taper_end > 0.0 && total_length - cur.running_length < opts.taper_end {
            let te = ((total_length - cur.running_length) / opts.taper_end).clamp(0.0, 1.0);
            radius *= te * (2.0 - te);
        }

        if i == 0 {
            first_radius = radius;
        }
        last_radius = radius;

        let next_vector = if i < last_idx { sp[i + 1].vector } else { cur.vector };
        let next_dpr = if i < last_idx {
            vec_dpr(cur.vector, next_vector)
        } else {
            1.0
        };
        let prev_dpr = vec_dpr(cur.vector, prev_vector);

        let is_sharp_corner = prev_dpr < 0.0 || next_dpr < 0.0;
        if is_sharp_corner {
            // Fan semicircle around sharp reversal so outline never self-intersects.
            let offset = vec_mul(vec_per(prev_vector), radius);
            for step in 0..=6 {
                let f = (step as f64) / 6.0;
                let tl = vec_rot_around(vec_sub(pt, offset), pt, PI * f);
                let tr = vec_rot_around(vec_add(pt, offset), pt, -PI * f);
                left_pts.push(tl);
                right_pts.push(tr);
            }
            pl = *left_pts.last().unwrap_or(&pt);
            pr = *right_pts.last().unwrap_or(&pt);
            prev_vector = next_vector;
            continue;
        }

        let dir = vec_uni((
            lerp(next_vector.0, cur.vector.0, 0.5),
            lerp(next_vector.1, cur.vector.1, 0.5),
        ));
        let dir = if dir == (0.0, 0.0) { cur.vector } else { dir };
        let offset = vec_mul(vec_per(dir), radius);
        let tl = vec_sub(pt, offset);
        let tr = vec_add(pt, offset);

        let dl2 = (tl.0 - pl.0).powi(2) + (tl.1 - pl.1).powi(2);
        let dr2 = (tr.0 - pr.0).powi(2) + (tr.1 - pr.1).powi(2);
        if i <= 1 || i == last_idx || dl2 > min_distance {
            left_pts.push(tl);
            pl = tl;
        }
        if i <= 1 || i == last_idx || dr2 > min_distance {
            right_pts.push(tr);
            pr = tr;
        }
        prev_vector = cur.vector;
    }

    if left_pts.is_empty() || right_pts.is_empty() {
        return Vec::new();
    }

    let first_pt = (sp[0].x, sp[0].y);
    let last_pt = (sp[last_idx].x, sp[last_idx].y);

    // Start cap
    let mut start_cap: Vec<(f64, f64)> = Vec::new();
    if opts.cap_start {
        let dir = vec_uni(vec_sub(left_pts[0], right_pts[0]));
        let base_pt = vec_add(first_pt, vec_mul(dir, first_radius));
        let steps = 8usize;
        for i in 1..steps {
            let f = (i as f64) / (steps as f64);
            start_cap.push(vec_rot_around(base_pt, first_pt, PI * f));
        }
    } else {
        // Flat bevel cap for highlighter
        let mid = (
            (left_pts[0].0 + right_pts[0].0) * 0.5,
            (left_pts[0].1 + right_pts[0].1) * 0.5,
        );
        start_cap.push(mid);
    }

    // End cap
    let mut end_cap: Vec<(f64, f64)> = Vec::new();
    if opts.cap_end {
        let dir = vec_uni(vec_per(sp[last_idx].vector));
        let start = vec_add(last_pt, vec_mul(dir, last_radius));
        let steps = 10usize;
        for i in 1..steps {
            let f = (i as f64) / (steps as f64);
            end_cap.push(vec_rot_around(start, last_pt, PI * f));
        }
    } else {
        let last_l = *left_pts.last().unwrap();
        let last_r = *right_pts.last().unwrap();
        end_cap.push(((last_l.0 + last_r.0) * 0.5, (last_l.1 + last_r.1) * 0.5));
    }

    let mut poly = Vec::with_capacity(left_pts.len() + end_cap.len() + right_pts.len() + start_cap.len());
    poly.extend_from_slice(&left_pts);
    poly.extend_from_slice(&end_cap);
    poly.extend(right_pts.into_iter().rev());
    poly.extend_from_slice(&start_cap);
    poly
}

/// Convert a closed outline polygon in world space into a smooth quadratic-midpoint `rune::Path`
/// transformed into screen space via `vp` (matching `ink/render.ts::outlinePath`).
pub fn outline_to_screen_path(outline: &[(f64, f64)], vp: Viewport) -> Path {
    let n = outline.len();
    if n < 2 {
        return Path::new();
    }
    let to_pt = |p: (f64, f64)| -> [f32; 2] {
        let (sx, sy) = world_to_screen(vp, p.0, p.1);
        [sx as f32, sy as f32]
    };
    let mut path = Path::new().move_to(to_pt(outline[0]));
    for i in 0..n {
        let p0 = to_pt(outline[i]);
        let p1 = to_pt(outline[(i + 1) % n]);
        let mid = [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5];
        path = path.quad_to(p0, mid);
    }
    path.close()
}

/// Convert a closed outline polygon in card-local space into a smooth screen-space `rune::Path`,
/// scaling by `(sx, sy)` and translating to `(card_x, card_y)` before applying `vp`.
pub fn card_outline_to_screen_path(
    outline: &[(f64, f64)],
    card_x: f64,
    card_y: f64,
    sx: f64,
    sy: f64,
    vp: Viewport,
) -> Path {
    let n = outline.len();
    if n < 2 {
        return Path::new();
    }
    let to_pt = |p: (f64, f64)| -> [f32; 2] {
        let wx = card_x + p.0 * sx;
        let wy = card_y + p.1 * sy;
        let (px, py) = world_to_screen(vp, wx, wy);
        [px as f32, py as f32]
    };
    let mut path = Path::new().move_to(to_pt(outline[0]));
    for i in 0..n {
        let p0 = to_pt(outline[i]);
        let p1 = to_pt(outline[(i + 1) % n]);
        let mid = [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5];
        path = path.quad_to(p0, mid);
    }
    path.close()
}

/// Build a smooth Catmull-Rom / quadratic-midpoint open centerline `rune::Path` in screen coords.
pub fn smooth_centerline_screen_path(pts: &[[f64; 3]], vp: Viewport) -> Path {
    if pts.is_empty() {
        return Path::new();
    }
    let to_pt = |p: [f64; 3]| -> [f32; 2] {
        let (sx, sy) = world_to_screen(vp, p[0], p[1]);
        [sx as f32, sy as f32]
    };
    if pts.len() == 1 {
        let p = to_pt(pts[0]);
        return Path::new().move_to(p).line_to([p[0] + 0.5, p[1] + 0.5]);
    }
    if pts.len() == 2 {
        return Path::new().move_to(to_pt(pts[0])).line_to(to_pt(pts[1]));
    }
    let mut path = Path::new().move_to(to_pt(pts[0]));
    for i in 1..pts.len() - 1 {
        let cur = to_pt(pts[i]);
        let next = to_pt(pts[i + 1]);
        let mid = [(cur[0] + next[0]) * 0.5, (cur[1] + next[1]) * 0.5];
        path = path.quad_to(cur, mid);
    }
    let prev = to_pt(pts[pts.len() - 2]);
    let last = to_pt(pts[pts.len() - 1]);
    path.quad_to(prev, last)
}

/// Convert a closed outline polygon to an SVG `d` string matching `ink/render.ts::outlinePath`.
pub fn outline_to_svg_path(outline: &[(f64, f64)]) -> String {
    let n = outline.len();
    if n < 2 {
        return String::new();
    }
    let fmt = |v: f64| -> String {
        let r = (v * 100.0).round() / 100.0;
        if (r - r.trunc()).abs() < 1e-6 {
            format!("{}", r as i64)
        } else {
            format!("{r}")
        }
    };
    let mut d = format!("M{},{}Q", fmt(outline[0].0), fmt(outline[0].1));
    for i in 0..n {
        let (x0, y0) = outline[i];
        let (x1, y1) = outline[(i + 1) % n];
        d.push_str(&format!(
            "{},{} {},{} ",
            fmt(x0),
            fmt(y0),
            fmt((x0 + x1) * 0.5),
            fmt((y0 + y1) * 0.5)
        ));
    }
    while d.ends_with(' ') {
        d.pop();
    }
    d.push('Z');
    d
}

// ---------------------------------------------------------------------------
// Geometry & Eraser hit-test helpers
// ---------------------------------------------------------------------------

/// Axis-aligned bounding box intersection (`[x, y, w, h]`).
#[inline]
pub fn box_intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[0] + b[2]
        && b[0] <= a[0] + a[2]
        && a[1] <= b[1] + b[3]
        && b[1] <= a[1] + a[3]
}

/// Union of two axis-aligned boxes `[x, y, w, h]`.
#[inline]
pub fn box_union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let x0 = a[0].min(b[0]);
    let y0 = a[1].min(b[1]);
    let x1 = (a[0] + a[2]).max(b[0] + b[2]);
    let y1 = (a[1] + a[3]).max(b[1] + b[3]);
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

/// Minimum Euclidean gap between two axis-aligned boxes (`0.0` when intersecting).
#[inline]
pub fn box_gap(a: [f64; 4], b: [f64; 4]) -> f64 {
    let dx = (a[0] - (b[0] + b[2])).max(b[0] - (a[0] + a[2])).max(0.0);
    let dy = (a[1] - (b[1] + b[3])).max(b[1] - (a[1] + a[3])).max(0.0);
    dx.hypot(dy)
}

/// Pad a box on all four sides by `p`.
#[inline]
pub fn box_pad(b: [f64; 4], p: f64) -> [f64; 4] {
    [b[0] - p, b[1] - p, b[2] + 2.0 * p, b[3] + 2.0 * p]
}

/// Expand a box around its center to be at least `min_w × min_h`.
#[inline]
pub fn box_at_least(b: [f64; 4], min_w: f64, min_h: f64) -> [f64; 4] {
    let nw = b[2].max(min_w);
    let nh = b[3].max(min_h);
    let dx = (nw - b[2]) * 0.5;
    let dy = (nh - b[3]) * 0.5;
    [b[0] - dx, b[1] - dy, nw, nh]
}

/// World-space bounding box of a card.
#[inline]
pub fn card_box(c: &Card) -> [f64; 4] {
    [c.x, c.y, c.w, c.h]
}

/// Shortest Euclidean distance from point `(px, py)` to line segment `(ax, ay) -> (bx, by)`.
pub fn point_to_segment_dist(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-12 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    let qx = ax + t * dx;
    let qy = ay + t * dy;
    (px - qx).hypot(py - qy)
}

/// True when two 2D line segments `a1-a2` and `b1-b2` intersect (including endpoints).
pub fn segments_intersect(a1: (f64, f64), a2: (f64, f64), b1: (f64, f64), b2: (f64, f64)) -> bool {
    let orient = |p: (f64, f64), q: (f64, f64), r: (f64, f64)| -> f64 {
        (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0)
    };
    let on_seg = |p: (f64, f64), q: (f64, f64), r: (f64, f64)| -> bool {
        q.0 <= p.0.max(r.0) + 1e-9
            && q.0 + 1e-9 >= p.0.min(r.0)
            && q.1 <= p.1.max(r.1) + 1e-9
            && q.1 + 1e-9 >= p.1.min(r.1)
    };
    let o1 = orient(a1, a2, b1);
    let o2 = orient(a1, a2, b2);
    let o3 = orient(b1, b2, a1);
    let o4 = orient(b1, b2, a2);
    if (o1 > 0.0 && o2 < 0.0 || o1 < 0.0 && o2 > 0.0)
        && (o3 > 0.0 && o4 < 0.0 || o3 < 0.0 && o4 > 0.0)
    {
        return true;
    }
    (o1.abs() <= 1e-9 && on_seg(a1, b1, a2))
        || (o2.abs() <= 1e-9 && on_seg(a1, b2, a2))
        || (o3.abs() <= 1e-9 && on_seg(b1, a1, b2))
        || (o4.abs() <= 1e-9 && on_seg(b1, a2, b2))
}

/// Shortest distance between two 2D segments.
pub fn segment_to_segment_dist(
    a1: (f64, f64),
    a2: (f64, f64),
    b1: (f64, f64),
    b2: (f64, f64),
) -> f64 {
    if segments_intersect(a1, a2, b1, b2) {
        return 0.0;
    }
    point_to_segment_dist(a1.0, a1.1, b1.0, b1.1, b2.0, b2.1)
        .min(point_to_segment_dist(a2.0, a2.1, b1.0, b1.1, b2.0, b2.1))
        .min(point_to_segment_dist(b1.0, b1.1, a1.0, a1.1, a2.0, a2.1))
        .min(point_to_segment_dist(b2.0, b2.1, a1.0, a1.1, a2.0, a2.1))
}

/// Hit-test a world-space point `(wx, wy)` against a stroke (with optional card-local transform).
pub fn stroke_hits_point(
    stroke: &InkStroke,
    wx: f64,
    wy: f64,
    eraser_radius: f64,
    card_transform: Option<(f64, f64, f64, f64)>,
) -> bool {
    if stroke.points.is_empty() {
        return false;
    }
    let half_w = match stroke.tool {
        InkTool::Highlighter => stroke.width * 1.5,
        _ => stroke.width * 0.5,
    };
    let hit_r = eraser_radius + half_w;
    let map_pt = |p: [f64; 3]| -> (f64, f64) {
        if let Some((cx, cy, sx, sy)) = card_transform {
            (cx + p[0] * sx, cy + p[1] * sy)
        } else {
            (p[0], p[1])
        }
    };
    if stroke.points.len() == 1 {
        let (x, y) = map_pt(stroke.points[0]);
        return (wx - x).hypot(wy - y) <= hit_r;
    }
    for win in stroke.points.windows(2) {
        let a = map_pt(win[0]);
        let b = map_pt(win[1]);
        if point_to_segment_dist(wx, wy, a.0, a.1, b.0, b.1) <= hit_r {
            return true;
        }
    }
    false
}

/// Hit-test a world-space eraser drag segment `(ax, ay) -> (bx, by)` against a stroke.
pub fn stroke_hits_segment(
    stroke: &InkStroke,
    ax: f64,
    ay: f64,
    bx: f64,
    by: f64,
    eraser_radius: f64,
    card_transform: Option<(f64, f64, f64, f64)>,
) -> bool {
    if stroke.points.is_empty() {
        return false;
    }
    let half_w = match stroke.tool {
        InkTool::Highlighter => stroke.width * 1.5,
        _ => stroke.width * 0.5,
    };
    let hit_r = eraser_radius + half_w;
    let map_pt = |p: [f64; 3]| -> (f64, f64) {
        if let Some((cx, cy, sx, sy)) = card_transform {
            (cx + p[0] * sx, cy + p[1] * sy)
        } else {
            (p[0], p[1])
        }
    };
    if stroke.points.len() == 1 {
        let p = map_pt(stroke.points[0]);
        return point_to_segment_dist(p.0, p.1, ax, ay, bx, by) <= hit_r;
    }
    for win in stroke.points.windows(2) {
        let p0 = map_pt(win[0]);
        let p1 = map_pt(win[1]);
        if segment_to_segment_dist((ax, ay), (bx, by), p0, p1) <= hit_r {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Anchoring & committed stroke construction (`ink/anchor.ts` + `ink/stroke.ts`)
// ---------------------------------------------------------------------------

/// Length of segment `a -> b` clipped inside axis-aligned box `r` (Liang-Barsky, `anchor.ts`).
pub fn clipped_length(ax: f64, ay: f64, bx: f64, by: f64, r: [f64; 4]) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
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

/// Share of a polyline's length inside box `r` (`anchor.ts::shareInside`).
pub fn share_inside(pts: &[Pt4], r: [f64; 4]) -> f64 {
    let mut total = 0.0;
    let mut inside = 0.0;
    for win in pts.windows(2) {
        let (ax, ay) = (win[0][0], win[0][1]);
        let (bx, by) = (win[1][0], win[1][1]);
        total += (bx - ax).hypot(by - ay);
        inside += clipped_length(ax, ay, bx, by, r);
    }
    if total == 0.0 {
        if let Some(p) = pts.first()
            && p[0] >= r[0]
            && p[0] <= r[0] + r[2]
            && p[1] >= r[1]
            && p[1] <= r[1] + r[3]
        {
            return 1.0;
        }
        return 0.0;
    }
    inside / total
}

/// The card a world-space stroke anchors to (`>= 60%` of length, highest `z` on ties).
pub fn anchor_of<'a>(pts: &[Pt4], cards: impl Iterator<Item = &'a Card>) -> Option<&'a Card> {
    let mut best: Option<&'a Card> = None;
    for c in cards {
        if share_inside(pts, card_box(c)) < ANCHOR_SHARE {
            continue;
        }
        if best.is_none_or(|b| c.z > b.z) {
            best = Some(c);
        }
    }
    best
}

/// Cards whose bounding box intersects `bb` (`anchor.ts::touching`).
pub fn touching_cards<'a>(
    bb: [f64; 4],
    cards: impl Iterator<Item = &'a Card>,
) -> Vec<&'a Card> {
    cards.filter(|c| box_intersects(bb, card_box(c))).collect()
}

/// Free stroke IDs whose box touches exactly one card and that card is in `moved_ids` (`anchor.ts::ridersOfMoved`).
pub fn riders_of_moved(
    board: &Board,
    moved_ids: &BTreeSet<String>,
    card_of: impl Fn(&str) -> Option<&str>,
    bb_of: impl Fn(&InkStroke) -> [f64; 4],
) -> Vec<String> {
    if moved_ids.is_empty() {
        return Vec::new();
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut count = 0usize;
    for id in moved_ids {
        if let Some(c) = board.cards.get(id) {
            count += 1;
            min_x = min_x.min(c.x);
            min_y = min_y.min(c.y);
            max_x = max_x.max(c.x + c.w);
            max_y = max_y.max(c.y + c.h);
        }
    }
    if count == 0 {
        return Vec::new();
    }
    let moved_union = [min_x, min_y, max_x - min_x, max_y - min_y];
    let cards: Vec<&Card> = board.cards.values().collect();
    let mut out = Vec::new();
    for s in board.ink.values() {
        if card_of(&s.id).is_some() {
            continue;
        }
        let bb = bb_of(s);
        if !box_intersects(bb, moved_union) {
            continue;
        }
        let mut hit_id: Option<&str> = None;
        let mut multi = false;
        for c in &cards {
            if box_intersects(bb, card_box(c)) {
                if hit_id.is_some() {
                    multi = true;
                    break;
                }
                hit_id = Some(c.id.as_str());
            }
        }
        if !multi
            && let Some(hid) = hit_id
            && moved_ids.contains(hid)
        {
            out.push(s.id.clone());
        }
    }
    out
}

/// Complete built stroke ready for `Board::ink`, metadata store, and Yjs `ink` map (`ink/stroke.ts`).
#[derive(Clone, Debug)]
pub struct BuiltStroke {
    pub stroke: InkStroke,
    pub packed_bytes: Vec<u8>,
    pub origin: [f64; 2],
    pub bb: [f64; 4],
    pub has_pressure: bool,
    pub card_id: Option<String>,
    pub card_ver: u32,
    pub card_size: Option<[f64; 2]>,
    pub at_ms: u64,
    pub by: String,
}

/// Convert captured world-space points into committed `BuiltStroke` parts:
/// RDP at capture zoom (`RDP_SCREEN_PX / zoom`), card anchoring, card-local conversion,
/// 4,000-point split, and §2.6 delta-quantised packing (`ink/stroke.ts::buildStrokes`).
pub fn build_strokes(
    pts_world: &[Pt4],
    tool: InkTool,
    colour: InkColour,
    width: f64,
    has_pressure: bool,
    at_ms: u64,
    zoom: f64,
    cards: &std::collections::BTreeMap<String, Card>,
    by: &str,
) -> (Vec<BuiltStroke>, Option<String>) {
    if pts_world.is_empty() {
        return (Vec::new(), None);
    }
    let eps = RDP_SCREEN_PX / zoom.max(1e-3);
    let simple = rdp(pts_world, eps);
    let anchor = anchor_of(&simple, cards.values());
    let local: Vec<Pt4> = if let Some(card) = anchor {
        simple
            .iter()
            .map(|&[x, y, p, t]| [x - card.x, y - card.y, p, t])
            .collect()
    } else {
        simple
    };
    let parts = split_points(&local, MAX_POINTS);
    let mut out = Vec::with_capacity(parts.len());
    for (i, part) in parts.into_iter().enumerate() {
        let Some(&first) = part.first() else { continue };
        let origin = [first[0], first[1]];
        let pack_input: Vec<Pt4> = if has_pressure {
            part.clone()
        } else {
            part.iter().map(|&[x, y, _, t]| [x, y, 0.5, t]).collect()
        };
        let packed_bytes = pack_bytes(origin, &pack_input);
        let bb = bbox_of(&part, width * 0.5);
        let points3: Vec<[f64; 3]> = part.iter().map(|&[x, y, p, _]| [x, y, p]).collect();
        let id = generate_ulid(at_ms.saturating_add(i as u64));
        let stroke = InkStroke {
            id,
            tool,
            colour,
            width,
            points: points3,
        };
        out.push(BuiltStroke {
            stroke,
            packed_bytes,
            origin,
            bb,
            has_pressure,
            card_id: anchor.map(|c| c.id.clone()),
            card_ver: 0,
            card_size: anchor.map(|c| [c.w, c.h]),
            at_ms: at_ms.saturating_add(i as u64),
            by: by.to_owned(),
        });
    }
    (out, anchor.map(|c| c.id.clone()))
}

/// Wire string name for `InkTool` matching React/Yjs (`pen` | `marker` | `monoline`).
pub fn yjs_tool_name(tool: InkTool) -> &'static str {
    match tool {
        InkTool::Highlighter => "marker",
        InkTool::Pen => "pen",
        _ => "monoline",
    }
}

/// Wire string name for `InkColour` matching React/Yjs (`ink` | `blue` | `green` | `amber` | `red` | `violet`).
pub fn yjs_colour_name(colour: InkColour) -> &'static str {
    match colour {
        InkColour::Ink => "ink",
        InkColour::Blue => "blue",
        InkColour::Green => "green",
        InkColour::Amber => "amber",
        InkColour::Red => "red",
        InkColour::Violet => "violet",
    }
}

/// Write a `BuiltStroke` into a Yjs `"ink"` root map (`ink/stroke.ts::strokeValue` + `wb/model.rs`).
pub fn write_stroke_to_yjs(txn: &mut yrs::TransactionMut<'_>, built: &BuiltStroke) {
    use yrs::types::map::MapPrelim;
    use yrs::{Any, In, Map as _, WriteTxn as _};

    let ink_map = txn.get_or_insert_map("ink");
    let o_arr = Any::Array(vec![Any::from(built.origin[0]), Any::from(built.origin[1])].into());
    let bb_arr = Any::Array(
        vec![
            Any::from(built.bb[0]),
            Any::from(built.bb[1]),
            Any::from(built.bb[2]),
            Any::from(built.bb[3]),
        ]
        .into(),
    );
    let n = (built.packed_bytes.len() / 6) as f64;
    let mut fields: Vec<(&str, In)> = vec![
        ("pts", In::Any(Any::Buffer(built.packed_bytes.clone().into()))),
        ("n", In::Any(Any::from(n))),
        ("o", In::Any(o_arr)),
        ("bb", In::Any(bb_arr)),
        ("tool", In::Any(Any::from(yjs_tool_name(built.stroke.tool)))),
        ("colour", In::Any(Any::from(yjs_colour_name(built.stroke.colour)))),
        ("width", In::Any(Any::from(built.stroke.width))),
        ("p", In::Any(Any::from(if built.has_pressure { 1.0 } else { 0.0 }))),
        ("at", In::Any(Any::from(built.at_ms as f64))),
        ("by", In::Any(Any::from(built.by.as_str()))),
    ];
    if let Some(cid) = &built.card_id {
        fields.push(("card", In::Any(Any::from(cid.as_str()))));
        fields.push(("ver", In::Any(Any::from(built.card_ver as f64))));
        if let Some([cw, ch]) = built.card_size {
            let cs = Any::Array(vec![Any::from(cw), Any::from(ch)].into());
            fields.push(("cs", In::Any(cs)));
        }
    }
    let prelim: MapPrelim = fields.into_iter().collect();
    ink_map.insert(txn, built.stroke.id.clone(), prelim);
}
