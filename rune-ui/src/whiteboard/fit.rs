//! Fit-to-view, fit-selection, zoom targets, animated viewport lerps, and auto-fit card sizing.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/fit.ts` and viewport fitting helpers
//! while preserving the frozen [`fit_board`] signature.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeSet;

use super::geom::{board_bounds, card_box, intersects, pad, selection_bounds, MAX_ZOOM, MIN_ZOOM};
use super::model::{Board, BoxRect, Card, Viewport, WbCardKind};

// ============================================================================
// Viewport fitting constants
// ============================================================================

/// Screen-space padding (px) around fitted content.
pub const FIT_PADDING_PX: f64 = 48.0;
/// Maximum zoom level used by automatic fit-all / fit-selection so small boards stay legible.
pub const FIT_MAX_ZOOM: f64 = 1.0;
/// Default duration (ms) for smooth animated viewport transitions.
pub const DEFAULT_VIEWPORT_ANIM_MS: f64 = 220.0;

// ============================================================================
// Frozen entry point
// ============================================================================

/// Compute a [`Viewport`] that frames every card, frame, and ink stroke on `board` inside a
/// `view_w × view_h` screen rectangle. Returns the default origin viewport when the board is empty.
pub fn fit_board(board: &Board, view_w: f64, view_h: f64) -> Viewport {
    let Some(bounds) = board_bounds(board) else {
        return Viewport::default();
    };
    fit_rect(bounds, view_w, view_h, FIT_PADDING_PX, FIT_MAX_ZOOM)
}

/// Fit an arbitrary world-space rectangle `rect` inside `view_w × view_h` with `pad_px` margin.
pub fn fit_rect(
    rect: BoxRect,
    view_w: f64,
    view_h: f64,
    pad_px: f64,
    max_zoom: f64,
) -> Viewport {
    if !view_w.is_finite() || !view_h.is_finite() || view_w <= 1.0 || view_h <= 1.0 {
        return Viewport::default();
    }
    let avail_w = (view_w - pad_px * 2.0).max(32.0);
    let avail_h = (view_h - pad_px * 2.0).max(32.0);
    let rw = rect[2].max(1.0);
    let rh = rect[3].max(1.0);

    let zoom = (avail_w / rw)
        .min(avail_h / rh)
        .clamp(MIN_ZOOM, max_zoom.clamp(MIN_ZOOM, MAX_ZOOM));

    let cx = rect[0] + rect[2] * 0.5;
    let cy = rect[1] + rect[3] * 0.5;
    // Matches `geom::world_to_screen`: `screen = world * zoom + pan`, so centering `(cx, cy)`
    // at `(view_w / 2, view_h / 2)` sets `pan = view_half - center * zoom`.
    let x = view_w * 0.5 - cx * zoom;
    let y = view_h * 0.5 - cy * zoom;

    Viewport { x, y, zoom }
}

/// Fit the currently selected cards and frames into `view_w × view_h`.
/// Returns `None` if nothing valid is selected.
pub fn fit_selection(
    board: &Board,
    selected_cards: &BTreeSet<String>,
    selected_frames: &BTreeSet<String>,
    view_w: f64,
    view_h: f64,
) -> Option<Viewport> {
    let bounds = selection_bounds(board, selected_cards, selected_frames)?;
    Some(fit_rect(bounds, view_w, view_h, FIT_PADDING_PX, FIT_MAX_ZOOM))
}

/// Fit a single card comfortably into `view_w × view_h` (e.g. from Outline click or `meta.focus`).
pub fn fit_card(card: &Card, view_w: f64, view_h: f64) -> Viewport {
    fit_rect(card_box(card), view_w, view_h, FIT_PADDING_PX * 1.5, 1.25)
}

/// Reset zoom to `100%` (`1.0`) while keeping the current viewport center anchored on screen.
pub fn zoom_to_100(current: Viewport, view_w: f64, view_h: f64) -> Viewport {
    let cur_z = current.zoom.max(1e-6);
    super::geom::zoom_at_point(
        current,
        1.0 / cur_z,
        view_w * 0.5,
        view_h * 0.5,
        MIN_ZOOM,
        MAX_ZOOM,
    )
}

/// Zoom around the viewport center by `factor` (e.g. `1.2` for zoom-in, `1.0 / 1.2` for zoom-out).
pub fn zoom_by_factor(current: Viewport, factor: f64, view_w: f64, view_h: f64) -> Viewport {
    super::geom::zoom_at_point(
        current,
        factor,
        view_w * 0.5,
        view_h * 0.5,
        MIN_ZOOM,
        MAX_ZOOM,
    )
}

// ============================================================================
// Animated viewport lerp targets
// ============================================================================

/// Smooth cubic ease-out animation from `from` to `to` over `duration_ms`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportAnimation {
    pub from: Viewport,
    pub to: Viewport,
    pub start_ms: f64,
    pub duration_ms: f64,
}

impl ViewportAnimation {
    pub fn new(from: Viewport, to: Viewport, start_ms: f64, duration_ms: f64) -> Self {
        Self {
            from,
            to,
            start_ms,
            duration_ms: duration_ms.max(1.0),
        }
    }

    /// Evaluate the animated viewport at `now_ms`. Returns `(viewport, finished)`.
    pub fn step(&self, now_ms: f64) -> (Viewport, bool) {
        let raw_t = ((now_ms - self.start_ms) / self.duration_ms).clamp(0.0, 1.0);
        if raw_t >= 1.0 {
            return (self.to, true);
        }
        let ease = 1.0 - (1.0 - raw_t).powi(3);
        (lerp_viewport(self.from, self.to, ease), false)
    }
}

