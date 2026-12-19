//! Port of `crates/desktop/ui/src/components/chat/Panes.tsx`:
//! mounts the standalone `trellis::workspace_view` via [`TheuthViewRenderer`], configures
//! `floating: None`, `navigation: Focus`, `keymap: { FrameToggle: "Mod+Alt+Enter" }`, custom
//! panel menu (filtering unused float/dock/hide + appending Pop out & "Recently closed" submenu),
//! `CornerTabs` macOS traffic-light start inset, `EmptyWorkspace`, sidebar drag drop-zone overlay,
//! and phone single-pane fallback.
//! Owned by lane `panes-adapter-core`.

use rune::{Align, Cx, El, TextStyle, Tx, col, el, row, spacer, text};
use trellis::{
    BuiltInMenuId, MenuEntry, MenuItem, PanelMenuContext, ViewRenderCtx, ViewRenderer,
    WorkspaceAccess, menu::MenuAction,
};

use crate::app::{Route, State};
use crate::icons;
use crate::new_chat::header::MOBILE_BREAKPOINT;
use crate::new_chat::pickers::{MAIN_ID, active_space_default_project, bg_color_for};
use crate::new_chat::sidebar_toggle::sidebar_toggle;
use crate::panes::{DropEdge, lib_panes, lib_popout, lib_tile_shell};
use crate::sidebar::workspaces as sidebar_spaces;
use crate::theme::tok;
use crate::ui::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};

pub struct TheuthViewRenderer;

impl ViewRenderer<State> for TheuthViewRenderer {
    fn render_content(&self, state: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> El {
        crate::panes::pane_leaf::render_pane_leaf(state, cx, ctx)
    }

    fn render_tab_icon(&self, state: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> Option<El> {
        crate::panes::pane_leaf::render_tab_icon(state, cx, ctx)
    }

    fn render_empty(&self, state: &State, cx: &mut Cx<State>) -> Option<El> {
        Some(view_empty_workspace(state, cx))
    }

    fn customize_panel_menu(
        &self,
        state: &State,
        entries: Vec<MenuEntry>,
        ctx: &PanelMenuContext,
    ) -> Vec<MenuEntry> {
        customize_panel_menu(state, entries, ctx)
    }
}

pub fn workspace_access() -> WorkspaceAccess<State> {
    WorkspaceAccess {
        get: |s| &s.panes.ws,
        get_mut: |s| &mut s.panes.ws,
    }
}

/// Sync Trellis workspace palette tokens with light/dark polarity.
pub fn sync_theme_tokens(s: &mut State, dark: bool) {
    s.panes.ws.is_dark = dark;
    s.panes.ws.options.tokens = Some(crate::theme_kit::trellis_tokens(
        crate::theme::tok_for(dark),
        dark,
    ));
}

/// Remove leading, trailing, and consecutive duplicate separators from a menu entry list.
fn tidy_entries(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            MenuEntry::Separator => {
                if !out.is_empty() && !matches!(out.last(), Some(MenuEntry::Separator)) {
                    out.push(MenuEntry::Separator);
                }
            }
            MenuEntry::Item(item) => out.push(MenuEntry::Item(item)),
        }
    }
    while matches!(out.last(), Some(MenuEntry::Separator)) {
        out.pop();
    }
    out
}

