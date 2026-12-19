//! Dialog opened by "+ New project…" inside the compact new-chat Project menu.
//!
//! Direct port of `NewProjectDialog` in `crates/desktop/ui/src/components/chat/NewChatPane.tsx`
//! (lines 260–360).

use rune::{Cx, El, LoopSpec, TextStyle, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::project_style::{
    ProjectColorKey, ProjectColorPickerSize, ProjectIconPickerSize, project_chip_preview,
    project_color_picker, project_icon_picker,
};
use crate::theme;
use crate::ui::{self, ButtonSize, ButtonVariant};

/// Render `NewProjectDialog` when `s.pickers.create_project_open` is true.
pub fn project_create_dialog(s: &State, cx: &mut Cx<State>) -> El {
    if !s.pickers.create_project_open {
        return el().hidden(true);
    }

    let t = theme::tok(cx);
    let pending = s.pickers.create_project_pending;
    let name_str = s.pickers.create_project_name.text.as_str();
    let trimmed = name_str.trim();
    let icon = s.pickers.create_project_icon.as_deref();
    let color = s.pickers.create_project_color;
    let color_str = color.map(ProjectColorKey::as_str);
    let has_style = icon.is_some() || color.is_some();

    let header = col().w_full().gap(8.0).child(
        text("New project")
            .key("new-chat/new-project/title")
            .role("heading")
            .level(2)
            .font(TextStyle::new(18.0, 600.0).lh(18.0))
            .color(t.foreground),
    );

    // `<Input autoFocus placeholder="Project name" maxLength={128} aria-label="Project name" ... />`
    let name_input = ui::input_with(
        cx,
        "new-chat/new-project/name",
        &s.pickers.create_project_name,
        ui::InputProps::default().placeholder("Project name"),
    )
    .label("Project name")
    .max_len(128)
    .autofocus()
    .w_full()
    .on_edit(|s: &mut State| &mut s.pickers.create_project_name)
    .on_input_change(|s: &mut State, _| {
        // Enforce `maxLength={128}` on UTF-8 characters.
        if s.pickers.create_project_name.text.chars().count() > 128 {
            let truncated: String = s
                .pickers
                .create_project_name
                .text
                .chars()
                .take(128)
                .collect();
            s.pickers.create_project_name.replace_text(&truncated);
        }
        if s.pickers.create_project_error.is_some() {
            s.pickers.create_project_error = None;
        }
    })
    .on_submit(|s: &mut State, tx: &mut Tx| {
        crate::new_chat::pickers::submit_new_project_dialog(s, tx);
    });

    // Preview row: `flex min-w-0 items-center justify-between gap-2`
    let preview_left = row()
        .min_w(0.0)
        .grow(1.0)
        .items_center()
        .gap(8.0)
        .child(
            text("Preview")
                .font(TextStyle::new(12.0, 500.0).lh(16.0))
                .color(t.fg_secondary),
        )
        .child(project_chip_preview(
            cx,
            name_str,
            icon,
            color_str,
            "Project name",
        ));

    let mut preview_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(preview_left);

    if has_style {
        let mut clear_btn = ui::button(
            cx,
            text("Clear style")
                .font(TextStyle::new(12.0, 500.0).lh(16.0))
                .color(t.fg_secondary),
            ButtonVariant::Ghost,
            ButtonSize::Sm,
        )
        .key("new-chat/new-project/clear-style")
        .h(24.0)
        .px(8.0);

        if pending {
            clear_btn = clear_btn.disabled(true).dim(0.5);
        } else {
            clear_btn = clear_btn.on_press(|s: &mut State, _tx: &mut Tx| {
                s.pickers.create_project_icon = None;
                s.pickers.create_project_color = None;
            });
        }
        preview_row = preview_row.child(clear_btn);
    }

    let icon_section = col()
        .w_full()
        .gap(4.0)
        .child(
            text("Icon")
                .font(TextStyle::new(12.0, 500.0).lh(16.0))
                .color(t.fg_secondary),
        )
        .child(project_icon_picker(
            cx,
            "new-chat/new-project/icons",
            icon,
            color_str,
            ProjectIconPickerSize::Md,
            pending,
            |s: &mut State, picked: Option<String>, _tx: &mut Tx| {
                s.pickers.create_project_icon = picked;
            },
        ));

    let color_section = col()
        .w_full()
        .gap(4.0)
        .child(
            text("Colour")
                .font(TextStyle::new(12.0, 500.0).lh(16.0))
                .color(t.fg_secondary),
        )
        .child(project_color_picker(
            cx,
            "new-chat/new-project/colors",
            color_str,
            true,
            ProjectColorPickerSize::Md,
            pending,
            |s: &mut State, picked: Option<ProjectColorKey>, _tx: &mut Tx| {
                s.pickers.create_project_color = picked;
            },
        ));

    // `flex flex-col gap-2 rounded-lg border border-border-subtle bg-layer-1 p-3`
    let style_card = col()
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .radius(t.radius)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(preview_row)
        .child(icon_section)
        .child(color_section);

    let mut body = col()
        .w_full()
        .gap(12.0)
        .child(name_input)
        .child(style_card);

    if let Some(err) = &s.pickers.create_project_error {
        body = body.child(
            text(err.clone())
                .key("new-chat/new-project/error")
                .role("alert")
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    let cancel_btn = ui::button(cx, text("Cancel"), ButtonVariant::Outline, ButtonSize::Default)
        .key("new-chat/new-project/cancel")
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.pickers.close_new_project_dialog(tx);
        });

    let submit_disabled = trimmed.is_empty() || pending;
    let mut submit_label = row().items_center().gap(6.0);
    if pending {
        submit_label = submit_label.child(
            icons::loader_2(14.0, t.primary_foreground)
                .looping(LoopSpec::rotation(1.0).essential(true)),
        );
    }
    submit_label = submit_label.child(text("Create project"));

    let mut submit_btn = ui::button(
        cx,
        submit_label,
        ButtonVariant::Default,
        ButtonSize::Default,
    )
    .key("new-chat/new-project/submit")
    .default_button();

    if submit_disabled {
        submit_btn = submit_btn.disabled(true).dim(0.5);
    } else {
        submit_btn = submit_btn.on_press(|s: &mut State, tx: &mut Tx| {
            crate::new_chat::pickers::submit_new_project_dialog(s, tx);
        });
    }

    let footer = row()
        .w_full()
        .items_center()
        .justify_end()
        .gap(8.0)
        .child(spacer())
        .child(cancel_btn)
        .child(submit_btn);

    // `DialogContent className="p-5 sm:max-w-md"` -> width 448px, padding 20px, gap 16px
    let content = col()
        .key("new-chat/new-project/content")
        .w(448.0)
        .max_w(448.0)
        .padding(20.0)
        .gap(16.0)
        .labelled_by("new-chat/new-project/title")
        .modal_tx(true, |s: &mut State, tx: &mut Tx| {
            s.pickers.close_new_project_dialog(tx);
        })
        .on_escape(|s: &mut State, tx: &mut Tx| {
            s.pickers.close_new_project_dialog(tx);
        })
        .focus_return("new-chat/project-picker/trigger")
        .child(header)
        .child(body)
        .child(footer);

    ui::dialog(cx, "new-chat/new-project-dialog", true, content)
}
