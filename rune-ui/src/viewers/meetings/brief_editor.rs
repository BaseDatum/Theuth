//! Brief editor dialog (`New brief` / `Edit brief`).
//!
//! Direct port of `crates/desktop/ui/src/components/briefs/BriefEditor.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::rc::Rc;

use rune::{Cx, El, LoopSpec, Tx, col, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps,
    InputProps, TextareaProps, button, button_with, dialog_description, dialog_footer,
    dialog_header, dialog_title, dialog_with, input_with, label, textarea_with,
};
use crate::viewers::meetings::store;

/// Frozen seam signature: renders the BriefEditor for a given `brief_id` (or new when empty).
pub fn view(s: &State, cx: &mut Cx<State>, _brief_id: &str) -> El {
    view_modal(s, cx)
}

/// Renders the portaled `BriefEditor` modal dialog driven by `MeetingsState::brief_editor_open`.
pub fn view_modal(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let is_edit = m.editing_brief_id.is_some();
    let busy = m.brief_editor_busy;

    let bullet_count = m
        .brief_editor_bullets
        .text
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '\u{2022}']).trim())
        .filter(|l| !l.is_empty())
        .count();
    let bullet_hint = if bullet_count > 3 {
        Some("Keep briefs crisp: 2\u{2013}3 short factual bullets work best on the live strip.")
    } else {
        None
    };

    let mut form = col()
        .w_full()
        .gap(12.0)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(label(cx, "Title"))
                .child(
                    input_with(
                        cx,
                        "meetings/brief-editor/title",
                        &m.brief_editor_title,
                        InputProps::default()
                            .placeholder("e.g. Q3 Migration Plan")
                            .disabled(busy)
                            .autofocus(true),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.meetings.brief_editor_title),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(label(cx, "Bullets (one per line, 2\u{2013}3 recommended)"))
                .child(
                    textarea_with(
                        cx,
                        "meetings/brief-editor/bullets",
                        &m.brief_editor_bullets,
                        TextareaProps {
                            placeholder: Some(
                                "Cutover window is Friday 18:00 UTC\nRollback takes < 5 minutes\nOwner: Priya"
                                    .to_owned(),
                            ),
                            min_height: Some(88.0),
                            max_height: Some(180.0),
                            disabled: busy,
                            ..TextareaProps::default()
                        },
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.meetings.brief_editor_bullets),
                )
                .child(if let Some(hint) = bullet_hint {
                    text(hint)
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_warning_fg)
                } else {
                    text(format!("{bullet_count} bullet{}", if bullet_count == 1 { "" } else { "s" }))
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground)
                }),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(label(cx, "Aliases (comma-separated phrases people say)"))
                .child(
                    input_with(
                        cx,
                        "meetings/brief-editor/aliases",
                        &m.brief_editor_aliases,
                        InputProps::default()
                            .placeholder("e.g. Q3 migration, cutover, SRE-2386")
                            .disabled(busy),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.meetings.brief_editor_aliases),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(label(cx, "Tags (comma-separated)"))
                .child(
                    input_with(
                        cx,
                        "meetings/brief-editor/tags",
                        &m.brief_editor_tags,
                        InputProps::default()
                            .placeholder("e.g. infra, weekly-sync")
                            .disabled(busy),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.meetings.brief_editor_tags),
                ),
        );

    if let Some(err) = &m.brief_editor_error {
        form = form.child(
            text(err.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.destructive),
        );
    }

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm).disabled(busy),
    )
    .key("meetings/brief-editor/cancel")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.viewers.meetings.brief_editor_open = false;
        s.viewers.meetings.editing_brief_id = None;
        s.viewers.meetings.brief_editor_error = None;
    });

    let save_label = if is_edit { "Save" } else { "Create" };
    let save_btn = button_with(
        cx,
        if busy {
            ButtonContent::IconText {
                icon: icons::loader_circle(13.0, t.primary_foreground)
                    .looping(LoopSpec::rotation(1.0).essential(true)),
                text: "Saving…".to_owned(),
            }
        } else {
            ButtonContent::Text(save_label.to_owned())
        },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .disabled(busy)
            .default_button(true),
    )
    .key("meetings/brief-editor/save")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        store::save_brief_from_editor(s);
    });

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("meetings/brief-editor/title-heading"),
                if is_edit { "Edit brief" } else { "New brief" },
            ),
            dialog_description(
                cx,
                None,
                "Cached briefs surface automatically when any alias is spoken during a meeting.",
            ),
        ]))
        .child(form)
        .child(dialog_footer(
            cx,
            vec![cancel_btn, save_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "meetings/brief-editor/dialog",
        m.brief_editor_open,
        content,
        DialogProps {
            max_width: 520.0,
            on_close: Some(Rc::new(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.brief_editor_open = false;
                s.viewers.meetings.editing_brief_id = None;
                s.viewers.meetings.brief_editor_error = None;
            })),
            ..DialogProps::default()
        },
    )
}
