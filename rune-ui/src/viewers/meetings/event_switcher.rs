//! Calendar event picker for linking a meeting.
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/EventSwitcher.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::rc::Rc;

use rune::{Align, Color, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{radius, text_xs, tok, weight};
use crate::ui::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item,
    dropdown_menu_label, dropdown_menu_radio_item, dropdown_menu_separator, dropdown_menu_with,
};
use crate::viewers::meetings::store;
use crate::wire::types::{EventMatch, EventRef};

/// Frozen seam signature: calendar event picker for the StartForm (`/meetings/new`).
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let selected_id = s.viewers.meetings.start_event_id.clone();
    let current_ev = selected_id.as_deref().and_then(|id| {
        s.viewers
            .meetings
            .calendar_events
            .iter()
            .find(|e| e.id == id)
            .map(|c| EventRef {
                attendees: c.attendees.clone(),
                description: c.description.clone(),
                end: c.end.clone(),
                id: c.id.clone(),
                join_host: c.join_host.clone(),
                join_url: c.join_url.clone(),
                organizer: c.organizer.clone(),
                start: c.start.clone(),
                title: c.title.clone(),
                uid: c.uid.clone(),
            })
    });
    view_switcher(
        s,
        cx,
        "meetings/event-switcher/start",
        None,
        current_ev.as_ref(),
        &s.viewers.meetings.calendar_events,
        None,
        "No calendar event",
        "No event",
        false,
        Rc::new(|s, ev_id, _tx| {
            s.viewers.meetings.start_event_id = ev_id.clone();
            if let Some(id) = ev_id {
                if let Some(ev) = s
                    .viewers
                    .meetings
                    .calendar_events
                    .iter()
                    .find(|e| e.id == id)
                    .cloned()
                {
                    if s.viewers.meetings.start_title_edit.text.trim().is_empty() {
                        s.viewers.meetings.start_title = ev.title.clone();
                        s.viewers.meetings.start_title_edit.replace_text(&ev.title);
                    }
                }
            }
        }),
    )
}

/// EventSwitcher bound to a persisted meeting (`ControlCenter` header).
pub fn view_for_meeting(s: &State, cx: &mut Cx<State>, meeting_id: &str) -> El {
    let manifest = s.viewers.meetings.manifests.get(meeting_id);
    let current = manifest.and_then(|m| m.event.as_ref());
    let anchor = manifest.map(|m| m.started_at.as_str());
    let mid = meeting_id.to_owned();
    view_switcher(
        s,
        cx,
        &format!("meetings/event-switcher/meeting/{meeting_id}"),
        None,
        current,
        &s.viewers.meetings.switcher_candidates,
        anchor,
        "Link calendar event",
        "No event",
        false,
        Rc::new(move |s, ev_id, _tx| {
            store::set_meeting_event(s, mid.clone(), ev_id);
        }),
    )
}

