//! New Knowledge document modal dialog (`NewDocDialog.tsx`).
//!
//! Validates concept ids via `frontmatter::check_id`, checks for collisions against the loaded
//! concept list, and opens the unsaved draft editor (`open_draft`) — nothing is written until
//! the first Save (`⌘S`).
//!
//! Owned by lane `viewer-knowledge`.

use rune::{Cx, El, Tx, col, text};

use crate::app::State;
use crate::theme::{text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::input::{InputProps, input_with};

use super::frontmatter::check_id;
use super::open_draft;

/// Renders the `"New document"` modal dialog when `s.viewers.knowledge.new_dialog_open` is true.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El>`.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let k = &s.viewers.knowledge;
    if !k.new_dialog_open {
        return None;
    }

    let t = tok(cx);
    let raw_id = k.new_path_edit.text.as_str();
    let checked = check_id(raw_id);
    let taken = checked.error.is_none()
        && !checked.id.is_empty()
        && k.docs.iter().any(|c| c.meta.id == checked.id);
    let error = if taken {
        Some("Already exists".to_owned())
    } else {
        checked.error.clone()
    };
    let ok = !checked.id.is_empty() && error.is_none();

    let mut id_field_col = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Id")
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            input_with(
                cx,
                "knowledge/new-doc/id",
                &k.new_path_edit,
                InputProps::default()
                    .placeholder("projects/theuth")
                    .invalid(error.is_some())
                    .autofocus(true)
                    .a11y_label("Document Id"),
            )
            .on_edit(|st: &mut State| &mut st.viewers.knowledge.new_path_edit)
            .on_input_change(|st: &mut State, _tx: &mut Tx| {
                st.viewers.knowledge.new_path_draft =
                    st.viewers.knowledge.new_path_edit.text.clone();
            })
            .on_submit(|st: &mut State, tx: &mut Tx| submit_new_doc(st, tx)),
        );

    if let Some(ref err_msg) = error {
        id_field_col = id_field_col.child(
            text(err_msg.as_str())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .wrap(),
        );
    } else if checked.lowered && !checked.id.is_empty() {
        id_field_col = id_field_col.child(
            text(format!("Saved as {}", checked.id))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    let title_field_col = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Title")
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            input_with(
                cx,
                "knowledge/new-doc/title",
                &k.new_title_edit,
                InputProps::default()
                    .placeholder("Document title")
                    .a11y_label("Document Title"),
            )
            .on_edit(|st: &mut State| &mut st.viewers.knowledge.new_title_edit)
            .on_input_change(|st: &mut State, _tx: &mut Tx| {
                st.viewers.knowledge.new_title_draft =
                    st.viewers.knowledge.new_title_edit.text.clone();
            })
            .on_submit(|st: &mut State, tx: &mut Tx| submit_new_doc(st, tx)),
        );

    let body = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("knowledge/new-doc/title-el"), "New document"),
            dialog_description(
                cx,
                Some("knowledge/new-doc/desc-el"),
                "Up to three segments, like facts/theuth-toolchain.",
            ),
        ]))
        .child(col().w_full().py(4.0).gap(16.0).child(id_field_col).child(title_field_col))
        .child(dialog_footer(
            cx,
            vec![
                button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Default)
                    .key("knowledge/new-doc/cancel")
                    .on_press(|st: &mut State, _tx: &mut Tx| {
                        st.viewers.knowledge.new_dialog_open = false;
                    }),
                button_with(
                    cx,
                    "Create",
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Default)
                        .key("knowledge/new-doc/create")
                        .disabled(!ok)
                        .default_button(true),
                )
                .on_press(|st: &mut State, tx: &mut Tx| submit_new_doc(st, tx)),
            ],
            DialogFooterProps::default(),
        ));

    Some(dialog_with(
        cx,
        "knowledge/new-doc-dialog",
        true,
        body,
        DialogProps::default()
            .max_width(448.0)
            .title_key("knowledge/new-doc/title-el")
            .description_key("knowledge/new-doc/desc-el")
            .on_close(|st: &mut State, _tx: &mut Tx| {
                st.viewers.knowledge.new_dialog_open = false;
            }),
    ))
}

fn submit_new_doc(s: &mut State, tx: &mut Tx) {
    let raw_id = s.viewers.knowledge.new_path_edit.text.clone();
    let checked = check_id(&raw_id);
    if checked.id.is_empty() || checked.error.is_some() {
        return;
    }
    if s.viewers.knowledge
        .docs
        .iter()
        .any(|c| c.meta.id == checked.id)
    {
        return;
    }
    let raw_title = s.viewers.knowledge.new_title_edit.text.trim().to_owned();
    let title = if raw_title.is_empty() {
        checked
            .id
            .rsplit('/')
            .next()
            .unwrap_or(&checked.id)
            .to_owned()
    } else {
        raw_title
    };
    let host = s.viewers.knowledge.active_host.clone();
    open_draft(s, checked.id, title, &host, tx);
}
