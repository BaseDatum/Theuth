//! Meeting Control Center (`/meetings/:id`).
//!
//! Direct port of `crates/desktop/ui/src/routes/meetings.$id.tsx` and
//! `crates/desktop/ui/src/components/meeting/{ControlCenter,Summary,Note}.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{
    Color, Cursor, Cx, Drag, El, LoopSpec, Phase, ScrollSpec, Tx, col, el, row, spacer, text,
};
use rune_kit::Markdown;

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::new_chat::pickers::harness_glyph::theta_glyph;
use crate::theme::{radius, text_base, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit::kit;
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, InputProps, button, button_with,
    input_with,
};
use crate::viewers::meetings::{
    actions, bar, brief_column, detection_banner, event_switcher, meeting_list, project_chip,
    review, store,
};
use crate::wire::types::{
    MeetingManifest, MeetingState, OracleDisposition, PostStage, Track, Utterance,
};

/// Frozen seam signature: renders `/meetings/:id` (`ControlCenter`).
pub fn view(s: &State, cx: &mut Cx<State>, meeting_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let host_back = host.clone();

    let Some(manifest) = m.manifests.get(meeting_id) else {
        if let Some(err) = m.detail_errors.get(meeting_id) {
            let mid_retry = meeting_id.to_owned();
            return col()
                .key(format!("meetings/cc/err/{meeting_id}"))
                .w_full()
                .h_full()
                .center()
                .gap(10.0)
                .padding(24.0)
                .fill(t.background)
                .child(icons::circle_alert(22.0, t.destructive))
                .child(
                    text(format!("Failed to load meeting: {err}"))
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            button(cx, "Back to meetings", ButtonVariant::Outline, ButtonSize::Sm)
                                .key("meetings/cc/err-back")
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    navigate_in_host(s, &host_back, "/meetings", tx);
                                }),
                        )
                        .child(
                            button(cx, "Retry", ButtonVariant::Default, ButtonSize::Sm)
                                .key("meetings/cc/err-retry")
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    store::fetch_meeting_bundle(s, &mid_retry);
                                }),
                        ),
                );
        }
        return col()
            .key(format!("meetings/cc/loading/{meeting_id}"))
            .w_full()
            .h_full()
            .center()
            .gap(8.0)
            .fill(t.background)
            .child(
                icons::loader_circle(18.0, t.muted_foreground)
                    .looping(LoopSpec::rotation(1.0).essential(true)),
            )
            .child(
                text("Loading meeting…")
                    .font(text_sm(weight::NORMAL))
                    .color(t.muted_foreground),
            );
    };

    let is_live = m.is_live_meeting(meeting_id)
        || matches!(
            manifest.state,
            MeetingState::Starting
                | MeetingState::Recording
                | MeetingState::Paused
                | MeetingState::Stopping
        );

    let title_str = manifest
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| manifest.event.as_ref().map(|e| e.title.as_str()))
        .unwrap_or(&manifest.id)
        .to_owned();

    let briefs_count = if is_live && !m.briefs.is_empty() {
        m.briefs.len()
    } else {
        m.meeting_briefs.get(meeting_id).map_or(0, Vec::len)
    };

    // Oracle counters when oracle decisions were recorded
    let oracle_badge = if is_live && !m.oracle_decisions.is_empty() {
        let skipped = m
            .oracle_decisions
            .iter()
            .filter(|d| matches!(d.disposition, OracleDisposition::Skip))
            .count();
        let brief_hits = m
            .oracle_decisions
            .iter()
            .filter(|d| matches!(d.disposition, OracleDisposition::Brief { .. }))
            .count();
        Some(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .h(22.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(icons::zap(11.0, t.fg_accent))
                .child(
                    text(format!("{brief_hits} cached \u{00B7} {skipped} skipped"))
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        )
    } else {
        None
    };

    // Header bar
    let session_id_jump = manifest.session.clone();
    let mut header = row()
        .key(format!("meetings/cc/header/{meeting_id}"))
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .px(14.0)
        .py(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .fill(t.background)
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::chevron_left(15.0, t.foreground)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .a11y_label("Back to meetings"),
            )
            .key("meetings/cc/back")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_back, "/meetings", tx);
            }),
        )
        .child(
            text(title_str)
                .font(text_sm(weight::SEMIBOLD))
                .color(t.foreground)
                .truncate(),
        )
        .child(meeting_list::state_pill(cx, &manifest.state))
        .child(event_switcher::view_for_meeting(s, cx, meeting_id))
        .child(project_chip::view(s, cx, meeting_id));

    if let Some(ob) = oracle_badge {
        header = header.child(ob);
    }

    header = header
        .child(spacer())
        .child(actions::view_with_host(s, cx, meeting_id, host))
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::panel_left(13.0, t.foreground),
                    text: format!("Briefs \u{00B7} {briefs_count}"),
                },
                ButtonProps::new(
                    if m.briefs_panel_open {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::Xs,
                ),
            )
            .key("meetings/cc/toggle-briefs")
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.briefs_panel_open = !s.viewers.meetings.briefs_panel_open;
            }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::external_link(12.0, t.muted_foreground),
                    text: "Session".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
            )
            .key("meetings/cc/open-session")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate(s, Route::Session(session_id_jump.clone()), tx);
            }),
        );

    // Optional alert banners strip (ReleasePrompt, Inferred Project, Capture warning, Degradations, LifecycleStrip)
    let mut banners = col().w_full().gap(6.0);
    let mut has_banners = false;

    if let Some(rel) = detection_banner::view_with_host(s, cx, host) {
        has_banners = true;
        banners = banners.child(rel);
    }

    // Auto-filed inferred project chip banner
    if manifest.project_source.as_deref() == Some("inferred")
        && !m.inferred_chip_dismissed.contains(meeting_id)
    {
        if let Some(proj) = &manifest.project {
            has_banners = true;
            let mid_ok = meeting_id.to_owned();
            let proj_ok = proj.clone();
            let mid_clear = meeting_id.to_owned();
            banners = banners.child(
                row()
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(12.0)
                    .py(7.0)
                    .radius(radius::MD)
                    .fill(t.status_info_bg)
                    .border(1.0, t.status_info_border.alpha(0.45))
                    .child(
                        text(format!("Auto-filed under project \"{proj}\""))
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_info_fg)
                            .grow(1.0),
                    )
                    .child(
                        button(cx, "Confirm", ButtonVariant::Outline, ButtonSize::Xs)
                            .key("meetings/cc/inferred-confirm")
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                store::set_meeting_project(
                                    s,
                                    mid_ok.clone(),
                                    Some(proj_ok.clone()),
                                );
                            }),
                    )
                    .child(
                        button(cx, "Unfile", ButtonVariant::Ghost, ButtonSize::Xs)
                            .key("meetings/cc/inferred-clear")
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                store::set_meeting_project(s, mid_clear.clone(), None);
                            }),
                    ),
            );
        }
    }

    // Live capture warning
    if is_live {
        if let Some(cap) = &m.capture {
            if let Some((severe, msg)) = store::capture_warning_message(cap) {
                has_banners = true;
                banners = banners.child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(8.0)
                        .px(12.0)
                        .py(7.0)
                        .radius(radius::MD)
                        .fill(if severe {
                            t.status_danger_bg
                        } else {
                            t.status_warning_bg
                        })
                        .border(
                            1.0,
                            if severe {
                                t.status_danger_border.alpha(0.5)
                            } else {
                                t.status_warning_border.alpha(0.5)
                            },
                        )
                        .child(icons::alert_triangle(
                            14.0,
                            if severe {
                                t.status_danger_fg
                            } else {
                                t.status_warning_fg
                            },
                        ))
                        .child(
                            text(msg)
                                .font(text_xs(weight::MEDIUM))
                                .color(if severe {
                                    t.status_danger_fg
                                } else {
                                    t.status_warning_fg
                                })
                                .grow(1.0),
                        ),
                );
            }
        }
    }

    // Degradations strip
    let degradations = if is_live && !m.degraded.is_empty() {
        m.degraded.as_slice()
    } else {
        manifest.degraded.as_slice()
    };
    if !degradations.is_empty() {
        has_banners = true;
        let labels: Vec<String> = degradations.iter().map(store::degradation_label).collect();
        banners = banners.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(6.0)
                .radius(radius::MD)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.4))
                .child(icons::alert_triangle(13.0, t.status_warning_fg))
                .child(
                    text(labels.join(" \u{00B7} "))
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_warning_fg)
                        .grow(1.0),
                ),
        );
    }

    // LifecycleStrip (post / review / summarizing / done / failed)
    if !is_live && manifest.state != MeetingState::Idle {
        has_banners = true;
        banners = banners.child(lifecycle_strip(s, cx, meeting_id, manifest));
    }

    // Center column top pane (LiveLog vs Summary + Review)
    let center_top = if is_live {
        live_top_pane(s, cx, meeting_id)
    } else {
        completed_top_pane(s, cx, meeting_id, manifest)
    };

    let ratio = m.center_top_ratio.clamp(0.28, 0.80);

    // Embedded live session chat bottom pane (`ControlCenter.tsx:293`)
    let session_pane = col()
        .key(format!("meetings/cc/session-wrap/{}", manifest.session))
        .w_full()
        .grow(1.0 - ratio)
        .h(0.0)
        .min_h(140.0)
        .min_w(0.0)
        .px(10.0)
        .pt(6.0)
        .pb(10.0)
        .clip_soft(0.0)
        .child(
            col()
                .key(format!("meetings/cc/session/{}", manifest.session))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .radius(radius::LG)
                .border(1.0, t.border_subtle)
                .fill(t.bg_page)
                .clip_soft(0.0)
                .child(crate::session::view_live_session(
                    s,
                    cx,
                    &manifest.session,
                    "meeting-session",
                    false,
                    false,
                )),
        );

    // Horizontal drag splitter between top transcript/review and bottom chat session
    let (_, win_h) = cx.window_size();
    let usable_h = (win_h - 150.0).max(280.0);
    let h_splitter = el()
        .key("meetings/cc/h-splitter")
        .w_full()
        .h(5.0)
        .shrink_by(0.0)
        .fill(t.border_subtle.alpha(0.4))
        .hover_fill(t.fg_accent.alpha(0.45))
        .cursor(Cursor::ResizeRow)
        .on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| match d.phase {
            Phase::Down => {
                s.viewers.meetings.drag_start_val = s.viewers.meetings.center_top_ratio;
            }
            Phase::Move | Phase::Up => {
                let delta_ratio = d.dy / usable_h.max(200.0);
                s.viewers.meetings.center_top_ratio =
                    (s.viewers.meetings.drag_start_val + delta_ratio).clamp(0.28, 0.80);
            }
        });

    let center_col = col()
        .key(format!("meetings/cc/center/{meeting_id}"))
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .min_w(280.0)
        .clip_soft(0.0)
        .child(
            center_top
                .grow(ratio)
                .h(0.0)
                .min_h(120.0)
                .min_w(0.0)
                .clip_soft(0.0),
        )
        .child(h_splitter)
        .child(session_pane);

    // 3-column desktop body: [BriefColumn | Center | NotePane]
    let mut body_row = row()
        .key(format!("meetings/cc/body/{meeting_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0);

    if m.briefs_panel_open {
        let left_resize = el()
            .key("meetings/cc/briefs-resize")
            .w(4.0)
            .h_full()
            .fill(Color::TRANSPARENT)
            .hover_fill(t.fg_accent.alpha(0.45))
            .cursor(Cursor::ResizeColumn)
            .on_drag(|s: &mut State, d: &mut Drag, _tx: &mut Tx| match d.phase {
                Phase::Down => {
                    s.viewers.meetings.drag_start_val = s.viewers.meetings.briefs_panel_width;
                }
                Phase::Move | Phase::Up => {
                    s.viewers.meetings.briefs_panel_width =
                        (s.viewers.meetings.drag_start_val + d.dx).clamp(190.0, 480.0);
                }
            });
        body_row = body_row
            .child(brief_column::view_with_host(s, cx, meeting_id, host))
            .child(left_resize);
    }

    body_row = body_row.child(center_col);

    // Right MeetingNote pane when `manifest.note` is present and viewport is wide enough.
    let (win_w, _) = cx.window_size();
    if let Some(note_doc_id) = &manifest.note {
        if win_w >= 1020.0 {
            let right_resize = el()
                .key("meetings/cc/note-resize")
                .w(4.0)
                .h_full()
                .fill(Color::TRANSPARENT)
                .hover_fill(t.fg_accent.alpha(0.45))
                .cursor(Cursor::ResizeColumn)
                .on_drag(|s: &mut State, d: &mut Drag, _tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        s.viewers.meetings.drag_start_val = s.viewers.meetings.note_panel_width;
                    }
                    Phase::Move | Phase::Up => {
                        s.viewers.meetings.note_panel_width =
                            (s.viewers.meetings.drag_start_val - d.dx).clamp(260.0, 560.0);
                    }
                });
            let note_col = col()
                .key(format!("meetings/cc/note/{note_doc_id}"))
                .w(m.note_panel_width.clamp(260.0, 560.0))
                .h_full()
                .min_h(0.0)
                .border_sides([0.0, 0.0, 0.0, 1.0], t.border)
                .child(crate::viewers::notes::note_page::view_embedded(
                    s,
                    cx,
                    note_doc_id,
                    Some(meeting_id),
                    host,
                ));
            body_row = body_row.child(right_resize).child(note_col);
        }
    }

    let mut page = col()
        .key(format!("meetings/cc/page/{meeting_id}"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.background)
        .child(header);

    if has_banners {
        page = page.child(
            banners
                .px(14.0)
                .py(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle),
        );
    }

    page.child(body_row)
}

