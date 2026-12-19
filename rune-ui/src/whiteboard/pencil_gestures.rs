//! Pencil gesture recognizers (circle-to-select, scratch-out-to-erase, hold-to-snap straight line)
//! AND Apple Pencil hardware double-tap / squeeze gesture router (`whiteboard/pencil-gestures.ts`).
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;

use rune::Tx;

use crate::app::State;
use crate::doc_sync::{self, DocOrigin};

use super::WhiteboardTool;
use super::ink_pack::{Pt4, bbox_of3};
use super::ink_stroke::{
    box_intersects, card_box, point_to_segment_dist, stroke_hits_segment,
};
use super::model::{Board, Card};

/// Frozen seam: classified geometric pencil gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PencilGesture {
    None,
    CircleSelect,
    ScratchOut,
    StraightLine,
}

/// Minimum hold duration (ms) at stroke end to trigger hold-to-snap straight line.
pub const STRAIGHT_LINE_HOLD_MS: u64 = 450;

/// Maximum pointer jitter (world px) while holding at stroke end for hold-to-snap.
pub const STRAIGHT_LINE_HOLD_RADIUS: f64 = 4.5;

/// Minimum chord length (world px) before a stroke can snap to a straight line.
pub const STRAIGHT_LINE_MIN_LEN: f64 = 24.0;

/// Targets touched by a `ScratchOut` zig-zag gesture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScratchTargets {
    pub strokes: Vec<String>,
    pub cards: Vec<String>,
}

impl ScratchTargets {
    pub fn is_empty(&self) -> bool {
        self.strokes.is_empty() && self.cards.is_empty()
    }
}

