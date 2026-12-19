//! Panel chrome, surface scaling/clipping, split dividers, floating 8-dir resize handles,
//! collapsed LOD split groups, hidden dock pills, and placeholder views mirroring
//! `workspace.ts` + `style.css` 1:1.
//! Owned by lane `trellis-tabs`.

use std::collections::HashMap;

use rune::{
    Anim, Color, Cursor, Cx, Drag, El, Key, KeyEvent, Orientation, Phase, Shadow, TextStyle, Tx,
    col, el, row, text,
};

use crate::dnd;
use crate::document;
use crate::layout::{self, Entry, LayoutMetrics};
use crate::model::{
    Axis, FloatingLayer, LayoutNode, MissingTypePolicy, PanelNode, Point, Rect, Size, SplitNode,
    ViewRenderer, ViewScaling,
};
use crate::motion;
use crate::navigation::NavigationMode;
use crate::popout_hooks;
use crate::resize::{self, FloatResizeDir, FloatResizeSession};
use crate::spatial;
use crate::style::{ShadowSpec, ThemeTokens};
use crate::tabs::{self, BarMode};
use crate::tree;
use crate::workspace::{
    FRAME_ONLY_SIZE, FREE_MIN_SIZE, PANEL_MIN_WIDTH, Workspace, WorkspaceAccess,
};

