//! Tab bar, individual tabs, overflow scrolling, badge/dot/close hover rules, and tab keyboard
//! navigation mirroring `@danfessler/trellis` `workspace.ts` + `style.css` 1:1.
//! Owned by lane `trellis-tabs`.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{
    Color, Cursor, Cx, Drag, El, HasPopup, Icon, Key, KeyEvent, Orientation, Phase, PointerPress,
    TextStyle, Tx, el, icon, row, text,
};

use crate::dnd::{self, TabSortItem, TabSortState};
use crate::menu::{self, ICON_CLOSE, ICON_MORE, MenuAlign};
use crate::model::{
    PanelNode, Point, Rect, TabbarMode, ViewBadge, ViewRenderCtx, ViewRenderer,
};
use crate::motion;
use crate::popout_hooks;
use crate::style::ThemeTokens;
use crate::workspace::{Workspace, WorkspaceAccess};

// ---------------------------------------------------------------------------
// Concave bottom-corner flare SVGs for the selected tab (`style.css:310-335`)
// ---------------------------------------------------------------------------

static ICON_TAB_FLARE_LEFT: Icon = Icon {
    name: "trellis-tab-flare-left",
    view: 16.0,
    body: r#"<path d="M16 0 A16 16 0 0 1 0 16 L16 16 Z" fill="currentColor"/>"#,
};

static ICON_TAB_FLARE_RIGHT: Icon = Icon {
    name: "trellis-tab-flare-right",
    view: 16.0,
    body: r#"<path d="M0 0 A16 16 0 0 0 16 16 L0 16 Z" fill="currentColor"/>"#,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarMode {
    Normal,
    Overlay,
    Hidden,
}

fn view_tabbar_rule(ws: &Workspace, view_id: &str) -> TabbarMode {
    ws.doc
        .views
        .get(view_id)
        .and_then(|rec| ws.options.types.get(&rec.view_type))
        .map(|def| def.rules.tabbar)
        .unwrap_or(TabbarMode::Always)
}

pub(crate) fn is_view_closable(ws: &Workspace, view_id: &str) -> bool {
    ws.doc
        .views
        .get(view_id)
        .and_then(|rec| ws.options.types.get(&rec.view_type))
        .map_or(true, |def| def.rules.closable)
}

/// Resolve the effective tab-bar mode for `panel` (`always` / `auto` / `never` / `overlay`),
/// mirroring `barMode()` in `workspace.ts:3350`.
pub fn bar_mode(ws: &Workspace, panel: &PanelNode) -> BarMode {
    if panel.views.is_empty() {
        return BarMode::Hidden;
    }
    let modes: Vec<TabbarMode> = panel
        .views
        .iter()
        .map(|vid| view_tabbar_rule(ws, vid))
        .collect();

    if modes.iter().all(|&m| m == TabbarMode::Never) {
        return BarMode::Hidden;
    }

    if panel.views.len() == 1 {
        match modes[0] {
            TabbarMode::Auto => {
                if ws
                    .dragger
                    .lifted_panel()
                    .is_some_and(|lifted| lifted.id == panel.id)
                {
                    return BarMode::Normal;
                }
                return BarMode::Hidden;
            }
            TabbarMode::Overlay => return BarMode::Overlay,
            TabbarMode::Always | TabbarMode::Never => {}
        }
    }

    BarMode::Normal
}

/// Height reserved above the panel surface (`tokens.tabbar_height` when `BarMode::Normal`, else `0`).
pub fn bar_height(ws: &Workspace, panel: &PanelNode, tokens: &ThemeTokens) -> f64 {
    match bar_mode(ws, panel) {
        BarMode::Normal => f64::from(tokens.tabbar_height),
        BarMode::Overlay | BarMode::Hidden => 0.0,
    }
}