/// Linearly interpolate two viewports at parameter `t ∈ [0, 1]`.
pub fn lerp_viewport(a: Viewport, b: Viewport, t: f64) -> Viewport {
    let t = t.clamp(0.0, 1.0);
    Viewport {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
        zoom: a.zoom + (b.zoom - a.zoom) * t,
    }
}

/// Returns `true` when two viewports are indistinguishable on screen.
pub fn viewports_close(a: Viewport, b: Viewport) -> bool {
    (a.x - b.x).abs() < 0.25 && (a.y - b.y).abs() < 0.25 && (a.zoom - b.zoom).abs() < 1e-4
}

// ============================================================================
// Content-driven card auto-fitting (`canvas/fit.ts`)
// ============================================================================

/// Minimum auto-fit card width (`canvas/fit.ts` `MIN_W`).
pub const FIT_MIN_W: f64 = 240.0;
/// Minimum auto-fit card height (`canvas/fit.ts` `MIN_H`).
pub const FIT_MIN_H: f64 = 160.0;
/// Maximum auto-fit card width (`canvas/fit.ts` `MAX_W`).
pub const FIT_MAX_W: f64 = 1600.0;
/// Maximum auto-fit card height (`canvas/fit.ts` `MAX_H`).
pub const FIT_MAX_H: f64 = 1200.0;
/// Clearance gap (world px) kept between an auto-fitted card and its neighbours (`canvas/fit.ts`).
pub const FIT_GAP: f64 = 24.0;

/// Result of fitting natural content dimensions into card bounds (`canvas/fit.ts`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FittedSize {
    pub w: f64,
    pub h: f64,
    /// `true` when the natural content exceeded `(FIT_MAX_W, FIT_MAX_H)` and had to be clamped.
    pub clipped: bool,
}

/// Whether `kind` auto-fits its frame to its measured content size (`canvas/fit.ts` `fitsContent`).
pub fn fits_content(kind: WbCardKind) -> bool {
    kind.fits_content()
}

/// Clamp natural content dimensions `(natural_w, natural_h)` into `[FIT_MIN, FIT_MAX]` while
/// preserving aspect ratio when shrinking down from oversized dimensions (`canvas/fit.ts` `fitSize`).
pub fn fit_size(natural_w: f64, natural_h: f64) -> FittedSize {
    let nw = if natural_w.is_finite() && natural_w > 0.0 {
        natural_w
    } else {
        FIT_MIN_W
    };
    let nh = if natural_h.is_finite() && natural_h > 0.0 {
        natural_h
    } else {
        FIT_MIN_H
    };

    let scale = (FIT_MAX_W / nw).min(FIT_MAX_H / nh).min(1.0);
    let clipped = scale < 1.0;
    let w = (nw * scale).round().clamp(FIT_MIN_W, FIT_MAX_W);
    let h = (nh * scale).round().clamp(FIT_MIN_H, FIT_MAX_H);
    FittedSize { w, h, clipped }
}

/// Find the closest non-overlapping top-left `(x, y)` for `preferred` against `others`, keeping
/// at least `gap` clearance (`canvas/fit.ts` `clearSpot`).
pub fn clear_spot(preferred: BoxRect, others: &[BoxRect], gap: f64) -> (f64, f64) {
    let overlaps_any = |x: f64, y: f64| -> bool {
        let candidate = pad([x, y, preferred[2], preferred[3]], gap * 0.5);
        others.iter().any(|&o| intersects(candidate, pad(o, gap * 0.5)))
    };

    if !overlaps_any(preferred[0], preferred[1]) {
        return (preferred[0], preferred[1]);
    }

    let step_x = (preferred[2] * 0.5).max(80.0) + gap;
    let step_y = (preferred[3] * 0.5).max(80.0) + gap;

    // Expanding ring search around `preferred`: right, down, left, up, and diagonals.
    for ring in 1_i32..=12 {
        let r = ring as f64;
        let mut best: Option<((f64, f64), f64)> = None;
        for dy in -ring..=ring {
            for dx in -ring..=ring {
                if dx.abs() != ring && dy.abs() != ring {
                    continue;
                }
                let cx = preferred[0] + dx as f64 * step_x;
                let cy = preferred[1] + dy as f64 * step_y;
                if !overlaps_any(cx, cy) {
                    let dist = (cx - preferred[0]).hypot(cy - preferred[1]);
                    if best.map_or(true, |(_, bd)| dist < bd) {
                        best = Some(((cx, cy), dist));
                    }
                }
            }
        }
        if let Some((pos, _)) = best {
            return pos;
        }
        let _ = r;
    }

    // Fallback: shift to the right of the rightmost obstacle.
    let max_right = others
        .iter()
        .map(|o| o[0] + o[2])
        .fold(preferred[0] + preferred[2], f64::max);
    (max_right + gap, preferred[1])
}

/// Compute the fitted rect for a card whose natural content measured `(natural_w, natural_h)`,
/// nudging position via [`clear_spot`] if growing would collide with sibling cards.
pub fn apply_fit_rect(
    card_rect: BoxRect,
    natural_w: f64,
    natural_h: f64,
    others: &[BoxRect],
) -> BoxRect {
    let sz = fit_size(natural_w, natural_h);
    let candidate = [card_rect[0], card_rect[1], sz.w, sz.h];
    let (x, y) = clear_spot(candidate, others, FIT_GAP);
    [x, y, sz.w, sz.h]
}