fn live_top_pane(s: &State, cx: &mut Cx<State>, meeting_id: &str) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;

    let utterances = if m.active_meeting.as_deref() == Some(meeting_id) {
        m.utterances.as_slice()
    } else {
        m.live_logs
            .get(meeting_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    };

    let mut log_col = col()
        .key(format!("meetings/live-log/{meeting_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .gap(6.0)
        .padding(12.0)
        .scroll(ScrollSpec::default());

    if utterances.is_empty() && m.partial_mic.is_none() && m.partial_system.is_none() {
        log_col = log_col.child(
            text("Listening… live transcript will appear here as speech arrives.")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .padding(8.0),
        );
    } else {
        for (idx, u) in utterances.iter().enumerate() {
            log_col = log_col.child(utterance_row(cx, u, false, idx));
        }
        if let Some(pm) = &m.partial_mic {
            log_col = log_col.child(utterance_row(cx, pm, true, 100_001));
        }
        if let Some(ps) = &m.partial_system {
            log_col = log_col.child(utterance_row(cx, ps, true, 100_002));
        }
    }

    // Typed live request input (`MeetingRequest`) with ThetaGlyph submit button.
    let req_busy = m.request_busy;
    let can_send = !req_busy && !m.request_edit.text.trim().is_empty();
    let req_bar = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.5))
        .child(
            input_with(
                cx,
                format!("meetings/live/request/{meeting_id}"),
                &m.request_edit,
                InputProps::default()
                    .placeholder("Ask the meeting assistant (e.g. look up that ticket)…")
                    .disabled(req_busy),
            )
            .on_edit(|s: &mut State| &mut s.viewers.meetings.request_edit)
            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.request_draft = s.viewers.meetings.request_edit.text.clone();
            })
            .on_submit(|s: &mut State, _tx: &mut Tx| {
                store::send_live_request(s);
            })
            .grow(1.0)
            .min_w(0.0),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: if req_busy {
                        icons::loader_circle(13.0, t.primary_foreground)
                            .looping(LoopSpec::rotation(1.0).essential(true))
                    } else {
                        theta_glyph(13.0, t.primary_foreground)
                    },
                    text: "Ask".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm).disabled(!can_send),
            )
            .key("meetings/live/request-submit")
            .on_press(|s: &mut State, _tx: &mut Tx| {
                store::send_live_request(s);
            }),
        );

    col()
        .w_full()
        .min_h(0.0)
        .min_w(0.0)
        .child(bar::view(s, cx, meeting_id))
        .child(log_col)
        .child(req_bar)
}

