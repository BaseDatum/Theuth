//! Panel chrome, surface scaling/clipping, split dividers, floating 8-dir resize handles,
//! collapsed LOD split groups, and placeholder views mirroring `workspace.ts` + `style.css` 1:1.
//! Owned by lane `trellis-tabs`.

use std::collections::HashMap;

use rune::{Cx, El};

use crate::layout::Entry;
use crate::model::{Axis, LayoutNode, PanelNode, Point, Rect, ViewRenderer};
use crate::style::ThemeTokens;
use crate::workspace::{Workspace, WorkspaceAccess};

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

/// Compute collapsed nested split groups when zoomed out past `options.detail.size` (default 48 px).
pub fn compute_collapsed(ws: &mut Workspace) {
    todo!("trellis-tabs: compute_collapsed")
}

pub fn group_outline(
    node: &LayoutNode,
    entries: &HashMap<String, Entry>,
    bounds: Rect,
    depth: usize,
) -> Vec<GroupOutlineLine> {
    todo!("trellis-tabs: group_outline")
}

pub fn group_segment_at(ws: &Workspace, group_id: &str, point_screen: Point) -> String {
    todo!("trellis-tabs: group_segment_at")
}

pub fn place_surface_metrics(
    ws: &Workspace,
    view_id: &str,
    body_rect: Rect,
    round: bool,
) -> SurfacePlacement {
    todo!("trellis-tabs: place_surface_metrics")
}

/// Render a docked or floating panel container (chrome, shadow, tabbar or frame-only icon tile,
/// and its mounted active surface).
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
    todo!("trellis-tabs: view_panel")
}

/// Render all interactive split dividers (`role="separator"`, drag-to-resize, double-click equalize,
/// arrow-key resize, 150 ms hover delay + 120 ms opacity highlight).
pub fn view_dividers<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> El {
    todo!("trellis-tabs: view_dividers")
}

/// Render 8-direction resize handles (`n, s, e, w, ne, nw, se, sw`) around a floating panel.
pub fn view_float_handles<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    panel_id: &str,
    rect: Rect,
) -> El {
    todo!("trellis-tabs: view_float_handles")
}

/// Render collapsed LOD split-group tiles (outline lines + double-click zoom-in).
pub fn view_collapsed_groups<S: 'static>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    tokens: &ThemeTokens,
) -> El {
    todo!("trellis-tabs: view_collapsed_groups")
}

/// Built-in placeholder body when `on_missing_type == MissingTypePolicy::Placeholder`.
pub fn view_placeholder(view_type: &str, tokens: &ThemeTokens) -> El {
    todo!("trellis-tabs: view_placeholder")
}
