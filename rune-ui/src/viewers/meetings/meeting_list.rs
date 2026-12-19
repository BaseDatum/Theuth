//! Meetings index list (`/meetings`).
//!
//! Direct port of `crates/desktop/ui/src/routes/meetings.index.tsx` and
//! `crates/desktop/ui/src/components/meeting/MeetingList.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::rc::Rc;

use rune::{Align, Color, Cursor, Cx, El, LoopSpec, ScrollSpec, Side, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::status::NoticeKind;
use crate::theme::{radius, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps,
    DialogProps, DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps,
    InputProps, SelectEntry, SelectOption, SelectProps, SelectSize, badge, button, button_with,
    dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
    dropdown_menu_item, dropdown_menu_separator, dropdown_menu_with, input_with, select_with,
};
use crate::viewers::meetings::{detection_banner, project_chip, store};
use crate::wire::types::{MeetingState, MeetingSummary};

const ALL_PROJECTS: &str = "__all__";
const UNFILED_PROJECTS: &str = "__unfiled__";

/// Frozen seam signature: renders `/meetings` (`MeetingList`).
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let host_briefs = host.clone();
    let host_new = host.clone();
    let host_empty_new = host.clone();

    // Project filter select (`All projects`, `Unfiled`, plus each project).
    let mut proj_entries: Vec<SelectEntry> = vec![
        SelectEntry::Option(SelectOption::new(ALL_PROJECTS, "All projects")),
        SelectEntry::Option(SelectOption::new(UNFILED_PROJECTS, "Unfiled")),
    ];
    let projects = store::all_project_names(s);
    if !projects.is_empty() {
        proj_entries.push(SelectEntry::Separator);
        for p in &projects {
            proj_entries.push(SelectEntry::Option(SelectOption::new(p.clone(), p.clone())));
        }
    }
    let proj_filter = select_with(
        s,
        cx,
        "meetings/list/project-filter",
        Some(&m.list_project_filter),
        proj_entries,
        SelectProps {
            size: SelectSize::Sm,
            min_popup_width: 180.0,
            a11y_label: Some("Filter by project".to_owned()),
            ..SelectProps::default()
        },
        |s: &mut State, val: String, _tx: &mut Tx| {
            s.viewers.meetings.list_project_filter = val;
            store::fetch_list(s);
        },
    );

    let search_input = input_with(
        cx,
        "meetings/list/search",
        &m.list_search,
        InputProps::default().placeholder("Search meetings…"),
    )
    .on_edit(|s: &mut State| &mut s.viewers.meetings.list_search);

    let header = row()
        .key("meetings/list/header")
        .w_full()
        .items_center()
        .gap(10.0)
        .px(16.0)
        .py(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .fill(t.background)
        .child(
            row()
                .items_center()
                .gap(2.0)
                .padding(2.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2.alpha(0.5))
                .child(
                    row()
                        .key("meetings/tabs/meetings-active")
                        .items_center()
                        .px(10.0)
                        .h(26.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_1)
                        .child(
                            text("Meetings")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.foreground),
                        ),
                )
                .child(
                    row()
                        .key("meetings/tabs/briefs-link")
                        .items_center()
                        .px(10.0)
                        .h(26.0)
                        .radius(radius::SM)
                        .hover_fill(t.accent.alpha(0.5))
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            navigate_in_host(s, &host_briefs, "/meetings/briefs", tx);
                        })
                        .child(
                            text("Briefs")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.muted_foreground),
                        ),
                ),
        )
        .child(proj_filter)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .w(220.0)
                .child(icons::search(13.0, t.muted_foreground))
                .child(search_input.grow(1.0).min_w(0.0)),
        )
        .child(spacer())
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::plus(13.0, t.primary_foreground),
                    text: "New meeting".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm),
            )
            .key("meetings/list/new-btn")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_new, "/meetings/new", tx);
            }),
        );

    // Filter rows by project (`__unfiled__`) and search query.
    let q = m.list_search.text.trim().to_lowercase();
    let filtered: Vec<&MeetingSummary> = m
        .meetings
        .iter()
        .filter(|row| {
            if m.list_project_filter == UNFILED_PROJECTS && row.project.is_some() {
                return false;
            }
            if m.list_project_filter != ALL_PROJECTS
                && m.list_project_filter != UNFILED_PROJECTS
                && row.project.as_deref() != Some(m.list_project_filter.as_str())
            {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            let title_match = row
                .title
                .as_deref()
                .is_some_and(|t| t.to_lowercase().contains(&q));
            let proc_match = row.process_name.to_lowercase().contains(&q);
            let proj_match = row
                .project
                .as_deref()
                .is_some_and(|p| p.to_lowercase().contains(&q));
            let id_match = row.id.to_lowercase().contains(&q);
            title_match || proc_match || proj_match || id_match
        })
        .collect();

    let mut content = col().w_full().max_w(860.0).gap(12.0).padding(20.0);

    // DetectionBanner / ReleasePrompt
    if let Some(banner) = detection_banner::view_with_host(s, cx, host) {
        content = content.child(banner);
    }

    if let Some(err) = &m.list_error {
        content = content.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(12.0)
                .radius(radius::MD)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.5))
                .child(icons::circle_alert(14.0, t.status_danger_fg))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_danger_fg)
                        .grow(1.0),
                )
                .child(
                    button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Xs)
                        .key("meetings/list/retry")
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            store::fetch_list(s);
                        }),
                ),
        );
    } else if m.list_loading && m.meetings.is_empty() {
        content = content.child(
            row()
                .w_full()
                .items_center()
                .justify_center()
                .gap(8.0)
                .py(48.0)
                .child(
                    icons::loader_circle(16.0, t.muted_foreground)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                )
                .child(
                    text("Loading meetings…")
                        .font(text_sm(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    } else if filtered.is_empty() {
        let empty_msg = if !q.is_empty() || m.list_project_filter != ALL_PROJECTS {
            "No meetings match that filter."
        } else {
            "No meetings recorded yet."
        };
        content = content.child(
            col()
                .w_full()
                .items_center()
                .gap(12.0)
                .py(56.0)
                .child(icons::audio_lines(28.0, t.muted_foreground.alpha(0.6)))
                .child(
                    text(empty_msg)
                        .font(text_sm(weight::NORMAL))
                        .color(t.muted_foreground),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::mic(13.0, t.primary_foreground),
                            text: "Start meeting…".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm),
                    )
                    .key("meetings/list/empty-start")
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        navigate_in_host(s, &host_empty_new, "/meetings/new", tx);
                    }),
                ),
        );
    } else {
        let mut list_card = col()
            .w_full()
            .radius(radius::LG)
            .border(1.0, t.border)
            .fill(t.card)
            .clip_rounded(radius::LG);
        for (idx, item) in filtered.iter().enumerate() {
            list_card = list_card.child(meeting_row(s, cx, item, idx > 0, host));
        }
        content = content.child(list_card);
    }

    // Delete confirm dialog
    let del_target = m.list_delete_target.clone();
    let del_open = del_target.is_some();
    let del_busy = m.list_deleting;
    let del_id_confirm = del_target.clone().unwrap_or_default();
    let del_dialog = dialog_with(
        cx,
        "meetings/list/delete-dialog",
        del_open,
        col()
            .w_full()
            .gap(16.0)
            .child(dialog_header(vec![
                dialog_title(cx, None, "Delete meeting?"),
                dialog_description(
                    cx,
                    None,
                    "This permanently removes the recording, transcript, summary, and session.",
                ),
            ]))
            .child(dialog_footer(
                cx,
                vec![
                    button_with(
                        cx,
                        "Cancel",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .disabled(del_busy),
                    )
                    .key("meetings/list/del-cancel")
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.meetings.list_delete_target = None;
                    }),
                    button_with(
                        cx,
                        if del_busy { "Deleting…" } else { "Delete" },
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                            .disabled(del_busy),
                    )
                    .key("meetings/list/del-confirm")
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        if !del_id_confirm.is_empty() {
                            store::delete_meeting(s, del_id_confirm.clone(), None);
                        }
                    }),
                ],
                DialogFooterProps::default(),
            )),
        DialogProps {
            max_width: 440.0,
            on_close: Some(Rc::new(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.list_delete_target = None;
            })),
            ..DialogProps::default()
        },
    );

    col()
        .key("meetings/list/page")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.background)
        .child(header)
        .child(
            col()
                .key("meetings/list/scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec::vertical())
                .child(content),
        )
        .child(del_dialog)
}