/// Compute horizontal scroll offset needed to keep a tab visible inside a tab strip of width
/// `strip_width` with 8 px reveal margin (`revealTab` in `workspace.ts:3435`).
pub fn reveal_tab(scroll_left: f32, strip_width: f32, tab_left: f32, tab_width: f32) -> f32 {
    if strip_width <= 0.0 {
        return scroll_left.max(0.0);
    }
    if tab_left < scroll_left {
        (tab_left - 8.0).max(0.0)
    } else if tab_left + tab_width > scroll_left + strip_width {
        (tab_left + tab_width - strip_width + 8.0).max(0.0)
    } else {
        scroll_left.max(0.0)
    }
}

/// Build a [`ViewRenderCtx`] for a view inside `panel` (shared between `tabs` and `panel`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_view_render_ctx(
    ws: &Workspace,
    panel: &PanelNode,
    view_id: &str,
    body_rect: Rect,
    scale: f64,
    interactive: bool,
    is_first_panel: bool,
    mode: BarMode,
    tokens: &ThemeTokens,
    overlay_end_inset: f32,
) -> ViewRenderCtx {
    let record = ws.doc.views.get(view_id);
    let view_type = record.map(|r| r.view_type.clone()).unwrap_or_default();
    let params = record
        .and_then(|r| r.params.clone())
        .unwrap_or_default();
    let selected = panel.selected == view_id;
    let focused = ws.focused_view.as_deref() == Some(view_id);
    let visible = selected && body_rect.w > 0.0 && body_rect.h > 0.0;
    let overlay_height = if mode == BarMode::Overlay {
        tokens.tabbar_height
    } else {
        0.0
    };
    let end_inset = if mode == BarMode::Overlay {
        overlay_end_inset
    } else {
        0.0
    };

    ViewRenderCtx {
        view_id: view_id.to_owned(),
        view_type,
        panel_id: panel.id.clone(),
        title: ws.title_of(view_id),
        badge: ws.badges.get(view_id).cloned(),
        selected,
        focused,
        visible,
        interactive,
        placement: ws.placement_of(view_id),
        single_in_panel: panel.views.len() == 1,
        is_first_panel,
        body_rect,
        scale,
        titlebar_overlay_height: overlay_height,
        titlebar_overlay_inset_end: end_inset,
        params,
    }
}

pub(crate) fn workspace_root_origin(ws: &Workspace) -> (f64, f64) {
    ws.root_origin
}

fn to_local_point(window_pt: [f32; 2], root_origin: (f64, f64)) -> Point {
    Point {
        x: f64::from(window_pt[0]) - root_origin.0,
        y: f64::from(window_pt[1]) - root_origin.1,
    }
}

fn build_tab_sort_state(
    tablist_layout: Option<[f32; 4]>,
    tab_layouts: &[(String, Option<[f32; 4]>)],
    root_origin: (f64, f64),
    view_id: &str,
    pointer_local: Point,
) -> Option<TabSortState> {
    let row_win = tablist_layout?;
    let row = Rect {
        x: f64::from(row_win[0]) - root_origin.0,
        y: f64::from(row_win[1]) - root_origin.1,
        w: f64::from(row_win[2]),
        h: f64::from(row_win[3]),
    };

    let mut items = Vec::with_capacity(tab_layouts.len());
    let mut order = Vec::with_capacity(tab_layouts.len());
    let mut dragged_left = None;

    for (vid, maybe_rect) in tab_layouts {
        let r = (*maybe_rect)?;
        let x = f64::from(r[0]) - root_origin.0;
        let width = f64::from(r[2]);
        if vid == view_id {
            dragged_left = Some(x);
        }
        items.push(TabSortItem {
            view_id: vid.clone(),
            x,
            width,
        });
        order.push(vid.clone());
    }

    let left = dragged_left?;
    Some(TabSortState {
        row,
        items,
        order,
        grab_offset: pointer_local.x - left,
        started: false,
        dragged_left: left,
    })
}

fn tab_sort_dx(sort: &TabSortState, view_id: &str, is_dragged: bool) -> Option<f64> {
    let initial = sort.items.iter().find(|it| it.view_id == view_id)?;
    if is_dragged {
        return Some(sort.dragged_left - initial.x);
    }
    let start_x = sort.items.first()?.x;
    let mut cursor = start_x;
    for ordered_id in &sort.order {
        if ordered_id == view_id {
            return Some(cursor - initial.x);
        }
        if let Some(it) = sort.items.iter().find(|i| &i.view_id == ordered_id) {
            cursor += it.width + 2.0; // matches `gap(2.0)` on tablist
        }
    }
    None
}


