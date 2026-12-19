//! Animation primitives, exact `@danfessler/trellis` physics constants (`motion.ts` + `style.css`),
//! `MotionEngine`, and Rune `Spring` / `Curve` / `Anim` bridges.
//! Owned by lane `trellis-style-motion`.

use std::collections::HashMap;

use rune::{Anim, AnimExt, Curve, Cx, Easing, Spring};

use crate::model::{PanelNode, Rect};
use crate::style::MotionPref;

/// Exact constants from `@danfessler/trellis` `src/runtime/motion.ts` & `dist/style.css`.
pub const SPRING_STIFFNESS: f64 = 210.0;
pub const SPRING_DAMPING: f64 = 29.0;
pub const SPRING_MAX_STEP: f64 = 0.032;
pub const SPRING_EPSILON: f64 = 1e-4;

pub const LAYOUT_MS: f64 = 460.0;
pub const PICKUP_MS: f64 = 280.0;
pub const SETTLE_MS: f64 = 150.0;
pub const APPEAR_MS: f64 = 220.0;
pub const DOCK_HIDE_MS: f64 = 300.0;
pub const DOCK_RESTORE_MS: f64 = 380.0;
pub const TAB_SORT_MS: f64 = 180.0;
pub const MENU_OPEN_MS: f64 = 120.0;
pub const DROP_SLOT_FADE_MS: f64 = 140.0;
pub const TAB_HOVER_MS: f64 = 120.0;
pub const DIVIDER_HOVER_MS: f64 = 120.0;
pub const DIVIDER_HOVER_DELAY_MS: f64 = 150.0;

/// Control points for `DOCK_EASE = cubic-bezier(0.2, 0.75, 0.2, 1.0)` (`motion.ts:1977`).
pub const DOCK_EASE: (f64, f64, f64, f64) = (0.2, 0.75, 0.2, 1.0);
/// Control points for `--trellis-ease: cubic-bezier(0.22, 1, 0.36, 1)` (`style.css:34`).
pub const TRELLIS_EASE: (f64, f64, f64, f64) = (0.22, 1.0, 0.36, 1.0);
/// Control points for inline tab-sort slide (`style.css:352`).
pub const TAB_SORT_EASE: (f64, f64, f64, f64) = (0.2, 0.8, 0.2, 1.0);

const DEFAULT_DT_SECS: f64 = 0.016;
const SAME_RECT_EPSILON: f64 = 1e-9;

#[inline]
fn clamp_dt(dt_secs: f64) -> f64 {
    let dt = if !dt_secs.is_finite() || dt_secs <= 0.0 {
        DEFAULT_DT_SECS
    } else {
        dt_secs
    };
    dt.min(SPRING_MAX_STEP)
}

/// Exact port of `sameRect2()` in `src/runtime/motion.ts:1926`.
#[inline]
pub fn same_rect(a: Rect, b: Rect, epsilon: f64) -> bool {
    (a.x - b.x).abs() < epsilon
        && (a.y - b.y).abs() < epsilon
        && (a.w - b.w).abs() < epsilon
        && (a.h - b.h).abs() < epsilon
}

/// Exact port of `isZero()` in `src/runtime/motion.ts:1929`.
#[inline]
pub fn is_zero_rect(r: Rect) -> bool {
    same_rect(r, Rect::ZERO, SAME_RECT_EPSILON)
}

/// Smooth spring camera / panel rect matching `RectSpring` in `src/runtime/motion.ts:1890`.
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
        Self {
            value: initial,
            target: initial,
            velocity: Rect::ZERO,
        }
    }

    pub fn moving(&self) -> bool {
        !same_rect(self.value, self.target, SAME_RECT_EPSILON) || !is_zero_rect(self.velocity)
    }

    /// Advance spring by `dt_secs` seconds (clamped to `SPRING_MAX_STEP`).
    /// Returns `true` while still moving, `false` once settled within `SPRING_EPSILON`.
    pub fn step(&mut self, dt_secs: f64) -> bool {
        let dt = clamp_dt(dt_secs);

        let step_axis = |val: &mut f64, vel: &mut f64, tgt: f64| -> f64 {
            *vel += ((tgt - *val) * SPRING_STIFFNESS - *vel * SPRING_DAMPING) * dt;
            *val += *vel * dt;
            (tgt - *val).abs() + vel.abs() * 0.1
        };

        let error = step_axis(&mut self.value.x, &mut self.velocity.x, self.target.x)
            + step_axis(&mut self.value.y, &mut self.velocity.y, self.target.y)
            + step_axis(&mut self.value.w, &mut self.velocity.w, self.target.w)
            + step_axis(&mut self.value.h, &mut self.velocity.h, self.target.h);

        if !error.is_finite() || error <= SPRING_EPSILON {
            self.finish();
            return false;
        }
        true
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
        Self {
            from: HashMap::new(),
            start_ms: 0.0,
            progress: 1.0,
        }
    }
}