/// Frozen seam: classify a world-space stroke polyline `[x, y, pressure]` into a pencil gesture.
///
/// Order of precedence:
/// 1. `ScratchOut` (zig-zag back-and-forth scribble with >= 3 sharp reversals)
/// 2. `CircleSelect` (closed loop enclosing a non-trivial area with ~2π winding)
/// 3. `StraightLine` (long low-curvature stroke whose points stay tightly on the chord)
/// 4. `None` (ordinary freehand ink)
pub fn classify_stroke(pts: &[[f64; 3]]) -> PencilGesture {
    if pts.len() < 4 {
        return PencilGesture::None;
    }

    let bb = bbox_of3(pts, 0.0);
    let bw = bb[2];
    let bh = bb[3];
    let diag = bw.hypot(bh);
    if diag < 18.0 {
        return PencilGesture::None;
    }

    // Resample / filter tiny jitter steps (< 2 px) so angle/reversal metrics are noise-resistant.
    let mut clean: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &[x, y, _] in pts {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        if let Some(&(lx, ly)) = clean.last()
            && (x - lx).hypot(y - ly) < 2.0
        {
            continue;
        }
        clean.push((x, y));
    }
    if let Some(&last) = pts.last()
        && clean
            .last()
            .is_some_and(|&(lx, ly)| (last[0] - lx).hypot(last[1] - ly) >= 0.5)
    {
        clean.push((last[0], last[1]));
    }
    if clean.len() < 4 {
        return PencilGesture::None;
    }

    let mut path_len = 0.0;
    for w in clean.windows(2) {
        path_len += (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
    }
    if path_len < 24.0 {
        return PencilGesture::None;
    }

    // 1. Scratch-out zig-zag detection:
    //    Count sharp direction reversals (turning angle > 115 deg) with substantial leg length.
    if is_scratch_out(&clean, path_len, diag) {
        return PencilGesture::ScratchOut;
    }

    // 2. Circle-around-cards detection:
    //    Closed loop (start ≈ end), large enough bbox, winding angle near ±2π.
    if is_circle_loop(&clean, path_len, bw, bh) {
        return PencilGesture::CircleSelect;
    }

    // 3. Straight-line detection:
    //    Chord length >= 24 px, path length within 8% of chord, max perpendicular deviation tiny.
    if is_straight_line(&clean, path_len) {
        return PencilGesture::StraightLine;
    }

    PencilGesture::None
}

fn is_scratch_out(pts: &[(f64, f64)], path_len: f64, diag: f64) -> bool {
    if diag < 20.0 || path_len / diag.max(1.0) < 2.1 {
        return false;
    }
    // Build coarser direction legs (at least 8 px per leg) so hand tremor doesn't count as reversals.
    let mut legs: Vec<(f64, f64)> = Vec::new();
    let mut anchor = pts[0];
    for &p in &pts[1..] {
        let dx = p.0 - anchor.0;
        let dy = p.1 - anchor.1;
        let len = dx.hypot(dy);
        if len >= 8.0 {
            legs.push((dx / len, dy / len));
            anchor = p;
        }
    }
    if legs.len() < 4 {
        return false;
    }

    // Sharp reversal when dot(prev_dir, cur_dir) < cos(115°) ≈ -0.4226.
    let mut reversals = 0usize;
    let mut prev_dir = legs[0];
    for &dir in &legs[1..] {
        let dot = prev_dir.0 * dir.0 + prev_dir.1 * dir.1;
        if dot < -0.42 {
            reversals += 1;
            prev_dir = dir;
        } else if dot > 0.7 {
            // Continue smoothly along current leg.
            prev_dir = dir;
        }
    }
    reversals >= 3
}

fn is_circle_loop(pts: &[(f64, f64)], path_len: f64, bw: f64, bh: f64) -> bool {
    if bw < 28.0 || bh < 28.0 || path_len < 90.0 {
        return false;
    }
    let first = pts[0];
    let last = *pts.last().unwrap();
    let close_dist = (last.0 - first.0).hypot(last.1 - first.1);
    let max_side = bw.max(bh);
    let close_limit = (max_side * 0.38).max(42.0);
    if close_dist > close_limit {
        return false;
    }

    // Compute signed winding angle around the stroke centroid.
    let n = pts.len() as f64;
    let cx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let cy = pts.iter().map(|p| p.1).sum::<f64>() / n;

    let mut total_angle = 0.0;
    let mut pos_steps = 0usize;
    let mut neg_steps = 0usize;
    let mut prev_theta = (pts[0].1 - cy).atan2(pts[0].0 - cx);
    for &(x, y) in &pts[1..] {
        let theta = (y - cy).atan2(x - cx);
        let mut d = theta - prev_theta;
        while d > PI {
            d -= 2.0 * PI;
        }
        while d < -PI {
            d += 2.0 * PI;
        }
        total_angle += d;
        if d > 0.02 {
            pos_steps += 1;
        } else if d < -0.02 {
            neg_steps += 1;
        }
        prev_theta = theta;
    }

    let abs_wind = total_angle.abs();
    // Require roughly one full loop (250°..=470°) and predominantly single winding direction.
    if !(4.35..=8.2).contains(&abs_wind) {
        return false;
    }
    let dominant = pos_steps.max(neg_steps);
    let total_steps = (pos_steps + neg_steps).max(1);
    (dominant as f64) / (total_steps as f64) >= 0.72
}

fn is_straight_line(pts: &[(f64, f64)], path_len: f64) -> bool {
    let first = pts[0];
    let last = *pts.last().unwrap();
    let chord = (last.0 - first.0).hypot(last.1 - first.1);
    if chord < STRAIGHT_LINE_MIN_LEN {
        return false;
    }
    if path_len / chord > 1.06 {
        return false;
    }
    let max_dev_allowed = (chord * 0.035).clamp(3.0, 10.0);
    for &(x, y) in pts {
        let d = point_to_segment_dist(x, y, first.0, first.1, last.0, last.1);
        if d > max_dev_allowed {
            return false;
        }
    }
    true
}

/// Hold-to-snap straight-line detector called while a pen stroke is still in flight.
///
/// When the pointer has stayed within [`STRAIGHT_LINE_HOLD_RADIUS`] for at least `hold_ms`
/// (default [`STRAIGHT_LINE_HOLD_MS`] = 450 ms) after drawing a sufficiently straight stroke
/// of length >= [`STRAIGHT_LINE_MIN_LEN`], returns `Some((start_world, end_world))`.
pub fn should_snap_straight_line(pts: &[Pt4], now_ms: u64, hold_ms: u64) -> Option<([f64; 2], [f64; 2])> {
    if pts.len() < 4 {
        return None;
    }
    let first = pts[0];
    let last = *pts.last()?;
    let chord = (last[0] - first[0]).hypot(last[1] - first[1]);
    if chord < STRAIGHT_LINE_MIN_LEN {
        return None;
    }

    // Verify the tail of the stroke has been stationary for >= hold_ms.
    let last_t_rel = last[3];
    let mut still_since = last_t_rel;
    for p in pts.iter().rev() {
        let dist = (p[0] - last[0]).hypot(p[1] - last[1]);
        if dist > STRAIGHT_LINE_HOLD_RADIUS {
            break;
        }
        still_since = p[3];
    }
    let elapsed_at_end = (last_t_rel - still_since).max(0.0) as u64;
    // Also consider wall time elapsed since the last sample arrived (stored in `now_ms`).
    let total_hold = elapsed_at_end.max(now_ms);
    if total_hold < hold_ms {
        return None;
    }

    // Check linearity of the full stroke (slightly looser than automatic classify since user explicitly held).
    let max_dev_allowed = (chord * 0.08).clamp(6.0, 22.0);
    let mut path_len = 0.0;
    for w in pts.windows(2) {
        path_len += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
    }
    if path_len / chord > 1.18 {
        return None;
    }
    for p in pts {
        let d = point_to_segment_dist(p[0], p[1], first[0], first[1], last[0], last[1]);
        if d > max_dev_allowed {
            return None;
        }
    }

    // Optional gentle angle snapping to exact horizontal / vertical / 45° within 4°.
    let dx = last[0] - first[0];
    let dy = last[1] - first[1];
    let angle = dy.atan2(dx);
    let step = PI / 4.0;
    let nearest = (angle / step).round() * step;
    let end = if (angle - nearest).abs() < (4.0_f64).to_radians() {
        [first[0] + chord * nearest.cos(), first[1] + chord * nearest.sin()]
    } else {
        [last[0], last[1]]
    };
    Some(([first[0], first[1]], end))
}

/// Generate evenly interpolated points along a snapped straight line so width/pressure stays smooth.
pub fn snapped_line_points(a: [f64; 2], b: [f64; 2], pressure: f64) -> Vec<Pt4> {
    let steps = 8usize;
    let mut out = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let f = (i as f64) / (steps as f64);
        out.push([
            a[0] + (b[0] - a[0]) * f,
            a[1] + (b[1] - a[1]) * f,
            pressure,
            (i as f64) * 16.0,
        ]);
    }
    out
}