/// Customize Trellis's default panel menu to match `Panes.tsx`:
/// - Filters out `float`, `dock`, and `hide` (theuth uses `floating: false` and no hidden drawer).
/// - Inserts `"Pop out"` when pop-out windows are supported and the view is not a draft.
/// - Appends a `"Recently closed"` submenu listing `State::panes.closed_stack` newest-first,
///   with `"⌘⇧T"` shortcut hint on the newest entry.
pub fn customize_panel_menu(
    s: &State,
    entries: Vec<MenuEntry>,
    ctx: &PanelMenuContext,
) -> Vec<MenuEntry> {
    let mut filtered: Vec<MenuEntry> = entries
        .into_iter()
        .filter(|entry| match entry {
            MenuEntry::Separator => true,
            MenuEntry::Item(item) => {
                let id_str = item.id.as_deref().unwrap_or("");
                let hidden_by_id = matches!(
                    id_str,
                    "float" | "dock" | "hide"
                );
                let hidden_by_action = matches!(
                    item.action,
                    Some(MenuAction::BuiltIn {
                        id: BuiltInMenuId::Float | BuiltInMenuId::Dock | BuiltInMenuId::Hide,
                        ..
                    })
                );
                !hidden_by_id && !hidden_by_action
            }
        })
        .collect();

    // Append Pop out action for non-draft leaves when multi-window pop-out is available.
    if lib_popout::can_popout() && !lib_panes::is_draft(&ctx.view.id) {
        let popout_item = MenuEntry::Item(MenuItem {
            id: Some("popout".into()),
            label: "Pop out".into(),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: Some(MenuAction::Custom(format!("popout:{}", ctx.view.id))),
            items: None,
        });
        // Insert just before the first `close` item if present, else at the end.
        if let Some(pos) = filtered.iter().position(|e| {
            matches!(
                e,
                MenuEntry::Item(item)
                    if item.id.as_deref() == Some("close")
                        || matches!(
                            item.action,
                            Some(MenuAction::BuiltIn {
                                id: BuiltInMenuId::Close,
                                ..
                            })
                        )
            )
        }) {
            filtered.insert(pos, popout_item);
            filtered.insert(pos + 1, MenuEntry::Separator);
        } else {
            filtered.push(MenuEntry::Separator);
            filtered.push(popout_item);
        }
    }

    // Append "Recently closed" submenu when closed tiles are available to reopen.
    if !s.panes.closed_stack.is_empty() {
        let reopen_items: Vec<MenuItem> = s
            .panes
            .closed_stack
            .iter()
            .rev()
            .enumerate()
            .map(|(idx, closed)| {
                let label = if closed.title.trim().is_empty() {
                    closed
                        .view_type
                        .strip_prefix("tile:")
                        .unwrap_or(&closed.leaf)
                        .to_owned()
                } else {
                    closed.title.clone()
                };
                MenuItem {
                    id: Some(format!("reopen-{}", closed.leaf)),
                    label,
                    shortcut: if idx == 0 {
                        Some("⌘⇧T".into())
                    } else {
                        None
                    },
                    disabled: false,
                    checked: None,
                    danger: false,
                    action: Some(MenuAction::Custom(format!("reopen:{}", closed.leaf))),
                    items: None,
                }
            })
            .collect();

        filtered.push(MenuEntry::Separator);
        filtered.push(MenuEntry::Item(MenuItem {
            id: Some("reopen-closed".into()),
            label: "Recently closed".into(),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: None,
            items: Some(reopen_items),
        }));
    }

    tidy_entries(filtered)
}

