//! Port of `crates/desktop/ui/src/components/chat/VoiceHold.tsx` (visual states),
//! `MicButton.tsx` (button + hold gesture visuals), the Talk button from `Composer.tsx`,
//! and `MicGlyph` / `TalkGlyph` from `components/voice/VoiceIcons.tsx`.
//!
//! NOTE: Dictation, live Talk, and voice-note audio recording backends are out of scope
//! for this port. Every button, glyph, tooltip, disabled/active state, and floating
//! hold layer renders with exact visual parity; invoking them updates visual state or
//! displays a clear non-fatal status notice (documented in `notes/composer.md`).

use std::time::Duration;

use rune::{
    Align, Color, Cx, Cursor, Drag, El, LineCap, Phase, Shape, Side, TextStyle, Tx, canvas, col,
    el, row, text,
};

use crate::app::State;
use crate::composer::composer_icons::{COMPOSER_ICON_PX, icon_box_px};
use crate::composer::send_button::send_mark;
use crate::composer::stop_button::{CANCEL_PX, HOLD_MS, HoldAct, HoldPhase, HoldVerb, LOCK_PX, step_hold};
use crate::icons;
use crate::theme::tok;

/// What the composer row shows (`VoiceHold.tsx` `Stage`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VoiceStage {
    #[default]
    Idle,
    Held,
    Locked,
    Cancelled,
}

/// Exit animation kind for `VoiceLayer` (`VoiceHold.tsx` `Exit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VoiceExit {
    Send,
    Cancel,
    Lock,
}

/// Visual-only voice state stored on `ComposerState`.
#[derive(Clone, Debug, Default)]
pub struct VoiceHoldState {
    /// Current hold reducer phase on the mic button.
    pub hold: HoldPhase,
    /// Current row stage (`Idle`, `Held`, `Locked`, `Cancelled`).
    pub stage: VoiceStage,
    /// Active exit phase while the floating orb/pill animates out.
    pub exit: Option<VoiceExit>,
    /// Recording clock seconds displayed in `RecordingMeta` (`m:ss`).
    pub secs: u32,
    /// Clock timestamp (seconds) when recording started (for `m:ss` tick).
    pub started_at: Option<f64>,
    /// Clock timestamp (seconds) when a cancelled wiggle / exit finishes.
    pub clear_at: Option<f64>,
    /// Simulated mic level `0.0..=1.0` for the orb halo scale (`1 + 0.7 * level`).
    pub level: f32,
    /// Whether the dictation stub UI bar is toggled on (visual state).
    pub dictating: bool,
    /// Whether the inline Talk state is active (visual state).
    pub talk_here: bool,
    /// While `talk_here`, true shows the text box ("Type" toggle).
    pub talk_typing: bool,
    /// Whether another session owns Talk (dims the Talk button).
    pub talk_elsewhere: bool,
    /// Optional reason why dictation cannot start right now (tooltip + opacity 0.5).
    pub dictate_reason: Option<String>,
    /// Swallow `on_press` when `on_drag` handled a hold/release.
    pub swallow_press: bool,
    /// Whether `COMPOSER_VOICE_HOLD` keyed wake is currently armed.
    wake_armed: bool,
}

impl VoiceHoldState {
    pub fn reset(&mut self) {
        self.hold = HoldPhase::Idle;
        self.stage = VoiceStage::Idle;
        self.exit = None;
        self.secs = 0;
        self.started_at = None;
        self.clear_at = None;
        self.level = 0.0;
    }

    /// Advance visual timers from `poll(now)`; returns `true` only if visible state changed.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        let mut next_wake: Option<f64> = None;

        if let Some(until) = self.clear_at {
            if now >= until {
                self.clear_at = None;
                self.exit = None;
                if self.stage == VoiceStage::Cancelled {
                    self.stage = VoiceStage::Idle;
                }
                changed = true;
            } else {
                next_wake = Some(until);
            }
        }

        if matches!(self.stage, VoiceStage::Held | VoiceStage::Locked)
            && let Some(start) = self.started_at
        {
            let next_secs = ((now - start).max(0.0).floor()) as u32;
            if next_secs != self.secs {
                self.secs = next_secs;
                changed = true;
            }
            let tick_due = start + (next_secs + 1) as f64;
            next_wake = Some(match next_wake {
                Some(earlier) => earlier.min(tick_due),
                None => tick_due,
            });
        }