/// Ray-casting point-in-polygon test against a 2D closed polygon.
pub fn point_in_polygon(px: f64, py: f64, poly: &[[f64; 3]]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let xi = poly[i][0];
        let yi = poly[i][1];
        let xj = poly[j][0];
        let yj = poly[j][1];
        let intersect =
            ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi + 1e-12) + xi);
        if intersect {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Find all cards enclosed by a `CircleSelect` loop (card center inside polygon, or >= 3 corners inside).
pub fn enclosed_cards(pts: &[[f64; 3]], cards: &BTreeMap<String, Card>) -> Vec<String> {
    if pts.len() < 3 {
        return Vec::new();
    }
    let loop_bb = bbox_of3(pts, 0.0);
    let mut hits = Vec::new();
    for card in cards.values() {
        if !box_intersects(loop_bb, card_box(card)) {
            continue;
        }
        let cx = card.x + card.w * 0.5;
        let cy = card.y + card.h * 0.5;
        if point_in_polygon(cx, cy, pts) {
            hits.push(card.id.clone());
            continue;
        }
        let corners = [
            (card.x, card.y),
            (card.x + card.w, card.y),
            (card.x + card.w, card.y + card.h),
            (card.x, card.y + card.h),
        ];
        let inside_corners = corners
            .iter()
            .filter(|&&(x, y)| point_in_polygon(x, y, pts))
            .count();
        if inside_corners >= 3 {
            hits.push(card.id.clone());
        }
    }
    hits
}

/// Find all strokes and cards touched by a `ScratchOut` zig-zag gesture.
pub fn scratch_targets(
    pts: &[[f64; 3]],
    board: &Board,
    card_transform_of: impl Fn(&str) -> Option<(f64, f64, f64, f64)>,
) -> ScratchTargets {
    let mut out = ScratchTargets::default();
    if pts.len() < 2 {
        return out;
    }
    let scratch_bb = bbox_of3(pts, 6.0);

    // 1. Check committed strokes intersected by any segment of the scratch-out gesture.
    for stroke in board.ink.values() {
        let tf = card_transform_of(&stroke.id);
        let hit = pts.windows(2).any(|w| {
            stroke_hits_segment(stroke, w[0][0], w[0][1], w[1][0], w[1][1], 8.0, tf)
        });
        if hit {
            out.strokes.push(stroke.id.clone());
        }
    }

    // 2. If no strokes were scratched out, check cards strongly overlapped by the scratch-out.
    if out.strokes.is_empty() {
        for card in board.cards.values() {
            let cb = card_box(card);
            if !box_intersects(scratch_bb, cb) {
                continue;
            }
            // Count how many scratch samples land inside the card box.
            let inside = pts
                .iter()
                .filter(|p| {
                    p[0] >= cb[0]
                        && p[0] <= cb[0] + cb[2]
                        && p[1] >= cb[1]
                        && p[1] <= cb[1] + cb[3]
                })
                .count();
            if inside * 2 >= pts.len() {
                out.cards.push(card.id.clone());
            }
        }
    }

    out
}

/// Apply a classified pencil gesture to `OpenBoardState` and Yjs.
///
/// Returns `true` if the gesture was consumed (e.g., circled >= 1 card or scratched out >= 1
/// stroke/card) so the caller should NOT commit the gesture stroke itself as permanent ink.
pub fn apply_gesture(
    s: &mut State,
    doc_id: &str,
    gesture: PencilGesture,
    pts: &[[f64; 3]],
    card_transform_of: impl Fn(&str) -> Option<(f64, f64, f64, f64)>,
    tx: &mut Tx,
) -> bool {
    match gesture {
        PencilGesture::CircleSelect => {
            let ids = match s.whiteboard.open.get(doc_id) {
                Some(ob) => enclosed_cards(pts, &ob.board.cards),
                None => return false,
            };
            if ids.is_empty() {
                return false;
            }
            if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                ob.selected_cards = ids.into_iter().collect();
                ob.selected_frames.clear();
                ob.selected_links.clear();
                ob.tool = WhiteboardTool::Select;
            }
            true
        }
        PencilGesture::ScratchOut => {
            let targets = match s.whiteboard.open.get(doc_id) {
                Some(ob) => scratch_targets(pts, &ob.board, card_transform_of),
                None => return false,
            };
            if targets.is_empty() {
                return false;
            }
            let strokes_to_del = targets.strokes.clone();
            let cards_to_del = targets.cards.clone();
            if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                for sid in &strokes_to_del {
                    ob.board.ink.remove(sid);
                }
                for cid in &cards_to_del {
                    ob.board.cards.remove(cid);
                    ob.selected_cards.remove(cid);
                }
                ob.yjs_revision = ob.yjs_revision.wrapping_add(1);
            }
            let _ = doc_sync::transact_local(
                s,
                doc_id,
                DocOrigin::Owner,
                |txn| {
                    use yrs::{Map as _, WriteTxn as _};
                    if !strokes_to_del.is_empty() {
                        let ink_map = txn.get_or_insert_map("ink");
                        for sid in &strokes_to_del {
                            let _ = ink_map.remove(txn, sid);
                        }
                    }
                    if !cards_to_del.is_empty() {
                        let cards_map = txn.get_or_insert_map("cards");
                        for cid in &cards_to_del {
                            let _ = cards_map.remove(txn, cid);
                        }
                    }
                },
                tx,
            );
            true
        }
        PencilGesture::StraightLine | PencilGesture::None => false,
    }
}

