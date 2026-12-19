//! Meeting project assignment chip & selector.
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/ProjectChip.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::rc::Rc;

use rune::{Align, Color, Cursor, Cx, El, ScrollSpec, Side, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::project_style::project_icon;
use crate::theme::{self, radius, text_xs, tok, weight};
use crate::ui::{InputProps, PopoverProps, input_with, popover_with};
use crate::viewers::meetings::store;

/// Frozen seam signature: project assignment chip for a specific meeting (`meeting_id`).
pub fn view(s: &State, cx: &mut Cx<State>, meeting_id: &str) -> El {
    let current = s
        .viewers
        .meetings
        .manifests
        .get(meeting_id)
        .and_then(|m| m.project.clone())
        .or_else(|| {
            s.viewers
                .meetings
                .meetings
                .iter()
                .find(|m| m.id == meeting_id)
                .and_then(|m| m.project.clone())
        });
    let mid = meeting_id.to_owned();
    let mid_create = meeting_id.to_owned();
    view_picker(
        s,
        cx,
        &format!("meetings/project-chip/{meeting_id}"),
        current.as_deref(),
        "No project",
        false,
        Rc::new(move |s, proj, _tx| {
            store::set_meeting_project(s, mid.clone(), proj);
        }),
        Some(Rc::new(move |s, name, _tx| {
            store::create_project_and_assign(s, name, Some(mid_create.clone()));
        })),
    )
}

/// Generic `ProjectChip` picker used by `MeetingList`, `ControlCenter`, and `StartForm`.
#[allow(clippy::too_many_arguments)]
pub fn view_picker(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    value: Option<&str>,
    empty_label: &str,
    disabled: bool,
    on_change: Rc<dyn Fn(&mut State, Option<String>, &mut Tx)>,
    on_create: Option<Rc<dyn Fn(&mut State, String, &mut Tx)>>,
) -> El {
    let t = tok(cx);
    let pop_key = key.to_owned();
    let open = !disabled && s.ui.is_open(&pop_key);

    let trigger_label = value.unwrap_or(empty_label).to_owned();
    let is_empty = value.is_none();

    let mut trigger = row()
        .key(format!("{pop_key}/trigger"))
        .items_center()
        .gap(5.0)
        .h(26.0)
        .px(8.0)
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
        .child(project_icon(s, cx, value, 12.0))
        .child(
            text(trigger_label)
                .font(text_xs(weight::MEDIUM))
                .color(if is_empty {
                    t.muted_foreground
                } else {
                    t.foreground
                })
                .truncate(),
        )
        .child(icons::chevron_down(11.0, t.muted_foreground));

    if disabled {
        trigger = trigger.opacity(0.5);
    }

    let query = s.viewers.meetings.project_chip_query.text.trim().to_owned();
    let q_lower = query.to_lowercase();
    let projects = store::all_project_names(s);
    let filtered: Vec<String> = if q_lower.is_empty() {
        projects.clone()
    } else {
        projects
            .iter()
            .filter(|p| p.to_lowercase().contains(&q_lower))
            .cloned()
            .collect()
    };
    let exact_match = !q_lower.is_empty()
        && projects
            .iter()
            .any(|p| p.to_lowercase() == q_lower);

    // Build popover body
    let mut list_col = col().w_full().gap(2.0);

    // Empty / Unfiled / Default row
    if q_lower.is_empty() || empty_label.to_lowercase().contains(&q_lower) {
        let on_none = Rc::clone(&on_change);
        let close_k = pop_key.clone();
        let selected = value.is_none();
        list_col = list_col.child(
            row()
                .key(format!("{pop_key}/opt-none"))
                .w_full()
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(if selected {
                    t.accent.alpha(0.6)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.accent)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.close(&close_k);
                    s.viewers.meetings.project_chip_query.clear();
                    on_none(s, None, tx);
                })
                .child(project_icon(s, cx, None, 13.0))
                .child(
                    text(empty_label)
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground)
                        .grow(1.0)
                        .truncate(),
                )
                .child(if selected {
                    icons::check(13.0, t.foreground)
                } else {
                    el().size(13.0, 13.0)
                }),
        );
    }

    for proj in &filtered {
        let selected = value == Some(proj.as_str());
        let p_val = proj.clone();
        let on_pick = Rc::clone(&on_change);
        let close_k = pop_key.clone();
        list_col = list_col.child(
            row()
                .key(format!("{pop_key}/opt-{proj}"))
                .w_full()
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(if selected {
                    t.accent.alpha(0.6)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.accent)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.close(&close_k);
                    s.viewers.meetings.project_chip_query.clear();
                    on_pick(s, Some(p_val.clone()), tx);
                })
                .child(project_icon(s, cx, Some(proj), 13.0))
                .child(
                    text(proj.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.foreground)
                        .grow(1.0)
                        .truncate(),
                )
                .child(if selected {
                    icons::check(13.0, t.foreground)
                } else {
                    el().size(13.0, 13.0)
                }),
        );
    }

    if let Some(create_cb) = on_create {
        if !query.is_empty() && !exact_match {
            let new_name = query.clone();
            let close_k = pop_key.clone();
            let creating = s.viewers.meetings.project_chip_creating;
            list_col = list_col.child(
                row()
                    .key(format!("{pop_key}/create"))
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .px(8.0)
                    .py(6.0)
                    .mt(2.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .radius(radius::SM)
                    .hover_fill(t.accent)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&close_k);
                        s.viewers.meetings.project_chip_query.clear();
                        create_cb(s, new_name.clone(), tx);
                    })
                    .child(icons::plus(13.0, t.fg_accent))
                    .child(
                        text(if creating {
                            format!("Creating \"{query}\"…")
                        } else {
                            format!("New project \"{query}\"")
                        })
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_accent)
                        .truncate(),
                    ),
            );
        }
    }

    if filtered.is_empty() && !q_lower.is_empty() && exact_match {
        list_col = list_col.child(
            text("No matching projects")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .px(8.0)
                .py(8.0),
        );
    }

    let search_input = input_with(
        cx,
        format!("{pop_key}/search"),
        &s.viewers.meetings.project_chip_query,
        InputProps::default()
            .placeholder("Filter or create project…")
            .autofocus(true),
    )
    .on_edit(|s: &mut State| &mut s.viewers.meetings.project_chip_query);

    let content = col()
        .w_full()
        .gap(6.0)
        .padding(6.0)
        .child(search_input)
        .child(
            list_col
                .max_h(220.0)
                .scroll(ScrollSpec::vertical()),
        );

    let on_close_key = pop_key.clone();
    popover_with(
        cx,
        pop_key,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .width(Some(224.0))
            .padding(0.0)
            .wire_trigger_toggle(!disabled)
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.project_chip_query.clear();
                let _ = &on_close_key;
            }),
    )
}