impl LayoutTween {
    pub fn begin(&mut self, from: HashMap<String, Rect>, now_ms: f64) {
        let empty = from.is_empty();
        self.from = from;
        self.start_ms = now_ms;
        self.progress = if empty { 1.0 } else { 0.0 };
    }

    pub fn step(&mut self, now_ms: f64, duration_ms: f64) -> bool {
        if !self.active() {
            return false;
        }
        let elapsed = if duration_ms > 0.0 {
            (now_ms - self.start_ms) / duration_ms
        } else {
            1.0
        };
        self.progress = ease_out_quint(elapsed);
        if !elapsed.is_finite() || elapsed >= 1.0 || self.progress >= 1.0 {
            self.stop();
        }
        self.progress < 1.0
    }

    pub fn stop(&mut self) {
        self.progress = 1.0;
        self.from.clear();
    }

    pub fn active(&self) -> bool {
        self.progress < 1.0
    }

    pub fn apply(&self, id: &str, target: Rect) -> Rect {
        if self.progress < 1.0 {
            if let Some(&from) = self.from.get(id) {
                return lerp_rect(from, target, self.progress);
            }
        }
        target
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

impl LeavingPanel {
    /// Clamped linear progress `[0.0, 1.0]` at `now_ms`.
    #[inline]
    pub fn progress(&self, now_ms: f64) -> f64 {
        if self.duration_ms <= 0.0 {
            1.0
        } else {
            ((now_ms - self.start_ms) / self.duration_ms).clamp(0.0, 1.0)
        }
    }

    /// Sample `(rect, opacity)` at `now_ms` using `DOCK_EASE` (`workspace.ts:3896-3899`).
    #[inline]
    pub fn sample(&self, now_ms: f64) -> (Rect, f64) {
        let e = dock_ease(self.progress(now_ms));
        (lerp_rect(self.from, self.to, e), 1.0 - 0.9 * e)
    }

    #[inline]
    pub fn is_done(&self, now_ms: f64) -> bool {
        self.duration_ms <= 0.0 || now_ms - self.start_ms >= self.duration_ms
    }
}

#[derive(Clone, Debug)]
pub struct EnteringPanel {
    pub from: Rect,
    pub start_ms: f64,
}

impl EnteringPanel {
    /// Clamped linear progress `[0.0, 1.0]` at `now_ms` over `DOCK_RESTORE_MS` (380 ms).
    #[inline]
    pub fn progress(&self, now_ms: f64) -> f64 {
        ((now_ms - self.start_ms) / DOCK_RESTORE_MS).clamp(0.0, 1.0)
    }

    /// Sample `(rect, opacity)` at `now_ms` using `DOCK_EASE` (`workspace.ts:3900-3907`).
    #[inline]
    pub fn sample(&self, target: Rect, now_ms: f64) -> (Rect, f64) {
        let e = dock_ease(self.progress(now_ms));
        (lerp_rect(self.from, target, e), 0.1 + 0.9 * e)
    }

    #[inline]
    pub fn is_done(&self, now_ms: f64) -> bool {
        now_ms - self.start_ms >= DOCK_RESTORE_MS
    }
}

/// Newly inserted panel/tab entrance (`trellis-appear`: 220 ms `cubic-bezier(0.22, 1, 0.36, 1)`,
/// opacity `0 -> 1`, scale `0.97 -> 1`, `style.css:230-238`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppearingPanel {
    pub start_ms: f64,
}

impl AppearingPanel {
    #[inline]
    pub fn progress(&self, now_ms: f64) -> f64 {
        ((now_ms - self.start_ms) / APPEAR_MS).clamp(0.0, 1.0)
    }

