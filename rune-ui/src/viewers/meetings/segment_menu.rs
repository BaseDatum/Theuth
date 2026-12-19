//! Per-segment transcript context menu (play, split words, edit, assign speaker, enroll, copy, send to chat).
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/SegmentMenu.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeSet;

use rune::{Align, Cx, El, Side, Tx, row};

use crate::app::State;
use crate::icons;
use crate::status::NoticeKind;
use crate::theme::tok;
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, DropdownSubProps, button_with, dropdown_menu_item, dropdown_menu_separator,
    dropdown_menu_sub, dropdown_menu_with,
};
use crate::viewers::meetings::store;
use crate::wire::types::{EditOp, EnrollTarget, MeetingState, Segment, SpeakerLabel};

/// Frozen seam signature: per-segment `⋯` action menu keyed by `meeting_id` and `segment_id`.
pub fn view(s: &State, cx: &mut Cx<State>, meeting_id: &str, segment_id: &str) -> El {
    let seg_num: u32 = segment_id.parse().unwrap_or(0);
    let Some(tr) = s.viewers.meetings.transcripts.get(meeting_id) else {
        return row();
    };
    let Some(seg) = tr.segments.iter().find(|sg| sg.id == seg_num) else {
        return row();
    };
    let editable = s
        .viewers
        .meetings
        .manifests
        .get(meeting_id)
        .is_some_and(|mf| mf.state == MeetingState::Review);
    view_for_segment(s, cx, meeting_id, seg, &tr.speakers, editable)
}