        if let Some(due) = next_wake {
            self.wake_armed = true;
            tx.wake_at_key(crate::bg::wake_keys::COMPOSER_VOICE_HOLD, due);
        } else if self.stage == VoiceStage::Idle
            && self.exit.is_none()
            && (changed || self.wake_armed)
        {
            self.wake_armed = false;
            tx.cancel_wake(crate::bg::wake_keys::COMPOSER_VOICE_HOLD);
        }

        changed
    }
}

// ---------------------------------------------------------------------------
// VoiceIcons (`components/voice/VoiceIcons.tsx`)
// ---------------------------------------------------------------------------

/// `MicGlyph`: capsule + stand in `color`, carnelian bar (`t.project_carnelian`) across capsule.
pub fn mic_glyph(size: f32, color: Color, pen: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        // <rect x="9" y="3" width="6" height="11" rx="3" />
        .stroke_svg(
            "M12 3 H12 A3 3 0 0 1 15 6 V11 A3 3 0 0 1 12 14 H12 A3 3 0 0 1 9 11 V6 A3 3 0 0 1 12 3 Z",
            2.0,
            LineCap::Round,
            color,
        )
        .stroke_svg("M5 11a7 7 0 0 0 14 0M12 18v3", 2.0, LineCap::Round, color)
        .stroke_svg("M6.5 8.5h11", 2.0, LineCap::Round, pen);
    canvas(shape).size(size, size).a11y_hidden()
}

/// `TalkGlyph`: Θ ring in `color`, still carnelian wave (`t.project_carnelian`) inside.
pub fn talk_glyph(size: f32, color: Color, pen: Color) -> El {
    let shape = Shape::new()
        .view_box(24.0, 24.0)
        // <circle cx="12" cy="12" r="9" />
        .stroke_svg(
            "M3 12 a9 9 0 1 0 18 0 a9 9 0 1 0 -18 0 Z",
            2.0,
            LineCap::Round,
            color,
        )
        .stroke_svg(
            "M5.5 12c1.6-3.2 3.2-3.2 4.3 0s2.7 3.2 4.3 0 3-3.2 4.4 0",
            2.0,
            LineCap::Round,
            pen,
        );
    canvas(shape).size(size, size).a11y_hidden()
}

// ---------------------------------------------------------------------------
// VoiceHold.tsx pieces
// ---------------------------------------------------------------------------

/// `ORB = 64`, `PILL_W = 40`, `PILL_H = 88`, `GAP = 16` (`VoiceHold.tsx` lines 30-33).
const ORB_PX: f32 = 64.0;
const PILL_W: f32 = 40.0;
const PILL_H: f32 = 88.0;
const PILL_GAP: f32 = 16.0;