    /// Sample `(opacity, scale)` at `now_ms`.
    #[inline]
    pub fn sample(&self, now_ms: f64) -> (f64, f64) {
        let e = trellis_ease(self.progress(now_ms));
        (e, 0.97 + 0.03 * e)
    }

    #[inline]
    pub fn is_done(&self, now_ms: f64) -> bool {
        now_ms - self.start_ms >= APPEAR_MS
    }
}

/// Default hide-target rect when no explicit dock target is supplied (`towardRect` in `workspace.ts:4437`).
#[inline]
pub fn default_hide_target(from: Rect) -> Rect {
    Rect {
        x: from.x + from.w * 0.25,
        y: from.y + from.h,
        w: from.w * 0.5,
        h: from.h * 0.1,
    }
}

/// Unified workspace motion coordinator tracking per-panel animated rects, camera spring,
/// structural `LayoutTween`, hide/restore dock transitions, and `trellis-appear` entrances.
///
/// Snaps immediately whenever `MotionPref::Reduced`, `cx.system_reduced_motion()`, or
/// `rune::is_headless()` is active. `step(dt)` / `tick(now_ms)` return `false` once all
/// springs and tweens settle within `SPRING_EPSILON` so idle workspaces request zero redraw frames.
#[derive(Clone, Debug)]
pub struct MotionEngine {
    pub camera: RectSpring,
    pub panel_springs: HashMap<String, RectSpring>,
    pub tween: LayoutTween,
    pub leaving: HashMap<String, LeavingPanel>,
    pub entering: HashMap<String, EnteringPanel>,
    pub appearing: HashMap<String, AppearingPanel>,
    pub pref: MotionPref,
    pub system_reduced: bool,
    pub clock_ms: f64,
    last_tick_ms: Option<f64>,
}

impl Default for MotionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MotionEngine {
    pub fn new() -> Self {
        Self {
            camera: RectSpring::new(Rect::UNIT),
            panel_springs: HashMap::new(),
            tween: LayoutTween::default(),
            leaving: HashMap::new(),
            entering: HashMap::new(),
            appearing: HashMap::new(),
            pref: MotionPref::System,
            system_reduced: false,
            clock_ms: 0.0,
            last_tick_ms: None,
        }
    }

    /// True when motion must snap immediately (`MotionPref::Reduced`, system reduced motion,
    /// or headless capture).
    #[inline]
    pub fn is_reduced(&self) -> bool {
        self.pref.should_snap(self.system_reduced)
    }

    /// Update motion preference and OS reduced-motion state; snaps active animations immediately
    /// if reduced motion becomes active.
    pub fn set_motion_pref(&mut self, pref: MotionPref, system_reduced: bool) {
        self.pref = pref;
        self.system_reduced = system_reduced;
        if self.is_reduced() {
            self.snap_all();
        }
    }

    /// Synchronize motion preference with a Rune [`Cx`] (`cx.system_reduced_motion()`).
    pub fn sync_from_cx<S: 'static>(&mut self, pref: MotionPref, cx: &Cx<S>) {
        self.set_motion_pref(pref, cx.system_reduced_motion());
    }

    /// Set camera spring target (snapping immediately when reduced).
    pub fn set_camera_target(&mut self, target: Rect) {
        self.camera.target = target;
        if self.is_reduced() {
            self.camera.finish();
        }
    }

    /// Update a panel's target rect; newly tracked panels or reduced-motion sessions snap directly.
    pub fn set_panel_target(&mut self, panel_id: impl Into<String>, target: Rect) {
        let id = panel_id.into();
        if self.is_reduced() {
            self.panel_springs
                .entry(id)
                .and_modify(|s| s.jump(target))
                .or_insert_with(|| RectSpring::new(target));
            return;
        }
        match self.panel_springs.get_mut(&id) {
            Some(spring) => spring.target = target,
            None => {
                self.panel_springs.insert(id, RectSpring::new(target));
            }
        }
    }

    /// Snap a panel spring directly to `rect` without animating.
    pub fn jump_panel(&mut self, panel_id: impl Into<String>, rect: Rect) {
        let id = panel_id.into();
        self.panel_springs
            .entry(id)
            .and_modify(|s| s.jump(rect))
            .or_insert_with(|| RectSpring::new(rect));
    }

