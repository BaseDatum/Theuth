//! Freehand lasso polygon selection, marquee hit-testing, and stroke/frame geometry helpers.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/lasso.ts`.
//! Owned by lane `whiteboard-canvas`.

use rune_kit::node_graph::distance_to_segment;

use super::model::{Card, Frame, InkStroke};

/// Result of a lasso or marquee selection hit-test in world coordinates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LassoHit {
    pub card_ids: Vec<String>,
    pub frame_ids: Vec<String>,
    pub ink_ids: Vec<String>,
}

impl LassoHit {
    pub fn is_empty(&self) -> bool {
        self.card_ids.is_empty() && self.frame_ids.is_empty() && self.ink_ids.is_empty()
    }
}

/// Ray-casting even-odd point-in-polygon test in world coordinates.
///
/// Frozen cross-lane seam signature — do not alter.
pub fn point_in_polygon(px: f64, py: f64, poly: &[(f64, f64)]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let crosses_y = (yi > py) != (yj > py);
        if crosses_y {
            let denom = yj - yi;
            if denom.abs() > f64::EPSILON {
                let x_intersect = (xj - xi) * (py - yi) / denom + xi;
                if px < x_intersect {
                    inside = !inside;
                }
            }
        }
        j = i;
    }
    inside
}

/// Axis-aligned bounding box `[min_x, min_y, max_x, max_y]` of a polygon.
pub fn polygon_bounds(poly: &[(f64, f64)]) -> Option<[f64; 4]> {
    let &(x0, y0) = poly.first()?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (x0, y0, x0, y0);
    for &(x, y) in &poly[1..] {
        if x < min_x {
            min_x = x;
        }
        if y < min_y {
            min_y = y;
        }
        if x > max_x {
            max_x = x;
        }
        if y > max_y {
            max_y = y;
        }
    }
    Some([min_x, min_y, max_x, max_y])
}

/// Returns `true` if two `[x, y, w, h]` rectangles overlap (inclusive edges).
pub fn rect_intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[0] + b[2]
        && a[0] + a[2] >= b[0]
        && a[1] <= b[1] + b[3]
        && a[1] + a[3] >= b[1]
}

/// Returns `true` if point `(px, py)` lies inside `[x, y, w, h]`.
pub fn rect_contains_point(r: [f64; 4], px: f64, py: f64) -> bool {
    px >= r[0] && px <= r[0] + r[2] && py >= r[1] && py <= r[1] + r[3]
}

/// Normalise two arbitrary corner points into `[x, y, w, h]`.
pub fn normalize_world_rect(a: (f64, f64), b: (f64, f64)) -> [f64; 4] {
    let min_x = a.0.min(b.0);
    let min_y = a.1.min(b.1);
    let max_x = a.0.max(b.0);
    let max_y = a.1.max(b.1);
    [min_x, min_y, max_x - min_x, max_y - min_y]
}

/// Returns `true` when a card's center falls within a frame's bounds (matching React frame membership).
pub fn card_inside_frame(card: &Card, frame: &Frame) -> bool {
    let cx = card.x + card.w * 0.5;
    let cy = card.y + card.h * 0.5;
    rect_contains_point([frame.x, frame.y, frame.w, frame.h], cx, cy)
}

/// World-space bounding box `[x, y, w, h]` of an ink stroke, padded by half its width.
pub fn stroke_world_bbox(stroke: &InkStroke) -> Option<[f64; 4]> {
    let first = stroke.points.first()?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first[0], first[1], first[0], first[1]);
    for pt in &stroke.points[1..] {
        if pt[0] < min_x {
            min_x = pt[0];
        }
        if pt[1] < min_y {
            min_y = pt[1];
        }
        if pt[0] > max_x {
            max_x = pt[0];
        }
        if pt[1] > max_y {
            max_y = pt[1];
        }
    }
    let pad = (stroke.width * 0.5).max(1.0);
    Some([
        min_x - pad,
        min_y - pad,
        (max_x - min_x) + pad * 2.0,
        (max_y - min_y) + pad * 2.0,
    ])
}

/// Combined `[x, y, w, h]` bounding box of a set of ink strokes in world space.
pub fn strokes_combined_bbox<'a>(strokes: impl IntoIterator<Item = &'a InkStroke>) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for s in strokes {
        if let Some([x, y, w, h]) = stroke_world_bbox(s) {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
            any = true;
        }
    }
    if any {
        Some([min_x, min_y, max_x - min_x, max_y - min_y])
    } else {
        None
    }
}