#[derive(Clone, Debug)]
pub struct GroupOutlineLine {
    pub axis: Axis,
    pub x_frac: f64,
    pub y_frac: f64,
    pub len_frac: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct SurfacePlacement {
    pub layout_width: f64,
    pub layout_height: f64,
    pub scale: f64,
    pub scaled_inert: bool,
}

// ---------------------------------------------------------------------------
// Collapsed LOD split groups (`workspace.ts:3742-3835`)
// ---------------------------------------------------------------------------

fn mark_hidden_splits(node: &LayoutNode, hidden: &mut std::collections::HashSet<String>) {
    match node {
        LayoutNode::Split(split) => {
            hidden.insert(split.id.clone());
            for child in &split.children {
                mark_hidden_splits(child, hidden);
            }
        }
        LayoutNode::Stage(stage) => {
            if let Some(ref child) = stage.child {
                mark_hidden_splits(child, hidden);
            }
        }
        LayoutNode::Panel(_) => {}
    }
}

/// Compute collapsed nested split groups when zoomed out past `options.detail.size` (default 48 px).
pub fn compute_collapsed(ws: &mut Workspace) {
    ws.collapsed_of.clear();
    ws.collapsed_groups.clear();
    ws.hidden_splits.clear();

    let Some(detail) = ws.options.detail else {
        return;
    };
    if ws.options.navigation == NavigationMode::Off {
        return;
    }

    let size = detail.size;
    let framed_id = ws.nav.framed.clone();
    let Some(root) = ws.doc.root.clone() else {
        return;
    };

    fn visit(ws: &mut Workspace, node: &LayoutNode, size: f64, framed_id: Option<&str>) {
        match node {
            LayoutNode::Stage(stage) => {
                if let Some(ref child) = stage.child {
                    visit(ws, child, size, framed_id);
                }
            }
            LayoutNode::Split(split) => {
                let is_small = |ws: &Workspace, id: &str| -> bool {
                    let Some(e) = ws.entries.get(id) else {
                        return false;
                    };
                    let r = ws.to_screen(e.rect);
                    r.w < size || r.h < size
                };
                let nested = split.children.iter().any(|c| match c {
                    LayoutNode::Split(_) => true,
                    LayoutNode::Stage(st) => {
                        matches!(st.child.as_deref(), Some(LayoutNode::Split(_)))
                    }
                    LayoutNode::Panel(_) => false,
                });

                let should_collapse = framed_id != Some(split.id.as_str())
                    && nested
                    && (is_small(ws, &split.id)
                        || split.children.iter().all(|c| is_small(ws, c.id())));

                if should_collapse {
                    ws.collapsed_groups.insert(split.id.clone());
                    mark_hidden_splits(node, &mut ws.hidden_splits);
                    for leaf_id in spatial::leaf_ids(Some(node)) {
                        ws.collapsed_of.insert(leaf_id, split.id.clone());
                    }
                    return;
                }

                for child in &split.children {
                    visit(ws, child, size, framed_id);
                }
            }
            LayoutNode::Panel(_) => {}
        }
    }

    visit(ws, &root, size, framed_id.as_deref());
}

/// Collect normalized split-divider preview lines inside a collapsed LOD group tile.
pub fn group_outline(
    node: &LayoutNode,
    entries: &HashMap<String, Entry>,
    bounds: Rect,
    depth: usize,
) -> Vec<GroupOutlineLine> {
    let mut lines = Vec::new();
    if bounds.w <= 0.0 || bounds.h <= 0.0 || depth == 0 {
        return lines;
    }

    fn walk(
        n: &LayoutNode,
        entries: &HashMap<String, Entry>,
        bounds: Rect,
        level: usize,
        depth: usize,
        out: &mut Vec<GroupOutlineLine>,
    ) {
        match n {
            LayoutNode::Stage(stage) => {
                if let Some(ref child) = stage.child {
                    walk(child, entries, bounds, level, depth, out);
                }
            }
            LayoutNode::Split(split) => {
                if level >= depth {
                    return;
                }
                let Some(entry) = entries.get(&split.id) else {
                    return;
                };
                let r = entry.rect;
                for child in split.children.iter().skip(1) {
                    let Some(ce) = entries.get(child.id()) else {
                        continue;
                    };
                    let c = ce.rect;
                    match split.axis {
                        Axis::X => out.push(GroupOutlineLine {
                            axis: Axis::X,
                            x_frac: (c.x - bounds.x) / bounds.w,
                            y_frac: (r.y - bounds.y) / bounds.h,
                            len_frac: r.h / bounds.h,
                        }),
                        Axis::Y => out.push(GroupOutlineLine {
                            axis: Axis::Y,
                            x_frac: (r.x - bounds.x) / bounds.w,
                            y_frac: (c.y - bounds.y) / bounds.h,
                            len_frac: r.w / bounds.w,
                        }),
                    }
                }
                for child in &split.children {
                    walk(child, entries, bounds, level + 1, depth, out);
                }
            }
            LayoutNode::Panel(_) => {}
        }
    }

    walk(node, entries, bounds, 0, depth, &mut lines);
    lines
}

/// Resolve which sub-segment inside a collapsed LOD group tile lies under `point_screen`.
pub fn group_segment_at(ws: &Workspace, group_id: &str, point_screen: Point) -> String {
    let p = ws.from_screen(point_screen);
    let outline = ws.options.detail.map_or(2, |d| d.outline).max(1);
    let mut node: Option<&LayoutNode> = ws.entries.get(group_id).map(|e| &e.node);
    let mut target = group_id.to_owned();

    for _ in 0..outline {
        if let Some(LayoutNode::Stage(st)) = node {
            node = st.child.as_deref();
        }
        let Some(LayoutNode::Split(split)) = node else {
            break;
        };
        let found = split.children.iter().find(|c| {
            ws.entries
                .get(c.id())
                .is_some_and(|e| e.rect.contains(p))
        });
        let Some(child) = found else {
            break;
        };
        target = child.id().to_owned();
        node = Some(child);
    }

    target
}

// ---------------------------------------------------------------------------
// Surface scaling metrics (`workspace.ts:4024-4090`)
// ---------------------------------------------------------------------------

fn view_min_size(ws: &Workspace, view_id: &str) -> Option<Size> {
    let rules = ws
        .doc
        .views
        .get(view_id)
        .and_then(|rec| ws.options.types.get(&rec.view_type))
        .map(|def| &def.rules);
    if let Some(r) = rules {
        if r.scaling == ViewScaling::Disabled {
            return None;
        }
        if let Some(ms) = r.min_size {
            return Some(ms);
        }
    }
    if ws.options.navigation == NavigationMode::Free {
        Some(FREE_MIN_SIZE)
    } else {
        None
    }
}

fn view_scaling_mode(ws: &Workspace, view_id: &str) -> ViewScaling {
    ws.doc
        .views
        .get(view_id)
        .and_then(|rec| ws.options.types.get(&rec.view_type))
        .map(|def| def.rules.scaling)
        .unwrap_or(ViewScaling::Interactive)
}

pub fn place_surface_metrics(
    ws: &Workspace,
    view_id: &str,
    body_rect: Rect,
    round: bool,
) -> SurfacePlacement {
    let body_w = body_rect.w.max(0.0);
    let body_h = body_rect.h.max(0.0);
    let min = view_min_size(ws, view_id);
    let safe = match min {
        Some(m) => (body_w / m.width.max(1.0))
            .min(body_h / m.height.max(1.0))
            .min(1.0)
            .max(0.05),
        None => 1.0,
    };

    let cap = if ws.viewport.width >= 1.0 && ws.viewport.height >= 1.0 {
        1.0_f64
            .max(body_w / safe / (2.0 * ws.viewport.width))
            .max(body_h / safe / (2.0 * ws.viewport.height))
    } else {
        1.0
    };

    let raw_w = body_w / safe / cap;
    let raw_h = body_h / safe / cap;
    let layout_width = if round { raw_w.round() } else { raw_w };
    let layout_height = if round { raw_h.round() } else { raw_h };
    let scale = safe * cap;
    let scaled_inert = safe < 0.999 && view_scaling_mode(ws, view_id) == ViewScaling::Inert;

    SurfacePlacement {
        layout_width,
        layout_height,
        scale,
        scaled_inert,
    }
}

// ---------------------------------------------------------------------------
// Shadow & layout metric helpers
// ---------------------------------------------------------------------------

fn apply_shadow_spec(el: El, spec: &ShadowSpec) -> El {
    el.box_shadow(Shadow {
        x: spec.key.offset_x,
        y: spec.key.offset_y,
        blur: spec.key.blur,
        spread: spec.key.spread,
        color: spec.key.color,
        inset: false,
    })
    .box_shadow(Shadow {
        x: spec.ambient.offset_x,
        y: spec.ambient.offset_y,
        blur: spec.ambient.blur,
        spread: spec.ambient.spread,
        color: spec.ambient.color,
        inset: false,
    })
}

fn node_min_extent(node: &LayoutNode, axis: Axis, tabbar_h: f64) -> f64 {
    match node {
        LayoutNode::Panel(panel) => match axis {
            Axis::X => PANEL_MIN_WIDTH,
            Axis::Y => {
                let extra = if panel.views.len() > 1 { tabbar_h } else { 0.0 };
                (FRAME_ONLY_SIZE.height + extra).max(60.0)
            }
        },
        LayoutNode::Stage(stage) => match &stage.child {
            Some(child) => node_min_extent(child, axis, tabbar_h),
            None => match axis {
                Axis::X => PANEL_MIN_WIDTH,
                Axis::Y => 60.0,
            },
        },
        LayoutNode::Split(split) => {
            if split.axis == axis {
                split
                    .children
                    .iter()
                    .map(|c| node_min_extent(c, axis, tabbar_h))
                    .sum()
            } else {
                split
                    .children
                    .iter()
                    .map(|c| node_min_extent(c, axis, tabbar_h))
                    .fold(0.0_f64, f64::max)
            }
        }
    }
}

fn float_container_rect(ws: &Workspace, layer: FloatingLayer) -> Rect {
    if layer == FloatingLayer::Stage {
        if let Some(stage) = tree::find_stage(ws.doc.root.as_ref()) {
            if let Some(entry) = ws.entries.get(&stage.id) {
                let s = ws.to_screen(entry.rect);
                if s.w > 1.0 && s.h > 1.0 {
                    return s;
                }
            }
        }
    }
    Rect {
        x: 0.0,
        y: 0.0,
        w: ws.viewport.width.max(1.0),
        h: ws.viewport.height.max(1.0),
    }
}

fn screen_to_float_rect(ws: &Workspace, screen: Rect, layer: FloatingLayer) -> Rect {
    let c = float_container_rect(ws, layer);
    document::clamp_float(Rect {
        x: (screen.x - c.x) / c.w.max(1.0),
        y: (screen.y - c.y) / c.h.max(1.0),
        w: screen.w / c.w.max(1.0),
        h: screen.h / c.h.max(1.0),
    })
}

fn to_local_point(window_pt: [f32; 2], root_origin: (f64, f64)) -> Point {
    Point {
        x: f64::from(window_pt[0]) - root_origin.0,
        y: f64::from(window_pt[1]) - root_origin.1,
    }
}

// ---------------------------------------------------------------------------
// Panel chrome + surface rendering (`workspace.ts:3845-4090`, `style.css:195-620`)
// ---------------------------------------------------------------------------

/// Render a docked or floating panel container (chrome, shadow, tabbar or frame-only icon tile,
/// and its mounted active surface).
#[allow(clippy::too_many_arguments)]
pub fn view_panel<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    panel: &PanelNode,
    rect: Rect,
    floating: bool,
    lifted: bool,
    is_first_panel: bool,
    opacity: f32,
    tokens: &ThemeTokens,
) -> El {
    let ws = (access.get)(state);
    let mode = tabs::bar_mode(ws, panel);
    let bar = match mode {
        BarMode::Normal => f64::from(tokens.tabbar_height),
        BarMode::Overlay | BarMode::Hidden => 0.0,
    };
    let compact = rect.w < 140.0 || rect.h < bar + 24.0;
    let frame_only = !lifted
        && (rect.w < FRAME_ONLY_SIZE.width
            || rect.h
                < FRAME_ONLY_SIZE.height
                    + if panel.views.len() > 1 {
                        f64::from(tokens.tabbar_height)
                    } else {
                        0.0
                    });

    let body_rect = Rect {
        x: rect.x,
        y: rect.y + bar,
        w: rect.w.max(0.0),
        h: (rect.h - bar).max(0.0),
    };

    let border_color = if tokens.forced_colors {
        tokens.text
    } else {
        tokens.border
    };

    let mut container = el()
        .key(format!("trellis/panel/{}", panel.id))
        .role("region")
        .label(ws.title_of(&panel.selected))
        .absolute(rect.x as f32, rect.y as f32)
        .size(rect.w.max(0.0) as f32, rect.h.max(0.0) as f32)
        .fill(tokens.panel)
        .radius(tokens.radius)
        .border(1.0, border_color)
        .clip_rounded(tokens.radius);

    if lifted {
        container = apply_shadow_spec(container, &tokens.shadow_lifted);
    } else if floating {
        container = apply_shadow_spec(container, &tokens.shadow_float);
    }

    if opacity < 0.999 {
        container = container.opacity(opacity.clamp(0.0, 1.0));
    }

    // Frame-only LOD mode: panel is too small to use; show centered icon/initial,
    // whole frame drags, double-click maximizes/zooms to the panel.
    if frame_only {
        let icon_size = ((rect.w.min(rect.h) - 12.0)
            .clamp(12.0, f64::from(tokens.frame_icon_size).max(24.0))) as f32;
        let selected_id = panel.selected.clone();
        let ctx = tabs::build_view_render_ctx(
            ws,
            panel,
            &selected_id,
            body_rect,
            1.0,
            false,
            is_first_panel,
            BarMode::Hidden,
            tokens,
            0.0,
        );
        let glyph = renderer.render_tab_icon(state, cx, &ctx).unwrap_or_else(|| {
            let initial = ws
                .title_of(&selected_id)
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "•".to_owned());
            text(initial)
                .font(TextStyle::new(icon_size * 0.6, 700.0))
                .color(tokens.text_muted)
        });

        let drag_pid = panel.id.clone();
        let drag_vid = selected_id.clone();
        let dbl_pid = panel.id.clone();
        let frame_tile = el()
            .key(format!("trellis/panel/{}/frame-icon", panel.id))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .items_center()
            .justify_center()
            .cursor(Cursor::Grab)
            .unselectable()
            .on_double_press(move |s: &mut S, tx: &mut Tx| {
                let ws = (access.get_mut)(s);
                if ws.dragger.suppress_clicks(ws.last_tick_ms) {
                    tx.live_only();
                    return;
                }
                ws.toggle_frame(&dbl_pid);
            })
            .on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
                let ws = (access.get_mut)(s);
                let now_ms = d.time * 1000.0;
                ws.last_tick_ms = now_ms;
                let local = to_local_point(d.window_point(), ws.root_origin);
                match d.phase {
                    Phase::Down => {
                        dnd::begin_drag(ws, &drag_pid, None, local, None, now_ms);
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
            })
            .child(
                el().size(icon_size, icon_size)
                    .items_center()
                    .justify_center()
                    .child(glyph),
            );

        return container.child(frame_tile);
    }

    // Active view surface
    let selected_id = panel.selected.clone();
    let round = !ws.is_moving();
    let placement = place_surface_metrics(ws, &selected_id, body_rect, round);
    let busy = ws.dragger.active() || ws.nav.gesture_active;
    let interactive = !busy && !placement.scaled_inert;

    let overlay_end_inset = if mode == BarMode::Overlay {
        let acc_key = format!("trellis/panel/{}/accessories", panel.id);
        let btn_key = format!("trellis/panel/{}/menu-btn", panel.id);
        let acc_w = cx.layout_size(&acc_key).map_or(0.0, |s| s[0]);
        let btn_w = cx.layout_size(&btn_key).map_or(20.0, |s| s[0]);
        let scale_f32 = (placement.scale as f32).max(0.05);
        (acc_w + btn_w + 24.0) / scale_f32
    } else {
        0.0
    };

    let view_record = ws.doc.views.get(&selected_id);
    let is_registered = view_record
        .map(|rec| ws.options.types.contains_key(&rec.view_type))
        .unwrap_or(false);
    let missing_type_name = view_record
        .map(|rec| rec.view_type.clone())
        .unwrap_or_default();

    let render_ctx = tabs::build_view_render_ctx(
        ws,
        panel,
        &selected_id,
        body_rect,
        placement.scale,
        interactive,
        is_first_panel,
        mode,
        tokens,
        overlay_end_inset,
    );

    let body_content = if !is_registered
        && !selected_id.is_empty()
        && ws.options.on_missing_type == MissingTypePolicy::Placeholder
    {
        view_placeholder(&missing_type_name, tokens)
    } else if selected_id.is_empty()
        || placement.layout_width < 1.0
        || placement.layout_height < 1.0
    {
        el().w_full().h_full()
    } else {
        renderer.render_content(state, cx, &render_ctx)
    };

    let mut content_box = el()
        .key(format!("trellis/surface/{selected_id}/content"))
        .size(
            placement.layout_width.max(0.0) as f32,
            placement.layout_height.max(0.0) as f32,
        )
        .child(body_content);

    if (placement.scale - 1.0).abs() > 0.001 {
        content_box = content_box.origin(0.0, 0.0).scale(placement.scale as f32);
    }
    if !interactive {
        content_box = content_box.inert();
    }

    let surface_corners = match mode {
        BarMode::Normal => [0.0, 0.0, tokens.radius, tokens.radius],
        BarMode::Overlay | BarMode::Hidden => [tokens.radius; 4],
    };

    let mut surface = el()
        .key(format!("trellis/surface/{selected_id}"))
        .role("tabpanel")
        .fill(tokens.panel)
        .corners(surface_corners)
        .clip_corners(surface_corners)
        .child(content_box);

    // Clicking inside a floating panel raises its z-order and focuses it.
    // Clicking inside a docked panel updates workspace focus.
    let focus_pid = panel.id.clone();
    let focus_vid = selected_id.clone();
    surface = surface.on_press(move |s: &mut S, tx: &mut Tx| {
        let ws = (access.get_mut)(s);
        let mut changed = false;
        if floating {
            let raised = document::raise_float(&ws.doc, &focus_pid);
            if raised != ws.doc {
                ws.doc = raised;
                changed = true;
            }
        }
        if !focus_vid.is_empty() && ws.focused_view.as_deref() != Some(focus_vid.as_str()) {
            ws.focus(&focus_vid);
            changed = true;
        }
        if !changed {
            tx.live_only();
        }
    });

    let tabbar = tabs::view_tabbar(
        state,
        cx,
        access,
        renderer,
        panel,
        rect,
        mode,
        compact,
        is_first_panel,
        tokens,
    );

    match mode {
        BarMode::Normal => {
            let layout_col = col()
                .w_full()
                .h_full()
                .child(tabbar)
                .child(surface.w_full().grow(1.0).min_h(0.0));
            container.child(layout_col)
        }
        BarMode::Overlay => container
            .child(surface.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
            .child(tabbar),
        BarMode::Hidden => container.child(surface.w_full().h_full()),
    }
}