    /// Forget all motion state for a closed/removed panel.
    pub fn remove_panel(&mut self, panel_id: &str) {
        self.panel_springs.remove(panel_id);
        self.leaving.remove(panel_id);
        self.entering.remove(panel_id);
        self.appearing.remove(panel_id);
    }

    /// Begin a 460 ms `easeOutQuint` structural layout transition (or snap when reduced).
    pub fn begin_layout_tween(&mut self, from: HashMap<String, Rect>, now_ms: f64) {
        if now_ms.is_finite() {
            self.clock_ms = now_ms;
        }
        if self.is_reduced() {
            self.tween.stop();
        } else {
            self.tween.begin(from, self.clock_ms);
        }
    }

    /// Start a 220 ms `trellis-appear` fade/scale entrance for a newly inserted panel.
    pub fn begin_appear(&mut self, panel_id: impl Into<String>, now_ms: f64) {
        if now_ms.is_finite() {
            self.clock_ms = now_ms;
        }
        if !self.is_reduced() {
            self.appearing
                .insert(panel_id.into(), AppearingPanel { start_ms: self.clock_ms });
        }
    }

    /// Start a 300 ms `DOCK_EASE` hide animation for `panel`.
    pub fn begin_hide(
        &mut self,
        panel: PanelNode,
        from: Rect,
        to: Option<Rect>,
        now_ms: f64,
    ) {
        if now_ms.is_finite() {
            self.clock_ms = now_ms;
        }
        if self.is_reduced() {
            return;
        }
        let id = panel.id.clone();
        self.leaving.insert(
            id,
            LeavingPanel {
                panel,
                from,
                to: to.unwrap_or_else(|| default_hide_target(from)),
                start_ms: self.clock_ms,
                duration_ms: DOCK_HIDE_MS,
            },
        );
    }

    /// Start a 380 ms `DOCK_EASE` restore animation for `panel_id`.
    pub fn begin_restore(&mut self, panel_id: impl Into<String>, from: Rect, now_ms: f64) {
        if now_ms.is_finite() {
            self.clock_ms = now_ms;
        }
        let id = panel_id.into();
        self.leaving.remove(&id);
        if !self.is_reduced() {
            self.entering
                .insert(id, EnteringPanel { from, start_ms: self.clock_ms });
        }
    }

    /// Resolve the current animated screen rect for `panel_id`.
    pub fn panel_rect(&self, panel_id: &str, target: Rect) -> Rect {
        if let Some(leaving) = self.leaving.get(panel_id) {
            return leaving.sample(self.clock_ms).0;
        }
        if let Some(entering) = self.entering.get(panel_id) {
            return entering.sample(target, self.clock_ms).0;
        }
        if self.tween.active() {
            return self.tween.apply(panel_id, target);
        }
        if let Some(spring) = self.panel_springs.get(panel_id) {
            if spring.moving() {
                return spring.value;
            }
        }
        target
    }

    /// Resolve current `(opacity, scale)` for `panel_id` from hide, restore, or appear transitions.
    pub fn panel_opacity_scale(&self, panel_id: &str) -> (f64, f64) {
        if let Some(leaving) = self.leaving.get(panel_id) {
            return (leaving.sample(self.clock_ms).1, 1.0);
        }
        if let Some(entering) = self.entering.get(panel_id) {
            let e = dock_ease(entering.progress(self.clock_ms));
            return (0.1 + 0.9 * e, 1.0);
        }
        if let Some(appearing) = self.appearing.get(panel_id) {
            return appearing.sample(self.clock_ms);
        }
        (1.0, 1.0)
    }

    /// Snap all active springs, tweens, and dock/appear transitions immediately to rest.
    pub fn snap_all(&mut self) {
        self.camera.finish();
        for spring in self.panel_springs.values_mut() {
            spring.finish();
        }
        self.tween.stop();
        self.leaving.clear();
        self.entering.clear();
        self.appearing.clear();
        self.last_tick_ms = None;
    }

    /// Whether any spring, tween, or dock/appear transition is currently in flight.
    pub fn is_active(&self) -> bool {
        self.camera.moving()
            || self.tween.active()
            || self.panel_springs.values().any(RectSpring::moving)
            || !self.leaving.is_empty()
            || !self.entering.is_empty()
            || !self.appearing.is_empty()
    }