/// Floating voice-hold layer: 64 px danger orb with level halo centred on the mic button,
/// and 40×88 px lock pill floating 16 px above the orb (`VoiceHold.tsx` `VoiceLayer`).
pub fn voice_layer(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let v = &s.composer.voice;
    let active = matches!(v.hold, HoldPhase::Held { .. }) || v.exit.is_some();
    if !active {
        return None;
    }

    let t = tok(cx);
    let dy = match v.hold {
        HoldPhase::Held { dy, .. } => dy.max(0.0),
        _ => 0.0,
    };
    let up_frac = (dy / LOCK_PX).clamp(0.0, 1.0);
    let halo_scale = if v.exit.is_some() {
        0.0
    } else {
        1.0 + 0.7 * v.level
    };
    let orb_scale = match v.exit {
        Some(VoiceExit::Cancel) => 0.0,
        Some(VoiceExit::Send | VoiceExit::Lock) => 0.56,
        None => 1.0,
    };
    let orb_opacity = if v.exit.is_some() { 0.0 } else { 1.0 };
    let pill_opacity = if v.exit.is_some() { 0.0 } else { 1.0 };

    let lock_icon = if v.exit == Some(VoiceExit::Lock) {
        icons::lock(20.0, t.fg_accent)
    } else {
        let col = if up_frac > 0.5 {
            t.fg_accent
        } else {
            t.fg_secondary
        };
        icons::lock_open(20.0, col)
    };

    let pill = col()
        .key("composer/voice-lock-pill")
        .size(PILL_W, PILL_H)
        .py(10.0)
        .items_center()
        .justify_between()
        .radius(999.0)
        .fill(t.popover)
        .border(1.0, t.border_subtle)
        .shadow(4.0, 16.0, t.fg_primary.alpha(0.18))
        .offset(0.0, -dy * 0.45)
        .opacity(pill_opacity)
        .a11y_hidden()
        .child(lock_icon)
        .child(
            el().opacity(1.0 - up_frac)
                .child(icons::chevron_up(16.0, t.fg_tertiary)),
        );

    let orb = el()
        .key("composer/voice-orb")
        .size(ORB_PX, ORB_PX)
        .center()
        .radius(999.0)
        .a11y_hidden()
        .child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(999.0)
                .fill(t.status_danger_fg)
                .opacity(if v.exit.is_some() { 0.0 } else { 0.22 })
                .scale(halo_scale),
        )
        .child(
            el().size(ORB_PX, ORB_PX)
                .center()
                .radius(999.0)
                .fill(t.status_danger_fg)
                .shadow(4.0, 18.0, t.fg_primary.alpha(0.22))
                .scale(orb_scale)
                .opacity(orb_opacity)
                .child(icons::mic(28.0, t.primary_foreground)),
        );

    Some(
        col()
            .key("composer/voice-layer")
            .anchored("composer/mic", Side::Top, Align::Center, -14.0)
            .raise()
            .items_center()
            .gap(PILL_GAP)
            .a11y_hidden()
            .child(pill)
            .child(orb),
    )
}

/// Left of the wave: red dot + `m:ss`, or red trash icon during `VoiceStage::Cancelled`
/// (`VoiceHold.tsx` `RecordingMeta`).
pub fn recording_meta(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let secs = s.composer.voice.secs;
    let stage = s.composer.voice.stage;
    let clock = format!("{}:{:02}", secs / 60, secs % 60);

    let mut r = row()
        .key("composer/recording-meta")
        .role("status")
        .h(36.0)
        .min_w(48.0)
        .px(4.0)
        .items_center()
        .justify_center()
        .gap(8.0);

    if stage == VoiceStage::Cancelled {
        r = r.child(
            el().label("Recording deleted")
                .child(icons::trash_2(16.0, t.status_danger_fg)),
        );
    } else {
        r = r
            .child(
                el().size(8.0, 8.0)
                    .radius(999.0)
                    .fill(t.status_danger_fg)
                    .a11y_hidden(),
            )
            .child(
                text(clock)
                    .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                    .color(t.fg_secondary),
            );
    }
    r
}

/// `"‹ slide to cancel"` overlay where the placeholder sits while held (`VoiceHold.tsx` `CancelHint`).
pub fn cancel_hint(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let left_travel = match s.composer.voice.hold {
        HoldPhase::Held { dx, .. } => (-dx).max(0.0),
        _ => 0.0,
    };
    let opacity = if s.composer.voice.stage == VoiceStage::Cancelled {
        0.0
    } else {
        (1.0 - left_travel / CANCEL_PX).clamp(0.0, 1.0)
    };

    row()
        .key("composer/cancel-hint")
        .pin(Some(12.0), Some(0.0), Some(0.0), Some(0.0))
        .items_center()
        .gap(2.0)
        .offset(-left_travel, 0.0)
        .opacity(opacity)
        .a11y_hidden()
        .child(icons::chevron_left(14.0, t.fg_tertiary))
        .child(
            text("slide to cancel")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_tertiary),
        )
}

