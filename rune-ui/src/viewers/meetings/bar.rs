//! Live recording transport bar (timer, levels, pause/resume/stop, mute).
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/MeetingBar.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Color, Cursor, Cx, El, LoopSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::theme::{radius, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button, button_with};
use crate::viewers::meetings::store;
use crate::wire::types::MeetingState;

/// Frozen seam signature: live recording transport bar embedded inside ControlCenter.
pub fn view(s: &State, cx: &mut Cx<State>, meeting_id: &str) -> El {
    view_inner(s, cx, meeting_id, false)
}

/// Global bottom recording strip for the desktop app shell (`__root.tsx` `<MeetingBar />`).
///
/// Returns `Some(El)` whenever a meeting is `Starting`, `Recording`, or `Paused` and the
/// user is not currently on that meeting's control center.
pub fn view_global(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if !s.viewers.meetings.has_live_bar() {
        return None;
    }
    let mid = s.viewers.meetings.active_meeting.as_deref()?;
    Some(view_inner(s, cx, mid, true))
}

fn view_inner(s: &State, cx: &mut Cx<State>, meeting_id: &str, global: bool) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let is_recording = m.live_state == MeetingState::Recording;
    let is_paused = m.live_state == MeetingState::Paused;
    let is_stopping = m.live_state == MeetingState::Stopping;
    let elapsed = store::mmss(m.current_elapsed_ms());

    // Live pulsing red dot while recording; muted dot while paused/starting.
    let dot_base = el().size(8.0, 8.0).radius(radius::FULL).fill(if is_recording {
        t.status_danger_fg
    } else {
        t.muted_foreground
    });
    let dot = if is_recording {
        dot_base.looping(LoopSpec::opacity(1.4, 0.0, 0.35, 1.0).essential(true))
    } else {
        dot_base
    };

    let status_text = match m.live_state {
        MeetingState::Starting => "Starting…",
        MeetingState::Recording => "Recording",
        MeetingState::Paused => "Paused",
        MeetingState::Stopping => "Stopping…",
        _ => store::state_label(&m.live_state),
    };

    // Audio level meters (mic + system RMS bars).
    let mic_level = if m.mic_muted || !is_recording {
        0.0
    } else {
        (m.mic_rms * 6.0).clamp(0.0, 1.0)
    };
    let sys_level = if !is_recording {
        0.0
    } else {
        (m.system_rms * 6.0).clamp(0.0, 1.0)
    };

    let levels = row()
        .items_center()
        .gap(8.0)
        .child(level_meter(cx, "Mic", mic_level, m.mic_muted))
        .child(level_meter(cx, "Sys", sys_level, false));

    let mut left = row()
        .items_center()
        .gap(8.0)
        .min_w(0.0)
        .child(dot)
        .child(
            text(status_text)
                .font(text_xs(weight::MEDIUM))
                .color(if is_recording {
                    t.foreground
                } else {
                    t.muted_foreground
                }),
        )
        .child(
            text(elapsed)
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(levels);

    if let Some(act) = &m.activity {
        left = left.child(
            text(act.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .truncate(),
        );
    }

    if m.approval_waiting {
        left = left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.5))
                .child(
                    text("Approval waiting")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_warning_fg),
                ),
        );
    }

    let mut controls = row().items_center().gap(6.0);

    if global {
        let nav_id = meeting_id.to_owned();
        controls = controls.child(
            button(cx, "Meeting", ButtonVariant::Ghost, ButtonSize::Xs)
                .key("meetings/bar/open")
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    navigate_in_host(s, &ViewHost::FullWindow, &format!("/meetings/{nav_id}"), tx);
                }),
        );
    }

    // Mic mute toggle (visual indicator + local mute state).
    let muted = m.mic_muted;
    controls = controls.child(
        button_with(
            cx,
            ButtonContent::Icon(if muted {
                icons::mic_off(13.0, t.destructive)
            } else {
                icons::mic(13.0, t.foreground)
            }),
            ButtonProps::new(
                if muted {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::IconXs,
            )
            .a11y_label(if muted {
                "Unmute microphone"
            } else {
                "Mute microphone"
            }),
        )
        .key(format!("meetings/bar/mute/{meeting_id}"))
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.viewers.meetings.mic_muted = !s.viewers.meetings.mic_muted;
        }),
    );

    if is_recording {
        controls = controls.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::pause(12.0, t.foreground),
                    text: "Pause".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
            )
            .key(format!("meetings/bar/pause/{meeting_id}"))
            .on_press(|s: &mut State, tx: &mut Tx| {
                store::pause_meeting(s, tx);
            }),
        );
    } else if is_paused {
        controls = controls.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::play(12.0, t.primary_foreground),
                    text: "Resume".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs),
            )
            .key(format!("meetings/bar/resume/{meeting_id}"))
            .on_press(|s: &mut State, tx: &mut Tx| {
                store::resume_meeting(s, tx);
            }),
        );
    }

    controls = controls.child(
        button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::square(11.0, t.primary_foreground),
                text: if is_stopping {
                    "Stopping…".to_owned()
                } else {
                    "Stop".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs).disabled(is_stopping),
        )
        .key(format!("meetings/bar/stop/{meeting_id}"))
        .on_press(|s: &mut State, tx: &mut Tx| {
            store::stop_meeting(s, tx);
        }),
    );

    let mut bar = row()
        .key(format!(
            "meetings/bar/{}/{}",
            if global { "global" } else { "inline" },
            meeting_id
        ))
        .w_full()
        .items_center()
        .gap(12.0)
        .px(12.0)
        .py(8.0)
        .fill(t.bg_layer_1)
        .child(left.grow(1.0))
        .child(controls);

    if global {
        bar = bar.border_sides([1.0, 0.0, 0.0, 0.0], t.border);
    } else {
        bar = bar.border_sides([0.0, 0.0, 1.0, 0.0], t.border);
    }
    bar
}

fn level_meter(cx: &Cx<State>, label: &str, level: f32, muted: bool) -> El {
    let t = tok(cx);
    let fill_w = (level * 44.0).clamp(0.0, 44.0);
    let fill_color = if muted {
        t.muted_foreground.alpha(0.35)
    } else if level > 0.85 {
        t.status_danger_fg
    } else {
        t.status_success_fg
    };
    row()
        .items_center()
        .gap(4.0)
        .child(
            text(label)
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        )
        .child(
            row()
                .w(44.0)
                .h(5.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .clip_rounded(radius::FULL)
                .child(
                    el().w(fill_w)
                        .h(5.0)
                        .radius(radius::FULL)
                        .fill(fill_color),
                ),
        )
}