/// Empty workspace landing view (`EmptyWorkspace` in `Panes.tsx`):
/// top-left macOS traffic-light clearance + optional `SidebarToggle`, centered `LayoutDashboard`
/// card, active Space badge & empty-space/normal prompt, `+ New chat` (and optional `Switch space`)
/// CTA buttons, and floating composer dock overlay.
pub fn view_empty_workspace(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let active_lens = sidebar_spaces::active_lens(s);
    let is_custom_space = active_lens.id != MAIN_ID;
    let empty_custom_space = is_custom_space
        && active_lens
            .projects
            .as_ref()
            .is_some_and(|ps| ps.is_empty());
    let archived = crate::new_chat::pickers::archived_project_names(&s.pickers.projects);
    let default_project = active_space_default_project(
        &s.pickers.lenses,
        &s.pickers.active_lens_id,
        &s.pickers.last_project_by_lens,
        None,
        &archived,
    );
    let has_multiple_spaces = s.pickers.lenses.iter().filter(|l| !l.archived).count() > 1;
    let space_dot_color = bg_color_for(active_lens.color.as_deref(), t);

    let corner_inset = lib_tile_shell::corner_tab_inset(s).max(12.0);
    let show_toggle = lib_tile_shell::needs_sidebar_toggle(s, true);

    let mut top_bar = row()
        .key("panes/empty/header")
        .w_full()
        .h(crate::app::TITLEBAR_HEIGHT)
        .items_center()
        .pl(corner_inset)
        .pr(12.0)
        .gap(8.0);
    if show_toggle {
        top_bar = top_bar.child(sidebar_toggle(s, cx));
    }
    top_bar = top_bar.child(spacer().window_drag());

    // 40×40 rounded-xl icon container (`size-10 rounded-xl bg-bg-layer-1 border border-border-subtle`).
    let icon_card = el()
        .key("panes/empty/icon-card")
        .size(40.0, 40.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .center()
        .child(icons::render(&icons::raw::LAYOUT_DASHBOARD, 20.0, t.fg_secondary));

    let heading_text = if is_custom_space {
        active_lens.name.clone()
    } else {
        "No open panes".to_owned()
    };

    let mut title_row = row()
        .key("panes/empty/title-row")
        .items_center()
        .justify_center()
        .gap(8.0);
    if let Some(dot_color) = space_dot_color {
        title_row = title_row.child(
            el().key("panes/empty/space-dot")
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(dot_color),
        );
    }
    title_row = title_row.child(
        text(heading_text)
            .font(TextStyle::new(15.0, 500.0).lh(20.0))
            .color(t.fg_primary),
    );

    let subtitle_str = if empty_custom_space {
        format!(
            "Choose projects for {} to focus your lists and chats.",
            active_lens.name
        )
    } else {
        "This space is empty. Drag any chat or view from the sidebar here, or start a new chat."
            .to_owned()
    };

    let subtitle = text(subtitle_str)
        .font(TextStyle::new(13.0, 400.0).lh(18.0))
        .color(t.fg_secondary)
        .align(Align::Center)
        .w_full()
        .wrap();

    let mut project_picker: Option<El> = None;
    if empty_custom_space {
        let active_projects: Vec<&crate::wire::types::Project> = s
            .pickers
            .projects
            .iter()
            .filter(|p| !archived.contains(&p.name))
            .collect();
        let selected_set = active_lens.projects.clone().unwrap_or_default();
        let mut list_col = col()
            .key("panes/empty/project-multiselect")
            .w_full()
            .min_w(0.0)
            .max_h(190.0)
            .padding(6.0)
            .gap(2.0)
            .radius(10.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            });

        if active_projects.is_empty() {
            list_col = list_col.child(
                text("No projects yet.")
                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                    .color(t.fg_tertiary)
                    .px(8.0)
                    .py(6.0),
            );
        } else {
            for proj in active_projects {
                let checked = selected_set.iter().any(|n| n == &proj.name);
                let space_id = active_lens.id.clone();
                let proj_name = proj.name.clone();
                let dot_color = bg_color_for(proj.color.as_deref(), t);
                let mut item_row = row()
                    .key(format!("panes/empty/proj/{}", proj.name))
                    .w_full()
                    .min_w(0.0)
                    .h(28.0)
                    .px(8.0)
                    .gap(8.0)
                    .items_center()
                    .radius(6.0)
                    .hover_fill(t.bg_layer_2)
                    .role("checkbox")
                    .checked(checked)
                    .label(format!("Toggle project {}", proj.name))
                    .focusable(true)
                    .press_on_return()
                    .cursor(rune::Cursor::Pointer)
                    .child(
                        el().size(14.0, 14.0)
                            .radius(4.0)
                            .center()
                            .fill(if checked { t.primary } else { t.bg_page })
                            .border(
                                1.0,
                                if checked {
                                    t.primary
                                } else {
                                    t.border_default
                                },
                            )
                            .child(if checked {
                                icons::check(10.0, t.primary_foreground)
                            } else {
                                el()
                            }),
                    );
                if let Some(dc) = dot_color {
                    item_row = item_row.child(el().size(7.0, 7.0).radius(4.0).fill(dc));
                }
                item_row = item_row
                    .child(
                        text(proj.name.clone())
                            .font(TextStyle::new(12.5, 400.0).lh(17.0))
                            .color(t.fg_primary)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let next_checked = !checked;
                        let add = if next_checked {
                            Some(vec![proj_name.clone()])
                        } else {
                            None
                        };
                        let remove = if !next_checked {
                            Some(vec![proj_name.clone()])
                        } else {
                            None
                        };
                        if let Some(lens) = st.pickers.lenses.iter_mut().find(|l| l.id == space_id) {
                            let list = lens.projects.get_or_insert_with(Vec::new);
                            if next_checked {
                                if !list.iter().any(|n| n == &proj_name) {
                                    list.push(proj_name.clone());
                                }
                            } else {
                                list.retain(|n| n != &proj_name);
                            }
                        }
                        crate::sidebar::store::rebuild_rows(st);
                        let sid_cb = space_id.clone();
                        st.rpc.call::<crate::wire::methods::WorkspaceSetProjects>(
                            (space_id.clone(), add, remove),
                            move |s2, res, _tx2| {
                                if let Ok(ws) = res {
                                    let updated = crate::new_chat::pickers::Lens::from_workspace(&ws);
                                    if let Some(l) = s2.pickers.lenses.iter_mut().find(|l| l.id == sid_cb) {
                                        *l = updated;
                                    }
                                    crate::sidebar::store::rebuild_rows(s2);
                                }
                            },
                        );
                    });
                list_col = list_col.child(item_row);
            }
        }
        project_picker = Some(list_col);
    }

    let cta_label = match default_project.as_deref() {
        Some(proj) if is_custom_space => format!("New chat in {proj}"),
        _ => "New chat".to_owned(),
    };

    let mut actions = row()
        .key("panes/empty/actions")
        .items_center()
        .justify_center()
        .gap(8.0);

    if !empty_custom_space {
        let new_chat_btn = button_with(
            cx,
            ButtonContent::Children(vec![
                icons::render(&icons::raw::PLUS, 14.0, t.fg_inverse),
                text(cta_label)
                    .font(TextStyle::new(13.0, 500.0).lh(18.0))
                    .color(t.fg_inverse),
            ]),
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key("panes/empty/new-chat")
                .has_svg(true),
        )
        .on_press(|s: &mut State, tx: &mut Tx| {
            crate::app::navigate(s, Route::NewChat, tx);
        });
        actions = actions.child(new_chat_btn);
    }

    if has_multiple_spaces {
        let switch_btn = button_with(
            cx,
            "Switch space",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key("panes/empty/switch-space"),
        )
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.sidebar.spaces.switcher_open = true;
        });
        actions = actions.child(switch_btn);
    }

    let mut center_card = col()
        .key("panes/empty/card")
        .max_w(360.0)
        .w_full()
        .items_center()
        .gap(12.0)
        .child(icon_card)
        .child(title_row)
        .child(subtitle);

    if let Some(picker) = project_picker {
        center_card = center_card.child(picker);
    }

    let center_card = center_card.child(actions);

    let mut root = col()
        .key("panes/empty")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .child(top_bar)
        .child(
            col()
                .key("panes/empty/body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .px(24.0)
                .child(center_card),
        );

    if let Some(dock) = crate::panes::floating::floating_composer_dock::view(s, cx) {
        root = root.child(dock);
    }

    root
}