/// Render a panel's tab bar (`data-trellis-part="tabbar"`):
/// scrollable tab list, active tab flared corners & focused 2 px top accent, badge pill / dot
/// yielding to close `×` on hover, middle-click close, drag-to-reorder & detach, right-click
/// context menu, double-click maximize, active view accessory slot, and panel menu `⋯` button.
#[allow(clippy::too_many_arguments)]
pub fn view_tabbar<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    panel: &PanelNode,
    panel_rect: Rect,
    mode: BarMode,
    compact: bool,
    is_first_panel: bool,
    tokens: &ThemeTokens,
) -> El {
    let tabbar_key = format!("trellis/panel/{}/tabbar", panel.id);
    if mode == BarMode::Hidden {
        return el().key(tabbar_key).hidden(true);
    }

    let ws = (access.get)(state);
    let reduced = ws.reduced_motion || cx.system_reduced_motion() || rune::is_headless();
    let hover_anim = motion::to_rune_hover_anim(reduced);
    let is_overlay = mode == BarMode::Overlay;
    let is_panel_focused = ws.focused_panel.as_deref() == Some(panel.id.as_str());

    let tablist_key = format!("trellis/panel/{}/tablist", panel.id);

    // Precompute customized panel menu entries once so right-click and `⋯` button both respect
    // `ViewRenderer::customize_panel_menu` without capturing `&R` in `'static` closures.
    let customized_menu = menu::customize_panel_menu_entries(state, ws, renderer, panel);
    let show_menu_btn = ws.options.panel_menu_enabled || !customized_menu.is_empty();
    let menu_open_for_panel = ws
        .menu
        .open_request
        .as_ref()
        .is_some_and(|r| r.panel_id == panel.id);

    // Determine active inline tab-sort state for this panel (if any)
    let active_sort: Option<(String, &TabSortState)> =
        ws.dragger.session.as_ref().and_then(|sess| {
            let sort = sess.tab_sort.as_ref()?;
            if sort.started && sess.lifted.id == panel.id {
                Some((sess.pending_tab.clone()?, sort))
            } else {
                None
            }
        });
    let active_sort_view: Option<&str> = active_sort.as_ref().map(|(v, _)| v.as_str());

    // Body rect estimate for ViewRenderCtx passed to tab icon / accessory renderers
    let bh = if mode == BarMode::Normal {
        f64::from(tokens.tabbar_height)
    } else {
        0.0
    };
    let body_rect = Rect {
        x: panel_rect.x,
        y: panel_rect.y + bh,
        w: panel_rect.w.max(0.0),
        h: (panel_rect.h - bh).max(0.0),
    };
    let accessories_key = format!("trellis/panel/{}/accessories", panel.id);
    let menu_btn_key = format!("trellis/panel/{}/menu-btn", panel.id);
    let overlay_end_inset = if is_overlay {
        let acc_w = cx.layout_size(&accessories_key).map_or(0.0, |s| s[0]);
        let btn_w = if show_menu_btn {
            cx.layout_size(&menu_btn_key).map_or(20.0, |s| s[0])
        } else {
            0.0
        };
        acc_w + btn_w + 24.0
    } else {
        0.0
    };

    // Render each tab
    let mut tab_els: Vec<El> = Vec::with_capacity(panel.views.len());
    for vid in &panel.views {
        let selected = panel.selected == *vid;
        let closable = is_view_closable(ws, vid);
        let title = ws.title_of(vid);
        let badge = ws.badges.get(vid).cloned();
        let is_dot_badge = matches!(badge, Some(ViewBadge::Dot));
        let is_sorting_dragged = active_sort_view == Some(vid.as_str());

        let tab_ctx = build_view_render_ctx(
            ws,
            panel,
            vid,
            body_rect,
            1.0,
            true,
            is_first_panel,
            mode,
            tokens,
            overlay_end_inset,
        );
        let tab_icon = renderer.render_tab_icon(state, cx, &tab_ctx);

        let tab_key = format!("trellis/panel/{}/tab/{vid}", panel.id);
        let close_key = format!("trellis/panel/{}/tab/{vid}/close", panel.id);

        // --- Tab hit area (icon + truncated title + pill badge) ---
        // Separated from the `×` close button sibling so clicking `×` on an inactive tab
        // NEVER triggers the tab's `on_press` or `on_drag` (`PanesTabClose` invariant).
        let mut hit_row = row()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .items_center()
            .gap(6.0)
            .pl(10.0)
            .pr(if !compact && (closable || is_dot_badge) {
                0.0
            } else {
                10.0
            })
            .cursor(if is_sorting_dragged {
                Cursor::Grabbing
            } else {
                Cursor::Default
            });

        if let Some(icon_el) = tab_icon {
            hit_row = hit_row.child(
                el().size(16.0, 16.0)
                    .items_center()
                    .justify_center()
                    .child(icon_el),
            );
        }

        if !compact {
            let mut title_el = text(title.clone())
                .font(TextStyle::new(tokens.font_size, 500.0))
                .color(if selected || is_sorting_dragged {
                    tokens.text
                } else {
                    tokens.text_muted
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0);
            if !selected && !is_sorting_dragged {
                title_el = title_el.group_color(tokens.text);
            }
            hit_row = hit_row.child(title_el);

            // Non-dot badge pill (text or count) sits beside the title
            match &badge {
                Some(ViewBadge::Text(s)) if !s.is_empty() => {
                    hit_row = hit_row.child(render_badge_pill(s.clone(), tokens));
                }
                Some(ViewBadge::Count(n)) => {
                    hit_row = hit_row.child(render_badge_pill(n.to_string(), tokens));
                }
                _ => {}
            }
        }

        // Click on tab body selects & focuses (unless clicks suppressed after drag)
        let press_vid = vid.clone();
        hit_row = hit_row.on_press(move |s: &mut S, tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            if ws.dragger.suppress_clicks(ws.last_tick_ms) {
                tx.live_only();
                return;
            }
            ws.select(&press_vid);
            ws.focus(&press_vid);
        });

        // Double-click tab body toggles frame maximize
        let dbl_panel_id = panel.id.clone();
        hit_row = hit_row.on_double_press(move |s: &mut S, tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            if ws.dragger.suppress_clicks(ws.last_tick_ms) {
                tx.live_only();
                return;
            }
            ws.toggle_frame(&dbl_panel_id);
        });

        // Pointer drag on tab body forwards to `dnd::begin_drag` / `move_drag` / `end_drag`
        let drag_panel_id = panel.id.clone();
        let drag_vid = vid.clone();
        let multi_tab = panel.views.len() > 1;
        hit_row = hit_row.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            let now_ms = d.time * 1000.0;
            ws.last_tick_ms = now_ms;
            let local = to_local_point(d.window_point(), ws.root_origin);
            match d.phase {
                Phase::Down => {
                    let view_arg = if multi_tab {
                        Some(drag_vid.as_str())
                    } else {
                        None
                    };
                    dnd::begin_drag(ws, &drag_panel_id, view_arg, local, None, now_ms);
                    if multi_tab {
                        let view_ids: Vec<String> = ws
                            .find_panel(&drag_panel_id)
                            .map(|p| p.views.clone())
                            .unwrap_or_default();
                        let tab_count = view_ids.len();
                        if tab_count > 1 {
                            let tablist_k = format!("trellis/panel/{drag_panel_id}/tablist");
                            let acc = Rc::new(RefCell::new((
                                None::<[f32; 4]>,
                                Vec::<(String, Option<[f32; 4]>)>::with_capacity(tab_count),
                            )));
                            let acc_list = Rc::clone(&acc);
                            tx.read_layout(
                                tablist_k,
                                move |_s: &mut S, rect, cb_tx: &mut Tx| {
                                    acc_list.borrow_mut().0 = rect;
                                    cb_tx.live_only();
                                },
                            );
                            for (i, vid_i) in view_ids.into_iter().enumerate() {
                                let tab_k = format!("trellis/panel/{drag_panel_id}/tab/{vid_i}");
                                let acc_i = Rc::clone(&acc);
                                let is_last = i + 1 == tab_count;
                                let target_vid = drag_vid.clone();
                                tx.read_layout(
                                    tab_k,
                                    move |s: &mut S, rect, cb_tx: &mut Tx| {
                                        let mut guard = acc_i.borrow_mut();
                                        guard.1.push((vid_i, rect));
                                        if is_last {
                                            let ws = (access.get_mut)(s);
                                            let sort = build_tab_sort_state(
                                                guard.0,
                                                &guard.1,
                                                ws.root_origin,
                                                &target_vid,
                                                local,
                                            );
                                            if let Some(sess) = ws.dragger.session.as_mut() {
                                                if sess.pending_tab.as_deref()
                                                    == Some(target_vid.as_str())
                                                {
                                                    sess.tab_sort = sort;
                                                }
                                            }
                                        }
                                        cb_tx.live_only();
                                    },
                                );
                            }
                        }
                    }
                }
                Phase::Move => {
                    dnd::move_drag(ws, local, now_ms);
                }
                Phase::Up => {
                    let torn_off = !d.cancelled()
                        && ws.dragger.active()
                        && ws.popout_hook.is_some()
                        && popout_hooks::should_tear_off(
                            local,
                            ws.viewport,
                            popout_hooks::DEFAULT_TEAR_OFF_MARGIN,
                        );
                    if torn_off {
                        dnd::end_drag(ws, false, now_ms);
                        popout_hooks::request_popout(ws, &drag_vid);
                    } else {
                        dnd::end_drag(ws, !d.cancelled(), now_ms);
                    }
                }
            }
        });

        // --- Trailing close / dot slot (sibling of `hit_row`, never triggers tab press/drag) ---
        let trailing_slot = if !compact && (closable || is_dot_badge) {
            let dot_color = if selected {
                tokens.text
            } else {
                tokens.text_muted
            };

            let mut slot = el()
                .size(20.0, 20.0)
                .items_center()
                .justify_center();

            if is_dot_badge {
                let mut dot = el()
                    .size(8.0, 8.0)
                    .radius(4.0)
                    .fill(dot_color)
                    .inert();
                if closable {
                    // Dot sits in the close slot and yields to `×` on tab hover
                    dot = dot.group_opacity(1.0, 0.0);
                }
                slot = slot.child(dot);
            }

            if closable {
                let close_vid = vid.clone();
                let rest_opacity = if selected && !is_dot_badge { 0.55 } else { 0.0 };
                let close_btn = el()
                    .key(close_key)
                    .role("button")
                    .label(format!("Close {title}"))
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .items_center()
                    .justify_center()
                    .radius(5.0)
                    .hover_fill(tokens.tab_hover)
                    .hover_motion(hover_anim, hover_anim)
                    .cursor(Cursor::Pointer)
                    .group_opacity(rest_opacity, 0.55)
                    .on_press(move |s: &mut S, _tx: &mut Tx| {
                        // PanesTabClose invariant: close ONLY this view without activating or focusing it.
                        (access.get_mut)(s).close(&close_vid, false);
                    })
                    .child(icon(&ICON_CLOSE, 14.0).color(tokens.text));
                slot = slot.child(close_btn);
            }

            Some(slot)
        } else {
            None
        };

        // --- Outer tab container ---
        let tab_bg = if selected || is_sorting_dragged {
            tokens.tab_active
        } else {
            Color::TRANSPARENT
        };
        let mut tab_el = row()
            .key(tab_key)
            .role("tab")
            .label(title.clone())
            .checked(selected)
            .h_full()
            .items_center()
            .gap(2.0)
            .pr(if !compact && (closable || is_dot_badge) {
                6.0
            } else {
                0.0
            })
            .corners([tokens.tab_radius, tokens.tab_radius, 0.0, 0.0])
            .fill(tab_bg)
            .hover_group()
            .unselectable()
            .focusable(selected)
            .focus_ring(tokens.focus_ring_width, -tokens.focus_ring_width, tokens.focus_ring_color)
            .child(hit_row);

        if ws.options.tabs.fill {
            tab_el = tab_el.grow(1.0).min_w(0.0);
        } else {
            tab_el = tab_el
                .min_w(tokens.tab_min_width)
                .max_w(tokens.tab_max_width)
                .shrink();
        }

        if !selected && !is_sorting_dragged {
            tab_el = tab_el
                .hover_fill(tokens.tab_hover)
                .hover_motion(hover_anim, hover_anim);
        }

        if let Some(slot) = trailing_slot {
            tab_el = tab_el.child(slot);
        }

        // Selected tab top indicator (2px accent when focused, 1px subtle top line otherwise)
        // + flared bottom concave corners
        if selected && !is_overlay {
            if is_panel_focused {
                tab_el = tab_el.child(
                    el().pin(Some(0.0), Some(0.0), Some(0.0), None)
                        .h(2.0)
                        .corners([tokens.tab_radius, tokens.tab_radius, 0.0, 0.0])
                        .fill(tokens.accent)
                        .inert(),
                );
            } else {
                tab_el = tab_el.child(
                    el().pin(Some(0.0), Some(0.0), Some(0.0), None)
                        .h(1.0)
                        .fill(tokens.text.alpha(0.07))
                        .inert(),
                );
            }

            let r = tokens.tab_radius;
            if r > 0.0 {
                tab_el = tab_el
                    .child(
                        el().size(r, r)
                            .pin(Some(-r), None, None, Some(0.0))
                            .inert()
                            .child(icon(&ICON_TAB_FLARE_LEFT, r).color(tokens.tab_active)),
                    )
                    .child(
                        el().size(r, r)
                            .pin(None, None, Some(-r), Some(0.0))
                            .inert()
                            .child(icon(&ICON_TAB_FLARE_RIGHT, r).color(tokens.tab_active)),
                    );
            }

            if tokens.forced_colors {
                tab_el = tab_el.border(2.0, tokens.accent);
            }
        }

        if is_overlay {
            tab_el = tab_el.opacity(0.0);
        }

        // Middle-click closes tab without activating or changing focus
        if closable {
            let mid_vid = vid.clone();
            tab_el = tab_el.on_middle_press(move |s: &mut S, _tx: &mut Tx| {
                (access.get_mut)(s).close(&mid_vid, false);
            });
        }

        // Right-click opens panel context menu at pointer
        let ctx_panel_id = panel.id.clone();
        let ctx_entries = customized_menu.clone();
        tab_el = tab_el.on_secondary_press(move |s: &mut S, p: PointerPress, _tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            let local = to_local_point([p.x, p.y], ws.root_origin);
            menu::open_menu_with_entries(
                ws,
                ctx_panel_id.clone(),
                ctx_entries.clone(),
                local.x,
                local.y,
                MenuAlign::Start,
                false,
            );
        });

        // Keyboard navigation on focused tab strip
        let key_panel_id = panel.id.clone();
        tab_el = tab_el.on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            tab_keydown((access.get_mut)(s), &key_panel_id, ev)
        });

        if let Some((_, sort)) = &active_sort {
            if let Some(dx) = tab_sort_dx(sort, vid, is_sorting_dragged) {
                if dx.abs() > 0.01 {
                    tab_el = tab_el.offset(dx as f32, 0.0);
                }
            }
        }

        tab_els.push(tab_el);
    }

    // Scrollable horizontal tab strip (`data-trellis-part="tabs"`)
    let inset = tokens.tab_inset;
    let end_pad = inset.max(tokens.tab_radius);
    let mut tablist = row()
        .key(tablist_key)
        .role("tablist")
        .orientation(Orientation::Horizontal)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .items_stretch()
        .gap(2.0)
        .pt(inset)
        .pl(inset)
        .pr(end_pad)
        .scroll_x()
        .scroll_edge_fade(12.0)
        .children(tab_els);

    // Trailing empty space inside the tab strip drags the whole panel and double-click maximizes
    let spacer_panel_id = panel.id.clone();
    let spacer_dbl_id = panel.id.clone();
    let spacer_selected_id = panel.selected.clone();
    let spacer_menu_id = panel.id.clone();
    let spacer_menu_entries = customized_menu.clone();
    let drag_spacer = el()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .on_double_press(move |s: &mut S, tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            if ws.dragger.suppress_clicks(ws.last_tick_ms) {
                tx.live_only();
                return;
            }
            ws.toggle_frame(&spacer_dbl_id);
        })
        .on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            let now_ms = d.time * 1000.0;
            ws.last_tick_ms = now_ms;
            let local = to_local_point(d.window_point(), ws.root_origin);
            match d.phase {
                Phase::Down => {
                    dnd::begin_drag(ws, &spacer_panel_id, None, local, None, now_ms);
                }
                Phase::Move => {
                    dnd::move_drag(ws, local, now_ms);
                }
                Phase::Up => {
                    let torn_off = !d.cancelled()
                        && ws.dragger.active()
                        && ws.popout_hook.is_some()
                        && popout_hooks::should_tear_off(
                            local,
                            ws.viewport,
                            popout_hooks::DEFAULT_TEAR_OFF_MARGIN,
                        );
                    if torn_off {
                        dnd::end_drag(ws, false, now_ms);
                        popout_hooks::request_popout(ws, &spacer_selected_id);
                    } else {
                        dnd::end_drag(ws, !d.cancelled(), now_ms);
                    }
                }
            }
        })
        .on_secondary_press(move |s: &mut S, p: PointerPress, _tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            let local = to_local_point([p.x, p.y], ws.root_origin);
            menu::open_menu_with_entries(
                ws,
                spacer_menu_id.clone(),
                spacer_menu_entries.clone(),
                local.x,
                local.y,
                MenuAlign::Start,
                false,
            );
        });
    tablist = tablist.child(drag_spacer);

    // Active view accessory slot (`render_tab_accessory` / `render_tab_bar_extra`)
    let accessories_el = if !compact && !panel.selected.is_empty() {
        let sel_ctx = build_view_render_ctx(
            ws,
            panel,
            &panel.selected,
            body_rect,
            1.0,
            true,
            is_first_panel,
            mode,
            tokens,
            overlay_end_inset,
        );
        renderer.render_tab_accessory(state, cx, &sel_ctx).map(|acc| {
            row()
                .key(accessories_key)
                .items_center()
                .gap(4.0)
                .child(acc)
        })
    } else {
        None
    };

    // Panel menu `⋯` button (`data-trellis-part="panel-menu"`)
    let menu_btn_el = if show_menu_btn {
        let btn_panel_id = panel.id.clone();
        let btn_entries = customized_menu.clone();
        let btn_anchor_x = panel_rect.x + panel_rect.w - 2.0;
        let btn_anchor_y = panel_rect.y + f64::from(tokens.tabbar_height) + 4.0;
        Some(
            el().key(menu_btn_key)
                .role("button")
                .label("Panel actions")
                .has_popup(HasPopup::Menu)
                .expanded(menu_open_for_panel)
                .size(20.0, 20.0)
                .ml(2.0)
                .items_center()
                .justify_center()
                .radius(5.0)
                .fill(if menu_open_for_panel {
                    tokens.tab_hover
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(tokens.tab_hover)
                .hover_motion(hover_anim, hover_anim)
                .opacity(if menu_open_for_panel { 1.0 } else { 0.55 })
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .focus_ring(tokens.focus_ring_width, 0.0, tokens.focus_ring_color)
                .on_press(move |s: &mut S, _tx: &mut Tx| {
                    let ws = (access.get_mut)(s);
                    let already_open = ws
                        .menu
                        .open_request
                        .as_ref()
                        .is_some_and(|r| r.panel_id == btn_panel_id);
                    if already_open {
                        menu::close_menu(ws);
                    } else {
                        menu::open_menu_with_entries(
                            ws,
                            btn_panel_id.clone(),
                            btn_entries.clone(),
                            btn_anchor_x,
                            btn_anchor_y,
                            MenuAlign::End,
                            false,
                        );
                    }
                })
                .child(icon(&ICON_MORE, 14.0).color(tokens.text)),
        )
    } else {
        None
    };

    // Assemble tabbar container (`data-trellis-part="tabbar"`)
    let mut bar = row()
        .key(tabbar_key)
        .w_full()
        .h(tokens.tabbar_height)
        .items_center()
        .gap(2.0)
        .pr(2.0)
        .unselectable()
        .clip_corners([tokens.radius, tokens.radius, 0.0, 0.0]);

    if is_first_panel && ws.first_panel_start_inset > 0.0 {
        bar = bar.pl(ws.first_panel_start_inset);
    }

    if is_overlay {
        bar = bar
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .fill(Color::TRANSPARENT);
    } else {
        bar = bar
            .fill(tokens.tabbar)
            .corners([tokens.radius, tokens.radius, 0.0, 0.0])
            .border_sides([0.0, 0.0, 1.0, 0.0], tokens.border);
    }

    bar = bar.child(tablist);
    if let Some(acc) = accessories_el {
        bar = bar.child(acc);
    }
    if let Some(btn) = menu_btn_el {
        bar = bar.child(btn);
    }

    bar
}

fn render_badge_pill(label: String, tokens: &ThemeTokens) -> El {
    el().min_w(16.0)
        .h(16.0)
        .px(5.0)
        .radius(8.0)
        .fill(tokens.accent)
        .items_center()
        .justify_center()
        .child(
            text(label)
                .font(TextStyle::new(10.0, 650.0).lh(16.0))
                .color(tokens.accent_contrast),
        )
}

/// Handle `ArrowLeft`, `ArrowRight`, `Home`, `End`, `Delete`, `Enter`/`Space`, `ContextMenu`,
/// and `Shift+F10` on a focused tab strip (`tabKeydown` in `workspace.ts:4679`).
pub fn tab_keydown(ws: &mut Workspace, panel_id: &str, event: &KeyEvent) -> bool {
    let Some(panel) = ws.find_panel(panel_id) else {
        return false;
    };
    if panel.views.is_empty() {
        return false;
    }

    let index = panel
        .views
        .iter()
        .position(|v| v == &panel.selected)
        .unwrap_or(0);
    let len = panel.views.len();

    let select_index = |ws: &mut Workspace, target: usize| {
        let vid = panel.views[target % len].clone();
        ws.select(&vid);
        ws.focus(&vid);
    };

    match &event.key {
        Key::Right => {
            select_index(ws, (index + 1) % len);
            true
        }
        Key::Left => {
            select_index(ws, (index + len - 1) % len);
            true
        }
        Key::Home => {
            select_index(ws, 0);
            true
        }
        Key::End => {
            select_index(ws, len - 1);
            true
        }
        Key::Delete => {
            if is_view_closable(ws, &panel.selected) {
                ws.close(&panel.selected, false);
                true
            } else {
                false
            }
        }
        Key::Enter => {
            ws.focus(&panel.selected);
            true
        }
        Key::Text(s) if s == " " => {
            ws.focus(&panel.selected);
            true
        }
        Key::ContextMenu => {
            open_keyboard_panel_menu(ws, &panel);
            true
        }
        Key::Function(10) if event.mods.shift => {
            open_keyboard_panel_menu(ws, &panel);
            true
        }
        _ => false,
    }
}

fn open_keyboard_panel_menu(ws: &mut Workspace, panel: &PanelNode) {
    let entries = menu::panel_menu_entries(ws, panel);
    if entries.is_empty() {
        return;
    }
    let tokens = ws.resolved_tokens();
    let anchor_rect = ws
        .last_rects
        .get(&panel.id)
        .copied()
        .unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            w: ws.viewport.width.min(320.0),
            h: f64::from(tokens.tabbar_height),
        });
    menu::open_menu_with_entries(
        ws,
        panel.id.clone(),
        entries,
        anchor_rect.x + anchor_rect.w - 2.0,
        anchor_rect.y + f64::from(tokens.tabbar_height) + 4.0,
        MenuAlign::End,
        true,
    );
}
