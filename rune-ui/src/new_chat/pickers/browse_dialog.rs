//! Remote / local folder browser dialog backed by `path_complete`.
//!
//! Direct port of `BrowseDialog` in `crates/desktop/ui/src/components/chat/NewChatPane.tsx`
//! (lines 948–1007).

use rune::{Color, Cursor, Cx, El, ScrollSpec, TextStyle, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::machine_picker::MachineRow;
use crate::theme;
use crate::ui::{self, ButtonSize, ButtonVariant};

/// Render `BrowseDialog` when `s.pickers.browse_open` is true for `machine`.
pub fn browse_dialog(s: &State, cx: &mut Cx<State>, machine: &MachineRow) -> El {
    if !s.pickers.browse_open {
        return el().hidden(true);
    }

    let t = theme::tok(cx);
    let r_md = (t.radius - 2.0).max(4.0);
    let title = format!("Folder on {}", machine.name);
    let path_str = s.pickers.browse_path.text.as_str();
    let trimmed = path_str.trim();
    let machine_id = machine.id.clone();

    let header = col().w_full().gap(8.0).child(
        text(title.clone())
            .key("new-chat/browse-dialog/title")
            .role("heading")
            .level(2)
            .font(TextStyle::new(18.0, 600.0).lh(18.0))
            .color(t.foreground),
    );

    // `<Input value={path} className="font-mono" aria-label={`Folder on ${machine.name}`} autoFocus />`
    let path_input = ui::input_with(
        cx,
        "new-chat/browse-dialog/path",
        &s.pickers.browse_path,
        ui::InputProps::default().placeholder("~/"),
    )
    .label(title)
    .font(TextStyle::new(14.0, 400.0).mono().lh(20.0))
    .autofocus()
    .w_full()
    .on_edit(|s: &mut State| &mut s.pickers.browse_path)
    .on_input_change(move |s: &mut State, _tx: &mut Tx| {
        crate::new_chat::pickers::request_path_complete(s, machine_id.clone());
    })
    .on_submit(|s: &mut State, tx: &mut Tx| {
        s.pickers.accept_browse_dialog(tx);
    });

    // Only show candidates matching the exact asked text (mirrors `const shown = asked === path ? data : undefined`).
    let shown = s
        .pickers
        .browse_completion
        .as_ref()
        .filter(|_| s.pickers.browse_asked == path_str);

    let mut list = col().w_full().gap(2.0);
    if let Some(comp) = shown {
        let token_start = comp.token_start as usize;
        let token_end = comp.token_end as usize;
        let machine_id_click = machine.id.clone();
        for c in comp.candidates.iter().filter(|c| c.is_dir) {
            let insert = c.insert.clone();
            let display = c.display.clone();
            let mid = machine_id_click.clone();
            list = list.child(
                row()
                    .key(format!("new-chat/browse-dialog/cand/{insert}"))
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(r_md)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.accent)
                    .press_fill(t.bg_layer_3)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let cur = s.pickers.browse_path.text.clone();
                        let start = token_start.min(cur.len());
                        let end = token_end.min(cur.len()).max(start);
                        if cur.is_char_boundary(start) && cur.is_char_boundary(end) {
                            let next = format!("{}{}{}", &cur[..start], insert, &cur[end..]);
                            s.pickers.browse_path.replace_text(&next);
                            crate::new_chat::pickers::request_path_complete(s, mid.clone());
                        }
                    })
                    .child(icons::folder(16.0, t.fg_secondary))
                    .child(
                        text(display)
                            .font(TextStyle::new(14.0, 400.0).mono().lh(20.0))
                            .color(t.foreground)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }
    }

    // `max-h-60 overflow-y-auto` -> max_h 240px
    let candidates_scroll = col()
        .key("new-chat/browse-dialog/candidates")
        .w_full()
        .max_h(240.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list);

    let cancel_btn = ui::button(cx, text("Cancel"), ButtonVariant::Outline, ButtonSize::Default)
        .key("new-chat/browse-dialog/cancel")
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.pickers.close_browse_dialog(tx);
        });

    let mut use_btn = ui::button(
        cx,
        text("Use this folder"),
        ButtonVariant::Default,
        ButtonSize::Default,
    )
    .key("new-chat/browse-dialog/accept")
    .default_button();

    if trimmed.is_empty() {
        use_btn = use_btn.disabled(true).dim(0.5);
    } else {
        use_btn = use_btn.on_press(|s: &mut State, tx: &mut Tx| {
            s.pickers.accept_browse_dialog(tx);
        });
    }

    let footer = row()
        .w_full()
        .items_center()
        .justify_end()
        .gap(8.0)
        .child(spacer())
        .child(cancel_btn)
        .child(use_btn);

    let content = col()
        .key("new-chat/browse-dialog/content")
        .w(448.0)
        .max_w(448.0)
        .padding(24.0)
        .gap(16.0)
        .labelled_by("new-chat/browse-dialog/title")
        .modal_tx(true, |s: &mut State, tx: &mut Tx| {
            s.pickers.close_browse_dialog(tx);
        })
        .on_escape(|s: &mut State, tx: &mut Tx| {
            s.pickers.close_browse_dialog(tx);
        })
        .focus_return("new-chat/folder-picker/trigger")
        .child(header)
        .child(path_input)
        .child(candidates_scroll)
        .child(footer);

    ui::dialog(cx, "new-chat/browse-dialog", true, content)
}
