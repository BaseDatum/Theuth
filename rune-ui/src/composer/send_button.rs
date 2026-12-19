//! Port of:
//! - `crates/desktop/ui/src/lib/send-gesture.ts` (tap / hold-to-interrupt / drag-up-to-fork state machine)
//! - `crates/desktop/ui/src/components/chat/SendGestureButton.tsx` (button, rising affordance, context menu)
//! - `SendButton`, `Tail`, and `handsOff` from `Composer.tsx`
//! - `SendMark` SVG vector glyph from `crates/desktop/ui/src/components/Mark.tsx`

use std::time::Duration;

use rune::{
    Align, Color, Cx, Cursor, Drag, El, FillRule, Phase, Shape, Side, TextStyle, Tx, canvas, col,
    el, row, text,
};

use crate::app::State;
use crate::composer::composer_icons::icon_box_px;
use crate::composer::send::{ComposerGesture, handle_gesture, send_as_parallel_stream};
use crate::icons;
use crate::theme::tok;

// ---------------------------------------------------------------------------
// lib/send-gesture.ts
// ---------------------------------------------------------------------------

/// Long-press duration before the hold affordance registers (400 ms).
pub const SEND_HOLD_MS: u64 = 400;
/// Upward drag distance from press origin to arm "New stream" (56 px).
pub const DRAG_UP_PX: f32 = 56.0;
/// Horizontal drag distance that cancels the gesture (72 px).
pub const CANCEL_X_PX: f32 = 72.0;
/// Downward drag distance below the button that cancels the gesture (48 px).
pub const CANCEL_DOWN_PX: f32 = 48.0;
/// Pointer drift allowed before `SEND_HOLD_MS` while still counting as a tap (10 px).
pub const TAP_SLOP_PX: f32 = 10.0;

#[derive(Clone, Debug)]
pub struct SendGestureCaps {
    pub running: bool,
    pub can_tap: bool,
    pub can_interrupt: bool,
    pub can_fork: bool,
    pub fork_refusal: Option<String>,
}