    /// Advance all active animations by `dt_secs` seconds (for `poll(dt)` loops).
    /// Returns `true` ONLY while motion remains active; returns `false` once everything
    /// settles within `SPRING_EPSILON` so idle workspaces request zero redraw frames.
    pub fn step(&mut self, dt_secs: f64) -> bool {
        if self.is_reduced() {
            if self.is_active() {
                self.snap_all();
            }
            return false;
        }
        if !self.is_active() {
            return false;
        }
        let dt = clamp_dt(dt_secs);
        self.clock_ms += dt * 1000.0;
        self.advance_at(dt, self.clock_ms)
    }

    /// Advance all active animations to timestamp `now_ms` (matching `workspace.ts:3673`).
    /// Returns `true` ONLY while motion remains active.
    pub fn tick(&mut self, now_ms: f64) -> bool {
        if self.is_reduced() {
            if self.is_active() {
                self.snap_all();
            }
            self.last_tick_ms = None;
            return false;
        }
        if !self.is_active() {
            self.last_tick_ms = None;
            return false;
        }
        let dt_raw = match self.last_tick_ms {
            Some(prev) if now_ms > prev => (now_ms - prev) / 1000.0,
            _ => DEFAULT_DT_SECS,
        };
        let dt = clamp_dt(dt_raw);
        self.last_tick_ms = Some(now_ms);
        self.clock_ms = now_ms;
        let still_moving = self.advance_at(dt, now_ms);
        if !still_moving {
            self.last_tick_ms = None;
        }
        still_moving
    }

    fn advance_at(&mut self, dt: f64, now_ms: f64) -> bool {
        let mut moving = false;

        if self.camera.moving() {
            moving |= self.camera.step(dt);
        }

        for spring in self.panel_springs.values_mut() {
            if spring.moving() {
                moving |= spring.step(dt);
            }
        }

        if self.tween.active() {
            moving |= self.tween.step(now_ms, LAYOUT_MS);
        }

        self.leaving.retain(|_, l| !l.is_done(now_ms));
        if !self.leaving.is_empty() {
            moving = true;
        }

        self.entering.retain(|_, e| !e.is_done(now_ms));
        if !self.entering.is_empty() {
            moving = true;
        }

        self.appearing.retain(|_, a| !a.is_done(now_ms));
        if !self.appearing.is_empty() {
            moving = true;
        }

        moving
    }
}

pub fn ease_out_quint(t: f64) -> f64 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(5)
}

/// `easeOutCubic(t) = 1 - (1 - t)^3` used for drag pickup compacting (`280 ms`).
pub fn ease_out_cubic(t: f64) -> f64 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
}

pub fn lerp_rect(a: Rect, b: Rect, t: f64) -> Rect {
    Rect {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
        w: a.w + (b.w - a.w) * t,
        h: a.h + (b.h - a.h) * t,
    }
}

#[inline]
fn bezier_sample(a: f64, b: f64, t: f64) -> f64 {
    ((1.0 - 3.0 * b + 3.0 * a) * t + (3.0 * b - 6.0 * a)) * t * t + 3.0 * a * t
}

/// 24-iteration binary-search cubic-Bezier evaluator matching `cubicBezier()` in `motion.ts:1959`.
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    if x.is_nan() || x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut t = x;
    for _ in 0..24 {
        let v = bezier_sample(x1, x2, t);
        if (v - x).abs() < 1e-5 {
            break;
        }
        if v < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) * 0.5;
    }
    bezier_sample(y1, y2, t)
}

/// `DOCK_EASE = cubic-bezier(0.2, 0.75, 0.2, 1.0)` used for panel hide (300 ms) & restore (380 ms).
pub fn dock_ease(t: f64) -> f64 {
    cubic_bezier(DOCK_EASE.0, DOCK_EASE.1, DOCK_EASE.2, DOCK_EASE.3, t)
}

/// `--trellis-ease: cubic-bezier(0.22, 1, 0.36, 1)` used for panel appear (220 ms) & menu open (120 ms).
pub fn trellis_ease(t: f64) -> f64 {
    cubic_bezier(TRELLIS_EASE.0, TRELLIS_EASE.1, TRELLIS_EASE.2, TRELLIS_EASE.3, t)
}

/// Rune `Spring` matching `stiffness: 210, damping: 29` (or instant when `reduced` or headless).
pub fn to_rune_spring(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::Spring(Spring::from_stiffness_damping(
        SPRING_STIFFNESS as f32,
        SPRING_DAMPING as f32,
        1.0,
    )))
}