/// Locked voice-note bar's left end: trash button (`VoiceHold.tsx` `DeleteNote`).
pub fn delete_note(cx: &mut Cx<State>, tight: bool) -> El {
    let t = tok(cx);
    let box_px = icon_box_px(tight);
    el()
        .key("composer/voice-delete")
        .role("button")
        .label("Delete recording")
        .help("Delete recording")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(box_px, box_px)
        .center()
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.status_danger_bg)
        .press_fill(t.bg_layer_3)
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.composer.voice.reset();
            s.composer.voice.stage = VoiceStage::Cancelled;
            s.composer.voice.clear_at = Some(tx.clock() + 0.420);
            s.composer.voice.wake_armed = true;
            tx.wake_after_key(
                crate::bg::wake_keys::COMPOSER_VOICE_HOLD,
                Duration::from_millis(420),
            );
        })
        .child(icons::trash_2(20.0, t.fg_secondary))
}

/// Locked voice-note bar's right end: sends the voice note (stubbed backend; `VoiceHold.tsx` `SendNote`).
pub fn send_note(cx: &mut Cx<State>, disabled: bool, tight: bool) -> El {
    let t = tok(cx);
    let box_px = icon_box_px(tight);
    let mark_px = if tight { 28.0 } else { 32.0 };
    el()
        .key("composer/voice-send-note")
        .role("button")
        .label("Send voice note")
        .help("Send voice note")
        .focusable(!disabled)
        .disabled(disabled)
        .press_on_return()
        .hover_group()
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .size(box_px, box_px)
        .center()
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .opacity(if disabled { 0.50 } else { 1.0 })
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.composer.voice.reset();
            s.composer.voice.wake_armed = false;
            tx.cancel_wake(crate::bg::wake_keys::COMPOSER_VOICE_HOLD);
            s.composer.status_notice =
                Some("Voice notes are not wired in the Rune desktop build yet.".to_string());
        })
        .child(
            el().group_opacity(1.0, if disabled { 1.0 } else { 0.80 })
                .child(send_mark(mark_px, t.fg_primary, t.project_carnelian)),
        )
}

// ---------------------------------------------------------------------------
// MicButton (`MicButton.tsx`) & Talk button (`Composer.tsx` lines 2303-2355)
// ---------------------------------------------------------------------------