/// Overlay drawn while dragging a session, view, or tile from the left sidebar onto the workspace
/// (`DragOverlay` in `Panes.tsx`): translucent accent drop-zone highlight, `"· new tab"` badge
/// when targeting a panel tab drop, and cursor-following ghost pill.
pub fn view_sidebar_drag_overlay(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let drag = s.panes.sidebar_drag.as_ref()?;
    let t = tok(cx);

    let mut layer = el()
        .key("panes/sidebar-drag-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full();

    if let Some(ref target) = drag.target {
        let z = lib_panes::zone(target);
        let mut zone_box = el()
            .key("panes/sidebar-drag-zone")
            .absolute(z.x as f32, z.y as f32)
            .size(z.w.max(0.0) as f32, z.h.max(0.0) as f32)
            .radius(8.0)
            .fill(t.fg_accent.alpha(0.14))
            .border(2.0, t.fg_accent.alpha(0.75))
            .center();

        if target.edge == DropEdge::Tab {
            let tab_badge = el()
                .key("panes/sidebar-drag-tab-badge")
                .px(10.0)
                .py(4.0)
                .radius(999.0)
                .fill(t.bg_elevated)
                .border(1.0, t.fg_accent.alpha(0.4))
                .child(
                    text("· new tab")
                        .font(TextStyle::new(12.0, 500.0).lh(16.0))
                        .color(t.fg_accent),
                );
            zone_box = zone_box.child(tab_badge);
        }

        layer = layer.child(zone_box);
    }

    let label_text = if drag.label.trim().is_empty() {
        "Pane".to_owned()
    } else {
        drag.label.clone()
    };

    let ghost_pill = row()
        .key("panes/sidebar-drag-ghost")
        .absolute((drag.pointer_x + 12.0) as f32, (drag.pointer_y + 12.0) as f32)
        .max_w(220.0)
        .px(10.0)
        .py(6.0)
        .radius(8.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(4.0, 12.0, t.fg_primary.alpha(0.14))
        .items_center()
        .gap(6.0)
        .child(
            text(label_text)
                .font(TextStyle::new(12.5, 500.0).lh(16.0))
                .color(t.fg_primary)
                .min_w(0.0)
                .truncate(),
        );

    layer = layer.child(ghost_pill);
    Some(layer)
}

/// Top-level pane workspace view (`Panes` in `Panes.tsx`):
/// - Below `MOBILE_BREAKPOINT` (`768px`) or when `s.panes.is_mobile`, renders the focused/first
///   pane directly as a single-pane fallback.
/// - On desktop, mounts `trellis::workspace_view` with [`TheuthViewRenderer`], plus the
///   [`floating_composer_dock`] and [`view_sidebar_drag_overlay`] overlays.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let is_mobile = s.panes.is_mobile || cx.window_width() < MOBILE_BREAKPOINT;

    if is_mobile {
        let single_leaf = s
            .panes
            .focused
            .clone()
            .filter(|l| s.panes.leaves.contains(l))
            .or_else(|| s.panes.first.clone())
            .or_else(|| s.panes.leaves.first().cloned());

        return match single_leaf {
            Some(leaf_id) => {
                let doc = s.panes.ws.get_document();
                let rec = doc.views.get(&leaf_id);
                let ctx = ViewRenderCtx {
                    view_id: leaf_id.clone(),
                    view_type: rec
                        .map(|r| r.view_type.clone())
                        .unwrap_or_else(|| crate::panes::CHAT_TYPE.to_owned()),
                    panel_id: "mobile".into(),
                    title: rec.and_then(|r| r.title.clone()).unwrap_or_default(),
                    badge: None,
                    selected: true,
                    focused: true,
                    visible: true,
                    interactive: true,
                    placement: trellis::ViewPlacement::Docked,
                    single_in_panel: true,
                    is_first_panel: true,
                    body_rect: trellis::Rect::ZERO,
                    scale: 1.0,
                    titlebar_overlay_height: 0.0,
                    titlebar_overlay_inset_end: 0.0,
                    params: rec.and_then(|r| r.params.clone()).unwrap_or_default(),
                };
                col()
                    .key("panes/mobile-root")
                    .w_full()
                    .h_full()
                    .min_w(0.0)
                    .min_h(0.0)
                    .child(crate::panes::pane_leaf::render_pane_leaf(s, cx, &ctx))
            }
            None => view_empty_workspace(s, cx),
        };
    }

    let live_tokens = crate::theme_kit::trellis_tokens(crate::theme::tok(cx), cx.system_dark());
    let ws_el = trellis::workspace_view_with_tokens(
        s,
        cx,
        workspace_access(),
        &TheuthViewRenderer,
        Some(live_tokens),
    );

    let mut root = col()
        .key("panes/root")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(ws_el);

    if !s.panes.leaves.is_empty()
        && let Some(dock) = crate::panes::floating::floating_composer_dock::view(s, cx)
    {
        root = root.child(dock);
    }

    if let Some(drag_overlay) = view_sidebar_drag_overlay(s, cx) {
        root = root.child(drag_overlay);
    }

    root
}
