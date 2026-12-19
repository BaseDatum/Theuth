//! Active call detection banner & app-release stop prompt.
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/DetectionBanner.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Align, Color, Cursor, Cx, El, LoopSpec, Side, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::new_chat::pickers::project_style::project_icon;
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry,
    DropdownMenuItemProps, DropdownMenuProps, badge, button, button_with, dropdown_menu,
    dropdown_menu_item,
};
use crate::viewers::meetings::{event_switcher, store};
use crate::wire::types::MeetingState;

/// Frozen seam signature: renders the active call `DetectionBanner` or `ReleasePrompt` if present.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    view_with_host(s, cx, &ViewHost::FullWindow)
}

/// Host-aware detection/release banner rendered at the top of `MeetingList` and `ControlCenter`.
pub fn view_with_host(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> Option<El> {
    if let Some(rel) = &s.viewers.meetings.release_prompt {
        if matches!(
            s.viewers.meetings.live_state,
            MeetingState::Recording | MeetingState::Paused
        ) && s.viewers.meetings.active_meeting.as_deref() == Some(rel.meeting.as_str())
        {
            return Some(view_release_prompt(s, cx, rel.app.name.as_str(), rel.released_for_s));
        }
    }

    let det = s.viewers.meetings.detection.as_ref()?;
    if matches!(
        s.viewers.meetings.live_state,
        MeetingState::Starting | MeetingState::Recording | MeetingState::Paused
    ) {
        return None;
    }

    let t = tok(cx);
    let busy = s.viewers.meetings.detection_busy;
    let app_name = det.app.name.clone();
    let app_id = det.app_id.clone();
    let app_id_never = det.app_id.clone();
    let host_start = host.clone();

    let mut subtitle_row = row().items_center().flex_wrap().gap(6.0);
    if let Some(ev_match) = &det.event {
        subtitle_row = subtitle_row.child(
            text(store::event_line(&ev_match.event))
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    }
    if let Some(proj) = &det.project {
        let icon_el = project_icon(s, cx, Some(proj), 11.0);
        subtitle_row = subtitle_row.child(badge(
            cx,
            vec![
                icon_el,
                text(proj.clone())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.secondary_foreground),
            ],
            BadgeVariant::Secondary,
        ));
    }
    subtitle_row = subtitle_row.child(event_switcher::view_for_detection(s, cx));

    let start_btn = button_with(
        cx,
        if busy {
            ButtonContent::IconText {
                icon: icons::loader_circle(13.0, t.primary_foreground)
                    .looping(LoopSpec::rotation(1.0).essential(true)),
                text: "Starting…".to_owned(),
            }
        } else {
            ButtonContent::IconText {
                icon: icons::mic(13.0, t.primary_foreground),
                text: "Start recording".to_owned(),
            }
        },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm).disabled(busy),
    )
    .key("meetings/detection/start")
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        store::start_meeting_from_detection(s, host_start.clone());
    });

    let not_now_btn = button_with(
        cx,
        "Not now",
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm).disabled(busy),
    )
    .key("meetings/detection/not-now")
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        store::dismiss_detection(s, app_id.clone(), false);
    });

    let more_menu = dropdown_menu(
        s,
        cx,
        "meetings/detection/more",
        button_with(
            cx,
            ButtonContent::Icon(icons::more_horizontal(14.0, t.muted_foreground)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .disabled(busy)
                .a11y_label("More options"),
        ),
        vec![DropdownEntry::Item(dropdown_menu_item(
            cx,
            "meetings/detection/more",
            "meetings/detection/never",
            format!("Never for {app_name}"),
            DropdownMenuItemProps::default(),
            move |s: &mut State, _tx: &mut Tx| {
                store::dismiss_detection(s, app_id_never.clone(), true);
            },
        ))],
    );

    let mut body = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(format!("{app_name} is using your microphone"))
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(subtitle_row);

    if let Some(bullets) = &det.brief {
        if !bullets.is_empty() {
            let mut bcol = col().gap(2.0).mt(4.0);
            for (i, line) in bullets.iter().enumerate() {
                bcol = bcol.child(
                    row()
                        .key(format!("meetings/detection/brief/{i}"))
                        .items_start()
                        .gap(6.0)
                        .child(
                            text("\u{2022}")
                                .font(text_xs(weight::NORMAL))
                                .color(t.muted_foreground),
                        )
                        .child(
                            text(line.clone())
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .grow(1.0),
                        ),
                );
            }
            body = body.child(bcol);
        }
    }

    body = body.child(
        text(store::LAWFUL)
            .font(text_xs(weight::NORMAL))
            .color(t.muted_foreground)
            .mt(2.0),
    );

    if let Some(err) = &s.viewers.meetings.detection_error {
        body = body.child(
            text(err.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.destructive),
        );
    }

    Some(
        row()
            .key("meetings/detection-banner")
            .w_full()
            .items_start()
            .gap(12.0)
            .padding(12.0)
            .radius(radius::LG)
            .border(1.0, t.status_info_border.alpha(0.5))
            .fill(t.status_info_bg)
            .child(
                el().size(28.0, 28.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .center()
                    .child(icons::mic(14.0, t.fg_accent)),
            )
            .child(body)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(start_btn)
                    .child(not_now_btn)
                    .child(more_menu),
            ),
    )
}

fn view_release_prompt(s: &State, cx: &mut Cx<State>, app_name: &str, released_for_s: u32) -> El {
    let t = tok(cx);
    let busy = s.viewers.meetings.release_busy;
    row()
        .key("meetings/release-prompt")
        .w_full()
        .items_start()
        .gap(12.0)
        .padding(12.0)
        .radius(radius::LG)
        .border(1.0, t.status_warning_border.alpha(0.5))
        .fill(t.status_warning_bg)
        .child(
            el().size(28.0, 28.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_1)
                .center()
                .child(icons::mic_off(14.0, t.status_warning_fg)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(format!(
                        "{app_name} stopped using the microphone ({released_for_s}s ago) \u{2014} Stop recording?"
                    ))
                    .font(text_sm(weight::MEDIUM))
                    .color(t.foreground),
                )
                .child(
                    text("You can stop now to start transcription and summary, or keep recording.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    button_with(
                        cx,
                        "Stop",
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                            .disabled(busy),
                    )
                    .key("meetings/release/stop")
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.viewers.meetings.release_busy = true;
                        store::stop_meeting(s, tx);
                    }),
                )
                .child(
                    button(cx, "Keep recording", ButtonVariant::Ghost, ButtonSize::Sm)
                        .key("meetings/release/keep")
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.meetings.release_prompt = None;
                        }),
                ),
        )
}
