//! Knowledge raw Markdown editor (`rune_kit::CodeEditor`).
//!
//! Ports `crates/desktop/ui/src/components/knowledge/Editor.tsx`: edits the whole concept file
//! (YAML frontmatter + Markdown body) with line wrapping, `⌘S` to write via `knowledge_write`,
//! `Escape` / `Cancel` to leave (prompting via an AlertDialog when dirty), and inline save error.
//!
//! Owned by lane `viewer-knowledge`.

use std::rc::Rc;

use rune::{Cx, El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use rune_kit::CodeEditor;

use crate::app::State;
use crate::theme::{text_base_mono, text_sm, text_xs, tok, weight};
use crate::theme_kit::kit;
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};

use super::{confirm_discard_editor, request_leave_editor, save_active_editor};

/// Renders the raw Markdown `CodeEditor` + Save/Cancel footer + Discard-changes confirmation dialog.
///
/// Used both inline for unsaved `?draft=` creation and inside the 720 px `"Open raw"` sheet.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let k = &s.viewers.knowledge;
    let active_id = k
        .draft_mode
        .as_ref()
        .map(|(id, _)| id.as_str())
        .or(k.selected_path.as_deref())
        .unwrap_or("");

    // Support both live `editor_edit` and headless scene fixtures that seed `editor_draft` directly.
    let edit_snap: TextEdit = if k.editor_edit.text.is_empty() && !k.editor_draft.is_empty() {
        let mut te = TextEdit::default();
        te.replace_text(&k.editor_draft);
        te
    } else {
        k.editor_edit.clone()
    };

    let k_kit = kit(cx);
    let editor_el = CodeEditor::new(&edit_snap)
        .key("knowledge/raw-editor")
        .language("markdown")
        .style(text_base_mono(weight::NORMAL))
        .plain()
        .padding(16.0, 16.0)
        .line_numbers(false)
        .highlight_active_line(false)
        .wrap(true)
        .internal_scroll(true)
        .on_edit(|st: &mut State| {
            let ks = &mut st.viewers.knowledge;
            if ks.editor_edit.text.is_empty() && !ks.editor_draft.is_empty() {
                let draft = ks.editor_draft.clone();
                ks.editor_edit.replace_text(&draft);
            }
            &mut ks.editor_edit
        })
        .on_change(|st: &mut State, _tx: &mut Tx| {
            let ks = &mut st.viewers.knowledge;
            ks.editor_draft = ks.editor_edit.text.clone();
            ks.dirty = ks.editor_draft != ks.editor_initial;
            ks.editor_error = None;
        })
        .on_key(|st: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if st.viewers.knowledge.editor_confirm_discard {
                return false;
            }
            if matches!(ev.key, Key::Command('s' | 'S')) {
                if !st.viewers.knowledge.saving {
                    save_active_editor(st, tx);
                }
                return true;
            }
            if ev.key == Key::Escape {
                request_leave_editor(st, tx);
                return true;
            }
            false
        })
        .build(&k_kit);

    let editor_wrap = col()
        .key("knowledge/raw-editor/body")
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .child(editor_el);

    // Footer bar (`Editor.tsx:90-100`): error or dirty status on left, Cancel + Save ⌘S on right.
    let mut footer = row()
        .key("knowledge/raw-editor/footer")
        .w_full()
        .shrink(0.0)
        .items_center()
        .gap(8.0)
        .px(16.0)
        .py(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

    if let Some(err) = &k.editor_error {
        footer = footer.child(
            text(err.clone())
                .font(text_sm(weight::NORMAL))
                .color(t.danger)
                .truncate()
                .min_w(0.0)
                .grow(1.0),
        );
    } else if k.dirty {
        footer = footer
            .child(
                text("Unsaved changes")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
            .child(el().grow(1.0).min_w(0.0));
    } else {
        footer = footer.child(el().grow(1.0).min_w(0.0));
    }

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::default()
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .key("knowledge/raw-editor/cancel"),
    )
    .on_press(|st: &mut State, tx: &mut Tx| {
        request_leave_editor(st, tx);
    });

    let save_label = row()
        .items_center()
        .gap(4.0)
        .child(
            text(if k.saving { "Saving…" } else { "Save" })
                .font(text_sm(weight::MEDIUM))
                .color(t.primary_foreground),
        )
        .child(
            text("⌘S")
                .font(text_xs(weight::NORMAL))
                .color(t.primary_foreground.alpha(0.6)),
        );

    let save_btn = button_with(
        cx,
        ButtonContent::El(save_label),
        ButtonProps::default()
            .variant(ButtonVariant::Default)
            .size(ButtonSize::Sm)
            .disabled(k.saving)
            .key("knowledge/raw-editor/save")
            .a11y_label("Save document"),
    )
    .on_press(|st: &mut State, tx: &mut Tx| {
        if !st.viewers.knowledge.saving {
            save_active_editor(st, tx);
        }
    });

    footer = footer.child(cancel_btn).child(save_btn);

    let mut root = col()
        .key("knowledge/raw-editor/root")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .child(editor_wrap)
        .child(footer);

    // Discard-changes AlertDialog (`Editor.tsx:101-112`).
    if k.editor_confirm_discard {
        let dialog_content = col()
            .w_full()
            .gap(16.0)
            .child(dialog_header(vec![
                dialog_title(cx, Some("knowledge/discard-dialog/title"), "Discard changes?"),
                dialog_description(
                    cx,
                    Some("knowledge/discard-dialog/desc"),
                    format!("Unsaved edits to {active_id} will be lost."),
                ),
            ]))
            .child(dialog_footer(
                cx,
                vec![
                    button(cx, "Keep editing", ButtonVariant::Outline, ButtonSize::Default)
                        .key("knowledge/discard-dialog/keep")
                        .on_press(|st: &mut State, _tx: &mut Tx| {
                            st.viewers.knowledge.editor_confirm_discard = false;
                        }),
                    button(cx, "Discard", ButtonVariant::Default, ButtonSize::Default)
                        .key("knowledge/discard-dialog/discard")
                        .on_press(|st: &mut State, tx: &mut Tx| {
                            confirm_discard_editor(st, tx);
                        }),
                ],
                DialogFooterProps::default(),
            ));

        let discard_dialog = dialog_with(
            cx,
            "knowledge/discard-dialog",
            true,
            dialog_content,
            DialogProps::default()
                .max_width(448.0)
                .show_close_button(false)
                .title_key("knowledge/discard-dialog/title")
                .description_key("knowledge/discard-dialog/desc")
                .on_close(Rc::new(|st: &mut State, _tx: &mut Tx| {
                    st.viewers.knowledge.editor_confirm_discard = false;
                })),
        );
        root = root.child(discard_dialog);
    }

    root
}