impl SendGestureCaps {
    pub fn supports_hold(&self) -> bool {
        (self.running && (self.can_interrupt || self.can_fork || self.fork_refusal.is_some()))
            || (!self.running && self.can_fork)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum SendGestureState {
    #[default]
    Idle,
    Pressed {
        x: f32,
        y: f32,
    },
    /// Hold registered; `dy > 0` = upward travel (`origin_y - current_y`).
    Held {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    /// Dragged up >= `DRAG_UP_PX` with `can_fork == true`.
    Armed {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    /// Dragged up >= `DRAG_UP_PX` with `fork_refusal.is_some()`; releasing is a no-op.
    Refused {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        reason: String,
    },
    /// Dragged sideways or below the button; remains cancelled until release.
    Cancelled {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
}

impl SendGestureState {
    pub fn is_active_hold(&self) -> bool {
        matches!(
            self,
            Self::Held { .. } | Self::Armed { .. } | Self::Refused { .. } | Self::Cancelled { .. }
        )
    }

    /// Normalized 0..=1 upward progress along the drag-up track.
    pub fn drag_progress(&self) -> f32 {
        match *self {
            Self::Held { dy, .. } | Self::Armed { dy, .. } | Self::Refused { dy, .. } => {
                (dy / DRAG_UP_PX).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SendGestureEvent {
    Down { x: f32, y: f32 },
    Move { x: f32, y: f32 },
    Up { x: f32, y: f32 },
    Timer,
    Cancel,
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendGestureVerb {
    Send,
    Queue,
    Interrupt,
    Fork,
    Hold,
    Arm,
    Disarm,
    Cancel,
}

pub fn step_send_gesture(
    state: SendGestureState,
    event: SendGestureEvent,
    caps: &SendGestureCaps,
) -> (SendGestureState, Option<SendGestureVerb>) {
    if matches!(event, SendGestureEvent::Reset) {
        return (SendGestureState::Idle, None);
    }
    if matches!(event, SendGestureEvent::Cancel) {
        let active = matches!(
            state,
            SendGestureState::Held { .. }
                | SendGestureState::Armed { .. }
                | SendGestureState::Refused { .. }
        );
        return (
            SendGestureState::Idle,
            active.then_some(SendGestureVerb::Cancel),
        );
    }

    match state {
        SendGestureState::Idle => match event {
            SendGestureEvent::Down { x, y } => {
                if !caps.can_tap && !caps.can_interrupt && !caps.can_fork {
                    (SendGestureState::Idle, None)
                } else {
                    (SendGestureState::Pressed { x, y }, None)
                }
            }
            _ => (SendGestureState::Idle, None),
        },
        SendGestureState::Pressed { x, y } => match event {
            SendGestureEvent::Move { x: mx, y: my } => {
                if (mx - x).hypot(my - y) > TAP_SLOP_PX {
                    (SendGestureState::Idle, None)
                } else {
                    (SendGestureState::Pressed { x, y }, None)
                }
            }
            SendGestureEvent::Timer => {
                if !caps.supports_hold() {
                    (SendGestureState::Pressed { x, y }, None)
                } else {
                    (
                        SendGestureState::Held {
                            x,
                            y,
                            dx: 0.0,
                            dy: 0.0,
                        },
                        Some(SendGestureVerb::Hold),
                    )
                }
            }
            SendGestureEvent::Up { x: ux, y: uy } => {
                let within_slop = (ux - x).hypot(uy - y) <= TAP_SLOP_PX;
                if !within_slop || !caps.can_tap {
                    (SendGestureState::Idle, None)
                } else {
                    (
                        SendGestureState::Idle,
                        Some(if caps.running {
                            SendGestureVerb::Queue
                        } else {
                            SendGestureVerb::Send
                        }),
                    )
                }
            }
            _ => (SendGestureState::Pressed { x, y }, None),
        },
        SendGestureState::Held { x, y, .. }
        | SendGestureState::Armed { x, y, .. }
        | SendGestureState::Refused { x, y, .. } => {
            let was_armed = matches!(state, SendGestureState::Armed { .. });
            let was_refused = matches!(state, SendGestureState::Refused { .. });
            match event {
                SendGestureEvent::Move { x: mx, y: my } => {
                    let dx = mx - x;
                    let dy = y - my;
                    if dx.abs() >= CANCEL_X_PX || dy <= -CANCEL_DOWN_PX {
                        return (
                            SendGestureState::Cancelled { x, y, dx, dy },
                            Some(SendGestureVerb::Cancel),
                        );
                    }
                    if dy >= DRAG_UP_PX {
                        if caps.can_fork {
                            return (
                                SendGestureState::Armed { x, y, dx, dy },
                                (!was_armed).then_some(SendGestureVerb::Arm),
                            );
                        }
                        if let Some(ref reason) = caps.fork_refusal {
                            return (
                                SendGestureState::Refused {
                                    x,
                                    y,
                                    dx,
                                    dy,
                                    reason: reason.clone(),
                                },
                                None,
                            );
                        }
                        return (SendGestureState::Held { x, y, dx, dy }, None);
                    }
                    let verb = (was_armed || was_refused).then_some(SendGestureVerb::Disarm);
                    (SendGestureState::Held { x, y, dx, dy }, verb)
                }
                SendGestureEvent::Up { .. } => {
                    if was_armed {
                        (
                            SendGestureState::Idle,
                            caps.can_fork.then_some(SendGestureVerb::Fork),
                        )
                    } else if was_refused {
                        (SendGestureState::Idle, None)
                    } else if caps.running {
                        (
                            SendGestureState::Idle,
                            caps.can_interrupt.then_some(SendGestureVerb::Interrupt),
                        )
                    } else {
                        (
                            SendGestureState::Idle,
                            caps.can_tap.then_some(SendGestureVerb::Send),
                        )
                    }
                }
                _ => (state, None),
            }
        }
        SendGestureState::Cancelled { x, y, .. } => match event {
            SendGestureEvent::Up { .. } => (SendGestureState::Idle, None),
            SendGestureEvent::Move { x: mx, y: my } => (
                SendGestureState::Cancelled {
                    x,
                    y,
                    dx: mx - x,
                    dy: y - my,
                },
                None,
            ),
            _ => (state, None),
        },
    }
}

// ---------------------------------------------------------------------------
// Tail hand-off (`Composer.tsx` `Tail` + `handsOff`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TailButton {
    Stop,
    Send,
}

/// The round button that ends the bar: Stop while a turn runs, Send otherwise,
/// `None` while a voice note or talk column holds the row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tail {
    pub session: Option<String>,
    pub button: Option<TailButton>,
}

/// True only when this session's Stop just gave way to Send and motion is allowed.
pub fn hands_off(prev: &Tail, next: &Tail, reduced_motion: bool) -> bool {
    !reduced_motion
        && prev.session == next.session
        && prev.button == Some(TailButton::Stop)
        && next.button == Some(TailButton::Send)
}

// ---------------------------------------------------------------------------
// SendMark SVG canvas (`Mark.tsx` `SendMark`)
// ---------------------------------------------------------------------------

/// `RING` from `Mark.tsx` shifted by `(-14, -14)` into a `92×92` viewBox.
const SEND_MARK_RING: &str =
    "M4 46 a42 42 0 1 0 84 0 a42 42 0 1 0 -84 0 Z M13 46 a37 37 0 1 0 74 0 a37 37 0 1 0 -74 0 Z";
/// `BAR` (reed pen) from `Mark.tsx` shifted by `(-14, -14)` into a `92×92` viewBox.
const SEND_MARK_BAR: &str = "M10 42.5 H72 L87 46 L72 49.5 H10 Z";

/// Renders the theuth Θ-moon SendMark (`size-8` = 32×32 px).
/// Crescent ring in `ring_color`, reed pen bar in `pen_color` (`t.project_carnelian`).
pub fn send_mark(size: f32, ring_color: Color, pen_color: Color) -> El {
    let shape = Shape::new()
        .view_box(92.0, 92.0)
        .fill_svg_with(SEND_MARK_RING, FillRule::EvenOdd, ring_color)
        .fill_svg(SEND_MARK_BAR, pen_color);
    canvas(shape).size(size, size).a11y_hidden()
}

// ---------------------------------------------------------------------------
// SendButton / SendGestureButton component
// ---------------------------------------------------------------------------

pub struct SendButtonProps {
    pub running: bool,
    pub filled: bool,
    pub has_queued: bool,
    pub blocked: bool,
    pub waiting: Option<String>,
    pub show_fork_option: bool,
    pub stream_refusal: Option<String>,
    pub tight: bool,
    pub playing: bool,
    pub arrive: bool,
}

/// Renders the unified Send / Steer / Interrupt / Fork gesture button (`SendGestureButton.tsx`),
/// its floating rising hold affordance, and its right-click context menu.
pub fn send_button(s: &State, cx: &mut Cx<State>, props: SendButtonProps) -> El {
    let t = tok(cx);
    let box_px = icon_box_px(props.tight);
    let gesture = &s.composer.send_gesture;

    let can_tap = props.filled && !props.blocked && props.waiting.is_none();
    let can_interrupt =
        props.running && (props.filled || props.has_queued) && !props.blocked && props.waiting.is_none();
    let can_fork = props.show_fork_option
        && props.stream_refusal.is_none()
        && props.filled
        && !props.blocked
        && props.waiting.is_none();
    let fork_refusal = if props.show_fork_option && props.filled {
        props.stream_refusal.clone()
    } else {
        None
    };
    let show_fork_target =
        props.show_fork_option && props.filled && (can_fork || fork_refusal.is_some());

    let caps = SendGestureCaps {
        running: props.running,
        can_tap,
        can_interrupt,
        can_fork,
        fork_refusal: fork_refusal.clone(),
    };

    let hard_disabled = if !props.running {
        !can_tap
    } else {
        !can_tap && !can_interrupt
    };
    let visually_dimmed = !can_tap && (!props.running || !can_interrupt);

    let aria_label = match gesture {
        SendGestureState::Armed { .. } => "Release for new stream",
        SendGestureState::Refused { .. } => "Can't start new stream — release to cancel",
        SendGestureState::Cancelled { .. } => "Send cancelled",
        SendGestureState::Held { .. } => {
            if props.running {
                "Release to interrupt"
            } else {
                "Release to send"
            }
        }
        _ => {
            if props.running {
                if props.filled {
                    "Queue message"
                } else {
                    "Interrupt with queued messages"
                }
            } else {
                "Send"
            }
        }
    };

    let send_chord = "Enter";
    let interject_chord = if cfg!(target_os = "macos") {
        "\u{2318}\u{21A9}"
    } else {
        "Ctrl+Enter"
    };
    let fork_chord = if cfg!(target_os = "macos") {
        "\u{21E7}\u{2318}\u{21A9}"
    } else {
        "Ctrl+Shift+Enter"
    };

    let tooltip = if let Some(ref w) = props.waiting {
        w.clone()
    } else if props.running {
        let mut parts = vec![
            format!("Tap or {send_chord} to queue"),
            format!("Hold or {interject_chord} to interrupt"),
        ];
        if props.show_fork_option {
            if let Some(ref refusal) = props.stream_refusal {
                parts.push(format!("New stream unavailable: {refusal}"));
            } else {
                parts.push(format!("Hold and drag up or {fork_chord} for new stream"));
            }
        }
        parts.join(" \u{00B7} ")
    } else if can_fork {
        format!("Send ({send_chord}) \u{00B7} Hold and drag up or {fork_chord} for new stream")
    } else {
        format!("Send ({send_chord})")
    };

    let scale = match gesture {
        SendGestureState::Pressed { .. } => 1.08,
        SendGestureState::Held { .. } => 1.14,
        SendGestureState::Armed { .. } => 1.18,
        _ => 1.0,
    };

    let base_opacity = if props.playing {
        1.0
    } else if matches!(
        gesture,
        SendGestureState::Refused { .. } | SendGestureState::Cancelled { .. }
    ) {
        0.60
    } else if visually_dimmed {
        0.50
    } else if props.running && !props.filled && can_interrupt {
        0.65
    } else {
        1.0
    };

    let ring_color = if matches!(gesture, SendGestureState::Armed { .. }) {
        t.fg_accent
    } else {
        t.fg_primary
    };

    let border_col = match gesture {
        SendGestureState::Held { .. } => t.fg_primary.alpha(0.35),
        SendGestureState::Armed { .. } => t.fg_accent,
        _ => Color::TRANSPARENT,
    };
    let border_w = if matches!(
        gesture,
        SendGestureState::Held { .. } | SendGestureState::Armed { .. }
    ) {
        2.0
    } else {
        0.0
    };

    let caps_drag = caps.clone();
    let caps_press = caps.clone();
    let running_flag = props.running;
    let mark_px = if props.tight { 28.0 } else { 32.0 };

    let mut btn = el()
        .key("composer/send")
        .role("button")
        .label(aria_label)
        .help(tooltip)
        .focusable(!hard_disabled)
        .disabled(hard_disabled)
        .press_on_return()
        .hover_group()
        .cursor(if hard_disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .size(box_px, box_px)
        .center()
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .border(border_w, border_col)
        .opacity(base_opacity)
        .scale(scale)
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            let [wx, wy] = d.window;
            let ev = match d.phase {
                Phase::Down => {
                    s.composer.send_swallow_press = false;
                    if caps_drag.supports_hold() {
                        tx.drag_repeat_after(Duration::from_millis(SEND_HOLD_MS));
                    }
                    SendGestureEvent::Down { x: wx, y: wy }
                }
                Phase::Move => {
                    if tx.drag_repeat() {
                        SendGestureEvent::Timer
                    } else {
                        SendGestureEvent::Move { x: wx, y: wy }
                    }
                }
                Phase::Up => {
                    if d.cancelled() {
                        SendGestureEvent::Cancel
                    } else {
                        SendGestureEvent::Up { x: wx, y: wy }
                    }
                }
            };

            let prev = std::mem::take(&mut s.composer.send_gesture);
            let (next, verb) = step_send_gesture(prev, ev, &caps_drag);
            s.composer.send_gesture = next;

            if matches!(
                verb,
                Some(
                    SendGestureVerb::Hold
                        | SendGestureVerb::Arm
                        | SendGestureVerb::Cancel
                        | SendGestureVerb::Send
                        | SendGestureVerb::Queue
                        | SendGestureVerb::Interrupt
                        | SendGestureVerb::Fork
                )
            ) {
                s.composer.send_swallow_press = true;
            }

            match verb {
                Some(SendGestureVerb::Send | SendGestureVerb::Queue) => {
                    handle_gesture(s, ComposerGesture::Press, tx);
                }
                Some(SendGestureVerb::Interrupt) => {
                    handle_gesture(s, ComposerGesture::Interrupt, tx);
                }
                Some(SendGestureVerb::Fork) => {
                    send_as_parallel_stream(s, tx);
                }
                _ => {}
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if s.composer.send_swallow_press {
                s.composer.send_swallow_press = false;
                return;
            }
            if !caps_press.can_tap {
                return;
            }
            handle_gesture(s, ComposerGesture::Press, tx);
        })
        .on_secondary_press(|s: &mut State, _pt, _tx: &mut Tx| {
            if !s.composer.send_gesture.is_active_hold() {
                s.composer.send_context_menu_open = !s.composer.send_context_menu_open;
            }
        });

    // When Stop just handed off to Send (`arrive`), paint Stop's red disc behind the mark
    // until the arrival settles (`Composer.tsx` lines 2511-2515).
    if props.arrive {
        btn = btn.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(999.0)
                .fill(t.status_danger_fg.alpha(0.18))
                .a11y_hidden(),
        );
    }

    let mark_el = el()
        .group_opacity(1.0, if hard_disabled { 1.0 } else { 0.80 })
        .child(send_mark(mark_px, ring_color, t.project_carnelian));
    btn = btn.child(mark_el);

    let mut host = row().key("composer/send-wrap").items_center().child(btn);

    // Rising hold affordance (`SendGestureAffordance` from `SendGestureButton.tsx`)
    if gesture.is_active_hold() {
        host = host.child(send_gesture_affordance(
            cx,
            gesture,
            running_flag,
            can_fork,
            fork_refusal.as_deref(),
            show_fork_target,
        ));
    }

    // Right-click context menu (`SendGestureButton.tsx` lines 557-624)
    if s.composer.send_context_menu_open {
        host = host.child(send_context_menu(
            cx,
            running_flag,
            can_tap,
            can_interrupt,
            can_fork,
            props.show_fork_option,
            props.stream_refusal.as_deref(),
            send_chord,
            interject_chord,
            fork_chord,
        ));
    }

    host
}

fn send_gesture_affordance(
    cx: &mut Cx<State>,
    state: &SendGestureState,
    running: bool,
    can_fork: bool,
    fork_refusal: Option<&str>,
    show_fork_target: bool,
) -> El {
    let t = tok(cx);
    let armed = matches!(state, SendGestureState::Armed { .. });
    let refused = matches!(state, SendGestureState::Refused { .. });
    let cancelled = matches!(state, SendGestureState::Cancelled { .. });
    let fork_disabled = !can_fork && fork_refusal.is_some();
    let progress = state.drag_progress();

    let action_label = if cancelled {
        "Cancelled \u{2014} release"
    } else if armed {
        "Release for new stream"
    } else if refused {
        "Can't fork \u{2014} release to cancel"
    } else if running {
        "Release to interrupt"
    } else {
        "Release to send"
    };

    let mut stack = col()
        .key("composer/send-affordance")
        .anchored("composer/send", Side::Top, Align::End, 10.0)
        .raise()
        .items_end()
        .gap(6.0)
        .a11y_hidden();

    // Top target: New stream
    if show_fork_target && !cancelled {
        let (bg, border_col, fg, opacity) = if armed {
            (t.fg_accent, t.fg_accent, t.primary_foreground, 1.0)
        } else if refused {
            (t.popover.alpha(0.95), t.border_strong, t.fg_tertiary, 0.90)
        } else if fork_disabled {
            (t.popover.alpha(0.90), t.border_subtle, t.fg_tertiary, 0.75)
        } else {
            (t.popover, t.border_subtle, t.fg_primary, 1.0)
        };

        let icon = if fork_disabled {
            icons::ban(14.0, fg)
        } else {
            icons::git_fork(14.0, if armed { fg } else { t.fg_accent })
        };

        let mut target_card = col()
            .max_w(256.0)
            .items_end()
            .px(12.0)
            .py(8.0)
            .radius(16.0)
            .fill(bg)
            .border(1.0, border_col)
            .opacity(opacity)
            .scale(if armed { 1.03 } else { 1.0 })
            .shadow(4.0, 16.0, t.fg_primary.alpha(0.16))
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(icon)
                    .child(
                        text("New stream")
                            .font(TextStyle::new(12.0, 500.0).lh(16.0))
                            .color(fg),
                    ),
            );
        if refused {
            target_card = target_card.border_dash(4.0, 3.0);
        }
        if fork_disabled
            && let Some(reason) = fork_refusal
        {
            target_card = target_card.child(
                text(reason.to_string())
                    .mt(2.0)
                    .font(TextStyle::new(11.0, 400.0).lh(14.0))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
        }
        stack = stack.child(target_card);

        // Vertical progress rail + upward chevron (`mr-[11px]`, `h-7 w-1.5`)
        let chev_color = if armed {
            t.fg_accent
        } else if fork_disabled {
            t.fg_tertiary.alpha(0.60)
        } else {
            t.fg_tertiary
        };
        let fill_color = if armed {
            t.fg_accent
        } else if fork_disabled {
            t.fg_tertiary.alpha(0.40)
        } else {
            t.fg_accent.alpha(0.70)
        };
        let fill_h = (28.0 * progress.max(0.12)).round();

        stack = stack.child(
            col()
                .mr(11.0)
                .items_center()
                .gap(2.0)
                .child(icons::chevron_up(14.0, chev_color))
                .child(
                    col()
                        .size(6.0, 28.0)
                        .justify_end()
                        .radius(999.0)
                        .fill(t.border_subtle)
                        .clip_soft(0.0)
                        .child(el().w_full().h(fill_h).radius(999.0).fill(fill_color)),
                ),
        );
    }

    // Bottom status pill
    let (pill_bg, pill_border, pill_fg) = if armed {
        (t.fg_accent, t.fg_accent, t.primary_foreground)
    } else if cancelled || refused {
        (t.popover, t.border_subtle, t.fg_tertiary)
    } else if running {
        (t.primary, t.border_strong, t.primary_foreground)
    } else {
        (t.popover, t.border_subtle, t.fg_primary)
    };
    let pill_icon = if cancelled {
        icons::x(14.0, pill_fg)
    } else if armed {
        icons::git_fork(14.0, pill_fg)
    } else if refused {
        icons::ban(14.0, pill_fg)
    } else if running {
        icons::zap(14.0, pill_fg)
    } else {
        icons::corner_down_left(14.0, pill_fg)
    };

    stack.child(
        row()
            .max_w(288.0)
            .items_center()
            .gap(6.0)
            .px(12.0)
            .py(6.0)
            .radius(999.0)
            .fill(pill_bg)
            .border(1.0, pill_border)
            .shadow(4.0, 16.0, t.fg_primary.alpha(0.16))
            .child(pill_icon)
            .child(
                text(action_label)
                    .font(TextStyle::new(12.0, 500.0).lh(16.0))
                    .color(pill_fg),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn send_context_menu(
    cx: &mut Cx<State>,
    running: bool,
    can_tap: bool,
    can_interrupt: bool,
    can_fork: bool,
    show_fork_option: bool,
    stream_refusal: Option<&str>,
    send_chord: &str,
    interject_chord: &str,
    fork_chord: &str,
) -> El {
    let t = tok(cx);
    let item_radius = (t.radius - 2.0).max(4.0);

    let make_row = |key: &'static str,
                    icon: El,
                    title: &'static str,
                    sub: Option<String>,
                    chord: String,
                    enabled: bool| {
        let mut content = col().grow(1.0).min_w(0.0).child(
            text(title)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.popover_foreground)
                .truncate(),
        );
        if let Some(sub_text) = sub {
            content = content.child(
                text(sub_text)
                    .font(TextStyle::new(11.0, 400.0).lh(14.0))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
        }

        row()
            .key(key)
            .role("menuitem")
            .focusable(enabled)
            .disabled(!enabled)
            .press_on_return()
            .cursor(if enabled {
                Cursor::Pointer
            } else {
                Cursor::Default
            })
            .w_full()
            .items_center()
            .gap(8.0)
            .px(10.0)
            .py(6.0)
            .radius(item_radius)
            .opacity(if enabled { 1.0 } else { 0.50 })
            .hover_fill(if enabled {
                t.accent
            } else {
                Color::TRANSPARENT
            })
            .press_fill(if enabled {
                t.bg_layer_3
            } else {
                Color::TRANSPARENT
            })
            .child(icon)
            .child(content)
            .child(
                text(chord)
                    .ml(16.0)
                    .font(TextStyle::new(11.0, 400.0).mono().lh(14.0))
                    .color(t.fg_tertiary),
            )
    };

    let mut menu = col()
        .key("composer/send-context-menu")
        .role("menu")
        .anchored("composer/send", Side::Top, Align::End, 8.0)
        .raise()
        .min_w(208.0)
        .px(4.0)
        .py(4.0)
        .radius(t.radius)
        .fill(t.popover)
        .border(1.0, t.border_subtle)
        .shadow(4.0, 18.0, t.fg_primary.alpha(0.18))
        .on_escape(|s: &mut State, tx: &mut Tx| {
            s.composer.send_context_menu_open = false;
            tx.focus("composer/send", true);
        });

    if running {
        menu = menu
            .child(
                make_row(
                    "composer/send-menu-queue",
                    icons::corner_down_left(16.0, t.fg_secondary),
                    "Queue",
                    None,
                    send_chord.to_string(),
                    can_tap,
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.composer.send_context_menu_open = false;
                    handle_gesture(s, ComposerGesture::Press, tx);
                }),
            )
            .child(
                make_row(
                    "composer/send-menu-interrupt",
                    icons::zap(16.0, t.fg_secondary),
                    "Interrupt and send",
                    None,
                    interject_chord.to_string(),
                    can_interrupt,
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.composer.send_context_menu_open = false;
                    handle_gesture(s, ComposerGesture::Interrupt, tx);
                }),
            );
    } else {
        menu = menu.child(
            make_row(
                "composer/send-menu-send",
                icons::corner_down_left(16.0, t.fg_secondary),
                "Send",
                None,
                send_chord.to_string(),
                can_tap,
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                s.composer.send_context_menu_open = false;
                handle_gesture(s, ComposerGesture::Press, tx);
            }),
        );
    }

    if show_fork_option {
        menu = menu.child(
            make_row(
                "composer/send-menu-fork",
                icons::git_fork(16.0, t.fg_accent),
                "Send as new stream",
                stream_refusal.map(str::to_string),
                fork_chord.to_string(),
                can_fork,
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                s.composer.send_context_menu_open = false;
                send_as_parallel_stream(s, tx);
            }),
        );
    }

    menu
}