fn meeting_row(
    s: &State,
    cx: &mut Cx<State>,
    item: &MeetingSummary,
    border_top: bool,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let is_live = m.is_live_meeting(&item.id)
        || matches!(
            item.state,
            MeetingState::Recording | MeetingState::Starting | MeetingState::Paused
        );
    let is_recording = item.state == MeetingState::Recording
        || (m.active_meeting.as_deref() == Some(item.id.as_str())
            && m.live_state == MeetingState::Recording);

    let title_str = item
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if !item.process_name.is_empty() {
                format!("Meeting ({})", item.process_name)
            } else {
                item.id.clone()
            }
        });
    let date_str = store::format_local_datetime(&item.started_at);
    let dur_str = if is_live && m.active_meeting.as_deref() == Some(item.id.as_str()) {
        store::mmss(m.current_elapsed_ms())
    } else {
        store::format_duration(item.duration_ms)
    };
    let speaker_count = m
        .transcripts
        .get(&item.id)
        .map(|tr| tr.speakers.len());

    let mut meta_parts = vec![date_str.clone()];
    if !item.process_name.is_empty() {
        meta_parts.push(item.process_name.clone());
    }
    if !dur_str.is_empty() {
        meta_parts.push(dur_str);
    }
    if let Some(sc) = speaker_count {
        meta_parts.push(format!(
            "{sc} speaker{}",
            if sc == 1 { "" } else { "s" }
        ));
    }

    let status_pill = state_pill(cx, &item.state);

    let mid_open = item.id.clone();
    let host_open = host.clone();
    let main_col = col()
        .key(format!("meetings/row/open/{}", item.id))
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            navigate_in_host(s, &host_open, &format!("/meetings/{mid_open}"), tx);
        })
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(if is_recording {
                    el().size(7.0, 7.0)
                        .radius(radius::FULL)
                        .fill(t.status_danger_fg)
                        .looping(LoopSpec::opacity(1.4, 0.0, 0.35, 1.0).essential(true))
                } else {
                    el().size(0.0, 0.0)
                })
                .child(
                    text(title_str.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground)
                        .truncate(),
                )
                .child(status_pill),
        )
        .child(
            text(meta_parts.join(" \u{00B7} "))
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .truncate(),
        );

    let mid_attach = item.id.clone();
    let title_attach = title_str.clone();
    let date_attach = date_str.clone();
    let mid_del = item.id.clone();

    let menu_key = format!("meetings/row/menu/{}", item.id);
    let menu_open = s.ui.is_open(&menu_key);
    let mid_menu_open = item.id.clone();
    let host_menu_open = host.clone();
    let mid_menu_attach = item.id.clone();
    let title_menu_attach = title_str.clone();
    let date_menu_attach = date_str.clone();
    let link_copy = format!("/meetings/{}", item.id);
    let mid_menu_del = item.id.clone();

    let mut menu_entries = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/open"),
            "Open meeting",
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_menu_open, &format!("/meetings/{mid_menu_open}"), tx);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/attach"),
            "Attach to chat",
            DropdownMenuItemProps {
                icon: Some(icons::paperclip(13.0, t.muted_foreground)),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, tx: &mut Tx| {
                store::attach_meeting_to_chat(
                    s,
                    &mid_menu_attach,
                    &title_menu_attach,
                    &date_menu_attach,
                    tx,
                );
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/copy"),
            "Copy link",
            DropdownMenuItemProps {
                icon: Some(icons::copy(13.0, t.muted_foreground)),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, tx: &mut Tx| {
                tx.copy(link_copy.clone());
                store::push_toast(s, NoticeKind::Info, "Meeting link copied");
            },
        )),
    ];
    if !is_live {
        menu_entries.push(DropdownEntry::Separator);
        menu_entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/delete"),
            "Delete…",
            DropdownMenuItemProps {
                variant: DropdownItemVariant::Destructive,
                icon: Some(icons::trash_2(13.0, t.destructive)),
                ..DropdownMenuItemProps::default()
            },
            move |s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.list_delete_target = Some(mid_menu_del.clone());
            },
        )));
    }

    let overflow = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        button_with(
            cx,
            ButtonContent::Icon(icons::more_horizontal(14.0, t.muted_foreground)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .a11y_label("Meeting menu"),
        ),
        menu_entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(168.0),
    );

    let mut hover_actions = row()
        .items_center()
        .gap(2.0)
        .group_opacity(0.0, 1.0)
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::paperclip(13.0, t.muted_foreground)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .a11y_label("Attach to chat"),
            )
            .key(format!("meetings/row/attach/{}", item.id))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                store::attach_meeting_to_chat(s, &mid_attach, &title_attach, &date_attach, tx);
            }),
        );
    if !is_live {
        hover_actions = hover_actions.child(
            button_with(
                cx,
                ButtonContent::Icon(icons::trash_2(13.0, t.destructive)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .a11y_label("Delete meeting"),
            )
            .key(format!("meetings/row/del/{}", item.id))
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.list_delete_target = Some(mid_del.clone());
            }),
        );
    }

    let mut r = row()
        .key(format!("meetings/row/{}", item.id))
        .hover_group()
        .w_full()
        .items_center()
        .gap(12.0)
        .px(14.0)
        .py(11.0)
        .hover_fill(t.accent.alpha(0.35))
        .child(main_col)
        .child(project_chip::view(s, cx, &item.id))
        .child(hover_actions)
        .child(overflow);

    if border_top {
        r = r.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
    }
    r
}