/// Microphone button: tap -> dictation visual stub; hold >= 200 ms -> voice-note hold gesture
/// (`VoiceLayer`, slide up to lock hands-free, slide left to cancel, release to send stub).
pub fn mic_button(s: &State, cx: &mut Cx<State>, disabled: bool, tight: bool) -> El {
    let t = tok(cx);
    let v = &s.composer.voice;
    let box_px = icon_box_px(tight);

    if matches!(v.hold, HoldPhase::Locked) {
        return send_note(cx, disabled, tight);
    }

    let held = matches!(v.hold, HoldPhase::Held { .. });
    let reason = v.dictate_reason.as_deref();
    let tooltip = reason.map(str::to_string).unwrap_or_else(|| {
        "Dictation (Ctrl+D) \u{00B7} hold to record a voice note \u{00B7} slide up to lock, left to cancel"
            .to_string()
    });
    let aria_label = if held {
        "Recording \u{2014} release to send"
    } else {
        "Microphone"
    };
    let scale = if matches!(v.hold, HoldPhase::Pressed { .. }) {
        1.12
    } else {
        1.0
    };
    let opacity = if disabled || (!held && reason.is_some()) {
        0.50
    } else {
        1.0
    };

    let btn = el()
        .key("composer/mic")
        .role("button")
        .label(aria_label)
        .help(tooltip)
        .focusable(!disabled)
        .disabled(disabled)
        .press_on_return()
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .size(box_px, box_px)
        .center()
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(if disabled {
            Color::TRANSPARENT
        } else {
            t.bg_layer_2
        })
        .press_fill(if disabled {
            Color::TRANSPARENT
        } else {
            t.bg_layer_3
        })
        .opacity(opacity)
        .scale(scale)
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            if disabled {
                return;
            }
            let [wx, wy] = d.window;
            let act = match d.phase {
                Phase::Down => {
                    s.composer.voice.swallow_press = false;
                    tx.drag_repeat_after(Duration::from_millis(HOLD_MS));
                    HoldAct::Down { x: wx, y: wy }
                }
                Phase::Move => {
                    if tx.drag_repeat() {
                        HoldAct::Timer
                    } else {
                        HoldAct::Move { x: wx, y: wy }
                    }
                }
                Phase::Up => {
                    if d.cancelled() {
                        HoldAct::Interrupt
                    } else {
                        HoldAct::Up { x: wx, y: wy }
                    }
                }
            };
            let (next, verb) = step_hold(s.composer.voice.hold, act);
            s.composer.voice.hold = next;
            match next {
                HoldPhase::Held { .. } => s.composer.voice.stage = VoiceStage::Held,
                HoldPhase::Locked => s.composer.voice.stage = VoiceStage::Locked,
                HoldPhase::Idle | HoldPhase::Pressed { .. } => {
                    if s.composer.voice.stage != VoiceStage::Cancelled {
                        s.composer.voice.stage = VoiceStage::Idle;
                    }
                }
            }
            match verb {
                Some(HoldVerb::Record) => {
                    s.composer.voice.swallow_press = true;
                    s.composer.voice.exit = None;
                    s.composer.voice.secs = 0;
                    s.composer.voice.started_at = Some(tx.clock());
                    s.composer.voice.wake_armed = true;
                    tx.wake_after_key(
                        crate::bg::wake_keys::COMPOSER_VOICE_HOLD,
                        Duration::from_secs(1),
                    );
                }
                Some(HoldVerb::Lock) => {
                    s.composer.voice.swallow_press = true;
                    s.composer.voice.exit = Some(VoiceExit::Lock);
                    s.composer.voice.clear_at = Some(tx.clock() + 0.400);
                    s.composer.voice.wake_armed = true;
                    tx.wake_after_key(
                        crate::bg::wake_keys::COMPOSER_VOICE_HOLD,
                        Duration::from_millis(400),
                    );
                }
                Some(HoldVerb::Send) => {
                    s.composer.voice.swallow_press = true;
                    s.composer.voice.exit = Some(VoiceExit::Send);
                    s.composer.voice.started_at = None;
                    s.composer.voice.clear_at = Some(tx.clock() + 0.160);
                    s.composer.status_notice = Some(
                        "Voice notes are not wired in the Rune desktop build yet.".to_string(),
                    );
                    s.composer.voice.wake_armed = true;
                    tx.wake_after_key(
                        crate::bg::wake_keys::COMPOSER_VOICE_HOLD,
                        Duration::from_millis(160),
                    );
                }
                Some(HoldVerb::Cancel) => {
                    s.composer.voice.swallow_press = true;
                    s.composer.voice.stage = VoiceStage::Cancelled;
                    s.composer.voice.exit = Some(VoiceExit::Cancel);
                    s.composer.voice.started_at = None;
                    s.composer.voice.clear_at = Some(tx.clock() + 0.420);
                    s.composer.voice.wake_armed = true;
                    tx.wake_after_key(
                        crate::bg::wake_keys::COMPOSER_VOICE_HOLD,
                        Duration::from_millis(420),
                    );
                }
                Some(HoldVerb::Tap) => {
                    s.composer.voice.swallow_press = true;
                    toggle_dictation_stub(s);
                }
                None => {}
            }
        })
        .on_press(|s: &mut State| {
            if s.composer.voice.swallow_press {
                s.composer.voice.swallow_press = false;
                return;
            }
            toggle_dictation_stub(s);
        })
        .child(mic_glyph(20.0, t.fg_primary, t.project_carnelian));

    let mut host = row().key("composer/mic-wrap").items_center().child(btn);
    if let Some(layer) = voice_layer(s, cx) {
        host = host.child(layer);
    }
    host
}

fn toggle_dictation_stub(s: &mut State) {
    s.composer.voice.dictating = !s.composer.voice.dictating;
    if s.composer.voice.dictating {
        s.composer.status_notice =
            Some("Dictation backend is not wired in the Rune desktop build yet.".to_string());
    }
}