fn utterance_row(cx: &Cx<State>, u: &Utterance, partial: bool, idx: usize) -> El {
    let t = tok(cx);
    let speaker_label = match u.track {
        Track::Mic => "Me".to_owned(),
        Track::System => u
            .speaker
            .as_deref()
            .unwrap_or("Them")
            .to_owned(),
    };
    let badge_col = match u.track {
        Track::Mic => t.fg_accent,
        Track::System => t.chart_1,
    };

    let mut r = row()
        .key(format!("meetings/live/u/{idx}/{}", u.t0_ms))
        .w_full()
        .items_start()
        .gap(8.0)
        .child(
            text(store::hhmmss(u.t0_ms))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.muted_foreground)
                .w(60.0),
        )
        .child(
            row()
                .items_center()
                .px(6.0)
                .h(18.0)
                .radius(4.0)
                .fill(badge_col.alpha(0.14))
                .child(
                    text(speaker_label)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.foreground),
                ),
        )
        .child(
            text(u.text.clone())
                .font(text_sm(weight::NORMAL))
                .color(if partial {
                    t.muted_foreground
                } else {
                    t.foreground
                })
                .grow(1.0)
                .min_w(0.0),
        );

    if partial {
        r = r.opacity(0.75);
    }
    r
}

fn completed_top_pane(
    s: &State,
    cx: &mut Cx<State>,
    meeting_id: &str,
    manifest: &MeetingManifest,
) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;

    let mut top_col = col()
        .key(format!("meetings/cc/post-top/{meeting_id}"))
        .w_full()
        .min_h(0.0)
        .min_w(0.0)
        .gap(12.0)
        .padding(14.0)
        .scroll(ScrollSpec::default());

    // Summary markdown card when available (`Summary.tsx:15` — omitted once a linked Note owns the summary)
    if manifest.note.is_none()
        && manifest.state == MeetingState::Done
        && let Some(summary_md) = m.summaries.get(meeting_id)
    {
        let k = kit(cx);
        top_col = top_col.child(
            col()
                .key(format!("meetings/cc/summary/{meeting_id}"))
                .w_full()
                .gap(8.0)
                .padding(14.0)
                .radius(radius::LG)
                .fill(t.card)
                .border(1.0, t.border)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(6.0)
                        .child(
                            text("Summary")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.muted_foreground),
                        )
                        .child(spacer())
                        .child(
                            button(cx, "Copy summary", ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("meetings/cc/copy-summary/{meeting_id}"))
                                .on_press({
                                    let md = summary_md.clone();
                                    move |s: &mut State, tx: &mut Tx| {
                                        tx.copy(md.clone());
                                        store::push_toast(
                                            s,
                                            crate::status::NoticeKind::Info,
                                            "Summary copied",
                                        );
                                    }
                                }),
                        ),
                )
                .child(Markdown::new(summary_md).build(&k)),
        );
    }

    // Transcript review section
    if matches!(
        manifest.state,
        MeetingState::Review | MeetingState::Summarizing | MeetingState::Done
    ) {
        top_col = top_col.child(review::view(s, cx, meeting_id));
    } else if matches!(manifest.state, MeetingState::Post(_)) {
        top_col = top_col.child(
            row()
                .w_full()
                .items_center()
                .justify_center()
                .gap(8.0)
                .py(36.0)
                .child(
                    icons::loader_circle(16.0, t.fg_accent)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                )
                .child(
                    text(format!(
                        "{}… ({}%)",
                        store::state_label(&manifest.state),
                        m.post_pct
                    ))
                    .font(text_sm(weight::MEDIUM))
                    .color(t.muted_foreground),
                ),
        );
    }

    // Recording manifest metadata footer
    if !manifest.tracks.is_empty() {
        let track_list: Vec<String> = manifest
            .tracks
            .iter()
            .map(|tf| format!("{} ({} Hz)", tf.file, tf.sample_rate))
            .collect();
        top_col = top_col.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .pt(8.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(icons::audio_lines(12.0, t.muted_foreground))
                .child(
                    text(format!(
                        "Recording: {} \u{00B7} {} \u{00B7} {}",
                        store::format_local_datetime(&manifest.started_at),
                        store::format_duration(manifest.duration_ms),
                        track_list.join(", ")
                    ))
                    .font(text_xs(weight::NORMAL))
                    .color(t.muted_foreground)
                    .truncate(),
                ),
        );
    }

    top_col
}

