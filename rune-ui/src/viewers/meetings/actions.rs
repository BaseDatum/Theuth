//! Meeting header action buttons (Done reviewing, Summarize, Re-run post, Export, Send to chat, Delete).
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/MeetingActions.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::rc::Rc;

use rune::{Align, Cx, El, LoopSpec, Side, Tx, col, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::status::NoticeKind;
use crate::theme::{text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps,
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps, button,
    button_with, dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
    dropdown_menu_item, dropdown_menu_separator, dropdown_menu_with,
};
use crate::viewers::meetings::store;
use crate::wire::types::{EditOp, MeetingState};

/// Frozen seam signature: renders the meeting header action buttons for `meeting_id`.
pub fn view(s: &State, cx: &mut Cx<State>, meeting_id: &str) -> El {
    view_with_host(s, cx, meeting_id, &ViewHost::FullWindow)
}

/// Host-aware meeting header action buttons + confirmation dialogs.
pub fn view_with_host(s: &State, cx: &mut Cx<State>, meeting_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let Some(manifest) = m.manifests.get(meeting_id) else {
        return row().key(format!("meetings/actions/empty/{meeting_id}"));
    };
    let state = &manifest.state;
    let transcript = m.transcripts.get(meeting_id);
    let summary = m.summaries.get(meeting_id);
    let busy = m.detail_action_busy.is_some();

    let mut actions_row = row()
        .key(format!("meetings/actions/{meeting_id}"))
        .items_center()
        .gap(6.0);

    // State-driven primary actions matching `MeetingActions.tsx`.
    if *state == MeetingState::Review {
        if let Some(reviewed_at) = transcript.and_then(|tr| tr.reviewed_at.as_deref()) {
            let hm = store::format_local_hm(reviewed_at);
            actions_row = actions_row.child(
                row()
                    .items_center()
                    .gap(4.0)
                    .px(6.0)
                    .child(icons::check(12.0, t.status_success_fg))
                    .child(
                        text(if hm.is_empty() {
                            "Reviewed".to_owned()
                        } else {
                            format!("Reviewed {hm}")
                        })
                        .font(text_xs(weight::MEDIUM))
                        .color(t.muted_foreground),
                    ),
            );
        } else {
            let mid = meeting_id.to_owned();
            actions_row = actions_row.child(
                button_with(
                    cx,
                    "Done reviewing",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
                )
                .key(format!("meetings/actions/reviewed/{meeting_id}"))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    store::edit_transcript(s, mid.clone(), vec![EditOp::Reviewed]);
                }),
            );
        }

        let mid_sum = meeting_id.to_owned();
        let sum_busy = m.detail_action_busy.as_deref() == Some("summarize");
        actions_row = actions_row.child(
            button_with(
                cx,
                if sum_busy {
                    ButtonContent::IconText {
                        icon: icons::loader_circle(12.0, t.primary_foreground)
                            .looping(LoopSpec::rotation(1.0).essential(true)),
                        text: "Summarizing…".to_owned(),
                    }
                } else {
                    ButtonContent::Text("Summarize".to_owned())
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs).disabled(busy),
            )
            .key(format!("meetings/actions/summarize/{meeting_id}"))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::summarize_meeting(s, mid_sum.clone());
            }),
        );
    } else if *state == MeetingState::Done && summary.is_none() {
        let mid_sum = meeting_id.to_owned();
        actions_row = actions_row.child(
            button_with(
                cx,
                "Retry summary",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
            )
            .key(format!("meetings/actions/retry-summary/{meeting_id}"))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::summarize_meeting(s, mid_sum.clone());
            }),
        );
    } else if *state == MeetingState::Failed {
        let mid_retry = meeting_id.to_owned();
        actions_row = actions_row.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::refresh_cw(12.0, t.foreground),
                    text: "Retry".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
            )
            .key(format!("meetings/actions/retry/{meeting_id}"))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                store::retry_post_pipeline(s, mid_retry.clone());
            }),
        );
    }

    // Export markdown (copies full formatted markdown to clipboard).
    if matches!(
        state,
        MeetingState::Review | MeetingState::Summarizing | MeetingState::Done
    ) {
        let mid_exp = meeting_id.to_owned();
        actions_row = actions_row.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::download(12.0, t.foreground),
                    text: "Export".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .a11y_label("Export markdown"),
            )
            .key(format!("meetings/actions/export/{meeting_id}"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(mf) = s.viewers.meetings.manifests.get(&mid_exp) {
                    let md = store::format_meeting_markdown(
                        mf,
                        s.viewers.meetings.summaries.get(&mid_exp).map(String::as_str),
                        s.viewers.meetings.transcripts.get(&mid_exp),
                    );
                    tx.copy(md);
                    store::push_toast(
                        s,
                        NoticeKind::Done,
                        "Meeting markdown copied to clipboard",
                    );
                }
            }),
        );
    }

    // Send / Attach meeting to chat.
    {
        let mid_chat = meeting_id.to_owned();
        let title_chat = manifest
            .title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| manifest.event.as_ref().map(|e| e.title.clone()))
            .unwrap_or_else(|| manifest.id.clone());
        let meta_chat = store::format_local_datetime(&manifest.started_at);
        actions_row = actions_row.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::paperclip(12.0, t.foreground),
                    text: "Send to chat".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
            )
            .key(format!("meetings/actions/send-chat/{meeting_id}"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                store::attach_meeting_to_chat(s, &mid_chat, &title_chat, &meta_chat, tx);
            }),
        );
    }

    // Overflow `⋯` menu: Re-run post pipeline, Copy link, Delete meeting…
    let menu_key = format!("meetings/actions/more/{meeting_id}");
    let open = s.ui.is_open(&menu_key);
    let mut entries: Vec<DropdownEntry> = Vec::new();

    if matches!(state, MeetingState::Review | MeetingState::Done | MeetingState::Failed) {
        let mid_rerun = meeting_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/rerun"),
            "Re-run post pipeline…",
            DropdownMenuItemProps {
                icon: Some(icons::refresh_cw(14.0, t.muted_foreground)),
                disabled: busy,
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.detail_rerun_confirm = Some(mid_rerun.clone());
            },
        )));
    }

    {
        let link_path = format!("/meetings/{meeting_id}");
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/copy-link"),
            "Copy link",
            DropdownMenuItemProps {
                icon: Some(icons::copy(14.0, t.muted_foreground)),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, tx: &mut Tx| {
                tx.copy(link_path.clone());
                store::push_toast(s, NoticeKind::Info, "Meeting link copied");
            },
        )));
    }

    let is_live = m.is_live_meeting(meeting_id);
    if !is_live {
        entries.push(DropdownEntry::Separator);
        let mid_del = meeting_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/delete"),
            "Delete meeting…",
            DropdownMenuItemProps {
                variant: DropdownItemVariant::Destructive,
                icon: Some(icons::trash_2(14.0, t.destructive)),
                disabled: busy,
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.detail_delete_confirm = Some(mid_del.clone());
            },
        )));
    }

    let more_menu = dropdown_menu_with(
        cx,
        menu_key,
        open,
        button_with(
            cx,
            ButtonContent::Icon(icons::more_horizontal(14.0, t.muted_foreground)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .a11y_label("More meeting actions"),
        ),
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(184.0),
    );

    actions_row = actions_row.child(more_menu);

    // Re-run post pipeline confirm dialog
    let rerun_open = m.detail_rerun_confirm.as_deref() == Some(meeting_id);
    let mid_rerun_go = meeting_id.to_owned();
    let rerun_dialog = dialog_with(
        cx,
        format!("meetings/actions/rerun-dialog/{meeting_id}"),
        rerun_open,
        col()
            .w_full()
            .gap(16.0)
            .child(dialog_header(vec![
                dialog_title(cx, None, "Re-run post pipeline?"),
                dialog_description(
                    cx,
                    None,
                    "This re-transcribes and re-diarizes the audio tracks from scratch. Any manual transcript edits will be replaced.",
                ),
            ]))
            .child(dialog_footer(
                cx,
                vec![
                    button(cx, "Cancel", ButtonVariant::Outline, ButtonSize::Sm)
                        .key("meetings/rerun/cancel")
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.meetings.detail_rerun_confirm = None;
                        }),
                    button(cx, "Re-run", ButtonVariant::Destructive, ButtonSize::Sm)
                        .key("meetings/rerun/confirm")
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            store::retry_post_pipeline(s, mid_rerun_go.clone());
                        }),
                ],
                DialogFooterProps::default(),
            )),
        DialogProps {
            max_width: 440.0,
            on_close: Some(Rc::new(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.detail_rerun_confirm = None;
            })),
            ..DialogProps::default()
        },
    );

    // Delete meeting confirm dialog
    let del_open = m.detail_delete_confirm.as_deref() == Some(meeting_id);
    let mid_del_go = meeting_id.to_owned();
    let host_del = host.clone();
    let del_dialog = dialog_with(
        cx,
        format!("meetings/actions/delete-dialog/{meeting_id}"),
        del_open,
        col()
            .w_full()
            .gap(16.0)
            .child(dialog_header(vec![
                dialog_title(cx, None, "Delete meeting?"),
                dialog_description(
                    cx,
                    None,
                    "This permanently deletes the audio tracks, transcript, summary, and agent session for this meeting.",
                ),
            ]))
            .child(dialog_footer(
                cx,
                vec![
                    button(cx, "Cancel", ButtonVariant::Outline, ButtonSize::Sm)
                        .key("meetings/delete/cancel")
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.meetings.detail_delete_confirm = None;
                        }),
                    button(cx, "Delete", ButtonVariant::Destructive, ButtonSize::Sm)
                        .key("meetings/delete/confirm")
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            store::delete_meeting(s, mid_del_go.clone(), Some(host_del.clone()));
                        }),
                ],
                DialogFooterProps::default(),
            )),
        DialogProps {
            max_width: 440.0,
            on_close: Some(Rc::new(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.detail_delete_confirm = None;
            })),
            ..DialogProps::default()
        },
    );

    actions_row.child(rerun_dialog).child(del_dialog)
}