/// Convenience wrapper rendering a floating panel together with its 8-direction resize handles
/// (raises z-order on press, titlebar drags via `view_tabbar`, edges/corners resize via
/// `view_float_handles`).
#[allow(clippy::too_many_arguments)]
pub fn view_floating_panel<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    panel: &PanelNode,
    rect: Rect,
    lifted: bool,
    opacity: f32,
    tokens: &ThemeTokens,
) -> El {
    let panel_el = view_panel(
        state,
        cx,
        access,
        renderer,
        panel,
        rect,
        true,
        lifted,
        false,
        opacity,
        tokens,
    );
    let mut wrap = el()
        .key(format!("trellis/floating/{}", panel.id))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(panel_el);
    if !lifted {
        wrap = wrap.child(view_float_handles(state, cx, access, &panel.id, rect));
    }
    wrap
}

// ---------------------------------------------------------------------------
// Interactive split dividers (`workspace.ts:4095-4130, 4820-4895`, `style.css:620-665`)
// ---------------------------------------------------------------------------

fn collect_splits<'a>(node: &'a LayoutNode, out: &mut Vec<&'a SplitNode>) {
    match node {
        LayoutNode::Split(split) => {
            out.push(split);
            for child in &split.children {
                collect_splits(child, out);
            }
        }
        LayoutNode::Stage(stage) => {
            if let Some(ref child) = stage.child {
                collect_splits(child, out);
            }
        }
        LayoutNode::Panel(_) => {}
    }
}

