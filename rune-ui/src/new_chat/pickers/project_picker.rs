//! Compact borderless Project icon picker for the new-chat control row.
//!
//! Direct port of `NewChatProjectMenu` in `crates/desktop/ui/src/components/chat/NewChatPane.tsx`
//! (lines 362–410).

use rune::{Cx, El, TextStyle, Tx, el, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::icon_picker_menu::{
    IconPickerMenuProps, icon_picker_menu, picker_item, picker_label, picker_separator,
};
use crate::new_chat::pickers::project_create_dialog::project_create_dialog;
use crate::new_chat::pickers::project_style::project_icon;
use crate::theme;

pub const PROJECT_MENU_KEY: &str = "new-chat/project-picker";

/// Cross-lane entry point placed by `crate::new_chat` inside the new-chat options row.
///
/// Renders the `Pyramid` icon trigger + active dot + chevron, dropdown of `None` + active
/// projects (with `ProjectIcon` and `Check`) + separator + `+ New project…`, and mounts
/// `NewProjectDialog` when creating.
pub fn project_picker(s: &State, cx: &mut Cx<State>) -> El {
    let t = theme::tok(cx);
    let current = s.pickers.effective_project();
    let known = s.pickers.known_projects();
    let mut projects = known;
    if let Some(cur) = &current {
        if !projects.iter().any(|p| p == cur) {
            projects.push(cur.clone());
            projects.sort();
        }
    }

    let label = format!("Project: {}", current.as_deref().unwrap_or("None"));
    let active = current.is_some();
    let open = s.ui.is_open(PROJECT_MENU_KEY);
    let icon_color = if active || open {
        t.foreground
    } else {
        t.fg_secondary
    };

    let mut items = Vec::with_capacity(projects.len() + 4);
    items.push(picker_label(cx, "Project"));

    // "None" row
    let mut none_children = vec![
        text("None")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(t.popover_foreground)
            .grow(1.0)
            .min_w(0.0),
    ];
    if current.is_none() {
        none_children.push(icons::check(14.0, t.popover_foreground));
    }
    items.push(picker_item(
        cx,
        "new-chat/project-picker/none",
        PROJECT_MENU_KEY,
        false,
        false,
        false,
        8.0,
        |s: &mut State, _tx: &mut Tx| {
            crate::new_chat::pickers::select_project(s, None);
        },
        none_children,
    ));

    // Known project rows
    for p in &projects {
        let p_name = p.clone();
        let is_selected = current.as_deref() == Some(p.as_str());
        let mut row_children = vec![
            project_icon(s, cx, Some(p.as_str()), 14.0),
            text(p.clone())
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.popover_foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        ];
        if is_selected {
            row_children.push(icons::check(14.0, t.popover_foreground));
        }
        items.push(picker_item(
            cx,
            format!("new-chat/project-picker/item/{p}"),
            PROJECT_MENU_KEY,
            false,
            false,
            false,
            8.0,
            move |s: &mut State, _tx: &mut Tx| {
                crate::new_chat::pickers::select_project(s, Some(p_name.clone()));
            },
            row_children,
        ));
    }

    items.push(picker_separator(cx));

    // "+ New project…" row
    items.push(picker_item(
        cx,
        "new-chat/project-picker/new",
        PROJECT_MENU_KEY,
        false,
        false,
        false,
        8.0,
        |s: &mut State, _tx: &mut Tx| {
            s.pickers.open_new_project_dialog();
        },
        vec![
            icons::plus(14.0, t.fg_secondary),
            text("New project…")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_secondary),
        ],
    ));

    let menu = icon_picker_menu(
        s,
        cx,
        IconPickerMenuProps {
            key: PROJECT_MENU_KEY,
            aria_label: label.clone(),
            tooltip: label,
            active,
            disabled: false,
            // `w-[min(16rem,calc(100vw-2rem))]` -> 256px
            content_width: 256.0,
            content_padding: 4.0,
            trigger: icons::pyramid(16.0, icon_color).group_color(t.foreground),
            header: None,
            footer: None,
            items,
        },
    );

    if s.pickers.create_project_open {
        el().key("new-chat/project-picker-host")
            .child(menu)
            .child(project_create_dialog(s, cx))
    } else {
        menu
    }
}