// ---------------------------------------------------------------------------
// Apple Pencil hardware double-tap / squeeze gesture router (`pencil-gestures.ts`)
// ---------------------------------------------------------------------------

/// Hardware Apple Pencil double-tap / squeeze action forwarded by the OS shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PencilHardwareAction {
    SwitchEraser,
    SwitchPrevious,
    ShowColorPalette,
    ShowInkAttributes,
    ShowContextualPalette,
    RunSystemShortcut,
    Ignore,
}

/// Previous tool remembered for `SwitchPrevious` (matching `pencil-gestures.ts::PreviousTool`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviousTool {
    pub tool: WhiteboardTool,
    pub erase: bool,
}

impl Default for PreviousTool {
    fn default() -> Self {
        Self {
            tool: WhiteboardTool::Pen,
            erase: false,
        }
    }
}

/// Output of `pencil_action` matching React's `{ patch, showTools }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PencilActionResult {
    pub next_tool: Option<WhiteboardTool>,
    pub show_tools: bool,
}

thread_local! {
    static PREVIOUS_TOOL_BY_DOC: RefCell<BTreeMap<String, PreviousTool>> =
        const { RefCell::new(BTreeMap::new()) };
}

/// Record a user tool switch so `PencilHardwareAction::SwitchPrevious` swaps back cleanly.
pub fn record_tool_change(doc_id: &str, prev_tool: WhiteboardTool, new_tool: WhiteboardTool) {
    if prev_tool == new_tool {
        return;
    }
    PREVIOUS_TOOL_BY_DOC.with(|map| {
        map.borrow_mut().insert(
            doc_id.to_owned(),
            PreviousTool {
                tool: prev_tool,
                erase: prev_tool == WhiteboardTool::Eraser,
            },
        );
    });
}