/// Talk controls on the composer toolbar (`Composer.tsx` lines 2303-2355):
/// - While `talk_here` is active: Type/Talk toggle + red End talk button
/// - Otherwise when idle & editor empty: Talk glyph button (disabled/dimmed if `talk_elsewhere` or busy)
pub fn talk_controls(
    s: &State,
    cx: &mut Cx<State>,
    can_talk: bool,
    busy: bool,
    editor_empty: bool,
    tight: bool,
) -> Option<El> {
    let t = tok(cx);
    let v = &s.composer.voice;
    let box_px = icon_box_px(tight);

    if v.talk_here {
        if v.stage != VoiceStage::Idle {
            return None;
        }
        let toggle_label = if v.talk_typing { "Talk view" } else { "Type" };
        let toggle_btn = el()
            .key("composer/talk-toggle")
            .role("button")
            .label(toggle_label)
            .help(toggle_label)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .size(box_px, box_px)
            .center()
            .radius(999.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .on_press(|s: &mut State, tx: &mut Tx| {
                s.composer.voice.talk_typing = !s.composer.voice.talk_typing;
                if s.composer.voice.talk_typing {
                    tx.focus("composer/editor", false);
                }
            })
            .child(if v.talk_typing {
                talk_glyph(20.0, t.fg_accent, t.project_carnelian)
            } else {
                icons::keyboard(COMPOSER_ICON_PX, t.fg_secondary)
            });

        let end_btn = el()
            .key("composer/talk-end")
            .role("button")
            .label("End talk")
            .help("End talk")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .size(box_px, box_px)
            .center()
            .radius(999.0)
            .fill(t.status_danger_fg.alpha(0.10))
            .hover_fill(t.status_danger_fg.alpha(0.20))
            .press_fill(t.status_danger_fg.alpha(0.28))
            .on_press(|s: &mut State| {
                s.composer.voice.talk_here = false;
                s.composer.voice.talk_typing = false;
            })
            .child(icons::x(COMPOSER_ICON_PX, t.status_danger_fg));

        return Some(
            row()
                .key("composer/talk-active")
                .items_center()
                .gap(if tight { 2.0 } else { 4.0 })
                .child(toggle_btn)
                .child(end_btn),
        );
    }

    if v.dictating || v.stage != VoiceStage::Idle || !editor_empty {
        return None;
    }

    let dimmed = v.talk_elsewhere || !can_talk;
    let tooltip = if !can_talk {
        "Talk is unavailable for this chat"
    } else if v.talk_elsewhere {
        "Talking in another chat \u{2014} open"
    } else {
        "Talk"
    };

    Some(
        el().key("composer/talk")
            .role("button")
            .label("Talk")
            .help(tooltip)
            .focusable(!busy)
            .disabled(busy)
            .press_on_return()
            .cursor(if busy {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .size(box_px, box_px)
            .center()
            .radius(999.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(if busy {
                Color::TRANSPARENT
            } else {
                t.bg_layer_2
            })
            .press_fill(if busy {
                Color::TRANSPARENT
            } else {
                t.bg_layer_3
            })
            .opacity(if busy || dimmed { 0.50 } else { 1.0 })
            .on_press(move |s: &mut State| {
                if !can_talk {
                    return;
                }
                s.composer.status_notice =
                    Some("Live Talk backend is not wired in the Rune desktop build yet.".to_string());
            })
            .child(talk_glyph(20.0, t.fg_primary, t.project_carnelian)),
    )
}

/// Visual-only dictation bar below the text input while `s.composer.voice.dictating` is true
/// (`Composer.tsx` lines 2097-2121).
pub fn dictation_bar(cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    row()
        .key("composer/dictation-bar")
        .role("button")
        .label("Stop dictation")
        .help("Stop dictation (Ctrl+D)")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .mt(4.0)
        .w_full()
        .h(36.0)
        .px(4.0)
        .items_center()
        .gap(8.0)
        .radius(8.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.bg_layer_2.alpha(0.5))
        .on_press(|s: &mut State| {
            s.composer.voice.dictating = false;
        })
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(
                    el().size(8.0, 8.0)
                        .radius(999.0)
                        .fill(t.status_danger_fg)
                        .a11y_hidden(),
                )
                .child(
                    text("Listening… (dictation backend stub)")
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_secondary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        )
        .child(
            el().size(32.0, 32.0)
                .center()
                .radius(999.0)
                .hover_fill(t.bg_layer_2)
                .child(icons::square(14.0, t.fg_secondary)),
        )
}
