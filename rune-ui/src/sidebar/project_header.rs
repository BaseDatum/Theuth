//! Collapsible `ProjectHeader` row (rendered inside `El::virtual_rows`) and shared
//! `ProjectMenu` dropdown portal (new chat in project, edit icon & colour, expand/collapse).
//!
//! Ports `ProjectHeader` and `ProjectMenu` from `components/sidebar/SessionList.tsx`.
//! Owned by the `sidebar-list` lane.

use rune::{
    Align, Cursor, Cx, El, FocusGroupAxis, HasPopup, Orientation, PointerPress, Side, Tx, col, el,
    row, text,
};

use crate::app::{Route, State};
use crate::icons;
use crate::new_chat::pickers::project_style::{color_for, render_project_glyph};
use crate::sidebar::indicators;
use crate::theme::{Tok, text_px, weight};
use crate::ui::popover::popover_portal;
use crate::ui::{DropdownMenuItemProps, PopoverAnchor, PopoverProps, dropdown_menu_item};

/// Sidebar display name of the `None` (no project) bucket (`SessionList.tsx` `UNGROUPED`).
pub const UNGROUPED: &str = "Ungrouped";

/// Key of the single shared `ProjectMenu` portal mounted outside `El::virtual_rows`.
pub const PROJECT_MENU_KEY: &str = "sidebar/project-menu";

/// Anchor target for the shared `ProjectMenu` portal outside `El::virtual_rows`.
///
/// `name == ""` represents the `Ungrouped` bucket, matching `ListState::collapsed_projects`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMenuTarget {
    pub name: String,
    pub anchor_key: String,
}

/// Menu label of the project header's new-chat action (`SessionList.tsx` `newChatLabel`).
pub fn new_chat_label(project: Option<&str>) -> String {
    match project {
        None => "New chat (no project)".to_string(),
        Some(p) => format!("New chat in \u{201C}{p}\u{201D}"),
    }
}

/// Navigate to `Route::NewChat` seeded with `project` (`None` explicitly picks no project).
pub fn open_new_chat_in_project(s: &mut State, project: Option<String>, tx: &mut Tx) {
    s.pickers.reset_draft(project.clone());
    if project.is_none() {
        // Explicitly select "No project" instead of letting default resolution pick a project.
        s.pickers.project_override = Some(None);
    }
    crate::app::navigate(s, Route::NewChat, tx);
}

/// Toggle collapsed state for `bucket_key` (`""` = Ungrouped) and rebuild virtualized rows.
pub fn toggle_project_collapse(s: &mut State, bucket_key: &str) {
    if !s.sidebar.list.collapsed_projects.remove(bucket_key) {
        s.sidebar
            .list
            .collapsed_projects
            .insert(bucket_key.to_owned());
    }
    crate::sidebar::store::rebuild_rows(s);
}

/// Collision-free key segment distinguishing `None` (Ungrouped) from any named project.
fn project_key_segment(name: Option<&str>) -> String {
    match name {
        None => "ungrouped".to_string(),
        Some(p) => format!("named:{p}"),
    }
}