pub fn state_pill(cx: &Cx<State>, state: &MeetingState) -> El {
    let t = tok(cx);
    let label = store::state_label(state);
    let (bg, fg, border) = match state {
        MeetingState::Recording => (
            t.status_danger_bg,
            t.status_danger_fg,
            t.status_danger_border.alpha(0.45),
        ),
        MeetingState::Paused | MeetingState::Starting | MeetingState::Stopping => (
            t.status_warning_bg,
            t.status_warning_fg,
            t.status_warning_border.alpha(0.45),
        ),
        MeetingState::Post(_) | MeetingState::Summarizing => (
            t.status_info_bg,
            t.status_info_fg,
            t.status_info_border.alpha(0.45),
        ),
        MeetingState::Review => (
            t.status_warning_bg,
            t.status_warning_fg,
            t.status_warning_border.alpha(0.45),
        ),
        MeetingState::Done => (
            t.status_success_bg,
            t.status_success_fg,
            t.status_success_border.alpha(0.45),
        ),
        MeetingState::Failed => (
            t.status_danger_bg,
            t.status_danger_fg,
            t.status_danger_border.alpha(0.5),
        ),
        MeetingState::Idle => (t.muted, t.muted_foreground, t.border),
    };
    row()
        .items_center()
        .px(6.0)
        .h(18.0)
        .radius(radius::FULL)
        .fill(bg)
        .border(1.0, border)
        .child(
            text(label)
                .font(text_xs(weight::MEDIUM))
                .color(fg),
        )
}
