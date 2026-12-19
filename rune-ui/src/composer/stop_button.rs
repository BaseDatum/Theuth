//! Port of:
//! - `crates/desktop/ui/src/lib/stop-gesture.ts` (Esc hold / triple-tap state machine)
//! - `crates/desktop/ui/src/lib/hold.ts` (shared hold-and-slide reducer for Stop & Mic)
//! - `crates/desktop/ui/src/components/chat/StopButton.tsx`
//! - `crates/desktop/ui/src/components/chat/StopHoldMenu.tsx`

use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Duration;

use rune::{
    Align, Cursor, Cx, Drag, El, LineCap, Path, Phase, Shape, Side, TextStyle, Tx, canvas, col, el,
    row, text,
};

use crate::app::State;
use crate::composer::composer_icons::icon_box_px;
use crate::composer::send::{cancel_session, stop_and_hold_queue};
use crate::icons;
use crate::theme::tok;
use crate::wire::types::{CancelReason, CancelScope};

// ---------------------------------------------------------------------------
// lib/stop-gesture.ts — Esc hold (700 ms) + triple-tap (3 taps in 1000 ms)
// ---------------------------------------------------------------------------

/// A held Esc stops the whole agent tree after 700 ms (`HOLD_MS = 700`).
pub const ESC_HOLD_SECS: f64 = 0.700;
/// Three Esc taps inside 1000 ms stop the whole agent tree (`TAP_WINDOW_MS = 1000`).
pub const ESC_TAP_WINDOW_SECS: f64 = 1.000;
/// Number of taps inside `ESC_TAP_WINDOW_SECS` that triggers a tree stop.
pub const ESC_TAPS: usize = 3;
/// Tick interval while Esc is held down (50 ms, matching `Composer.tsx` line 1721).
pub const ESC_TICK_MS: u64 = 50;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopGestureState {
    /// Timestamps (seconds on `Tx::clock`) of recent non-repeat Esc keydowns.
    pub taps: Vec<f64>,
    /// Clock timestamp when the current Esc press began; `None` between presses.
    pub down: Option<f64>,
    /// True once this press already stopped the tree (no second tree stop until keyup).
    pub fired: bool,
    /// Current progress ring fraction `0.0..=1.0`.
    pub ring: f32,
}