/// Render a collapsible project bucket header (`name = None` for `Ungrouped`) inside `virtual_rows`.
pub fn project_header_row(
    s: &State,
    t: Tok,
    dark: bool,
    name: Option<&str>,
    count: usize,
    running: usize,
    collapsed: bool,
) -> El {
    let bucket_key = name.unwrap_or("");
    let label = name.unwrap_or(UNGROUPED);
    let key_seg = project_key_segment(name);
    let row_key = format!("sidebar/proj/{key_seg}");
    let toggle_key = format!("sidebar/proj/{key_seg}/toggle");
    let new_key = format!("sidebar/proj/{key_seg}/new");
    let menu_key = format!("sidebar/proj/{key_seg}/menu");

    let menu_open = s
        .sidebar
        .list
        .project_menu_target
        .as_ref()
        .is_some_and(|target| target.name == bucket_key && target.anchor_key == menu_key);

    let hover_bg = t.sidebar_accent.alpha(if dark { 0.35 } else { 0.45 });

    // Resolve project icon & colour without `Cx` (called inside `El::virtual_rows`).
    let style = name.and_then(|p| s.pickers.project_styles.get(p));
    let glyph_name = style.and_then(|st| st.icon.as_deref());
    let glyph_color = color_for(style.and_then(|st| st.color.as_deref()), &t);

    let chevron = if collapsed {
        icons::chevron_right(14.0, t.fg_tertiary)
    } else {
        icons::chevron_down(14.0, t.fg_tertiary)
    };

    let bucket_for_toggle = bucket_key.to_owned();
    let bucket_for_ctx = bucket_key.to_owned();
    let anchor_for_ctx = menu_key.clone();

    let mut toggle_btn = row()
        .key(toggle_key)
        .role("button")
        .label(label)
        .expanded(!collapsed)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(6.0)
        .items_center()
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            toggle_project_collapse(s, &bucket_for_toggle);
        })
        .on_secondary_press(move |s: &mut State, _press: PointerPress, _tx: &mut Tx| {
            s.sidebar.list.project_menu_target = Some(ProjectMenuTarget {
                name: bucket_for_ctx.clone(),
                anchor_key: anchor_for_ctx.clone(),
            });
        })
        .child(chevron)
        .child(render_project_glyph(glyph_name, 14.0, glyph_color))
        .child(
            text(label)
                .font(text_px(13.0, 18.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .help_when_truncated(label),
        );

    if running > 0 {
        toggle_btn = toggle_btn.child(
            row()
                .items_center()
                .gap(4.0)
                .px(4.0)
                .child(indicators::pulse_dot(6.0, t.status_success_fg))
                .child(
                    text(running.to_string())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_success_fg),
                ),
        );
    } else if collapsed && count > 0 {
        toggle_btn = toggle_btn.child(
            text(count.to_string())
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .px(2.0),
        );
    }

    let new_label = new_chat_label(name);
    let project_for_new = name.map(str::to_owned);
    let mut new_btn = el()
        .key(new_key)
        .role("button")
        .label(new_label.clone())
        .help(new_label)
        .size(22.0, 22.0)
        .items_center()
        .justify_center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .hover_fill(t.sidebar_accent)
        .press_fill(t.sidebar_accent.alpha(0.8))
        .child(icons::plus(14.0, t.fg_secondary))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            open_new_chat_in_project(s, project_for_new.clone(), tx);
        });
    if !menu_open {
        new_btn = new_btn.group_opacity(0.0, 1.0);
    }

    let bucket_for_menu = bucket_key.to_owned();
    let anchor_for_menu = menu_key.clone();
    let mut menu_btn = el()
        .key(menu_key)
        .role("button")
        .label("Project options")
        .help("Project options")
        .has_popup(HasPopup::Menu)
        .expanded(menu_open)
        .size(22.0, 22.0)
        .items_center()
        .justify_center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .hover_fill(t.sidebar_accent)
        .press_fill(t.sidebar_accent.alpha(0.8))
        .child(icons::more_horizontal(14.0, t.fg_secondary))
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let same = s
                .sidebar
                .list
                .project_menu_target
                .as_ref()
                .is_some_and(|cur| {
                    cur.name == bucket_for_menu && cur.anchor_key == anchor_for_menu
                });
            if same {
                s.sidebar.list.project_menu_target = None;
            } else {
                s.sidebar.list.project_menu_target = Some(ProjectMenuTarget {
                    name: bucket_for_menu.clone(),
                    anchor_key: anchor_for_menu.clone(),
                });
            }
        });
    if menu_open {
        menu_btn = menu_btn.fill(t.sidebar_accent);
    } else {
        menu_btn = menu_btn.group_opacity(0.0, 1.0);
    }

    row()
        .key(row_key)
        .w_full()
        .min_w(0.0)
        .h(32.0)
        .px(8.0)
        .gap(2.0)
        .items_center()
        .radius(8.0)
        .hover_group()
        .hover_fill(hover_bg)
        .child(toggle_btn)
        .child(new_btn)
        .child(menu_btn)
}