/// Pure Apple Pencil hardware action mapper (`pencil-gestures.ts::pencilAction`).
pub fn pencil_action(
    action: PencilHardwareAction,
    current_tool: WhiteboardTool,
    previous: PreviousTool,
) -> PencilActionResult {
    match action {
        PencilHardwareAction::SwitchEraser => {
            let next = if current_tool == WhiteboardTool::Eraser {
                if previous.tool == WhiteboardTool::Eraser {
                    WhiteboardTool::Pen
                } else {
                    previous.tool
                }
            } else {
                WhiteboardTool::Eraser
            };
            PencilActionResult {
                next_tool: Some(next),
                show_tools: false,
            }
        }
        PencilHardwareAction::SwitchPrevious => {
            let next = if previous.erase {
                WhiteboardTool::Eraser
            } else {
                previous.tool
            };
            PencilActionResult {
                next_tool: Some(next),
                show_tools: false,
            }
        }
        PencilHardwareAction::ShowColorPalette
        | PencilHardwareAction::ShowInkAttributes
        | PencilHardwareAction::ShowContextualPalette => PencilActionResult {
            next_tool: None,
            show_tools: true,
        },
        PencilHardwareAction::RunSystemShortcut | PencilHardwareAction::Ignore => {
            PencilActionResult {
                next_tool: None,
                show_tools: false,
            }
        }
    }
}

/// Apply an Apple Pencil hardware gesture directly to `OpenBoardState`.
/// Returns `true` if the tool picker palette should be surfaced.
pub fn handle_pencil_event(
    s: &mut State,
    doc_id: &str,
    action: PencilHardwareAction,
) -> bool {
    let Some(ob) = s.whiteboard.open.get_mut(doc_id) else {
        return false;
    };
    let current = ob.tool;
    let prev = PREVIOUS_TOOL_BY_DOC.with(|m| m.borrow().get(doc_id).copied().unwrap_or_default());
    let res = pencil_action(action, current, prev);
    if let Some(next) = res.next_tool
        && next != current
    {
        record_tool_change(doc_id, current, next);
        ob.tool = next;
    }
    res.show_tools
}
