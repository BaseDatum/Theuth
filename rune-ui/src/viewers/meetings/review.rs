//! Completed meeting transcript review view.
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/Review.tsx`.
//! Uses `El::virtual_rows` for long transcripts and `.items_start()` on segment rows so
//! checkbox, timestamp, and speaker badge pin to line 1.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::borrow::Cow;
use std::collections::BTreeMap;

use rune::{
    Align, Color, Cursor, Cx, El, LoopSpec, Mods, ScrollSpec, Side, Tx, col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, radius, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, InputProps, button, button_with, dropdown_menu_item, dropdown_menu_with,
    input_with,
};
use crate::viewers::meetings::{enroll_dialog, segment_menu, store};
use crate::wire::types::{
    EditOp, EnrollTarget, MeetingState, Segment, SpeakerLabel, Suggestion, SuggestionSource, Track,
};

/// Frozen seam signature: renders the transcript Review pane for `meeting_id`.
pub fn view(s: &State, cx: &mut Cx<State>, meeting_id: &str) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let Some(tr) = m.transcripts.get(meeting_id) else {
        return row()
            .key(format!("meetings/review/loading/{meeting_id}"))
            .w_full()
            .items_center()
            .gap(8.0)
            .padding(16.0)
            .child(
                icons::loader_circle(14.0, t.muted_foreground)
                    .looping(LoopSpec::rotation(1.0).essential(true)),
            )
            .child(
                text("Loading transcript…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.muted_foreground),
            );
    };

    let manifest = m.manifests.get(meeting_id);
    let editable = manifest.is_some_and(|mf| mf.state == MeetingState::Review);

    let mut root = col()
        .key(format!("meetings/review/{meeting_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .gap(10.0);

    // 1. Non-diarized note banner
    if !tr.diarized {
        if let Some(note) = &tr.note {
            root = root.child(
                row()
                    .w_full()
                    .items_start()
                    .gap(8.0)
                    .padding(10.0)
                    .radius(radius::MD)
                    .fill(t.status_info_bg)
                    .border(1.0, t.status_info_border.alpha(0.45))
                    .child(icons::circle_alert(14.0, t.status_info_fg))
                    .child(
                        text(note.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.status_info_fg)
                            .grow(1.0),
                    ),
            );
        }
    }

    // 2. Echo stats "Did you use speakers (not headphones)?" prompt
    if let Some(stats) = manifest.and_then(|mf| mf.stats.as_ref()) {
        if stats.speakers.is_none() && stats.echo_dupes > 0 {
            let mid_yes = meeting_id.to_owned();
            let mid_no = meeting_id.to_owned();
            root = root.child(
                row()
                    .w_full()
                    .items_center()
                    .gap(10.0)
                    .padding(10.0)
                    .radius(radius::MD)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border)
                    .child(icons::volume_2(14.0, t.muted_foreground))
                    .child(
                        text("Did you use speakers (not headphones) for this call?")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.foreground)
                            .grow(1.0),
                    )
                    .child(
                        button(cx, "Speakers", ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("meetings/review/speakers-yes/{meeting_id}"))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                store::set_meeting_speakers_used(s, mid_yes.clone(), true);
                            }),
                    )
                    .child(
                        button(cx, "Headphones", ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("meetings/review/speakers-no/{meeting_id}"))
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                store::set_meeting_speakers_used(s, mid_no.clone(), false);
                            }),
                    ),
            );
        }
    }

    // 3. Speaker legend + Suggest names button
    let mut speaker_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for seg in &tr.segments {
        *speaker_counts.entry(seg.speaker.as_str()).or_insert(0) += 1;
    }

    let suggest_loading = m.suggestions_loading.contains(meeting_id);
    let mid_suggest = meeting_id.to_owned();
    let mut legend_row = row().w_full().items_center().flex_wrap().gap(6.0);
    for (idx, sp) in tr.speakers.iter().enumerate() {
        let count = speaker_counts.get(sp.id.as_str()).copied().unwrap_or(0);
        legend_row = legend_row.child(speaker_legend_chip(
            s,
            cx,
            meeting_id,
            sp,
            idx,
            count,
            editable,
        ));
    }
    if editable {
        legend_row = legend_row.child(
            button_with(
                cx,
                if suggest_loading {
                    ButtonContent::IconText {
                        icon: icons::loader_circle(12.0, t.foreground)
                            .looping(LoopSpec::rotation(1.0).essential(true)),
                        text: "Suggesting…".to_owned(),
                    }
                } else {
                    ButtonContent::IconText {
                        icon: icons::zap(12.0, t.fg_accent),
                        text: "Suggest names".to_owned(),
                    }
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .disabled(suggest_loading || m.review_busy),
            )
            .key(format!("meetings/review/suggest/{meeting_id}"))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::fetch_suggestions(s, &mid_suggest);
            }),
        );
    }
    root = root.child(legend_row);

    // 4. SuggestionRow cards
    if let Some(sugs) = m.suggestions.get(meeting_id) {
        let dismissed = m.suggestions_dismissed.get(meeting_id);
        let visible_sugs: Vec<&Suggestion> = sugs
            .iter()
            .filter(|sg| {
                !dismissed.is_some_and(|set| set.contains(&format!("{}:{}", sg.label, sg.name)))
            })
            .collect();
        if !visible_sugs.is_empty() {
            let mut sug_col = col().w_full().gap(6.0);
            for sg in visible_sugs {
                sug_col = sug_col.child(suggestion_row(s, cx, meeting_id, sg, &tr.speakers));
            }
            root = root.child(sug_col);
        }
    }

    // 5. Filter pills (`All` + per speaker) + Search within transcript
    let mut filter_bar = row().w_full().items_center().flex_wrap().gap(6.0);
    let all_active = m.review_speaker_filter.is_none();
    filter_bar = filter_bar.child(filter_pill(
        cx,
        format!("meetings/review/filter/all/{meeting_id}"),
        &format!("All ({})", tr.segments.len()),
        all_active,
        |s, _tx| {
            s.viewers.meetings.review_speaker_filter = None;
            s.viewers.meetings.bump_review();
        },
    ));
    for sp in &tr.speakers {
        let cnt = speaker_counts.get(sp.id.as_str()).copied().unwrap_or(0);
        let active = m.review_speaker_filter.as_deref() == Some(sp.id.as_str());
        let sp_id = sp.id.clone();
        filter_bar = filter_bar.child(filter_pill(
            cx,
            format!("meetings/review/filter/{meeting_id}/{}", sp.id),
            &format!("{} ({cnt})", sp.name),
            active,
            move |s, _tx| {
                if s.viewers.meetings.review_speaker_filter.as_deref() == Some(sp_id.as_str()) {
                    s.viewers.meetings.review_speaker_filter = None;
                } else {
                    s.viewers.meetings.review_speaker_filter = Some(sp_id.clone());
                }
                s.viewers.meetings.bump_review();
            },
        ));
    }

    let search_q = m.review_search.text.trim().to_lowercase();
    let search_box = row()
        .items_center()
        .gap(6.0)
        .w(220.0)
        .child(icons::search(13.0, t.muted_foreground))
        .child(
            input_with(
                cx,
                format!("meetings/review/search/{meeting_id}"),
                &m.review_search,
                InputProps::default().placeholder("Search transcript…"),
            )
            .on_edit(|s: &mut State| &mut s.viewers.meetings.review_search)
            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.bump_review();
            })
            .grow(1.0)
            .min_w(0.0),
        );
    filter_bar = filter_bar.child(spacer()).child(search_box);
    root = root.child(filter_bar);

    // 6. Sticky multi-select action bar when >= 1 segment is selected
    if !m.review_selected.is_empty() {
        root = root.child(selection_bar(s, cx, meeting_id, tr, editable));
    }

    // 7. Inline review error banner
    if let Some(err) = &m.review_error {
        root = root.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(8.0)
                .radius(radius::MD)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.5))
                .child(icons::circle_alert(13.0, t.status_danger_fg))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_danger_fg)
                        .grow(1.0),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::x(12.0, t.status_danger_fg)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .a11y_label("Dismiss error"),
                    )
                    .key("meetings/review/dismiss-err")
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.meetings.review_error = None;
                    }),
                ),
        );
    }

    // 8. Compute filtered segment indices & render virtualized transcript rows.
    let visible_indices: Vec<usize> = tr
        .segments
        .iter()
        .enumerate()
        .filter(|(_, seg)| {
            if let Some(ref sp_f) = m.review_speaker_filter {
                if &seg.speaker != sp_f {
                    return false;
                }
            }
            if !search_q.is_empty() {
                let sp_name = tr
                    .speakers
                    .iter()
                    .find(|sp| sp.id == seg.speaker)
                    .map(|sp| sp.name.to_lowercase())
                    .unwrap_or_default();
                if !seg.text.to_lowercase().contains(&search_q) && !sp_name.contains(&search_q) {
                    return false;
                }
            }
            true
        })
        .map(|(i, _)| i)
        .collect();

    if visible_indices.is_empty() {
        root = root.child(
            text(if tr.segments.is_empty() {
                "No transcript segments."
            } else {
                "No transcript segments match that filter."
            })
            .font(text_sm(weight::NORMAL))
            .color(t.muted_foreground)
            .padding(20.0),
        );
    } else {
        let dark = cx.system_dark();
        let mid_v = meeting_id.to_owned();
        let mid_k = meeting_id.to_owned();
        let indices_k = visible_indices.clone();
        let indices_b = visible_indices.clone();
        let count = visible_indices.len();
        let rev_ver = m.review_version;

        // Keep SegmentMenu popovers mounted for interactive editing on the active segment rows.
        // We capture `t` and `dark` for the virtual row builder closure.
        let list = col()
            .key(format!("meetings/review/vscroll/{meeting_id}/{rev_ver}"))
            .w_full()
            .grow(1.0)
            .min_h(180.0)
            .min_w(0.0)
            .radius(radius::MD)
            .border(1.0, t.border)
            .fill(t.card)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key(format!("meetings/review/vlist/{meeting_id}/{rev_ver}"))
                    .w_full()
                    .min_w(0.0)
                    .growth(rune::GrowthSpec::default())
                    .virtual_rows(
                        count,
                        56.0,
                        move |st: &State, i: usize| {
                            let seg_id = indices_k
                                .get(i)
                                .and_then(|&idx| {
                                    st.viewers
                                        .meetings
                                        .transcripts
                                        .get(&mid_k)
                                        .and_then(|tr| tr.segments.get(idx))
                                        .map(|seg| seg.id)
                                })
                                .unwrap_or(i as u32);
                            Cow::Owned(format!("meetings/seg/{mid_k}/{seg_id}"))
                        },
                        move |st: &State, i: usize| {
                            let Some(&seg_idx) = indices_b.get(i) else {
                                return el();
                            };
                            let Some(tr) = st.viewers.meetings.transcripts.get(&mid_v) else {
                                return el();
                            };
                            let Some(seg) = tr.segments.get(seg_idx) else {
                                return el();
                            };
                            segment_row_virtual(st, t, dark, &mid_v, tr, seg, editable, i > 0)
                        },
                    ),
            );
        root = root.child(list);

        // Render an active SegmentMenu popover bar when a segment row's `⋯` is opened.
        // (For rows with an open menu key, we mount the full `SegmentMenu` below.)
        for &seg_idx in &visible_indices {
            if let Some(seg) = tr.segments.get(seg_idx) {
                let mk = format!("meetings/seg-menu/{meeting_id}/{}", seg.id);
                if s.ui.is_open(&mk) {
                    root = root.child(segment_menu::view_for_segment(
                        s,
                        cx,
                        meeting_id,
                        seg,
                        &tr.speakers,
                        editable,
                    ));
                }
            }
        }
    }

    if let Some(enroll_dlg) = enroll_dialog::view(s, cx) {
        root = root.child(enroll_dlg);
    }

    root
}

fn speaker_color(t: &Tok, speaker_id: &str, index: usize) -> Color {
    if speaker_id == "me" {
        return t.fg_accent;
    }
    match index % 8 {
        0 => t.chart_1,
        1 => t.chart_2,
        2 => t.chart_3,
        3 => t.chart_4,
        4 => t.chart_5,
        5 => t.chart_6,
        6 => t.chart_7,
        _ => t.chart_8,
    }
}

fn speaker_legend_chip(
    s: &State,
    cx: &mut Cx<State>,
    meeting_id: &str,
    sp: &SpeakerLabel,
    idx: usize,
    seg_count: usize,
    editable: bool,
) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let dot_col = speaker_color(t, &sp.id, idx);
    let is_renaming = m.review_renaming_speaker.as_deref() == Some(sp.id.as_str());
    let is_enrolling = m.review_enrolling_speaker.as_deref() == Some(sp.id.as_str());

    if is_renaming {
        let mid = meeting_id.to_owned();
        let sp_id = sp.id.clone();
        return row()
            .key(format!("meetings/review/sp-rename/{meeting_id}/{}", sp.id))
            .items_center()
            .gap(4.0)
            .padding(4.0)
            .radius(radius::MD)
            .border(1.0, t.fg_accent)
            .fill(t.bg_layer_1)
            .child(
                input_with(
                    cx,
                    format!("meetings/review/sp-rename-input/{meeting_id}/{}", sp.id),
                    &m.review_rename_text,
                    InputProps::default()
                        .placeholder("Speaker name")
                        .autofocus(true),
                )
                .on_edit(|s: &mut State| &mut s.viewers.meetings.review_rename_text)
                .w(130.0),
            )
            .child(
                button(cx, "Save", ButtonVariant::Default, ButtonSize::Xs)
                    .key(format!("meetings/review/sp-rename-save/{}", sp.id))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let name = s.viewers.meetings.review_rename_text.text.trim().to_owned();
                        if !name.is_empty() {
                            store::edit_transcript(
                                s,
                                mid.clone(),
                                vec![EditOp::Rename {
                                    speaker: sp_id.clone(),
                                    name,
                                }],
                            );
                        } else {
                            s.viewers.meetings.review_renaming_speaker = None;
                        }
                    }),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::x(12.0, t.muted_foreground)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                )
                .key(format!("meetings/review/sp-rename-cancel/{}", sp.id))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.meetings.review_renaming_speaker = None;
                }),
            );
    }

    if is_enrolling {
        let mid = meeting_id.to_owned();
        let sp_id = sp.id.clone();
        return row()
            .key(format!("meetings/review/sp-enroll/{meeting_id}/{}", sp.id))
            .items_center()
            .gap(4.0)
            .padding(4.0)
            .radius(radius::MD)
            .border(1.0, t.fg_accent)
            .fill(t.bg_layer_1)
            .child(
                input_with(
                    cx,
                    format!("meetings/review/sp-enroll-input/{meeting_id}/{}", sp.id),
                    &m.review_enroll_speaker_name,
                    InputProps::default()
                        .placeholder("Profile name")
                        .autofocus(true),
                )
                .on_edit(|s: &mut State| &mut s.viewers.meetings.review_enroll_speaker_name)
                .w(130.0),
            )
            .child(
                button(cx, "Enroll", ButtonVariant::Default, ButtonSize::Xs)
                    .key(format!("meetings/review/sp-enroll-save/{}", sp.id))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let name = s
                            .viewers
                            .meetings
                            .review_enroll_speaker_name
                            .text
                            .trim()
                            .to_owned();
                        if !name.is_empty() {
                            store::edit_transcript(
                                s,
                                mid.clone(),
                                vec![EditOp::Enroll {
                                    speaker: sp_id.clone(),
                                    name,
                                    entity: None,
                                }],
                            );
                        } else {
                            s.viewers.meetings.review_enrolling_speaker = None;
                        }
                    }),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::x(12.0, t.muted_foreground)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                )
                .key(format!("meetings/review/sp-enroll-cancel/{}", sp.id))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.meetings.review_enrolling_speaker = None;
                }),
            );
    }

    let mut chip = row()
        .key(format!("meetings/review/sp-chip/{meeting_id}/{}", sp.id))
        .items_center()
        .gap(6.0)
        .px(8.0)
        .py(4.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border)
        .child(el().size(8.0, 8.0).radius(radius::FULL).fill(dot_col))
        .child(
            text(sp.name.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            text(format!("{seg_count}"))
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );

    if sp.profile.is_some() {
        chip = chip.child(
            text("enrolled")
                .font(text_xs(weight::NORMAL))
                .color(t.status_success_fg),
        );
    }

    if editable {
        let sp_id = sp.id.clone();
        let sp_name = sp.name.clone();
        chip = chip.child(
            button_with(
                cx,
                ButtonContent::Icon(icons::pencil(11.0, t.muted_foreground)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .a11y_label("Rename speaker"),
            )
            .key(format!("meetings/review/sp-edit/{}", sp.id))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.review_renaming_speaker = Some(sp_id.clone());
                s.viewers.meetings.review_rename_text.replace_text(&sp_name);
                s.viewers.meetings.review_enrolling_speaker = None;
            }),
        );

        if sp.id != "me" && sp.profile.is_none() {
            if let Some(prop) = &sp.proposed {
                let mid_acc = meeting_id.to_owned();
                let sp_acc = sp.id.clone();
                let prop_name = prop.name.clone();
                chip = chip.child(
                    button(
                        cx,
                        format!("Accept {} ({:.0}%)", prop.name, prop.score * 100.0),
                        ButtonVariant::Secondary,
                        ButtonSize::Xs,
                    )
                    .key(format!("meetings/review/sp-accept-prop/{}", sp.id))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        store::edit_transcript(
                            s,
                            mid_acc.clone(),
                            vec![EditOp::Enroll {
                                speaker: sp_acc.clone(),
                                name: prop_name.clone(),
                                entity: None,
                            }],
                        );
                    }),
                );
            } else {
                let sp_en = sp.id.clone();
                let sp_en_name = if sp.name.starts_with("Speaker ") {
                    String::new()
                } else {
                    sp.name.clone()
                };
                chip = chip.child(
                    button(cx, "Enroll", ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("meetings/review/sp-start-enroll/{}", sp.id))
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.viewers.meetings.review_enrolling_speaker = Some(sp_en.clone());
                            s.viewers
                                .meetings
                                .review_enroll_speaker_name
                                .replace_text(&sp_en_name);
                            s.viewers.meetings.review_renaming_speaker = None;
                        }),
                );
            }
        }
    }

    chip
}

fn suggestion_row(
    _s: &State,
    cx: &mut Cx<State>,
    meeting_id: &str,
    sg: &Suggestion,
    speakers: &[SpeakerLabel],
) -> El {
    let t = tok(cx);
    let label_name = speakers
        .iter()
        .find(|sp| sp.id == sg.label)
        .map(|sp| sp.name.as_str())
        .unwrap_or(&sg.label);
    let is_warning = sg.source == SuggestionSource::Warning;
    let pct = (sg.confidence.clamp(0.0, 1.0) * 100.0).round() as u32;
    let meter_w = (sg.confidence.clamp(0.0, 1.0) * 48.0).max(4.0);

    let mid_acc = meeting_id.to_owned();
    let sg_label = sg.label.clone();
    let sg_name = sg.name.clone();
    let sg_profile = sg.profile.clone();

    let mid_dis = meeting_id.to_owned();
    let dismiss_key = format!("{}:{}", sg.label, sg.name);

    let mut r = row()
        .key(format!(
            "meetings/review/sug/{meeting_id}/{}/{}",
            sg.label, sg.name
        ))
        .w_full()
        .items_center()
        .gap(10.0)
        .px(10.0)
        .py(8.0)
        .radius(radius::MD)
        .fill(if is_warning {
            t.status_warning_bg
        } else {
            t.bg_layer_1
        })
        .border(
            1.0,
            if is_warning {
                t.status_warning_border.alpha(0.5)
            } else {
                t.border
            },
        );

    if is_warning {
        r = r.child(icons::alert_triangle(14.0, t.status_warning_fg)).child(
            text(sg.evidence.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.status_warning_fg)
                .grow(1.0),
        );
    } else {
        r = r
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(
                                text(format!("{label_name} \u{2192} {}", sg.name))
                                    .font(text_xs(weight::SEMIBOLD))
                                    .color(t.foreground),
                            )
                            .child(
                                row()
                                    .w(48.0)
                                    .h(4.0)
                                    .radius(radius::FULL)
                                    .fill(t.bg_layer_2)
                                    .clip_rounded(radius::FULL)
                                    .child(
                                        el().w(meter_w)
                                            .h(4.0)
                                            .radius(radius::FULL)
                                            .fill(t.fg_accent),
                                    ),
                            )
                            .child(
                                text(format!("{pct}%"))
                                    .font(text_xs_mono(weight::NORMAL))
                                    .color(t.muted_foreground),
                            ),
                    )
                    .child(
                        text(sg.evidence.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.muted_foreground),
                    ),
            )
            .child(
                button(cx, "Accept", ButtonVariant::Default, ButtonSize::Xs)
                    .key(format!("meetings/review/sug-acc/{}/{}", sg.label, sg.name))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let op = if sg_profile.is_some() {
                            EditOp::Enroll {
                                speaker: sg_label.clone(),
                                name: sg_name.clone(),
                                entity: None,
                            }
                        } else {
                            EditOp::Rename {
                                speaker: sg_label.clone(),
                                name: sg_name.clone(),
                            }
                        };
                        store::edit_transcript(s, mid_acc.clone(), vec![op]);
                        s.viewers
                            .meetings
                            .suggestions_dismissed
                            .entry(mid_acc.clone())
                            .or_default()
                            .insert(format!("{}:{}", sg_label, sg_name));
                    }),
            );
    }

    r.child(
        button(cx, "Not them", ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("meetings/review/sug-dis/{}/{}", sg.label, sg.name))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.viewers
                    .meetings
                    .suggestions_dismissed
                    .entry(mid_dis.clone())
                    .or_default()
                    .insert(dismiss_key.clone());
            }),
    )
}

fn selection_bar(
    s: &State,
    cx: &mut Cx<State>,
    meeting_id: &str,
    tr: &crate::wire::types::MeetingTranscript,
    editable: bool,
) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let count = m.review_selected.len();
    let selected_ids: Vec<u32> = tr
        .segments
        .iter()
        .filter(|seg| m.review_selected.contains(&seg.id))
        .map(|seg| seg.id)
        .collect();
    let total_ms: u64 = tr
        .segments
        .iter()
        .filter(|seg| m.review_selected.contains(&seg.id))
        .map(|seg| seg.t1_ms.saturating_sub(seg.t0_ms))
        .sum();
    let enroll_res = store::can_enroll(&tr.segments, &m.review_selected);
    let merge_ids = store::can_merge(&tr.segments, &m.review_selected);

    let mut bar = row()
        .key(format!("meetings/review/sel-bar/{meeting_id}"))
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .px(10.0)
        .py(8.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.fg_accent.alpha(0.6))
        .child(
            text(format!(
                "{count} selected \u{00B7} {}",
                store::format_speech_ms(total_ms)
            ))
            .font(text_xs(weight::SEMIBOLD))
            .color(t.foreground),
        )
        .child(spacer());

    // Enroll as new…
    let mid_en = meeting_id.to_owned();
    let segs_en = selected_ids.clone();
    let enroll_ok = enroll_res.ok();
    bar = bar.child(
        button_with(
            cx,
            "Enroll as new…",
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                .disabled(enroll_ok.is_none() || m.review_busy),
        )
        .key("meetings/review/sel/enroll-new")
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if let Some(ms) = enroll_ok {
                store::open_enroll_dialog(s, &mid_en, segs_en.clone(), ms, None);
            }
        }),
    );

    // Add to enrolled profile dropdown
    if !m.speakers.is_empty() && enroll_ok.is_some() {
        let mk = format!("meetings/review/sel-add/{meeting_id}");
        let open = s.ui.is_open(&mk);
        let mut entries = Vec::new();
        for prof in &m.speakers {
            let mid_p = meeting_id.to_owned();
            let segs_p = selected_ids.clone();
            let pid = prof.id.clone();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &mk,
                format!("{mk}/{}", prof.id),
                format!("{} ({}×)", prof.name, prof.samples),
                DropdownMenuItemProps::default(),
                move |s: &mut State, _tx: &mut Tx| {
                    store::enroll_segments(
                        s,
                        mid_p.clone(),
                        segs_p.clone(),
                        EnrollTarget::Existing {
                            profile: pid.clone(),
                        },
                        false,
                    );
                },
            )));
        }
        bar = bar.child(dropdown_menu_with(
            cx,
            mk,
            open,
            button(cx, "Add to \u{25BE}", ButtonVariant::Outline, ButtonSize::Xs),
            entries,
            DropdownMenuProps::default()
                .side(Side::Bottom)
                .align(Align::End),
        ));
    }

    // Relabel -> speaker dropdown (Review only)
    if editable && !tr.speakers.is_empty() {
        let mk = format!("meetings/review/sel-relabel/{meeting_id}");
        let open = s.ui.is_open(&mk);
        let mut entries = Vec::new();
        for sp in &tr.speakers {
            let mid_r = meeting_id.to_owned();
            let segs_r = selected_ids.clone();
            let sp_id = sp.id.clone();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &mk,
                format!("{mk}/{}", sp.id),
                sp.name.clone(),
                DropdownMenuItemProps::default(),
                move |s: &mut State, _tx: &mut Tx| {
                    store::edit_transcript(
                        s,
                        mid_r.clone(),
                        vec![EditOp::Relabel {
                            segments: segs_r.clone(),
                            speaker: sp_id.clone(),
                        }],
                    );
                },
            )));
        }
        bar = bar.child(dropdown_menu_with(
            cx,
            mk,
            open,
            button(cx, "Relabel \u{2192}", ButtonVariant::Outline, ButtonSize::Xs),
            entries,
            DropdownMenuProps::default()
                .side(Side::Bottom)
                .align(Align::End),
        ));
    }

    // Merge contiguous segments (Review only)
    if editable {
        let mid_m = meeting_id.to_owned();
        let can_m = merge_ids.is_some();
        bar = bar.child(
            button_with(
                cx,
                "Merge",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .disabled(!can_m || m.review_busy),
            )
            .key("meetings/review/sel/merge")
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if let Some(ids) = &merge_ids {
                    store::edit_transcript(
                        s,
                        mid_m.clone(),
                        vec![EditOp::Merge {
                            segments: ids.clone(),
                        }],
                    );
                }
            }),
        );
    }

    bar.child(
        button(cx, "Clear", ButtonVariant::Ghost, ButtonSize::Xs)
            .key("meetings/review/sel/clear")
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.review_selected.clear();
                s.viewers.meetings.review_anchor = None;
                s.viewers.meetings.bump_review();
            }),
    )
}

fn filter_pill(
    cx: &Cx<State>,
    key: String,
    label: &str,
    active: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    row()
        .key(key)
        .items_center()
        .px(9.0)
        .h(24.0)
        .radius(radius::FULL)
        .border(1.0, if active { t.primary } else { t.border })
        .fill(if active { t.primary } else { t.bg_layer_1 })
        .hover_fill(if active {
            t.primary.alpha(0.9)
        } else {
            t.accent.alpha(0.55)
        })
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_press)
        .child(
            text(label.to_owned())
                .font(text_xs(weight::MEDIUM))
                .color(if active {
                    t.primary_foreground
                } else {
                    t.muted_foreground
                }),
        )
}

/// Virtualized transcript segment row (`items_start()` pins checkbox, timestamp, and speaker badge to line 1).
#[allow(clippy::too_many_arguments)]
fn segment_row_virtual(
    s: &State,
    t: &Tok,
    _dark: bool,
    meeting_id: &str,
    tr: &crate::wire::types::MeetingTranscript,
    seg: &Segment,
    editable: bool,
    border_top: bool,
) -> El {
    let m = &s.viewers.meetings;
    let seg_id = seg.id;
    let selected = m.review_selected.contains(&seg_id);
    let is_editing = m.review_editing_seg == Some(seg_id);
    let is_words = m.review_words_seg == Some(seg_id);
    let is_playing = m.review_playing_seg == Some(seg_id);
    let is_play_loading = m.review_playing_loading == Some(seg_id);

    let sp_idx = tr
        .speakers
        .iter()
        .position(|sp| sp.id == seg.speaker)
        .unwrap_or(0);
    let sp_name = tr
        .speakers
        .get(sp_idx)
        .map(|sp| sp.name.as_str())
        .unwrap_or(&seg.speaker);
    let sp_col = speaker_color(t, &seg.speaker, sp_idx);

    // Checkbox (click toggles, Shift+click selects inclusive range)
    let mid_cb = meeting_id.to_owned();
    let mid_cb_shift = meeting_id.to_owned();
    let checkbox = el()
        .key(format!("meetings/seg/cb/{meeting_id}/{seg_id}"))
        .size(16.0, 16.0)
        .mt(2.0)
        .radius(4.0)
        .border(1.0, if selected { t.primary } else { t.border_strong })
        .fill(if selected { t.primary } else { Color::TRANSPARENT })
        .center()
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let segs = s
                .viewers
                .meetings
                .transcripts
                .get(&mid_cb)
                .map(|tr| tr.segments.clone())
                .unwrap_or_default();
            let mm = &mut s.viewers.meetings;
            store::toggle_select(
                &segs,
                &mut mm.review_selected,
                &mut mm.review_anchor,
                seg_id,
                false,
            );
            mm.bump_review();
        })
        .on_press_with(Mods::SHIFT, move |s: &mut State, _tx: &mut Tx| {
            let segs = s
                .viewers
                .meetings
                .transcripts
                .get(&mid_cb_shift)
                .map(|tr| tr.segments.clone())
                .unwrap_or_default();
            let mm = &mut s.viewers.meetings;
            store::toggle_select(
                &segs,
                &mut mm.review_selected,
                &mut mm.review_anchor,
                seg_id,
                true,
            );
            mm.bump_review();
        })
        .child(if selected {
            icons::check(11.0, t.primary_foreground)
        } else {
            el().size(0.0, 0.0)
        });

    // Playable timestamp pill
    let mid_play = meeting_id.to_owned();
    let seg_play = seg.clone();
    let play_icon = if is_play_loading {
        icons::loader_circle(11.0, t.fg_accent).looping(LoopSpec::rotation(1.0).essential(true))
    } else if is_playing {
        icons::square(10.0, t.fg_accent)
    } else {
        icons::play(10.0, t.muted_foreground)
    };
    let ts_btn = row()
        .key(format!("meetings/seg/ts/{meeting_id}/{seg_id}"))
        .items_center()
        .gap(4.0)
        .px(5.0)
        .h(20.0)
        .radius(4.0)
        .hover_fill(t.accent.alpha(0.6))
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            store::request_segment_audio(s, mid_play.clone(), &seg_play);
        })
        .child(play_icon)
        .child(
            text(store::hhmmss(seg.t0_ms))
                .font(text_xs_mono(weight::NORMAL))
                .color(if is_playing {
                    t.fg_accent
                } else {
                    t.muted_foreground
                }),
        );

    // Speaker badge
    let sp_badge = row()
        .items_center()
        .gap(5.0)
        .w(104.0)
        .h(20.0)
        .px(6.0)
        .radius(4.0)
        .fill(sp_col.alpha(0.14))
        .child(el().size(6.0, 6.0).radius(radius::FULL).fill(sp_col))
        .child(
            text(sp_name.to_owned())
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground)
                .truncate(),
        );

    // Segment text body (inline edit / word-split / plain text)
    let body = if is_editing {
        let mid_save = meeting_id.to_owned();
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(6.0)
            .child(
                rune::text_input(&m.review_edit_text, text_sm(weight::NORMAL))
                    .on_edit(|s: &mut State| &mut s.viewers.meetings.review_edit_text)
                    .key(format!("meetings/seg/edit-input/{meeting_id}/{seg_id}"))
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(radius::SM)
                    .border(1.0, t.fg_accent)
                    .fill(t.background)
                    .color(t.foreground),
            )
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(
                        row()
                            .key(format!("meetings/seg/edit-save/{meeting_id}/{seg_id}"))
                            .px(10.0)
                            .h(24.0)
                            .items_center()
                            .radius(radius::SM)
                            .fill(t.primary)
                            .cursor(Cursor::Pointer)
                            .press_on_return()
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                let txt = s.viewers.meetings.review_edit_text.text.trim().to_owned();
                                if !txt.is_empty() {
                                    store::edit_transcript(
                                        s,
                                        mid_save.clone(),
                                        vec![EditOp::FixText {
                                            segment: seg_id,
                                            text: txt,
                                        }],
                                    );
                                } else {
                                    s.viewers.meetings.review_editing_seg = None;
                                    s.viewers.meetings.bump_review();
                                }
                            })
                            .child(
                                text("Save")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.primary_foreground),
                            ),
                    )
                    .child(
                        row()
                            .key(format!("meetings/seg/edit-cancel/{meeting_id}/{seg_id}"))
                            .px(8.0)
                            .h(24.0)
                            .items_center()
                            .radius(radius::SM)
                            .hover_fill(t.accent)
                            .cursor(Cursor::Pointer)
                            .press_on_return()
                            .on_press(|s: &mut State, _tx: &mut Tx| {
                                s.viewers.meetings.review_editing_seg = None;
                                s.viewers.meetings.bump_review();
                            })
                            .child(
                                text("Cancel")
                                    .font(text_xs(weight::NORMAL))
                                    .color(t.muted_foreground),
                            ),
                    ),
            )
    } else if is_words && seg.words.len() >= 2 {
        let mut wrow = row().grow(1.0).min_w(0.0).flex_wrap().gap(4.0);
        for (wi, w) in seg.words.iter().enumerate() {
            let can_split = wi > 0;
            let mid_sp = meeting_id.to_owned();
            let mut chip = row()
                .key(format!("meetings/seg/word/{meeting_id}/{seg_id}/{wi}"))
                .px(5.0)
                .py(2.0)
                .radius(4.0)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_1)
                .child(
                    text(w.text.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.foreground),
                );
            if can_split {
                chip = chip
                    .hover_fill(t.status_info_bg)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        store::edit_transcript(
                            s,
                            mid_sp.clone(),
                            vec![EditOp::Split {
                                segment: seg_id,
                                at_word: wi as u32,
                            }],
                        );
                    });
            }
            wrow = wrow.child(chip);
        }
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(4.0)
            .child(
                text("Click any word (after the first) to split this segment there:")
                    .w_full()
                    .min_w(0.0)
                    .wrap()
                    .font(text_xs(weight::NORMAL))
                    .color(t.muted_foreground),
            )
            .child(wrow)
    } else {
        let txt_el = text(seg.text.clone())
            .font(text_sm(weight::NORMAL))
            .color(t.foreground)
            .wrap()
            .grow(1.0)
            .min_w(0.0);
        if editable {
            let seg_txt = seg.text.clone();
            txt_el
                .cursor(Cursor::Text)
                .on_double_press(move |s: &mut State, _tx: &mut Tx| {
                    s.viewers.meetings.review_editing_seg = Some(seg_id);
                    s.viewers.meetings.review_edit_text.replace_text(&seg_txt);
                    s.viewers.meetings.review_words_seg = None;
                    s.viewers.meetings.bump_review();
                })
        } else {
            txt_el
        }
    };

    // Per-row `⋯` menu trigger button (opens SegmentMenu keyed `meetings/seg-menu/{mid}/{seg_id}`).
    let menu_key = format!("meetings/seg-menu/{meeting_id}/{seg_id}");
    let menu_btn = row()
        .key(format!("{menu_key}/trigger"))
        .size(24.0, 24.0)
        .center()
        .radius(radius::SM)
        .hover_fill(t.accent)
        .group_opacity(0.35, 1.0)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(&menu_key);
        })
        .child(icons::more_horizontal(14.0, t.muted_foreground));

    let mut row_el = row()
        .key(format!("meetings/seg/row/{meeting_id}/{seg_id}"))
        .hover_group()
        .w_full()
        .items_start()
        .gap(8.0)
        .px(12.0)
        .py(9.0)
        .fill(if selected {
            t.accent.alpha(0.35)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent.alpha(0.25))
        .child(checkbox)
        .child(ts_btn)
        .child(sp_badge)
        .child(body)
        .child(menu_btn);

    if border_top {
        row_el = row_el.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
    }
    row_el
}