/// Render all interactive split dividers (`role="separator"`, drag-to-resize, double-click equalize,
/// arrow-key resize, 150 ms hover delay + 120 ms opacity highlight).
pub fn view_dividers<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> El {
    let ws = (access.get)(state);
    let layer_key = "trellis/dividers";

    // Hide split dividers while tweening, dragging a panel, or in a camera gesture
    // (keep visible when the user is actively dragging a divider itself).
    let show = !ws.tween.active()
        && !ws.dragger.active()
        && (!ws.nav.gesture_active || ws.active_divider.is_some());
    if !show {
        return el()
            .key(layer_key)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert();
    }

    let Some(ref root) = ws.doc.root else {
        return el()
            .key(layer_key)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert();
    };

    let reduced = ws.reduced_motion || cx.system_reduced_motion() || rune::is_headless();
    let hover_exit = motion::to_rune_hover_anim(reduced);
    let hover_enter = if reduced {
        Anim::INSTANT
    } else {
        Anim {
            delay: (motion::DIVIDER_HOVER_DELAY_MS / 1000.0) as f32,
            ..hover_exit
        }
    };
    let gap = f64::from(tokens.gap);
    let pad = gap * 0.5;
    let strip_size = (gap + 4.0).max(8.0);
    let tabbar_h = f64::from(tokens.tabbar_height);

    let mut splits = Vec::new();
    collect_splits(root, &mut splits);

    let mut divider_els = Vec::new();
    for split in splits {
        if ws.hidden_splits.contains(&split.id) || split.children.len() < 2 {
            continue;
        }
        let Some(entry) = ws.entries.get(&split.id) else {
            continue;
        };
        let r = ws.to_screen(entry.rect);
        let total: f64 = split.weights.iter().sum::<f64>().max(1e-9);

        let mut running = 0.0;
        for idx in 0..split.children.len() - 1 {
            running += split.weights.get(idx).copied().unwrap_or(0.0);
            let boundary = running / total;

            let rect = match split.axis {
                Axis::X => Rect {
                    x: r.x + r.w * boundary - strip_size * 0.5,
                    y: r.y + pad,
                    w: strip_size,
                    h: (r.h - gap).max(0.0),
                },
                Axis::Y => Rect {
                    x: r.x + pad,
                    y: r.y + r.h * boundary - strip_size * 0.5,
                    w: (r.w - gap).max(0.0),
                    h: strip_size,
                },
            };

            let visible = rect.x < ws.viewport.width
                && rect.y < ws.viewport.height
                && rect.x + rect.w > 0.0
                && rect.y + rect.h > 0.0;
            if !visible {
                continue;
            }

            let is_active = ws
                .active_divider
                .as_ref()
                .is_some_and(|d| d.split_id == split.id && d.index == idx);

            let accent_bar = match split.axis {
                Axis::X => el()
                    .pin(
                        Some((strip_size as f32 * 0.5) - 1.5),
                        Some(0.0),
                        None,
                        Some(0.0),
                    )
                    .w(3.0)
                    .radius(2.0)
                    .fill(tokens.accent)
                    .inert(),
                Axis::Y => el()
                    .pin(
                        Some(0.0),
                        Some((strip_size as f32 * 0.5) - 1.5),
                        Some(0.0),
                        None,
                    )
                    .h(3.0)
                    .radius(2.0)
                    .fill(tokens.accent)
                    .inert(),
            };

            let accent_bar = if is_active {
                accent_bar.opacity(1.0)
            } else {
                accent_bar
                    .group_opacity(0.0, 0.8)
                    .hover_motion(hover_enter, hover_exit)
            };

            let split_id_drag = split.id.clone();
            let split_id_dbl = split.id.clone();
            let split_id_key = split.id.clone();
            let axis = split.axis;
            let orient = match axis {
                Axis::X => Orientation::Vertical,
                Axis::Y => Orientation::Horizontal,
            };
            let cursor = match axis {
                Axis::X => Cursor::ResizeColumn,
                Axis::Y => Cursor::ResizeRow,
            };

            let div_el = el()
                .key(format!("trellis/divider/{}/{idx}", split.id))
                .role("separator")
                .orientation(orient)
                .range_value((boundary * 100.0).round(), 0.0, 100.0)
                .absolute(rect.x as f32, rect.y as f32)
                .size(rect.w as f32, rect.h as f32)
                .hit()
                .hover_group()
                .cursor(cursor)
                .focusable(true)
                .focus_ring(tokens.focus_ring_width, 0.0, tokens.focus_ring_color)
                .child(accent_bar)
                .on_double_press(move |s: &mut S, _tx: &mut Tx| {
                    let ws = (access.get_mut)(s);
                    let next_root = ws
                        .doc
                        .root
                        .as_ref()
                        .and_then(|r| resize::equalize_split(r, &split_id_dbl, idx));
                    if let Some(nr) = next_root {
                        let mut next = ws.doc.clone();
                        next.root = Some(nr);
                        ws.commit(next, true);
                    }
                })
                .on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
                    let ws = (access.get_mut)(s);
                    let decrease = match axis {
                        Axis::X => Key::Left,
                        Axis::Y => Key::Up,
                    };
                    let increase = match axis {
                        Axis::X => Key::Right,
                        Axis::Y => Key::Down,
                    };
                    if ev.key != decrease && ev.key != increase {
                        return false;
                    }
                    let Some(entry_rect) = ws.entries.get(&split_id_key).map(|e| e.rect) else {
                        return false;
                    };
                    let Some(root_clone) = ws.doc.root.clone() else {
                        return false;
                    };
                    let min_fn = |n: &LayoutNode, a: Axis| node_min_extent(n, a, tabbar_h);
                    let metrics = LayoutMetrics {
                        width: ws.viewport.width.max(1.0),
                        height: ws.viewport.height.max(1.0),
                        min: &min_fn,
                    };
                    let Some(push) = resize::drag_boundary(&root_clone, &metrics, &split_id_key, idx)
                    else {
                        return false;
                    };
                    let span = match axis {
                        Axis::X => entry_rect.w,
                        Axis::Y => entry_rect.h,
                    };
                    let step = (if ev.mods.shift { 0.1 } else { 0.02 }) * span;
                    let delta = if ev.key == increase { step } else { -step };
                    let next_root = push.solve_to(&root_clone, &metrics, push.start + delta);
                    if next_root != root_clone {
                        let mut next = ws.doc.clone();
                        next.root = Some(next_root);
                        ws.commit(next, false);
                    }
                    true
                })
                .on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
                    let ws = (access.get_mut)(s);
                    let local = to_local_point(d.window_point(), ws.root_origin);
                    match d.phase {
                        Phase::Down => {
                            let Some(root_clone) = ws.doc.root.clone() else {
                                return;
                            };
                            let min_fn =
                                |n: &LayoutNode, a: Axis| node_min_extent(n, a, tabbar_h);
                            let metrics = LayoutMetrics {
                                width: ws.viewport.width.max(1.0),
                                height: ws.viewport.height.max(1.0),
                                min: &min_fn,
                            };
                            if let Some(mut drag) =
                                resize::drag_boundary(&root_clone, &metrics, &split_id_drag, idx)
                            {
                                let world = ws.from_screen(local);
                                drag.grab_world = match drag.axis {
                                    Axis::X => world.x,
                                    Axis::Y => world.y,
                                };
                                ws.active_divider = Some(drag);
                                ws.nav.gesture_active = true;
                            }
                        }
                        Phase::Move => {
                            let Some(drag) = ws.active_divider.clone() else {
                                return;
                            };
                            let Some(cur_root) = ws.doc.root.clone() else {
                                return;
                            };
                            let world = ws.from_screen(local);
                            let along = match drag.axis {
                                Axis::X => world.x,
                                Axis::Y => world.y,
                            };
                            let target = drag.start + along - drag.grab_world;

                            let next_root = {
                                let min_fn =
                                    |n: &LayoutNode, a: Axis| node_min_extent(n, a, tabbar_h);
                                let metrics = LayoutMetrics {
                                    width: ws.viewport.width.max(1.0),
                                    height: ws.viewport.height.max(1.0),
                                    min: &min_fn,
                                };
                                if ws.options.keep_pushed {
                                    let active_push = resize::drag_boundary(
                                        &cur_root,
                                        &metrics,
                                        &drag.split_id,
                                        drag.index,
                                    )
                                    .unwrap_or_else(|| drag.clone());
                                    active_push.solve_to(&cur_root, &metrics, target)
                                } else {
                                    drag.solve_to(&drag.origin_root, &metrics, target)
                                }
                            };

                            ws.doc.root = Some(next_root);
                            let next_entries = {
                                let min_fn =
                                    |n: &LayoutNode, a: Axis| node_min_extent(n, a, tabbar_h);
                                let metrics = LayoutMetrics {
                                    width: ws.viewport.width.max(1.0),
                                    height: ws.viewport.height.max(1.0),
                                    min: &min_fn,
                                };
                                layout::layout_rects(ws.doc.root.as_ref(), Some(&metrics))
                            };
                            ws.entries = next_entries;
                        }
                        Phase::Up => {
                            let Some(drag) = ws.active_divider.take() else {
                                return;
                            };
                            ws.nav.gesture_active = false;
                            if d.cancelled() {
                                ws.doc.root = Some(drag.origin_root);
                                ws.sync();
                            } else {
                                let next_doc = ws.doc.clone();
                                ws.doc.root = Some(drag.origin_root);
                                ws.commit(next_doc, false);
                            }
                        }
                    }
                });

            divider_els.push(div_el);
        }
    }

    el().key(layer_key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .children(divider_els)
}

