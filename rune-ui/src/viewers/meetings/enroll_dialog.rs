//! Speaker voice enrollment & naming dialog.
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/EnrollDialog.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::rc::Rc;

use rune::{Cx, El, LoopSpec, Tx, col, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{radius, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps,
    InputProps, button, button_with, dialog_description, dialog_footer, dialog_header,
    dialog_title, dialog_with, input_with, label,
};
use crate::viewers::meetings::store;
use crate::wire::types::EnrollTarget;

/// Frozen seam signature: renders the speaker enrollment dialog when `enroll_open` is true.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let m = &s.viewers.meetings;
    if !m.enroll_open {
        return None;
    }

    let t = tok(cx);
    let busy = m.enroll_busy;
    let seg_count = m.enroll_segments.len();
    let speech_label = store::format_speech_ms(m.enroll_speech_ms);
    let name_trimmed = m.enroll_name.text.trim().to_owned();
    let can_submit = !busy && !name_trimmed.is_empty() && !m.enroll_segments.is_empty();

    let mut form = col()
        .w_full()
        .gap(12.0)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(label(cx, "Name"))
                .child(
                    input_with(
                        cx,
                        "meetings/enroll/name",
                        &m.enroll_name,
                        InputProps::default()
                            .placeholder("e.g. Elena Rossi")
                            .disabled(busy)
                            .autofocus(true),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.meetings.enroll_name),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(label(cx, "Knowledge entity (optional)"))
                .child(
                    input_with(
                        cx,
                        "meetings/enroll/entity",
                        &m.enroll_entity,
                        InputProps::default()
                            .placeholder("e.g. people/elena-rossi")
                            .disabled(busy),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.meetings.enroll_entity),
                ),
        );

    // Inline duplicate-name conflict banner with "Add to <Name> instead".
    if let Some(conflict) = &m.enroll_conflict {
        let cname = conflict.name.clone();
        let cprofile_id = conflict.id.clone();
        form = form.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(radius::MD)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.5))
                .child(
                    text(format!("\"{cname}\" is already enrolled."))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_warning_fg)
                        .grow(1.0),
                )
                .child(
                    button_with(
                        cx,
                        format!("Add to {cname} instead"),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
                    )
                    .key("meetings/enroll/add-existing")
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let Some(mid) = s.viewers.meetings.enroll_meeting_id.clone() else {
                            return;
                        };
                        let segs = s.viewers.meetings.enroll_segments.clone();
                        store::enroll_segments(
                            s,
                            mid,
                            segs,
                            EnrollTarget::Existing {
                                profile: cprofile_id.clone(),
                            },
                            true,
                        );
                    }),
                ),
        );
    }

    if let Some(err) = &m.enroll_error {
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
    .key("meetings/enroll/cancel")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.viewers.meetings.enroll_open = false;
        s.viewers.meetings.enroll_conflict = None;
        s.viewers.meetings.enroll_error = None;
    });

    let submit_btn = button_with(
        cx,
        if busy {
            ButtonContent::IconText {
                icon: icons::loader_circle(13.0, t.primary_foreground)
                    .looping(LoopSpec::rotation(1.0).essential(true)),
                text: "Enrolling…".to_owned(),
            }
        } else {
            ButtonContent::Text("Enroll".to_owned())
        },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .disabled(!can_submit)
            .default_button(true),
    )
    .key("meetings/enroll/submit")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        let Some(mid) = s.viewers.meetings.enroll_meeting_id.clone() else {
            return;
        };
        let segs = s.viewers.meetings.enroll_segments.clone();
        let name = s.viewers.meetings.enroll_name.text.trim().to_owned();
        if name.is_empty() || segs.is_empty() {
            return;
        }
        let entity_raw = s.viewers.meetings.enroll_entity.text.trim().to_owned();
        let entity = if entity_raw.is_empty() {
            None
        } else {
            Some(entity_raw)
        };
        store::enroll_segments(
            s,
            mid,
            segs,
            EnrollTarget::New {
                name,
                entity,
                gated: Some(false),
            },
            true,
        );
    });

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("meetings/enroll/heading"), "Enroll speaker"),
            dialog_description(
                cx,
                None,
                format!(
                    "Using {seg_count} segment{} ({speech_label} of speech) to recognize this voice in future meetings.",
                    if seg_count == 1 { "" } else { "s" }
                ),
            ),
        ]))
        .child(form)
        .child(dialog_footer(
            cx,
            vec![cancel_btn, submit_btn],
            DialogFooterProps::default(),
        ));

    Some(dialog_with(
        cx,
        "meetings/enroll/dialog",
        true,
        content,
        DialogProps {
            max_width: 440.0,
            on_close: Some(Rc::new(|s: &mut State, _tx: &mut Tx| {
                s.viewers.meetings.enroll_open = false;
                s.viewers.meetings.enroll_conflict = None;
                s.viewers.meetings.enroll_error = None;
            })),
            ..DialogProps::default()
        },
    ))
}