fn lifecycle_strip(
    s: &State,
    cx: &mut Cx<State>,
    meeting_id: &str,
    manifest: &MeetingManifest,
) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let steps = [
        "Transcribing",
        "Diarizing",
        "Aligning",
        "Review",
        "Summarizing",
        "Done",
    ];
    let current_idx: Option<usize> = match manifest.state {
        MeetingState::Post(PostStage::Transcribing) => Some(0),
        MeetingState::Post(PostStage::Diarizing) => Some(1),
        MeetingState::Post(PostStage::Aligning) => Some(2),
        MeetingState::Review => Some(3),
        MeetingState::Summarizing => Some(4),
        MeetingState::Done => Some(5),
        _ => None,
    };

    let mut strip = row()
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border);

    if manifest.state == MeetingState::Failed {
        let mid_retry = meeting_id.to_owned();
        let reason = manifest
            .failure
            .as_deref()
            .unwrap_or("Post-processing failed.");
        return strip
            .fill(t.status_danger_bg)
            .border(1.0, t.status_danger_border.alpha(0.5))
            .child(icons::circle_alert(14.0, t.status_danger_fg))
            .child(
                text(reason.to_owned())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.status_danger_fg)
                    .grow(1.0),
            )
            .child(
                button(cx, "Retry pipeline", ButtonVariant::Outline, ButtonSize::Xs)
                    .key("meetings/cc/lifecycle-retry")
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        store::retry_post_pipeline(s, mid_retry.clone());
                    }),
            );
    }

    for (idx, label) in steps.iter().enumerate() {
        let done = current_idx.is_some_and(|c| idx < c || (c == 5 && idx == 5));
        let active = current_idx == Some(idx) && idx < 5;
        let spinning = active && matches!(idx, 0 | 1 | 2 | 4);

        let icon = if done {
            icons::check(12.0, t.status_success_fg)
        } else if spinning {
            icons::loader_circle(12.0, t.fg_accent)
                .looping(LoopSpec::rotation(1.0).essential(true))
        } else if active {
            el().size(7.0, 7.0)
                .radius(radius::FULL)
                .fill(t.status_warning_fg)
        } else {
            el().size(6.0, 6.0)
                .radius(radius::FULL)
                .fill(t.border_strong)
        };

        strip = strip.child(
            row()
                .items_center()
                .gap(5.0)
                .child(icon)
                .child(
                    text(*label)
                        .font(text_xs(if active {
                            weight::SEMIBOLD
                        } else {
                            weight::NORMAL
                        }))
                        .color(if active {
                            t.foreground
                        } else if done {
                            t.fg_secondary
                        } else {
                            t.muted_foreground
                        }),
                ),
        );

        if idx + 1 < steps.len() {
            strip = strip.child(
                icons::chevron_right(11.0, t.muted_foreground.alpha(0.5)),
            );
        }
    }

    if matches!(manifest.state, MeetingState::Post(_)) && m.post_pct > 0 {
        let fill_w = ((m.post_pct as f32 / 100.0) * 80.0).clamp(4.0, 80.0);
        strip = strip.child(spacer()).child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    row()
                        .w(80.0)
                        .h(5.0)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2)
                        .clip_rounded(radius::FULL)
                        .child(
                            el().w(fill_w)
                                .h(5.0)
                                .radius(radius::FULL)
                                .fill(t.fg_accent),
                        ),
                )
                .child(
                    text(format!("{}%", m.post_pct))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    }

    strip
}