// ---------------------------------------------------------------------------
// Floating 8-direction resize handles (`workspace.ts:4895-4960`, `style.css:665-735`)
// ---------------------------------------------------------------------------

/// Render 8-direction resize handles (`n, s, e, w, ne, nw, se, sw`) around a floating panel.
pub fn view_float_handles<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    panel_id: &str,
    rect: Rect,
) -> El {
    let ws = (access.get)(state);
    let tabbar_h = f64::from(ws.resolved_tokens().tabbar_height);

    let handles: Vec<El> = FloatResizeDir::ALL
        .iter()
        .copied()
        .map(|dir| {
            let (dir_name, cursor, base) = match dir {
                FloatResizeDir::N => (
                    "n",
                    Cursor::ResizeNs,
                    el().pin(Some(8.0), Some(-4.0), Some(8.0), None).h(8.0),
                ),
                FloatResizeDir::S => (
                    "s",
                    Cursor::ResizeNs,
                    el().pin(Some(8.0), None, Some(8.0), Some(-4.0)).h(8.0),
                ),
                FloatResizeDir::E => (
                    "e",
                    Cursor::ResizeEw,
                    el().pin(None, Some(8.0), Some(-4.0), Some(8.0)).w(8.0),
                ),
                FloatResizeDir::W => (
                    "w",
                    Cursor::ResizeEw,
                    el().pin(Some(-4.0), Some(8.0), None, Some(8.0)).w(8.0),
                ),
                FloatResizeDir::NE => (
                    "ne",
                    Cursor::ResizeNesw,
                    el().pin(None, Some(-5.0), Some(-5.0), None)
                        .size(14.0, 14.0),
                ),
                FloatResizeDir::NW => (
                    "nw",
                    Cursor::ResizeNwse,
                    el().pin(Some(-5.0), Some(-5.0), None, None)
                        .size(14.0, 14.0),
                ),
                FloatResizeDir::SE => (
                    "se",
                    Cursor::ResizeNwse,
                    el().pin(None, None, Some(-5.0), Some(-5.0))
                        .size(14.0, 14.0),
                ),
                FloatResizeDir::SW => (
                    "sw",
                    Cursor::ResizeNesw,
                    el().pin(Some(-5.0), None, None, Some(-5.0))
                        .size(14.0, 14.0),
                ),
            };

            let pid = panel_id.to_owned();
            base.key(format!("trellis/float-handle/{panel_id}/{dir_name}"))
                .hit()
                .cursor(cursor)
                .on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
                    let ws = (access.get_mut)(s);
                    let local = to_local_point(d.window_point(), ws.root_origin);
                    match d.phase {
                        Phase::Down => {
                            let raised = document::raise_float(&ws.doc, &pid);
                            if raised != ws.doc {
                                ws.doc = raised;
                            }
                            ws.active_float_resize = Some(FloatResizeSession {
                                panel_id: pid.clone(),
                                dir,
                                start_rect_screen: rect,
                                start_pointer: local,
                            });
                            ws.nav.gesture_active = true;
                        }
                        Phase::Move => {
                            let Some(session) = ws.active_float_resize.clone() else {
                                return;
                            };
                            let Some(layer) = ws
                                .doc
                                .floating
                                .iter()
                                .find(|f| f.panel.id == session.panel_id)
                                .map(|f| f.layer)
                            else {
                                return;
                            };
                            let next_screen =
                                resize::apply_float_resize(&session, local, tabbar_h);
                            let next_float_rect = screen_to_float_rect(ws, next_screen, layer);
                            for f in &mut ws.doc.floating {
                                if f.panel.id == session.panel_id {
                                    f.rect = next_float_rect;
                                    break;
                                }
                            }
                        }
                        Phase::Up => {
                            let Some(session) = ws.active_float_resize.take() else {
                                return;
                            };
                            ws.nav.gesture_active = false;
                            let layer = ws
                                .doc
                                .floating
                                .iter()
                                .find(|f| f.panel.id == session.panel_id)
                                .map(|f| f.layer);
                            if d.cancelled() {
                                if let Some(l) = layer {
                                    let orig =
                                        screen_to_float_rect(ws, session.start_rect_screen, l);
                                    for f in &mut ws.doc.floating {
                                        if f.panel.id == session.panel_id {
                                            f.rect = orig;
                                            break;
                                        }
                                    }
                                }
                            } else {
                                let next_doc = ws.doc.clone();
                                if let Some(l) = layer {
                                    let orig =
                                        screen_to_float_rect(ws, session.start_rect_screen, l);
                                    for f in &mut ws.doc.floating {
                                        if f.panel.id == session.panel_id {
                                            f.rect = orig;
                                            break;
                                        }
                                    }
                                }
                                ws.commit(next_doc, false);
                            }
                        }
                    }
                })
        })
        .collect();

    el().key(format!("trellis/float-handles/{panel_id}"))
        .absolute(rect.x as f32, rect.y as f32)
        .size(rect.w.max(0.0) as f32, rect.h.max(0.0) as f32)
        .children(handles)
}