/// Single shared `ProjectMenu` portal mounted outside `El::virtual_rows`.
///
/// Anchors to `PopoverAnchor::Key(target.anchor_key)` and renders:
/// - `"New chat in “<project>”"` / `"New chat (no project)"`
/// - `"Icon & colour…"` (for named projects; opens `s.pickers.style_dialog_project`)
/// - `"Expand"` / `"Collapse"`
///
/// Note: `ProjectStyleDialog` itself is mounted once at the sidebar root by `app_sidebar.rs` so
/// keys never collide under `strict_keys(true)`.
pub fn project_menu_portal(s: &State, cx: &mut Cx<State>) -> El {
    let Some(target) = s.sidebar.list.project_menu_target.clone() else {
        return popover_portal(cx, PROJECT_MENU_KEY, false, el(), PopoverProps::default());
    };

    let bucket_key = target.name.clone();
    let project_opt: Option<&str> = if bucket_key.is_empty() {
        None
    } else {
        Some(bucket_key.as_str())
    };
    let collapsed = s.sidebar.list.collapsed_projects.contains(&bucket_key);

    let mut items: Vec<El> = Vec::with_capacity(3);

    // 1. New chat in project / no project
    let project_for_new = project_opt.map(str::to_owned);
    items.push(dropdown_menu_item(
        cx,
        PROJECT_MENU_KEY,
        format!("{PROJECT_MENU_KEY}/new"),
        new_chat_label(project_opt),
        DropdownMenuItemProps::default(),
        move |s: &mut State, tx: &mut Tx| {
            s.sidebar.list.project_menu_target = None;
            open_new_chat_in_project(s, project_for_new.clone(), tx);
        },
    ));

    // 2. Icon & colour… (omitted for Ungrouped, matching SessionList.tsx line 198)
    if let Some(proj_name) = project_opt {
        let proj_for_style = proj_name.to_owned();
        items.push(dropdown_menu_item(
            cx,
            PROJECT_MENU_KEY,
            format!("{PROJECT_MENU_KEY}/style"),
            "Icon & colour\u{2026}",
            DropdownMenuItemProps::default(),
            move |s: &mut State, _tx: &mut Tx| {
                s.sidebar.list.project_menu_target = None;
                s.pickers.style_dialog_project = Some(proj_for_style.clone());
                s.pickers.style_dialog_error = None;
            },
        ));
    }

    // 3. Expand / Collapse
    let bucket_for_fold = bucket_key;
    items.push(dropdown_menu_item(
        cx,
        PROJECT_MENU_KEY,
        format!("{PROJECT_MENU_KEY}/fold"),
        if collapsed { "Expand" } else { "Collapse" },
        DropdownMenuItemProps::default(),
        move |s: &mut State, _tx: &mut Tx| {
            s.sidebar.list.project_menu_target = None;
            toggle_project_collapse(s, &bucket_for_fold);
        },
    ));

    let content = col()
        .key(format!("{PROJECT_MENU_KEY}/items"))
        .role("menu")
        .orientation(Orientation::Vertical)
        .focus_group()
        .focus_group_axis(FocusGroupAxis::Vertical)
        .focus_group_wrap(true)
        .no_focus_follows()
        .w_full()
        .children(items);

    popover_portal(
        cx,
        PROJECT_MENU_KEY,
        true,
        content,
        PopoverProps::default()
            .side(Side::Right)
            .align(Align::Start)
            .side_offset(4.0)
            .width(Some(192.0)) // w-48
            .padding(4.0) // p-1
            .modal(true)
            .anchor(PopoverAnchor::Key(target.anchor_key))
            .a11y_label("Project options")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.list.project_menu_target = None;
            }),
    )
}