/// Rune `Anim` for `trellis-appear` (220 ms `cubic-bezier(0.22, 1, 0.36, 1)`).
pub fn to_rune_appear_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (APPEAR_MS / 1000.0) as f32,
        Easing::cubic(
            TRELLIS_EASE.0 as f32,
            TRELLIS_EASE.1 as f32,
            TRELLIS_EASE.2 as f32,
            TRELLIS_EASE.3 as f32,
        ),
    ))
}

/// Rune `Anim` for inline tab-sort sibling slide (180 ms `cubic-bezier(0.2, 0.8, 0.2, 1)`).
pub fn to_rune_tab_sort_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (TAB_SORT_MS / 1000.0) as f32,
        Easing::cubic(
            TAB_SORT_EASE.0 as f32,
            TAB_SORT_EASE.1 as f32,
            TAB_SORT_EASE.2 as f32,
            TAB_SORT_EASE.3 as f32,
        ),
    ))
}

/// Rune `Anim` for context menu open (120 ms `cubic-bezier(0.22, 1, 0.36, 1)`).
pub fn to_rune_menu_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (MENU_OPEN_MS / 1000.0) as f32,
        Easing::cubic(
            TRELLIS_EASE.0 as f32,
            TRELLIS_EASE.1 as f32,
            TRELLIS_EASE.2 as f32,
            TRELLIS_EASE.3 as f32,
        ),
    ))
}

/// Rune `Anim` for drop-slot / source-slot opacity fade (140 ms `ease-out`).
pub fn to_rune_slot_fade_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (DROP_SLOT_FADE_MS / 1000.0) as f32,
        Easing::EASE_OUT,
    ))
}

/// Rune `Anim` for hover color / close-button opacity transitions (120 ms `ease`).
pub fn to_rune_hover_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (TAB_HOVER_MS / 1000.0) as f32,
        Easing::EASE,
    ))
}

/// Rune `Anim` for split-divider hover bar (`120 ms`, with `150 ms` hover delay when `!active`,
/// `0 ms` delay when `active` / focused, matching `style.css:632-654`).
pub fn to_rune_divider_hover_anim(reduced: bool, active: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    let anim = Anim::new(Curve::tween(
        (DIVIDER_HOVER_MS / 1000.0) as f32,
        Easing::EASE,
    ));
    if active {
        anim
    } else {
        anim.delay((DIVIDER_HOVER_DELAY_MS / 1000.0) as f32)
    }
}

/// Rune `Anim` for panel hide-to-dock (`300 ms`, `DOCK_EASE`).
pub fn to_rune_dock_hide_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (DOCK_HIDE_MS / 1000.0) as f32,
        Easing::cubic(
            DOCK_EASE.0 as f32,
            DOCK_EASE.1 as f32,
            DOCK_EASE.2 as f32,
            DOCK_EASE.3 as f32,
        ),
    ))
}

/// Rune `Anim` for panel restore-from-dock (`380 ms`, `DOCK_EASE`).
pub fn to_rune_dock_restore_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (DOCK_RESTORE_MS / 1000.0) as f32,
        Easing::cubic(
            DOCK_EASE.0 as f32,
            DOCK_EASE.1 as f32,
            DOCK_EASE.2 as f32,
            DOCK_EASE.3 as f32,
        ),
    ))
}

/// Rune `Anim` for drag ghost pickup shrink (`280 ms`, `ease-out`).
pub fn to_rune_pickup_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (PICKUP_MS / 1000.0) as f32,
        Easing::EASE_OUT,
    ))
}