// ---------------------------------------------------------------------------
// Collapsed LOD split group tiles (`workspace.ts:3810-3840`, `style.css:515-540`)
// ---------------------------------------------------------------------------

/// Render collapsed LOD split-group tiles (outline lines + double-click zoom-in).
pub fn view_collapsed_groups<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> El {
    let ws = (access.get)(state);
    let layer_key = "trellis/groups";
    if ws.collapsed_groups.is_empty() {
        return el()
            .key(layer_key)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert();
    }

    let reduced = ws.reduced_motion || cx.system_reduced_motion() || rune::is_headless();
    let outline_depth = ws.options.detail.map_or(2, |d| d.outline);
    let border_color = if tokens.forced_colors {
        tokens.text
    } else {
        tokens.border
    };

    let mut group_ids: Vec<&String> = ws.collapsed_groups.iter().collect();
    group_ids.sort();

    let mut tiles = Vec::with_capacity(group_ids.len());
    for id in group_ids {
        let Some(entry) = ws.entries.get(id) else {
            continue;
        };
        if !matches!(entry.node, LayoutNode::Split(_)) {
            continue;
        }
        let r = ws.panel_screen(entry.rect);
        if r.w <= 0.0 || r.h <= 0.0 {
            continue;
        }

        let lines = group_outline(&entry.node, &ws.entries, entry.rect, outline_depth);
        let line_els: Vec<El> = lines
            .into_iter()
            .enumerate()
            .map(|(i, line)| match line.axis {
                Axis::X => el()
                    .key(format!("trellis/group/{id}/line/{i}"))
                    .absolute((line.x_frac * r.w - 0.5) as f32, (line.y_frac * r.h) as f32)
                    .size(1.0, (line.len_frac * r.h).max(0.0) as f32)
                    .fill(border_color)
                    .inert(),
                Axis::Y => el()
                    .key(format!("trellis/group/{id}/line/{i}"))
                    .absolute((line.x_frac * r.w) as f32, (line.y_frac * r.h - 0.5) as f32)
                    .size((line.len_frac * r.w).max(0.0) as f32, 1.0)
                    .fill(border_color)
                    .inert(),
            })
            .collect();

        let group_id = id.clone();
        let center = Point {
            x: r.x + r.w * 0.5,
            y: r.y + r.h * 0.5,
        };
        let tile = el()
            .key(format!("trellis/group/{id}"))
            .role("img")
            .label("Collapsed panel group")
            .absolute(r.x as f32, r.y as f32)
            .size(r.w as f32, r.h as f32)
            .fill(tokens.panel)
            .radius(tokens.radius)
            .border(1.0, border_color)
            .clip_rounded(tokens.radius)
            .hit()
            .cursor(Cursor::ZoomIn)
            .on_double_press(move |s: &mut S, _tx: &mut Tx| {
                let ws = (access.get_mut)(s);
                let target = group_segment_at(ws, &group_id, center);
                let doc = ws.doc.clone();
                ws.nav
                    .focus(&doc, Some(&target), true, &mut ws.camera, reduced);
            })
            .children(line_els);

        tiles.push(tile);
    }

    el().key(layer_key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .children(tiles)
}

// ---------------------------------------------------------------------------
// Hidden dock strip pills (`ws.doc.hidden`, click-to-restore with `DOCK_EASE`)
// ---------------------------------------------------------------------------

/// Render a strip of compact pills for all hidden panels (`ws.doc.hidden`).
/// Clicking a pill calls `ws.restore(&panel_id, pill_rect)` so the panel animates back out
/// with `DOCK_EASE` (`380 ms`). Returns `None` when no panels are hidden.
pub fn view_hidden_dock<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> Option<El> {
    let ws = (access.get)(state);
    if ws.doc.hidden.is_empty() {
        return None;
    }

    let reduced = ws.reduced_motion || cx.system_reduced_motion() || rune::is_headless();
    let hover_anim = motion::to_rune_hover_anim(reduced);
    let border_color = if tokens.forced_colors {
        tokens.text
    } else {
        tokens.border
    };

    let pills: Vec<El> = ws
        .doc
        .hidden
        .iter()
        .map(|hidden| {
            let pid = hidden.panel.id.clone();
            let pill_key = format!("trellis/hidden-dock/pill/{pid}");
            let pill_key_press = pill_key.clone();

            let base_title = ws.title_of(&hidden.panel.selected);
            let label = if hidden.panel.views.len() > 1 {
                format!("{base_title} +{}", hidden.panel.views.len() - 1)
            } else {
                base_title
            };

            row()
                .key(pill_key)
                .role("button")
                .label(format!("Restore {label}"))
                .h(26.0)
                .px(10.0)
                .items_center()
                .gap(6.0)
                .radius(tokens.radius)
                .fill(tokens.tabbar)
                .hover_fill(tokens.tab_hover)
                .hover_motion(hover_anim, hover_anim)
                .border(1.0, border_color)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .focus_ring(tokens.focus_ring_width, 0.0, tokens.focus_ring_color)
                .unselectable()
                .on_press(move |_s: &mut S, tx: &mut Tx| {
                    let pid = pid.clone();
                    tx.read_layout(
                        pill_key_press.clone(),
                        move |s: &mut S, rect, _tx: &mut Tx| {
                            let ws = (access.get_mut)(s);
                            let root_origin = ws.root_origin;
                            let pill_rect = rect.map(|r| Rect {
                                x: f64::from(r[0]) - root_origin.0,
                                y: f64::from(r[1]) - root_origin.1,
                                w: f64::from(r[2]),
                                h: f64::from(r[3]),
                            });
                            ws.restore(&pid, pill_rect);
                        },
                    );
                })
                .child(
                    text(label)
                        .font(TextStyle::new(tokens.font_size, 500.0))
                        .color(tokens.text)
                        .truncate(),
                )
        })
        .collect();

    Some(
        row()
            .key("trellis/hidden-dock")
            .role("toolbar")
            .label("Hidden panels")
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(4.0)
            .children(pills),
    )
}

// ---------------------------------------------------------------------------
// Missing-type placeholder (`workspace.ts:3215`, `style.css:580-595`)
// ---------------------------------------------------------------------------

/// Built-in placeholder body when `on_missing_type == MissingTypePolicy::Placeholder`.
pub fn view_placeholder(view_type: &str, tokens: &ThemeTokens) -> El {
    col()
        .key(format!("trellis/placeholder/{view_type}"))
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .padding(24.0)
        .gap(4.0)
        .child(
            text("Unavailable")
                .font(TextStyle::new(tokens.font_size, 600.0))
                .color(tokens.text),
        )
        .child(
            text(format!("No view type named \u{201C}{view_type}\u{201D} is registered."))
                .font(TextStyle::new(tokens.font_size, 400.0))
                .color(tokens.text_muted),
        )
}
