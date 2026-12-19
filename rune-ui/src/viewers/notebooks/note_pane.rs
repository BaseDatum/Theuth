//! Inline note editor pane inside a notebook's right-hand column (`NotePane.tsx`).
//!
//! Renders a compact `h-10` header (`← Notes`, inline editable note title, `Open in new window`
//! popout icon button) above `crate::viewers::editor::document_page::view`.
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Align, Cursor, Cx, El, Key, KeyEvent, Side, Tx, col, row, text, text_input};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::panes::lib_popout;
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::viewers::editor::document_page;
use crate::viewers::notebooks::store;

const TITLE_INPUT_KEY: &str = "notebooks/note-pane/title-input";

/// Frozen contract signature: renders the inline note pane for `doc_id`.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, host: &ViewHost) -> El {
    let nb_id = s
        .viewers
        .notebooks
        .active_notebook_id
        .as_deref()
        .unwrap_or("");
    view_in_notebook(s, cx, nb_id, doc_id, host)
}

/// Renders the inline note pane scoped to `notebook_id` and `doc_id`.
pub fn view_in_notebook(
    s: &State,
    cx: &mut Cx<State>,
    notebook_id: &str,
    doc_id: &str,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let nb = &s.viewers.notebooks;

    // Resolve live title: prefer doc_sync channel meta, fall back to notes_catalog summary.
    let live_title = s
        .doc_sync
        .channels
        .get(doc_id)
        .and_then(|ch| ch.meta.as_ref())
        .map(|m| m.title.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            store::find_note_summary(s, doc_id)
                .map(|d| d.title.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "Untitled note".to_owned());

    // ---- Back to Notes list button ----
    let nb_id_back = notebook_id.to_owned();
    let back_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::chevron_left(14.0, t.fg_secondary),
            text("Notes").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_secondary),
        ]),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("notebooks/{notebook_id}/note-pane/back"))
            .a11y_label("Back to notes list"),
    )
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        if nb_id_back.is_empty() {
            st.viewers.notebooks.active_note_id = None;
        } else {
            store::close_note_inline(st, &nb_id_back);
        }
    });

    // ---- Inline editable title ----
    let editing = nb.note_pane_title_doc.as_deref() == Some(doc_id);
    let title_el = if editing {
        let doc_commit = doc_id.to_owned();
        let doc_blur = doc_id.to_owned();
        let orig_title = live_title.clone();
        let orig_blur = live_title.clone();
        text_input(&nb.note_pane_title_edit, text_sm(weight::MEDIUM))
            .key(TITLE_INPUT_KEY)
            .single_line()
            .align_y(Align::Center)
            .grow(1.0)
            .min_w(0.0)
            .h(28.0)
            .px(6.0)
            .radius(radius::SM)
            .fill(t.layer_2)
            .border(1.0, t.border_strong)
            .color(t.fg_primary)
            .caret(t.fg_primary, t.primary.alpha(0.25))
            .on_edit(|st: &mut State| &mut st.viewers.notebooks.note_pane_title_edit)
            .on_submit(move |st: &mut State, _tx: &mut Tx| {
                let next = st
                    .viewers
                    .notebooks
                    .note_pane_title_edit
                    .text
                    .trim()
                    .to_owned();
                st.viewers.notebooks.note_pane_title_doc = None;
                if !next.is_empty() && next != orig_title {
                    store::rename_note_doc(st, doc_commit.clone(), next);
                }
            })
            .on_focus_change(move |st: &mut State, focused: bool, _tx: &mut Tx| {
                if !focused && st.viewers.notebooks.note_pane_title_doc.as_deref() == Some(&doc_blur)
                {
                    let next = st
                        .viewers
                        .notebooks
                        .note_pane_title_edit
                        .text
                        .trim()
                        .to_owned();
                    st.viewers.notebooks.note_pane_title_doc = None;
                    if !next.is_empty() && next != orig_blur {
                        store::rename_note_doc(st, doc_blur.clone(), next);
                    }
                }
            })
            .on_input_key(|st: &mut State, k: &KeyEvent, _tx: &mut Tx| {
                if k.key == Key::Escape {
                    st.viewers.notebooks.note_pane_title_doc = None;
                    return true;
                }
                false
            })
    } else {
        let doc_edit = doc_id.to_owned();
        let seed_title = live_title.clone();
        row()
            .key(format!("notebooks/{notebook_id}/note-pane/title/{doc_id}"))
            .grow(1.0)
            .min_w(0.0)
            .h(28.0)
            .px(6.0)
            .items_center()
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .hover_fill(t.layer_2)
            .child(
                text(live_title)
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                let nb_st = &mut st.viewers.notebooks;
                nb_st.note_pane_title_doc = Some(doc_edit.clone());
                nb_st.note_pane_title_edit.replace_text(&seed_title);
                nb_st.note_pane_title_edit.set_selection(0, seed_title.len());
                tx.focus_when_shown(TITLE_INPUT_KEY, true);
            })
    };

    let mut header = row()
        .key(format!("notebooks/{notebook_id}/note-pane/header/{doc_id}"))
        .w_full()
        .h(40.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(back_btn)
        .child(title_el);

    // ---- Popout button (opens note in new window and closes inline pane) ----
    if lib_popout::can_popout() && !lib_popout::is_popout_window(cx) {
        let doc_pop = doc_id.to_owned();
        let nb_pop = notebook_id.to_owned();
        let pop_btn = tooltip_with(
            button_with(
                cx,
                icons::app_window(14.0, t.fg_secondary),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                    .key(format!("notebooks/{notebook_id}/note-pane/popout/{doc_id}"))
                    .a11y_label("Open note in new window"),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                store::popout_note(st, &doc_pop, tx);
                if nb_pop.is_empty() {
                    st.viewers.notebooks.active_note_id = None;
                } else {
                    store::close_note_inline(st, &nb_pop);
                }
            }),
            "Open in new window",
            TooltipOptions::default().side(Side::Bottom),
        );
        header = header.child(pop_btn);
    }

    // ---- Inline Yjs document editor body (`<Live />` without outer DocumentPage header) ----
    let body = col()
        .key(format!("notebooks/{notebook_id}/note-pane/body/{doc_id}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(document_page::view_embedded_body(s, cx, doc_id, true));

    col()
        .key(format!("notebooks/{notebook_id}/note-pane/{doc_id}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(header)
        .child(body)
}