/// Full SegmentMenu builder used inside `Review` rows (supports Review-mode edits + Done-mode playback/enroll).
pub fn view_for_segment(
    s: &State,
    cx: &mut Cx<State>,
    meeting_id: &str,
    seg: &Segment,
    speakers: &[SpeakerLabel],
    editable: bool,
) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let menu_key = format!("meetings/seg-menu/{meeting_id}/{}", seg.id);
    let open = s.ui.is_open(&menu_key);
    let seg_id = seg.id;
    let is_playing = m.review_playing_seg == Some(seg_id);
    let is_words_open = m.review_words_seg == Some(seg_id);

    let mut entries: Vec<DropdownEntry> = Vec::new();

    // 1. Play / Stop segment audio
    {
        let mid = meeting_id.to_owned();
        let seg_clone = seg.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/play"),
            if is_playing {
                "Stop playback"
            } else {
                "Play segment"
            },
            DropdownMenuItemProps {
                icon: Some(if is_playing {
                    icons::square(13.0, t.foreground)
                } else {
                    icons::play(13.0, t.foreground)
                }),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, _tx: &mut Tx| {
                store::request_segment_audio(s, mid.clone(), &seg_clone);
            },
        )));
    }

    // 2. Review-only editing actions: Edit text, Split at a word / Hide words
    if editable {
        let seg_text = seg.text.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/edit"),
            "Edit text",
            DropdownMenuItemProps {
                icon: Some(icons::pencil(13.0, t.muted_foreground)),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.review_editing_seg = Some(seg_id);
                s.viewers.meetings.review_edit_text.replace_text(&seg_text);
                s.viewers.meetings.review_words_seg = None;
                s.viewers.meetings.bump_review();
            },
        )));

        if seg.words.len() >= 2 {
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/words"),
                if is_words_open {
                    "Hide words"
                } else {
                    "Split at a word"
                },
                DropdownMenuItemProps::default(),
                move |s: &mut State, _tx: &mut Tx| {
                    if s.viewers.meetings.review_words_seg == Some(seg_id) {
                        s.viewers.meetings.review_words_seg = None;
                    } else {
                        s.viewers.meetings.review_words_seg = Some(seg_id);
                        s.viewers.meetings.review_editing_seg = None;
                    }
                    s.viewers.meetings.bump_review();
                },
            )));
        }
    }

    // 3. Copy text & Send quote to chat
    {
        let copy_txt = seg.text.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/copy"),
            "Copy text",
            DropdownMenuItemProps {
                icon: Some(icons::copy(13.0, t.muted_foreground)),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, tx: &mut Tx| {
                tx.copy(copy_txt.clone());
                store::push_toast(s, NoticeKind::Info, "Segment text copied");
            },
        )));
    }

    {
        let sp_name = speakers
            .iter()
            .find(|sp| sp.id == seg.speaker)
            .map(|sp| sp.name.clone())
            .unwrap_or_else(|| seg.speaker.clone());
        let stamp = store::hhmmss(seg.t0_ms);
        let quote = format!("> [{stamp}] {sp_name}: {}\n\n", seg.text.trim());
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/quote"),
            "Send to chat",
            DropdownMenuItemProps {
                icon: Some(icons::send(13.0, t.muted_foreground)),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, tx: &mut Tx| {
                let mut existing = s.composer.editor.text.clone();
                if !existing.is_empty() && !existing.ends_with('\n') {
                    existing.push('\n');
                }
                existing.push_str(&quote);
                s.composer.editor.replace_text(&existing);
                store::push_toast(s, NoticeKind::Info, "Added quote to chat composer");
                if matches!(s.route, crate::app::Route::View(_)) {
                    crate::app::navigate(s, crate::app::Route::NewChat, tx);
                }
            },
        )));
    }

    // 4. Assign speaker submenu (Review only)
    if editable && !speakers.is_empty() {
        entries.push(DropdownEntry::Separator);
        let mut sp_entries: Vec<DropdownEntry> = Vec::new();
        for sp in speakers {
            let is_cur = sp.id == seg.speaker;
            let mid = meeting_id.to_owned();
            let sp_id = sp.id.clone();
            sp_entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/assign/{}", sp.id),
                sp.name.clone(),
                DropdownMenuItemProps {
                    disabled: is_cur,
                    icon: if is_cur {
                        Some(icons::check(13.0, t.fg_accent))
                    } else {
                        Some(icons::user(13.0, t.muted_foreground))
                    },
                    ..DropdownMenuItemProps::default()
                },
                move |s: &mut State, _tx: &mut Tx| {
                    store::edit_transcript(
                        s,
                        mid.clone(),
                        vec![EditOp::Relabel {
                            segments: vec![seg_id],
                            speaker: sp_id.clone(),
                        }],
                    );
                },
            )));
        }
        entries.push(DropdownEntry::Item(dropdown_menu_sub(
            s,
            cx,
            &menu_key,
            format!("{menu_key}/sub-assign"),
            "Assign speaker",
            sp_entries,
            DropdownSubProps::default(),
        )));
    }

    // 5. Voice enrollment actions (Enroll as new / Add to enrolled speaker)
    entries.push(DropdownEntry::Separator);
    let mut single = BTreeSet::new();
    single.insert(seg_id);
    let enroll_check = s
        .viewers
        .meetings
        .transcripts
        .get(meeting_id)
        .map(|tr| store::can_enroll(&tr.segments, &single))
        .unwrap_or(Err("Transcript unavailable"));

    match enroll_check {
        Ok(speech_ms) => {
            let mid = meeting_id.to_owned();
            let default_name = speakers
                .iter()
                .find(|sp| sp.id == seg.speaker)
                .map(|sp| sp.name.clone())
                .filter(|n| !n.starts_with("Speaker "))
                .unwrap_or_default();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/enroll-new"),
                "Enroll as new speaker…",
                DropdownMenuItemProps {
                    icon: Some(icons::mic(13.0, t.muted_foreground)),
                    ..DropdownMenuItemProps::default()
                },
                move |s: &mut State, _tx: &mut Tx| {
                    let init = if default_name.is_empty() {
                        None
                    } else {
                        Some(default_name.as_str())
                    };
                    store::open_enroll_dialog(s, &mid, vec![seg_id], speech_ms, init);
                },
            )));

            if !m.speakers.is_empty() {
                let mut prof_entries: Vec<DropdownEntry> = Vec::new();
                for prof in &m.speakers {
                    let mid_p = meeting_id.to_owned();
                    let pid = prof.id.clone();
                    let label = format!("{} ({}×)", prof.name, prof.samples);
                    prof_entries.push(DropdownEntry::Item(dropdown_menu_item(
                        cx,
                        &menu_key,
                        format!("{menu_key}/enroll-add/{}", prof.id),
                        label,
                        DropdownMenuItemProps::default(),
                        move |s: &mut State, _tx: &mut Tx| {
                            store::enroll_segments(
                                s,
                                mid_p.clone(),
                                vec![seg_id],
                                EnrollTarget::Existing {
                                    profile: pid.clone(),
                                },
                                false,
                            );
                        },
                    )));
                }
                entries.push(DropdownEntry::Item(dropdown_menu_sub(
                    s,
                    cx,
                    &menu_key,
                    format!("{menu_key}/sub-enroll-add"),
                    "Add to enrolled speaker",
                    prof_entries,
                    DropdownSubProps::default(),
                )));
            }
        }
        Err(reason) => {
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/enroll-disabled"),
                format!("Enroll unavailable: {reason}"),
                DropdownMenuItemProps {
                    disabled: true,
                    ..DropdownMenuItemProps::default()
                },
                |_s: &mut State, _tx: &mut Tx| {},
            )));
        }
    }

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        button_with(
            cx,
            ButtonContent::Icon(icons::more_horizontal(14.0, t.muted_foreground)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .a11y_label("Segment actions"),
        ),
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(196.0),
    )
}