/// Rune `Anim` for drag drop settle (`150 ms`, `ease-out`).
pub fn to_rune_settle_anim(reduced: bool) -> Anim {
    if reduced || rune::is_headless() {
        return Anim::INSTANT;
    }
    Anim::new(Curve::tween(
        (SETTLE_MS / 1000.0) as f32,
        Easing::EASE_OUT,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_spring_converges_and_idles() {
        let mut s = RectSpring::new(Rect::UNIT);
        assert!(!s.moving());
        assert!(!s.step(0.016));

        s.target = Rect { x: 0.25, y: 0.1, w: 0.5, h: 0.8 };
        assert!(s.moving());

        let mut steps = 0;
        while s.step(0.016) {
            steps += 1;
            assert!(steps < 500, "spring failed to settle within 500 frames");
        }
        assert!(!s.moving());
        assert_eq!(s.value, s.target);
        assert_eq!(s.velocity, Rect::ZERO);
        // Subsequent steps stay idle.
        assert!(!s.step(0.016));
    }

    #[test]
    fn rect_spring_clamps_large_dt() {
        let mut s = RectSpring::new(Rect::ZERO);
        s.target = Rect::UNIT;
        // Even with a huge frame hitch (5 s), dt clamps to SPRING_MAX_STEP (0.032 s) and remains finite.
        let moving = s.step(5.0);
        assert!(moving);
        assert!(s.value.w.is_finite());
        assert!(s.value.w > 0.0 && s.value.w < 1.0);
    }

    #[test]
    fn layout_tween_eases_out_quint_and_stops() {
        let mut tw = LayoutTween::default();
        assert!(!tw.active());
        assert!(!tw.step(100.0, LAYOUT_MS));

        let mut from = HashMap::new();
        from.insert("p1".to_string(), Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 });
        tw.begin(from, 1000.0);
        assert!(tw.active());

        let target = Rect { x: 200.0, y: 0.0, w: 100.0, h: 100.0 };
        assert!(tw.step(1230.0, LAYOUT_MS)); // midpoint t = 0.5 -> easeOutQuint = 1 - 0.5^5 = 0.96875
        let mid = tw.apply("p1", target);
        assert!((mid.x - 200.0 * 0.96875).abs() < 1e-6);

        assert!(!tw.step(1460.0, LAYOUT_MS));
        assert!(!tw.active());
        assert_eq!(tw.apply("p1", target), target);
    }

    #[test]
    fn cubic_bezier_boundaries_and_monotonicity() {
        assert_eq!(dock_ease(-0.5), 0.0);
        assert_eq!(dock_ease(0.0), 0.0);
        assert_eq!(dock_ease(1.0), 1.0);
        assert_eq!(dock_ease(1.5), 1.0);
        assert_eq!(dock_ease(f64::NAN), 0.0);

        let mut prev = 0.0;
        for i in 1..=100 {
            let t = i as f64 / 100.0;
            let v = dock_ease(t);
            assert!(v >= prev && v <= 1.0 + 1e-9, "non-monotonic at t={t}: {v} < {prev}");
            prev = v;
        }
        // DOCK_EASE (0.2, 0.75, 0.2, 1.0) eases out fast: at t=0.5 it is well above 0.5.
        assert!(dock_ease(0.5) > 0.75);
    }

    #[test]
    fn motion_engine_settles_to_zero_frames_and_respects_reduced_motion() {
        let mut eng = MotionEngine::new();
        eng.set_motion_pref(MotionPref::Full, false);
        assert!(!eng.step(0.016));

        eng.set_panel_target("p1", Rect { x: 0.0, y: 0.0, w: 400.0, h: 300.0 });
        assert!(!eng.step(0.016)); // initial insertion snaps

        eng.set_panel_target("p1", Rect { x: 100.0, y: 50.0, w: 600.0, h: 400.0 });
        assert!(eng.is_active());

        let mut frames = 0;
        while eng.step(0.016) {
            frames += 1;
            assert!(frames < 500);
        }
        assert!(!eng.is_active());
        assert!(!eng.step(0.016));

        // Switching to reduced motion snaps immediately with zero frames.
        eng.set_panel_target("p1", Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 });
        eng.set_motion_pref(MotionPref::Reduced, false);
        assert!(!eng.is_active());
        assert!(!eng.step(0.016));
        assert_eq!(
            eng.panel_rect("p1", Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 }),
            Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 }
        );
    }

    #[test]
    fn rune_anim_bridges_instant_when_reduced() {
        assert!(to_rune_spring(true).is_instant());
        assert!(to_rune_appear_anim(true).is_instant());
        assert!(to_rune_tab_sort_anim(true).is_instant());
        assert!(to_rune_menu_anim(true).is_instant());
        assert!(to_rune_slot_fade_anim(true).is_instant());
        assert!(to_rune_hover_anim(true).is_instant());
        assert!(to_rune_divider_hover_anim(true, false).is_instant());
        assert!(to_rune_dock_hide_anim(true).is_instant());
        assert!(to_rune_dock_restore_anim(true).is_instant());
    }
}
