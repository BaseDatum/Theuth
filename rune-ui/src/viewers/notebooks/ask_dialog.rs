//! Ask across notebooks dialog (`AskDialog.tsx`).
//!
//! Lets the user pick which live notebooks to query in parallel, write a multi-line question
//! (`Cmd/Ctrl+Enter` submits), optionally choose a notebook to save the answer into as a note,
//! and launch `notebook_ask`.
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::select::{SelectEntry, SelectOption, SelectProps, SelectSize, select_with};
use crate::ui::textarea::{TextareaProps, textarea_scroll_box, textarea_with};
use crate::viewers::notebooks::store;

const DIALOG_KEY: &str = "notebooks/ask-dialog";
const QUESTION_KEY: &str = "notebooks/ask-dialog/question";
const SAVE_SELECT_KEY: &str = "notebooks/ask-dialog/save-into";

/// Frozen contract signature: renders the Ask-across-notebooks dialog scoped to `notebook_id`
/// (when open).
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str) -> Option<El> {
    let cur = if notebook_id.is_empty() {
        None
    } else {
        Some(notebook_id)
    };
    view_with_host(s, cx, cur, &ViewHost::FullWindow)
}

/// Full Ask dialog entry point with explicit `ViewHost` so navigation lands in the right pane/tile.
pub fn view_with_host(
    s: &State,
    cx: &mut Cx<State>,
    current_notebook: Option<&str>,
    host: &ViewHost,
) -> Option<El> {
    let nb = &s.viewers.notebooks;
    if !nb.ask_dialog_open {
        return None;
    }

    let t = tok(cx);
    let current = nb.ask_dialog_current.as_deref().or(current_notebook);
    let ordered = store::scope_order(&nb.list, current);
    let total = ordered.len();
    let included_count = ordered
        .iter()
        .filter(|n| !nb.ask_dialog_excluded.contains(&n.doc.id))
        .count();

    let can_submit =
        !nb.ask_draft_edit.text.trim().is_empty() && included_count > 0 && !nb.ask_dialog_busy;

    // ---- Scope checklist ----
    let scope_header = row()
        .key("notebooks/ask-dialog/scope-hdr")
        .w_full()
        .items_center()
        .justify_between()
        .child(
            text("Notebooks")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(
            text(format!("{included_count} of {total}"))
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary),
        );

    let scope_list_body = if !nb.list_loaded && nb.list_loading {
        col().w_full().padding(12.0).child(
            text("Loading notebooks…")
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary),
        )
    } else if ordered.is_empty() {
        col().w_full().padding(12.0).child(
            text("No notebooks yet.")
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary),
        )
    } else {
        let mut rows = col().w_full().padding(6.0).gap(2.0);
        for item in &ordered {
            let id = item.doc.id.clone();
            let checked = !nb.ask_dialog_excluded.contains(&id);
            let is_current = current == Some(id.as_str());
            let title = if item.doc.title.trim().is_empty() {
                "Untitled notebook".to_owned()
            } else {
                item.doc.title.clone()
            };

            let mut checkbox = el()
                .w(15.0)
                .h(15.0)
                .shrink_by(0.0)
                .radius(4.0)
                .items_center()
                .justify_center()
                .fill(if checked {
                    t.primary
                } else {
                    Color::TRANSPARENT
                })
                .border(1.0, if checked { t.primary } else { t.border_strong });
            if checked {
                checkbox = checkbox.child(icons::check(11.0, t.primary_foreground));
            }

            let id_toggle = id.clone();
            let mut item_row = row()
                .key(format!("notebooks/ask-dialog/scope/{id}"))
                .w_full()
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(5.0)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.layer_2)
                .child(checkbox)
                .child(
                    text(title)
                        .font(text_sm(crate::theme::weight::NORMAL))
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            if is_current {
                item_row = item_row.child(
                    text("this notebook")
                        .font(text_xs(crate::theme::weight::NORMAL))
                        .color(t.fg_tertiary)
                        .shrink_by(0.0),
                );
            }
            item_row = item_row.on_press(move |st: &mut State, _tx: &mut Tx| {
                let nb_st = &mut st.viewers.notebooks;
                if nb_st.ask_dialog_excluded.contains(&id_toggle) {
                    nb_st.ask_dialog_excluded.remove(&id_toggle);
                } else {
                    nb_st.ask_dialog_excluded.insert(id_toggle.clone());
                }
                nb_st.ask_selected_sources = nb_st
                    .list
                    .iter()
                    .filter(|n| !nb_st.ask_dialog_excluded.contains(&n.doc.id))
                    .map(|n| n.doc.id.clone())
                    .collect();
            });

            rows = rows.child(item_row);
        }
        rows
    };

    let scope_box = col()
        .key("notebooks/ask-dialog/scope-box")
        .w_full()
        .max_h(180.0)
        .min_h(0.0)
        .radius(radius::MD)
        .border(1.0, t.border_subtle)
        .fill(t.layer_1)
        .scroll(ScrollSpec::default())
        .child(scope_list_body);

    let scope_section = col().w_full().gap(6.0).child(scope_header).child(scope_box);

    // ---- Question textarea ----
    let host_submit = host.clone();
    let textarea_props = TextareaProps::default()
        .placeholder("What do you want to know across these notebooks?")
        .min_height(76.0)
        .max_height(180.0)
        .return_inserts_newline(true)
        .autofocus(true)
        .disabled(nb.ask_dialog_busy)
        .a11y_label("Question");

    let field = textarea_with(cx, QUESTION_KEY, &nb.ask_draft_edit, textarea_props.clone())
        .on_edit(|st: &mut State| &mut st.viewers.notebooks.ask_draft_edit)
        .on_input_change(|st: &mut State, _tx: &mut Tx| {
            st.viewers.notebooks.ask_draft = st.viewers.notebooks.ask_draft_edit.text.clone();
        })
        .on_submit(move |st: &mut State, _tx: &mut Tx| {
            store::submit_ask_dialog(st, host_submit.clone());
        });

    let question_section = col()
        .w_full()
        .gap(4.0)
        .child(
            text("Question")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(textarea_scroll_box(
            cx,
            "notebooks/ask-dialog/question-scroll",
            field,
            &textarea_props,
        ))
        .child(
            text("Press ⌘/Ctrl+Enter to ask")
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_tertiary),
        );

    // ---- Save answer as note into ----
    let mut save_entries: Vec<SelectEntry> = Vec::with_capacity(ordered.len() + 1);
    save_entries.push(SelectEntry::Option(SelectOption::new("", "don't save")));
    for item in &ordered {
        let label = if item.doc.title.trim().is_empty() {
            "Untitled notebook".to_owned()
        } else {
            item.doc.title.clone()
        };
        save_entries.push(SelectEntry::Option(SelectOption::new(
            item.doc.id.clone(),
            label,
        )));
    }
    let save_val = nb.ask_dialog_save_into.as_deref().unwrap_or("");
    let save_select = select_with(
        s,
        cx,
        SAVE_SELECT_KEY,
        Some(save_val),
        save_entries,
        SelectProps::default()
            .size(SelectSize::Sm)
            .width(220.0)
            .disabled(nb.ask_dialog_busy)
            .a11y_label("Save answer as note into"),
        |st: &mut State, value: String, _tx: &mut Tx| {
            st.viewers.notebooks.ask_dialog_save_into =
                if value.is_empty() { None } else { Some(value) };
        },
    );

    let save_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            text("Save the answer as a note into")
                .font(text_xs(crate::theme::weight::NORMAL))
                .color(t.fg_secondary),
        )
        .child(save_select);

    // ---- Footer ----
    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Default)
            .key("notebooks/ask-dialog/cancel")
            .disabled(nb.ask_dialog_busy),
    )
    .on_press(|st: &mut State, _tx: &mut Tx| {
        store::close_ask_dialog(st);
    });

    let host_btn = host.clone();
    let ask_btn = button_with(
        cx,
        if nb.ask_dialog_busy { "Asking…" } else { "Ask" },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Default)
            .key("notebooks/ask-dialog/submit")
            .disabled(!can_submit),
    )
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        store::submit_ask_dialog(st, host_btn.clone());
    });

    let mut content = col()
        .w_full()
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("notebooks/ask-dialog/title"),
                "Ask across notebooks",
            ),
            dialog_description(
                cx,
                Some("notebooks/ask-dialog/desc"),
                "Searches every checked notebook in parallel and synthesises one answer with citations back to each source.",
            ),
        ]))
        .child(scope_section);

    if s.status.pause_all {
        content = content.child(crate::session::banners::view_pause_all_banner(
            s,
            cx,
            "ask-dialog",
        ));
    }

    content = content
        .child(question_section)
        .child(save_row)
        .child(dialog_footer(
            cx,
            vec![cancel_btn, ask_btn],
            DialogFooterProps::default(),
        ));

    Some(dialog_with(
        cx,
        DIALOG_KEY,
        true,
        content,
        DialogProps::default()
            .max_width(512.0)
            .title_key("notebooks/ask-dialog/title")
            .description_key("notebooks/ask-dialog/desc")
            .on_close(|st: &mut State, _tx: &mut Tx| {
                store::close_ask_dialog(st);
            }),
    ))
}
