//! Animation primitives, exact `@danfessler/trellis` physics constants (`motion.ts` + `style.css`),
//! and Rune `Spring` / `Curve` bridges.
//! Owned by lane `trellis-style-motion`.

use std::collections::HashMap;

use rune::{Anim, Curve, Spring};

use crate::model::{PanelNode, Rect};

/// Exact constants from `@danfessler/trellis` `src/runtime/motion.ts` & `dist/style.css`.
pub const SPRING_STIFFNESS: f64 = 210.0;
pub const SPRING_DAMPING: f64 = 29.0;
pub const SPRING_MAX_STEP: f64 = 0.032;
pub const SPRING_EPSILON: f64 = 1e-4;

pub const LAYOUT_MS: f64 = 460.0;
pub const PICKUP_MS: f64 = 280.0;
pub const APPEAR_MS: f64 = 220.0;
pub const DOCK_HIDE_MS: f64 = 300.0;
pub const DOCK_RESTORE_MS: f64 = 380.0;
pub const TAB_SORT_MS: f64 = 180.0;
pub const MENU_OPEN_MS: f64 = 120.0;
pub const DROP_SLOT_FADE_MS: f64 = 140.0;
pub const TAB_HOVER_MS: f64 = 120.0;
pub const DIVIDER_HOVER_MS: f64 = 120.0;
pub const DIVIDER_HOVER_DELAY_MS: f64 = 150.0;

/// Smooth spring camera rect matching `RectSpring` in `src/runtime/motion.ts:1890`.
#[derive(Clone, Debug)]
pub struct RectSpring {
    pub value: Rect,
    pub target: Rect,
    pub velocity: Rect,
}

impl Default for RectSpring {
    fn default() -> Self {
        Self::new(Rect::UNIT)
    }
}

impl RectSpring {
    pub fn new(initial: Rect) -> Self {
        Self { value: initial, target: initial, velocity: Rect::ZERO }
    }

    pub fn moving(&self) -> bool {
        todo!("trellis-style-motion: RectSpring::moving")
    }

    /// Advance spring by `dt` seconds (clamped to `SPRING_MAX_STEP`). Returns `true` while moving.
    pub fn step(&mut self, dt_secs: f64) -> bool {
        todo!("trellis-style-motion: RectSpring::step")
    }

    pub fn finish(&mut self) {
        self.value = self.target;
        self.velocity = Rect::ZERO;
    }

    pub fn jump(&mut self, rect: Rect) {
        self.target = rect;
        self.finish();
    }
}

/// 460 ms `easeOutQuint` rect tween matching `LayoutTween` in `src/runtime/motion.ts:1932`.
#[derive(Clone, Debug)]
pub struct LayoutTween {
    pub from: HashMap<String, Rect>,
    pub start_ms: f64,
    pub progress: f64,
}

impl Default for LayoutTween {
    fn default() -> Self {
        Self { from: HashMap::new(), start_ms: 0.0, progress: 1.0 }
    }
}

impl LayoutTween {
    pub fn begin(&mut self, from: HashMap<String, Rect>, now_ms: f64) {
        todo!("trellis-style-motion: LayoutTween::begin")
    }

    pub fn step(&mut self, now_ms: f64, duration_ms: f64) -> bool {
        todo!("trellis-style-motion: LayoutTween::step")
    }

    pub fn stop(&mut self) {
        self.progress = 1.0;
        self.from.clear();
    }

    pub fn active(&self) -> bool {
        self.progress < 1.0
    }

    pub fn apply(&self, id: &str, target: Rect) -> Rect {
        todo!("trellis-style-motion: LayoutTween::apply")
    }
}

#[derive(Clone, Debug)]
pub struct LeavingPanel {
    pub panel: PanelNode,
    pub from: Rect,
    pub to: Rect,
    pub start_ms: f64,
    pub duration_ms: f64,
}

#[derive(Clone, Debug)]
pub struct EnteringPanel {
    pub from: Rect,
    pub start_ms: f64,
}

pub fn ease_out_quint(t: f64) -> f64 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(5)
}

pub fn lerp_rect(a: Rect, b: Rect, t: f64) -> Rect {
    Rect {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
        w: a.w + (b.w - a.w) * t,
        h: a.h + (b.h - a.h) * t,
    }
}

/// 24-iteration binary-search cubic-Bezier evaluator matching `cubicBezier()` in `motion.ts:1959`.
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    todo!("trellis-style-motion: cubic_bezier")
}

/// `DOCK_EASE = cubic-bezier(0.2, 0.75, 0.2, 1.0)` used for panel hide (300 ms) & restore (380 ms).
pub fn dock_ease(t: f64) -> f64 {
    cubic_bezier(0.2, 0.75, 0.2, 1.0, t)
}

/// Rune `Spring` matching `stiffness: 210, damping: 29` (or instant when `reduced`).
pub fn to_rune_spring(reduced: bool) -> Anim {
    todo!("trellis-style-motion: to_rune_spring")
}

/// Rune `Anim` for `trellis-appear` (220 ms `cubic-bezier(0.22, 1, 0.36, 1)`).
pub fn to_rune_appear_anim(reduced: bool) -> Anim {
    todo!("trellis-style-motion: to_rune_appear_anim")
}

/// Rune `Anim` for inline tab-sort sibling slide (180 ms `cubic-bezier(0.2, 0.8, 0.2, 1)`).
pub fn to_rune_tab_sort_anim(reduced: bool) -> Anim {
    todo!("trellis-style-motion: to_rune_tab_sort_anim")
}

/// Rune `Anim` for context menu open (120 ms `cubic-bezier(0.22, 1, 0.36, 1)`).
pub fn to_rune_menu_anim(reduced: bool) -> Anim {
    todo!("trellis-style-motion: to_rune_menu_anim")
}

/// Rune `Anim` for drop-slot / source-slot opacity fade (140 ms).
pub fn to_rune_slot_fade_anim(reduced: bool) -> Anim {
    todo!("trellis-style-motion: to_rune_slot_fade_anim")
}

/// Rune `Curve` for hover color transitions (120 ms).
pub fn to_rune_hover_anim(reduced: bool) -> Anim {
    todo!("trellis-style-motion: to_rune_hover_anim")
}