/// Returns `true` when world point `(wx, wy)` is within `radius_world + stroke.width * 0.5`
/// of any segment (or single point) of `stroke`.
pub fn point_touches_stroke(wx: f64, wy: f64, stroke: &InkStroke, radius_world: f64) -> bool {
    if stroke.points.is_empty() {
        return false;
    }
    let thresh = (radius_world + stroke.width * 0.5).max(1.0);
    if let Some([bx, by, bw, bh]) = stroke_world_bbox(stroke) {
        if wx < bx - thresh || wx > bx + bw + thresh || wy < by - thresh || wy > by + bh + thresh {
            return false;
        }
    }
    if stroke.points.len() == 1 {
        let dx = wx - stroke.points[0][0];
        let dy = wy - stroke.points[0][1];
        return dx * dx + dy * dy <= thresh * thresh;
    }
    let p = [wx as f32, wy as f32];
    let thresh_f32 = thresh as f32;
    for seg in stroke.points.windows(2) {
        let a = [seg[0][0] as f32, seg[0][1] as f32];
        let b = [seg[1][0] as f32, seg[1][1] as f32];
        if distance_to_segment(p, a, b) <= thresh_f32 {
            return true;
        }
    }
    false
}

/// Select cards, frames, and ink strokes enclosed by a freehand lasso polygon (world coords).
///
/// Mirrors React `lassoSelect`:
/// - Cards: selected if the card center falls inside `poly`.
/// - Frames: selected if the frame center falls inside `poly` (or all 4 corners).
/// - Ink strokes: selected if any sampled point falls inside `poly`.
pub fn lasso_select<'a>(
    poly: &[(f64, f64)],
    cards: impl IntoIterator<Item = &'a Card>,
    frames: impl IntoIterator<Item = &'a Frame>,
    ink: impl IntoIterator<Item = &'a InkStroke>,
) -> LassoHit {
    let mut hit = LassoHit::default();
    let Some([pmin_x, pmin_y, pmax_x, pmax_y]) = polygon_bounds(poly) else {
        return hit;
    };
    if poly.len() < 3 {
        return hit;
    }
    let poly_rect = [pmin_x, pmin_y, pmax_x - pmin_x, pmax_y - pmin_y];

    for card in cards {
        let cx = card.x + card.w * 0.5;
        let cy = card.y + card.h * 0.5;
        if cx >= pmin_x && cx <= pmax_x && cy >= pmin_y && cy <= pmax_y && point_in_polygon(cx, cy, poly) {
            hit.card_ids.push(card.id.clone());
        }
    }

    for frame in frames {
        let cx = frame.x + frame.w * 0.5;
        let cy = frame.y + frame.h * 0.5;
        if cx >= pmin_x && cx <= pmax_x && cy >= pmin_y && cy <= pmax_y && point_in_polygon(cx, cy, poly) {
            hit.frame_ids.push(frame.id.clone());
        }
    }

    for stroke in ink {
        if let Some(bbox) = stroke_world_bbox(stroke) {
            if !rect_intersects(poly_rect, bbox) {
                continue;
            }
        }
        if stroke.points.iter().any(|pt| point_in_polygon(pt[0], pt[1], poly)) {
            hit.ink_ids.push(stroke.id.clone());
        }
    }

    hit
}

/// Select cards, frames, and ink strokes intersecting an axis-aligned marquee rect `[x, y, w, h]`
/// in world coordinates.
pub fn marquee_select<'a>(
    rect: [f64; 4],
    cards: impl IntoIterator<Item = &'a Card>,
    frames: impl IntoIterator<Item = &'a Frame>,
    ink: impl IntoIterator<Item = &'a InkStroke>,
) -> LassoHit {
    let mut hit = LassoHit::default();
    for card in cards {
        if rect_intersects(rect, [card.x, card.y, card.w, card.h]) {
            hit.card_ids.push(card.id.clone());
        }
    }
    for frame in frames {
        if rect_intersects(rect, [frame.x, frame.y, frame.w, frame.h]) {
            hit.frame_ids.push(frame.id.clone());
        }
    }
    for stroke in ink {
        if let Some(bbox) = stroke_world_bbox(stroke) {
            if rect_intersects(rect, bbox)
                && stroke
                    .points
                    .iter()
                    .any(|pt| rect_contains_point(rect, pt[0], pt[1]))
            {
                hit.ink_ids.push(stroke.id.clone());
            }
        }
    }
    hit
}