/// EventSwitcher bound to an active `Detection` prompt (`DetectionBanner`).
pub fn view_for_detection(s: &State, cx: &mut Cx<State>) -> El {
    let matched = s
        .viewers
        .meetings
        .detection
        .as_ref()
        .and_then(|d| d.event.as_ref());
    let current = matched.map(|m| &m.event);
    view_switcher(
        s,
        cx,
        "meetings/event-switcher/detection",
        matched,
        current,
        &s.viewers.meetings.switcher_candidates,
        None,
        "Link event",
        "None of these",
        s.viewers.meetings.detection_busy,
        Rc::new(|s, ev_id, _tx| {
            store::set_detection_event(s, ev_id);
        }),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn view_switcher(
    s: &State,
    cx: &mut Cx<State>,
    menu_key: &str,
    matched: Option<&EventMatch>,
    current: Option<&EventRef>,
    candidates: &[crate::wire::types::MeetingCalEvent],
    anchor_iso: Option<&str>,
    empty_trigger_label: &str,
    clear_label: &str,
    disabled: bool,
    on_pick: Rc<dyn Fn(&mut State, Option<String>, &mut Tx)>,
) -> El {
    let t = tok(cx);
    let key = menu_key.to_owned();
    let open = !disabled && s.ui.is_open(&key);

    let trigger_label = current
        .map(|ev| {
            let span = store::event_span(&ev.start, &ev.end);
            if span.is_empty() {
                ev.title.clone()
            } else {
                format!("{} \u{00B7} {span}", ev.title)
            }
        })
        .unwrap_or_else(|| empty_trigger_label.to_owned());

    let anchor_owned = anchor_iso.map(str::to_owned);
    let cache_k = key.clone();
    let toggle_k = key.clone();

    let mut trigger = row()
        .key(format!("{key}/trigger"))
        .items_center()
        .gap(5.0)
        .h(26.0)
        .px(8.0)
        .max_w(280.0)
        .radius(radius::SM)
        .border(1.0, t.border)
        .fill(t.bg_layer_1)
        .hover_fill(t.accent.alpha(0.5))
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .press_on_return()
        .child(icons::calendar(12.0, t.muted_foreground))
        .child(
            text(trigger_label)
                .font(text_xs(weight::MEDIUM))
                .color(if current.is_some() {
                    t.foreground
                } else {
                    t.muted_foreground
                })
                .truncate(),
        )
        .child(icons::chevron_down(11.0, t.muted_foreground));

    if disabled {
        trigger = trigger.opacity(0.5);
    } else {
        trigger = trigger.on_press(move |s: &mut State, _tx: &mut Tx| {
            let now_open = s.ui.toggle(&toggle_k);
            if now_open {
                store::fetch_event_switcher_candidates(s, anchor_owned.as_deref(), &cache_k);
            }
        });
    }

    let choices = store::switcher_choices(matched, candidates, current);
    let current_id = current.map(|e| e.id.as_str());
    let mut entries: Vec<DropdownEntry> = Vec::new();
    entries.push(DropdownEntry::Custom(dropdown_menu_label(
        cx,
        "Which meeting is this?",
        false,
    )));
    entries.push(DropdownEntry::Separator);

    if s.viewers.meetings.switcher_loading && choices.is_empty() {
        entries.push(DropdownEntry::Custom(
            text("Loading calendar events…")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .px(8.0)
                .py(6.0),
        ));
    } else if let Some(ref err) = s.viewers.meetings.switcher_error {
        entries.push(DropdownEntry::Custom(
            text(format!("Calendar unavailable: {err}"))
                .font(text_xs(weight::NORMAL))
                .color(t.destructive)
                .px(8.0)
                .py(6.0),
        ));
    } else if choices.is_empty() {
        entries.push(DropdownEntry::Custom(
            text("No events in this time window")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .px(8.0)
                .py(6.0),
        ));
    } else {
        for ch in choices {
            let selected = current_id == Some(ch.id.as_str());
            let label = if ch.subtitle.is_empty() {
                ch.title.clone()
            } else {
                format!("{}  ({})", ch.title, ch.subtitle)
            };
            let pick_cb = Rc::clone(&on_pick);
            let chosen_id = ch.id.clone();
            entries.push(DropdownEntry::Item(dropdown_menu_radio_item(
                cx,
                &key,
                format!("{key}/ev-{}", ch.id),
                label,
                selected,
                false,
                move |s: &mut State, tx: &mut Tx| {
                    pick_cb(s, Some(chosen_id.clone()), tx);
                },
            )));
        }
    }

    if current.is_some() {
        entries.push(DropdownEntry::Separator);
        let clear_cb = Rc::clone(&on_pick);
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &key,
            format!("{key}/clear"),
            clear_label,
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                clear_cb(s, None, tx);
            },
        )));
    }

    dropdown_menu_with(
        cx,
        key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .min_width(260.0)
            .max_height(320.0)
            .wire_trigger_toggle(false),
    )
}