#[derive(Clone, Copy, Debug)]
pub enum StopAct {
    Down { t: f64, repeat: bool },
    Tick { t: f64 },
    Up { t: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopVerb {
    Root,
    Tree,
}

impl StopGestureState {
    pub fn reset(&mut self) {
        self.taps.clear();
        self.down = None;
        self.fired = false;
        self.ring = 0.0;
    }

    pub fn is_held(&self) -> bool {
        self.down.is_some()
    }

    /// Pure step matching `lib/stop-gesture.ts` `step()`.
    pub fn step(&mut self, act: StopAct) -> Option<StopVerb> {
        let (verb, now) = match act {
            StopAct::Down { t, repeat } => {
                if repeat {
                    let v = self.step_tick(t);
                    (v, t)
                } else {
                    self.taps.retain(|&prev| t - prev < ESC_TAP_WINDOW_SECS);
                    self.taps.push(t);
                    if self.taps.len() >= ESC_TAPS {
                        self.taps.clear();
                        self.down = Some(t);
                        self.fired = true;
                        (Some(StopVerb::Tree), t)
                    } else {
                        self.down = Some(t);
                        self.fired = false;
                        (Some(StopVerb::Root), t)
                    }
                }
            }
            StopAct::Tick { t } => (self.step_tick(t), t),
            StopAct::Up { t } => {
                self.down = None;
                self.fired = false;
                (None, t)
            }
        };
        self.ring = self.progress_at(now);
        verb
    }

    fn step_tick(&mut self, t: f64) -> Option<StopVerb> {
        if let Some(down) = self.down
            && !self.fired
            && t - down >= ESC_HOLD_SECS
        {
            self.fired = true;
            return Some(StopVerb::Tree);
        }
        None
    }

    /// Progress 0.0..=1.0 for the circular ring around the Stop button.
    pub fn progress_at(&self, t: f64) -> f32 {
        match self.down {
            Some(down) if !self.fired => ((t - down) / ESC_HOLD_SECS).clamp(0.0, 1.0) as f32,
            _ => 0.0,
        }
    }
}

// ---------------------------------------------------------------------------
// lib/hold.ts — press-and-hold + slide-up/slide-left reducer (Stop & Mic)
// ---------------------------------------------------------------------------

/// Press -> held duration (200 ms).
pub const HOLD_MS: u64 = 200;
/// Upward travel that locks / arms (72 px).
pub const LOCK_PX: f32 = 72.0;
/// Leftward travel that cancels (96 px).
pub const CANCEL_PX: f32 = 96.0;
/// Travel before committing to X or Y axis (12 px).
pub const AXIS_PX: f32 = 12.0;
/// Maximum drift before release still counted as a tap (10 px).
pub const TAP_SLOP: f32 = 10.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HoldAxis {
    #[default]
    None,
    X,
    Y,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum HoldPhase {
    #[default]
    Idle,
    Pressed {
        x: f32,
        y: f32,
    },
    /// `dx < 0` = moved left (towards cancel); `dy > 0` = moved up (towards lock/arm).
    Held {
        x: f32,
        y: f32,
        axis: HoldAxis,
        dx: f32,
        dy: f32,
    },
    Locked,
}

#[derive(Clone, Copy, Debug)]
pub enum HoldAct {
    Down { x: f32, y: f32 },
    Move { x: f32, y: f32 },
    Up { x: f32, y: f32 },
    Timer,
    Interrupt,
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldVerb {
    Tap,
    Record,
    Lock,
    Send,
    Cancel,
}

pub fn step_hold(phase: HoldPhase, act: HoldAct) -> (HoldPhase, Option<HoldVerb>) {
    if matches!(act, HoldAct::Reset) {
        return (HoldPhase::Idle, None);
    }
    match phase {
        HoldPhase::Idle => match act {
            HoldAct::Down { x, y } => (HoldPhase::Pressed { x, y }, None),
            _ => (phase, None),
        },
        HoldPhase::Pressed { x, y } => match act {
            HoldAct::Timer => (
                HoldPhase::Held {
                    x,
                    y,
                    axis: HoldAxis::None,
                    dx: 0.0,
                    dy: 0.0,
                },
                Some(HoldVerb::Record),
            ),
            HoldAct::Up { x: ux, y: uy } => {
                let dist = (ux - x).hypot(uy - y);
                let verb = (dist <= TAP_SLOP).then_some(HoldVerb::Tap);
                (HoldPhase::Idle, verb)
            }
            HoldAct::Interrupt => (HoldPhase::Idle, None),
            _ => (phase, None),
        },
        HoldPhase::Held { x, y, mut axis, .. } => match act {
            HoldAct::Move { x: mx, y: my } => {
                let dx = mx - x;
                let dy = y - my;
                if axis == HoldAxis::None && dx.abs().max(dy.abs()) >= AXIS_PX {
                    axis = if dx.abs() >= dy.abs() {
                        HoldAxis::X
                    } else {
                        HoldAxis::Y
                    };
                }
                if axis == HoldAxis::Y && dy >= LOCK_PX {
                    return (HoldPhase::Locked, Some(HoldVerb::Lock));
                }
                if axis == HoldAxis::X && -dx >= CANCEL_PX {
                    return (HoldPhase::Idle, Some(HoldVerb::Cancel));
                }
                (
                    HoldPhase::Held {
                        x,
                        y,
                        axis,
                        dx: if axis == HoldAxis::Y { 0.0 } else { dx },
                        dy: if axis == HoldAxis::X { 0.0 } else { dy },
                    },
                    None,
                )
            }
            HoldAct::Up { .. } => (HoldPhase::Idle, Some(HoldVerb::Send)),
            HoldAct::Interrupt => (HoldPhase::Locked, Some(HoldVerb::Lock)),
            _ => (phase, None),
        },
        HoldPhase::Locked => (phase, None),
    }
}

// ---------------------------------------------------------------------------
// StopButton component (`StopButton.tsx`)
// ---------------------------------------------------------------------------

const RING_SIZE: f32 = 44.0;
const RING_STROKE: f32 = 2.5;

/// Renders the red circular Stop button with:
/// - Inner cut-out square (`size-4` in `t.background`, so it never reads as white on dark)
/// - Press-and-hold + slide-up gesture ("↑ Stop everything · N agents")
/// - Esc hold circular progress ring (`44×44` pt arc around the button)
pub fn stop_button(
    s: &State,
    cx: &mut Cx<State>,
    session: String,
    descendants: usize,
    tight: bool,
) -> El {
    let t = tok(cx);
    let box_px = icon_box_px(tight);
    let hold = s.composer.stop_hold;
    let ring = s.composer.stop_gesture.ring;
    let held = matches!(hold, HoldPhase::Held { .. });
    let armed = matches!(hold, HoldPhase::Locked);
    let dy = match hold {
        HoldPhase::Held { dy, .. } => dy.max(0.0),
        _ => 0.0,
    };

    let pill_active = held || armed;
    let show_label = pill_active || ring > 0.0;
    let pill_text = if pill_active {
        if descendants > 0 {
            format!(
                "\u{2191} Stop everything \u{00B7} {descendants} agent{}",
                if descendants == 1 { "" } else { "s" }
            )
        } else {
            "\u{2191} Stop everything".to_string()
        }
    } else {
        "Stop everything".to_string()
    };

    let aria_label = if armed {
        "Release to stop everything"
    } else if held {
        "Stop - slide up to stop everything"
    } else {
        "Stop"
    };

    let scale = if armed {
        1.20
    } else if matches!(hold, HoldPhase::Pressed { .. }) {
        1.12
    } else {
        1.0
    };

    let session_drag = session.clone();
    let session_press = session;

    let mut btn = el()
        .key("composer/stop")
        .role("button")
        .label(aria_label)
        .help(aria_label)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(box_px, box_px)
        .center()
        .radius(999.0)
        .fill(t.status_danger_fg)
        .hover_fill(t.status_danger_fg.alpha(0.90))
        .press_fill(t.status_danger_fg.alpha(0.82))
        .scale(scale)
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            let [wx, wy] = d.window;
            match d.phase {
                Phase::Down => {
                    s.composer.stop_swallow_press = false;
                    let (next, _) =
                        step_hold(s.composer.stop_hold, HoldAct::Down { x: wx, y: wy });
                    s.composer.stop_hold = next;
                    tx.drag_repeat_after(Duration::from_millis(HOLD_MS));
                }
                Phase::Move => {
                    let act = if tx.drag_repeat() {
                        HoldAct::Timer
                    } else {
                        HoldAct::Move { x: wx, y: wy }
                    };
                    let (next, verb) = step_hold(s.composer.stop_hold, act);
                    s.composer.stop_hold = next;
                    if matches!(verb, Some(HoldVerb::Record | HoldVerb::Lock | HoldVerb::Cancel)) {
                        s.composer.stop_swallow_press = true;
                    }
                }
                Phase::Up => {
                    if d.cancelled() {
                        s.composer.stop_hold = HoldPhase::Idle;
                        s.composer.stop_swallow_press = true;
                        return;
                    }
                    if matches!(s.composer.stop_hold, HoldPhase::Locked) {
                        s.composer.stop_hold = HoldPhase::Idle;
                        s.composer.stop_swallow_press = true;
                        cancel_session(
                            s,
                            session_drag.clone(),
                            CancelScope::Tree,
                            CancelReason::Stop,
                            false,
                            tx,
                        );
                    } else {
                        let (next, verb) =
                            step_hold(s.composer.stop_hold, HoldAct::Up { x: wx, y: wy });
                        s.composer.stop_hold = next;
                        if matches!(verb, Some(HoldVerb::Send)) {
                            // Released after HOLD_MS without arming tree -> stop root only.
                            s.composer.stop_swallow_press = true;
                            cancel_session(
                                s,
                                session_drag.clone(),
                                CancelScope::Root,
                                CancelReason::Stop,
                                false,
                                tx,
                            );
                        } else if matches!(verb, Some(HoldVerb::Tap)) {
                            // Let `on_press` fire once (or fire directly and swallow `on_press`).
                            s.composer.stop_swallow_press = true;
                            cancel_session(
                                s,
                                session_drag.clone(),
                                CancelScope::Root,
                                CancelReason::Stop,
                                false,
                                tx,
                            );
                        }
                    }
                }
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if s.composer.stop_swallow_press {
                s.composer.stop_swallow_press = false;
                return;
            }
            cancel_session(
                s,
                session_press.clone(),
                CancelScope::Root,
                CancelReason::Stop,
                false,
                tx,
            );
        })
        // Cut-out square inside the red disc (`size-4`, `fill-current text-background`).
        .child(
            el().size(14.0, 14.0)
                .radius(2.5)
                .fill(t.background)
                .a11y_hidden(),
        );

    if ring > 0.0 {
        let radius = (RING_SIZE - RING_STROKE) * 0.5;
        let sweep = (ring.clamp(0.0, 1.0) * TAU).max(0.02);
        let arc = Path::arc(
            [RING_SIZE * 0.5, RING_SIZE * 0.5],
            radius,
            -FRAC_PI_2,
            -FRAC_PI_2 + sweep,
        );
        let shape = Shape::new()
            .view_box(RING_SIZE, RING_SIZE)
            .stroke_path(&arc, RING_STROKE, LineCap::Round, t.primary_foreground);
        btn = btn.child(
            canvas(shape)
                .size(RING_SIZE, RING_SIZE)
                .pin(Some(-4.0), Some(-4.0), None, None)
                .a11y_hidden(),
        );
    }

    let mut wrapper = row().key("composer/stop-wrap").items_center().child(btn);

    if show_label {
        let pill_bg = if armed {
            t.status_danger_fg
        } else {
            t.popover
        };
        let pill_border = if armed {
            t.status_danger_fg
        } else {
            t.border_subtle
        };
        let pill_fg = if armed {
            t.primary_foreground
        } else {
            t.fg_secondary
        };

        let floating = el()
            .key("composer/stop-pill")
            .anchored("composer/stop", Side::Top, Align::Center, 12.0 + dy * 0.45)
            .raise()
            .px(12.0)
            .py(6.0)
            .radius(999.0)
            .fill(pill_bg)
            .border(1.0, pill_border)
            .shadow(4.0, 16.0, t.fg_primary.alpha(0.16))
            .a11y_hidden()
            .child(
                text(pill_text)
                    .font(TextStyle::new(12.0, 500.0).lh(16.0))
                    .color(pill_fg),
            );
        wrapper = wrapper.child(floating);
    }

    wrapper
}

// ---------------------------------------------------------------------------
// StopHoldMenu (`StopHoldMenu.tsx`) — chevron beside Stop while steers queued
// ---------------------------------------------------------------------------

/// Chevron menu beside the Stop button while steers are queued: its single action
/// stops the turn while keeping queued inputs held (`hold_queue = true`).
pub fn stop_hold_menu(s: &State, cx: &mut Cx<State>, session: String) -> El {
    let t = tok(cx);
    let open = s.composer.stop_hold_menu_open;

    let trigger = el()
        .key("composer/stop-hold-trigger")
        .role("button")
        .label("More stop options")
        .help("More stop options")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(24.0, 24.0)
        .center()
        .radius(999.0)
        .fill(rune::Color::TRANSPARENT)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .on_press(|s: &mut State| {
            s.composer.stop_hold_menu_open = !s.composer.stop_hold_menu_open;
        })
        .child(icons::chevron_down(14.0, t.fg_secondary));

    let mut host = row().key("composer/stop-hold-menu").items_center().child(trigger);

    if open {
        let menu = col()
            .key("composer/stop-hold-popover")
            .role("menu")
            .anchored("composer/stop-hold-trigger", Side::Top, Align::End, 6.0)
            .raise()
            .min_w(168.0)
            .px(4.0)
            .py(4.0)
            .radius(t.radius)
            .fill(t.popover)
            .border(1.0, t.border_subtle)
            .shadow(4.0, 16.0, t.fg_primary.alpha(0.14))
            .on_escape(|s: &mut State, tx: &mut Tx| {
                s.composer.stop_hold_menu_open = false;
                tx.focus("composer/stop-hold-trigger", true);
            })
            .child(
                row()
                    .key("composer/stop-hold-item")
                    .role("menuitem")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .px(10.0)
                    .py(6.0)
                    .radius((t.radius - 2.0).max(4.0))
                    .hover_fill(t.accent)
                    .press_fill(t.bg_layer_3)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.composer.stop_hold_menu_open = false;
                        stop_and_hold_queue(s, session.clone(), tx);
                    })
                    .child(
                        text("Stop and hold queue")
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .color(t.popover_foreground),
                    ),
            );
        host = host.child(menu);
    }

    host
}
