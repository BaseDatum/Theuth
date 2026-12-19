//! Drag-and-drop state machine, inline tab-strip sorting, hit-testing priority cascade,
//! live layout reflow (`DROP_SLOT` / `SOURCE_SLOT`), and lifted-panel compacting mirroring
//! `@danfessler/trellis` `src/runtime/drag.ts` 1:1.
//! Owned by lane `trellis-dnd`.

use std::collections::HashMap;

use crate::document::{
    InsertTarget, detach_view, float_panel, insert_panel, locate_panel, panel_of_view,
    remove_panel, reorder_tabs, select_view, uid,
};
use crate::layout::{Entry, LayoutMetrics, layout_rects};
use crate::model::{
    Axis, Edge, FloatingLayer, LayoutDocument, LayoutNode, PanelNode, Point, Rect, Region,
    ViewScaling,
};
use crate::navigation::NavigationMode;
use crate::popout_hooks::{DEFAULT_TEAR_OFF_MARGIN, request_popout, should_tear_off};
use crate::spatial::{
    DockSpec, SeamSpec, apply_dock_target, contains_node, drop_edge, drop_rects, frame_drop_target,
    leaf_ids, seam_target, tile_drop_target,
};
use crate::style::ThemeTokens;
use crate::tabs::bar_height;
use crate::tree::{find_node, find_stage};
use crate::workspace::{FREE_MIN_SIZE, FRAME_ONLY_SIZE, PANEL_MIN_WIDTH, Workspace};

pub const DROP_SLOT: &str = "__trellis-drop-slot";
pub const DROP_SLOT_ID: &str = DROP_SLOT;
pub const SOURCE_SLOT: &str = "__trellis-source-slot";
pub const THRESHOLD: f64 = 6.0;
pub const SETTLE_MS: f64 = 150.0;
pub const PICKUP_MS: f64 = 280.0;
pub const COMPACT_W: f64 = 380.0;
pub const COMPACT_H: f64 = 260.0;
pub const DESKTOP_SPLIT_MAX_PX: f64 = 64.0;
pub const MIN_SEAM_HIT_WIDTH: f64 = 8.0;
pub const OVERLAY_EDGE_BAND: f64 = 0.14;
pub const CLICK_SUPPRESS_MS: f64 = 350.0;

const TAB_GAP_PX: f64 = 2.0;
const TAB_FLOOR_WIDTH_PX: f64 = 72.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropTarget {
    Tab { panel: String, index: Option<usize> },
    Stage { stage: String },
    Dock { spec: DockSpec },
    Float,
}

impl DropTarget {
    /// Mirrors the `data-drop` attribute values set on the workspace root in `drag.ts:1413`.
    #[inline]
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Tab { .. } => "tab",
            Self::Stage { .. } => "stage",
            Self::Dock { .. } => "dock",
            Self::Float => "float",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TabSortItem {
    pub view_id: String,
    pub x: f64,
    pub width: f64,
}

#[derive(Clone, Debug)]
pub struct TabSortState {
    pub row: Rect,
    pub items: Vec<TabSortItem>,
    pub order: Vec<String>,
    pub grab_offset: f64,
    pub started: bool,
    pub dragged_left: f64,
}

#[derive(Clone, Debug)]
pub struct DragSession {
    pub start_screen: Point,
    pub active: bool,
    pub origin: LayoutDocument,
    pub lifted: PanelNode,
    pub in_doc: bool,
    pub pending_tab: Option<String>,
    pub tab_sort: Option<TabSortState>,
    pub excluded_host: Option<String>,
    pub tab_origin: Option<Rect>,
    pub tab_rollback: bool,
    pub from_float: Option<FloatingLayer>,
    pub from_frame: bool,
    pub base: HashMap<String, Rect>,
    pub source_screen: Rect,
    pub pdoc: LayoutDocument,
    pub drop_base: HashMap<String, Entry>,
    pub collapsed: bool,
    pub layout_targets: HashMap<String, Rect>,
    pub floating_rect: Rect,
    pub pickup_at_ms: f64,
    pub compact_from: f64,
    pub compact_to: f64,
    pub compact_amount: f64,
    pub desktop_amount: f64,
    pub size_tick_ms: f64,
    pub pointer: Point,
    pub grab_x: f64,
    pub grab_y: f64,
    pub target: Option<DropTarget>,
    pub candidate: Option<DropTarget>,
    pub candidate_since_ms: Option<f64>,
    pub drop_label: String,
}

#[derive(Clone, Debug, Default)]
pub struct DragController {
    pub session: Option<DragSession>,
    pub suppress_clicks_until_ms: f64,
}

impl DragController {
    pub fn active(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.active)
    }

    pub fn suppress_clicks(&self, now_ms: f64) -> bool {
        now_ms < self.suppress_clicks_until_ms
    }

    pub fn lifted_panel(&self) -> Option<&PanelNode> {
        self.session.as_ref().filter(|s| s.active).map(|s| &s.lifted)
    }

    pub fn layout_targets(&self) -> Option<&HashMap<String, Rect>> {
        self.session.as_ref().filter(|s| s.active).map(|s| &s.layout_targets)
    }

    pub fn drop_label(&self) -> &str {
        self.session.as_ref().map_or("", |s| s.drop_label.as_str())
    }

    /// Mirrors `data-drop` attribute on workspace root (`"tab"`, `"stage"`, `"dock"`, `"float"`,
    /// or `"none"` while dragging without a candidate).
    pub fn drop_kind_attr(&self) -> Option<&'static str> {
        let session = self.session.as_ref().filter(|s| s.active)?;
        Some(session.candidate.as_ref().map_or("none", DropTarget::kind_str))
    }
}

/// Exact `sameTarget()` equality from `src/runtime/drag.ts:1056`.
/// Note: seam equality compares `(axis, before, leaves)` (matching upstream's string key) rather
/// than `boundary` index alone.
pub fn same_target(a: Option<&DropTarget>, b: Option<&DropTarget>) -> bool {
    match (a, b) {
        (None, None) => true,
        (
            Some(DropTarget::Tab { panel: pa, index: ia }),
            Some(DropTarget::Tab { panel: pb, index: ib }),
        ) => pa == pb && ia == ib,
        (Some(DropTarget::Stage { stage: sa }), Some(DropTarget::Stage { stage: sb })) => sa == sb,
        (Some(DropTarget::Dock { spec: a }), Some(DropTarget::Dock { spec: b })) => {
            a.id == b.id && a.edge == b.edge && same_seam(a.seam.as_ref(), b.seam.as_ref())
        }
        (Some(DropTarget::Float), Some(DropTarget::Float)) => true,
        _ => false,
    }
}

fn same_seam(a: Option<&SeamSpec>, b: Option<&SeamSpec>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(sa), Some(sb)) => {
            sa.axis == sb.axis && sa.before == sb.before && sa.leaves == sb.leaves
        }
        _ => false,
    }
}

/// Returns `true` when post-drag / post-sort clicks should be swallowed (`CLICK_SUPPRESS_MS = 350`).
#[inline]
pub fn is_click_suppressed(ws: &Workspace, now_ms: f64) -> bool {
    ws.dragger.suppress_clicks(now_ms)
}

/// Cancel any active or pending drag immediately (e.g. `Escape`, pointer cancel, window blur),
/// restoring the untouched committed `LayoutDocument`.
#[inline]
pub fn cancel(ws: &mut Workspace, now_ms: f64) {
    end_drag(ws, false, now_ms);
}

/// Start a pointer drag from a panel's tab bar (whole panel when `view_id` is `None`, or a
/// single tab eligible for inline sort + detach when `panel.views.len() > 1`).
pub fn begin_drag(
    ws: &mut Workspace,
    panel_id: &str,
    view_id: Option<&str>,
    pointer_local: Point,
    tab_sort: Option<TabSortState>,
    now_ms: f64,
) {
    if ws.dragger.session.is_some() {
        return;
    }

    let panel = ws
        .find_panel(panel_id)
        .or_else(|| locate_panel(&ws.doc, panel_id).map(|loc| loc.panel().clone()));
    let Some(panel) = panel else {
        return;
    };

    let from_float = ws
        .doc
        .floating
        .iter()
        .find(|f| f.panel.id == panel.id)
        .map(|f| f.layer);
    let pending_tab = view_id
        .filter(|_| panel.views.len() > 1)
        .map(str::to_string);

    let screen = resolve_panel_screen(ws, &panel.id);
    let tokens = ws.resolved_tokens();
    let from_frame =
        screen.w > 0.0 && screen.h > 0.0 && is_frame_only(&panel, screen, f64::from(tokens.tabbar_height));

    let grab_x = if screen.w > 0.0 {
        (pointer_local.x - screen.x) / screen.w
    } else {
        0.5
    };
    let grab_y = pointer_local.y - screen.y;

    let origin = ws.doc.clone();
    let pdoc = origin.clone();

    ws.dragger.session = Some(DragSession {
        start_screen: pointer_local,
        active: false,
        origin,
        lifted: panel,
        in_doc: true,
        pending_tab: pending_tab.clone(),
        tab_sort: if pending_tab.is_some() { tab_sort } else { None },
        excluded_host: None,
        tab_origin: None,
        tab_rollback: false,
        from_float,
        from_frame,
        base: HashMap::new(),
        source_screen: screen,
        pdoc,
        drop_base: HashMap::new(),
        collapsed: false,
        layout_targets: HashMap::new(),
        floating_rect: screen,
        pickup_at_ms: 0.0,
        compact_from: 0.0,
        compact_to: 0.0,
        compact_amount: 0.0,
        desktop_amount: 0.0,
        size_tick_ms: now_ms,
        pointer: pointer_local,
        grab_x,
        grab_y,
        target: None,
        candidate: None,
        candidate_since_ms: None,
        drop_label: String::new(),
    });
}

/// Advance pointer movement during an active or pending drag (threshold 6 px, inline tab sort
/// while pointer stays in tab-bar row, detach + retarget + `SETTLE_MS = 150` hysteresis).
pub fn move_drag(ws: &mut Workspace, pointer_local: Point, now_ms: f64) {
    let Some(mut d) = ws.dragger.session.take() else {
        return;
    };

    if !d.active {
        let dist = (pointer_local.x - d.start_screen.x).hypot(pointer_local.y - d.start_screen.y);
        if dist < THRESHOLD {
            ws.dragger.session = Some(d);
            return;
        }
        if d.pending_tab.is_some() {
            if let Some(row) = d.tab_sort.as_ref().map(|s| s.row) {
                if row.contains(pointer_local) {
                    sort_tab_at_pointer(&mut d, pointer_local.x);
                    d.pointer = pointer_local;
                    ws.dragger.session = Some(d);
                    return;
                }
                // Pointer left the tab-bar row: keep `tab_sort.order` so `activate_drag` commits
                // the reordered strip before detaching the tab, matching `drag.ts:1206, 1221`.
                if let Some(sort) = d.tab_sort.as_mut() {
                    sort.started = false;
                }
            }
        }
        activate_drag(ws, &mut d, now_ms);
    }

    d.pointer = pointer_local;
    let next = retarget(ws, &d);
    settle_candidate(&mut d, next, now_ms);
    let _ = update_lifted_rect(ws, &mut d, now_ms);
    ws.last_rects.insert(d.lifted.id.clone(), d.floating_rect);
    ws.dragger.session = Some(d);
}

/// Poll the 150 ms target settle hysteresis timer and lifted-panel compacting interpolation.
/// Returns `true` if layout targets or lifted rect changed (or animation is still in progress).
pub fn tick_drag(ws: &mut Workspace, now_ms: f64) -> bool {
    let Some(mut d) = ws.dragger.session.take() else {
        return false;
    };

    if !d.active {
        ws.dragger.session = Some(d);
        return false;
    }

    let mut changed = false;

    if let Some(since) = d.candidate_since_ms {
        if now_ms - since >= SETTLE_MS {
            d.candidate_since_ms = None;
            let candidate = d.candidate.clone();
            apply_target(ws, &mut d, candidate, now_ms);
            changed = true;
        }
    }

    let still_animating = update_lifted_rect(ws, &mut d, now_ms);
    ws.last_rects.insert(d.lifted.id.clone(), d.floating_rect);
    let timer_pending = d.candidate_since_ms.is_some();

    ws.dragger.session = Some(d);
    changed || still_animating || timer_pending
}

/// Compute and update the lifted panel's screen rect for `now_ms`, returning it if a drag is active.
pub fn lifted_rect(ws: &mut Workspace, now_ms: f64) -> Option<Rect> {
    let mut d = ws.dragger.session.take()?;
    if !d.active {
        ws.dragger.session = Some(d);
        return None;
    }
    let _ = update_lifted_rect(ws, &mut d, now_ms);
    let rect = d.floating_rect;
    ws.last_rects.insert(d.lifted.id.clone(), rect);
    ws.dragger.session = Some(d);
    Some(rect)
}

/// Finish (`commit = true`) or cancel (`commit = false`, e.g. `Escape`) the current drag.
pub fn end_drag(ws: &mut Workspace, commit: bool, now_ms: f64) {
    let Some(mut d) = ws.dragger.session.take() else {
        return;
    };

    // Match `drag.ts:1587`: commit flushes any pending hysteresis candidate immediately.
    if commit && d.active {
        d.candidate_since_ms = None;
        let candidate = d.candidate.clone();
        apply_target(ws, &mut d, candidate, now_ms);
    }

    if !d.active {
        end_pending(ws, d, commit, now_ms);
        return;
    }

    ws.dragger.suppress_clicks_until_ms = now_ms + CLICK_SUPPRESS_MS;
    ws.settled = false;

    let lifted = d.lifted.clone();
    let mut from = ws.last_rects.clone();
    from.insert(lifted.id.clone(), d.floating_rect);

    let target = if commit { d.target.clone() } else { None };

    if target.is_none() {
        let torn_off = commit
            && ws.popout_hook.is_some()
            && should_tear_off(d.pointer, ws.viewport, DEFAULT_TEAR_OFF_MARGIN);

        ws.settling.insert(lifted.id.clone());
        ws.doc = d.origin;
        if !ws.reduced_motion && !torn_off {
            ws.tween.begin(from, now_ms);
        }
        ws.sync();

        if torn_off {
            let _ = request_popout(ws, &lifted.selected);
        }
        return;
    }

    let target = target.expect("checked Some above");
    let base = ws.doc.clone();
    let without = if d.in_doc {
        remove_panel(&base, &lifted.id)
    } else {
        base
    };
    let layer = ws.options.floating.unwrap_or(FloatingLayer::Overlay);

    let next = match &target {
        DropTarget::Tab { panel, index } => insert_panel(
            &without,
            lifted.clone(),
            InsertTarget::Into { into: panel.clone(), index: *index },
        ),
        DropTarget::Stage { stage } => insert_panel(
            &without,
            lifted.clone(),
            InsertTarget::Into { into: stage.clone(), index: None },
        ),
        DropTarget::Dock { spec } => {
            let root = apply_dock_target(
                without.root.clone(),
                spec,
                LayoutNode::Panel(lifted.clone()),
                uid("split"),
            );
            LayoutDocument { root: Some(root), ..without }
        }
        DropTarget::Float => {
            let float_layer = if d.from_float == Some(FloatingLayer::Overlay) {
                FloatingLayer::Overlay
            } else {
                layer
            };
            let rect = compute_float_rect(ws, &d, &without, float_layer);
            float_panel(&without, lifted.clone(), rect, float_layer)
        }
    };

    let repositioning =
        matches!(target, DropTarget::Float) && d.from_float.is_some() && !d.tab_rollback;
    if !repositioning && !matches!(target, DropTarget::Tab { .. }) {
        ws.settling.insert(lifted.id.clone());
    }

    // Restore `d.origin` before committing `next` (matching `drag.ts:1626-1627`), and seed
    // `ws.last_rects` + `ws.tween` with `from` so the dropped panel animates from cursor rect.
    ws.doc = d.origin;
    ws.last_rects.insert(lifted.id.clone(), d.floating_rect);
    ws.commit(next, !ws.reduced_motion);
    if !ws.reduced_motion {
        ws.tween.begin(from, now_ms);
    }

    // Post-move framing & focus update matching `workspace.ts:5035-5041`.
    let from_floating = d.from_float.is_some() && !d.tab_rollback;
    let stage_id = find_stage(ws.doc.root.as_ref()).map(|st| st.id.clone());
    if matches!(target, DropTarget::Float) && !from_floating {
        if let Some(sid) = stage_id {
            ws.nav
                .include(&ws.doc, &[sid], &mut ws.camera, ws.reduced_motion);
        }
    } else if !matches!(target, DropTarget::Float | DropTarget::Tab { .. }) && from_floating {
        ws.nav.include(
            &ws.doc,
            &[lifted.id.clone()],
            &mut ws.camera,
            ws.reduced_motion,
        );
    } else if let Some(p) = panel_of_view(&ws.doc, &lifted.selected) {
        ws.nav
            .ensure_visible(&ws.doc, &p.id, &mut ws.camera, ws.reduced_motion);
    }
    ws.focus(&lifted.selected);
}

/// Compute the retargeted [`DropTarget`] for `session.pointer` following the exact upstream priority:
/// 1. overlay floats (top z-order first) -> tab or center tab
/// 2. docked panel / collapsed LOD group -> tab bar / edge band / center tab (or float if floatMove)
/// 3. split seams within `max(inset, MIN_SEAM_HIT_WIDTH / 2)`
/// 4. empty stage edge band `min(64px, dim * 0.28)` vs desktop float / stage fill
/// 5. stage floats (when empty stage desktop)
/// 6. outer frame edge band `max(inset * 2, MIN_SEAM_HIT_WIDTH)`
/// 7. `excluded_host` & `allow` region filtering
pub fn retarget(ws: &Workspace, session: &DragSession) -> Option<DropTarget> {
    let viewport = ws.viewport;
    let p = session.pointer;
    let point = ws.from_screen(p);
    let within = p.x >= 0.0 && p.y >= 0.0 && p.x <= viewport.width && p.y <= viewport.height;
    let layer = ws.options.floating;
    let doc = &session.pdoc;
    let stage = find_stage(doc.root.as_ref());
    let stage_is_desktop =
        stage.is_some_and(|st| st.child.is_none()) && layer == Some(FloatingLayer::Stage);
    let overlay_move = session.from_float == Some(FloatingLayer::Overlay);
    let stage_world = stage
        .filter(|st| st.child.is_some())
        .and_then(|st| session.drop_base.get(&st.id))
        .map(|e| e.rect);
    let stage_move = session.from_float == Some(FloatingLayer::Stage)
        && !session.tab_rollback
        && stage_world.is_some_and(|r| r.contains(point));
    let float_move = overlay_move || stage_move;

    let tokens = ws.resolved_tokens();
    let inset_px = f64::from(tokens.gap) / 2.0;

    let mut next: Option<DropTarget> = None;

    // 1. Overlay floats (top z-order first).
    if within {
        let mut overlays: Vec<_> = doc
            .floating
            .iter()
            .filter(|f| f.layer == FloatingLayer::Overlay && f.panel.id != session.lifted.id)
            .collect();
        overlays.sort_by(|a, b| b.z.cmp(&a.z));

        for f in overlays {
            let r = ws.last_rects.get(&f.panel.id).copied().unwrap_or(Rect {
                x: f.rect.x * viewport.width,
                y: f.rect.y * viewport.height,
                w: f.rect.w * viewport.width,
                h: f.rect.h * viewport.height,
            });
            if !r.contains(p) {
                continue;
            }
            next = tab_target(ws, session, &f.panel, p, r, &tokens).or_else(|| {
                if drop_edge(p, r).is_some() {
                    None
                } else {
                    Some(DropTarget::Tab { panel: f.panel.id.clone(), index: None })
                }
            });
            return filter_target(ws, session, next);
        }
    }

    // 2. Docked panel or collapsed LOD split group.
    let mut hovered: Option<String> = None;
    if within {
        for id in leaf_ids(doc.root.as_ref()) {
            if id == session.lifted.id {
                continue;
            }
            if session.drop_base.get(&id).is_some_and(|e| e.rect.contains(point)) {
                hovered = Some(id);
                break;
            }
        }
    }

    let hovered_node = hovered
        .as_deref()
        .and_then(|id| find_node(doc.root.as_ref(), id));
    let collapsed = hovered.as_deref().and_then(|id| ws.collapsed_of.get(id));

    if let Some(collapsed_id) = collapsed {
        let rect = session.drop_base.get(collapsed_id).map(|e| e.rect);
        let edge = rect.and_then(|r| drop_edge(point, r));
        next = edge.map(|e| DropTarget::Dock {
            spec: tile_drop_target(&session.drop_base, collapsed_id, e),
        });
    } else if let (Some(hovered_id), Some(LayoutNode::Panel(panel))) =
        (hovered.as_deref(), hovered_node)
    {
        if let Some(world_rect) = session.drop_base.get(hovered_id).map(|e| e.rect) {
            let screen = ws.panel_screen(world_rect);
            if let Some(bar) = tab_target(ws, session, panel, p, screen, &tokens) {
                next = Some(bar);
            } else {
                let edge = if float_move {
                    overlay_edge(p, screen)
                } else {
                    drop_edge(point, world_rect)
                };
                next = match edge {
                    Some(e) => Some(DropTarget::Dock {
                        spec: tile_drop_target(&session.drop_base, hovered_id, e),
                    }),
                    None if float_move => Some(DropTarget::Float),
                    None => Some(DropTarget::Tab { panel: hovered_id.to_string(), index: None }),
                };
            }
        }
    }

    // 3. Split seams within `max(inset, MIN_SEAM_HIT_WIDTH / 2)`.
    let radius = inset_px.max(MIN_SEAM_HIT_WIDTH / 2.0);
    let mut closest = radius;
    if within {
        for entry in session.drop_base.values() {
            let LayoutNode::Split(split) = &entry.node else {
                continue;
            };
            if ws.hidden_splits.contains(&split.id) {
                continue;
            }
            let group_screen = ws.to_screen(entry.rect);
            if !group_screen.contains(p) {
                continue;
            }
            for (idx, child) in split.children.iter().skip(1).enumerate() {
                let Some(child_entry) = session.drop_base.get(child.id()) else {
                    continue;
                };
                let r = ws.to_screen(child_entry.rect);
                let distance = match split.axis {
                    Axis::X => (p.x - r.x).abs(),
                    Axis::Y => (p.y - r.y).abs(),
                };
                if distance >= closest {
                    continue;
                }
                if !leaf_ids(Some(&entry.node))
                    .iter()
                    .any(|leaf| leaf != &session.lifted.id)
                {
                    continue;
                }
                closest = distance;
                next = Some(DropTarget::Dock { spec: seam_target(split, idx + 1) });
            }
        }
    }

    // 4. Empty stage edge band `min(64px, dim * 0.28)` vs desktop float / stage fill.
    if within && closest == radius {
        if let Some(st) = stage.filter(|st| st.child.is_none()) {
            if let Some(world) = session.drop_base.get(&st.id).map(|e| e.rect) {
                if world.contains(point) {
                    let s = ws.panel_screen(world);
                    let mut distances = [
                        (Edge::Left, p.x - s.x),
                        (Edge::Right, s.x + s.w - p.x),
                        (Edge::Top, p.y - s.y),
                        (Edge::Bottom, s.y + s.h - p.y),
                    ];
                    distances.sort_by(|a, b| a.1.total_cmp(&b.1));
                    let (nearest_edge, dist) = distances[0];
                    let dim = match nearest_edge {
                        Edge::Left | Edge::Right => s.w,
                        Edge::Top | Edge::Bottom => s.h,
                    };
                    let near_edge = dist <= DESKTOP_SPLIT_MAX_PX.min(dim * 0.28);
                    next = if near_edge {
                        Some(DropTarget::Dock {
                            spec: tile_drop_target(&session.drop_base, &st.id, nearest_edge),
                        })
                    } else if stage_is_desktop {
                        Some(DropTarget::Float)
                    } else {
                        Some(DropTarget::Stage { stage: st.id.clone() })
                    };
                }
            }
        }
    }

    // 5. Stage floats (when empty stage is a floating desktop).
    if matches!(next, Some(DropTarget::Float)) && stage_is_desktop {
        let mut stage_floats: Vec<_> = doc
            .floating
            .iter()
            .filter(|f| f.layer == FloatingLayer::Stage && f.panel.id != session.lifted.id)
            .collect();
        stage_floats.sort_by(|a, b| b.z.cmp(&a.z));

        for f in stage_floats {
            let Some(r) = float_world(ws, doc, &session.drop_base, &f.panel.id) else {
                continue;
            };
            if !r.contains(point) {
                continue;
            }
            let screen = ws.last_rects.get(&f.panel.id).copied();
            next = screen
                .and_then(|sr| tab_target(ws, session, &f.panel, p, sr, &tokens))
                .or_else(|| {
                    if drop_edge(point, r).is_some() {
                        next.clone()
                    } else {
                        Some(DropTarget::Tab { panel: f.panel.id.clone(), index: None })
                    }
                });
            break;
        }
    }

    // 6. Outer frame edge band `max(inset * 2, MIN_SEAM_HIT_WIDTH)`.
    let framed_node = ws
        .nav
        .framed
        .as_deref()
        .and_then(|id| ws.nav.entries.get(id))
        .map(|e| &e.node);
    let group = framed_node.or(doc.root.as_ref());
    if let Some(group) = group {
        let frame_radius = (inset_px * 2.0).max(MIN_SEAM_HIT_WIDTH);
        if let Some(frame) =
            frame_drop_target(group, p, viewport.width, viewport.height, frame_radius)
        {
            if leaf_ids(Some(group))
                .iter()
                .any(|id| id != &session.lifted.id)
            {
                next = Some(DropTarget::Dock { spec: frame });
            }
        }
    }

    // 7. `excluded_host`, floatMove fallback, and `allow` region filtering.
    if let Some(DropTarget::Tab { ref panel, .. }) = next {
        if session.excluded_host.as_deref() == Some(panel.as_str()) {
            let host_float = doc.floating.iter().find(|f| f.panel.id == *panel);
            next = if host_float.is_some_and(|f| f.layer == FloatingLayer::Stage) {
                Some(DropTarget::Float)
            } else {
                None
            };
        }
    }
    if next.is_none() && within && (overlay_move || stage_move) {
        next = Some(DropTarget::Float);
    }

    filter_target(ws, session, next)
}

/// Build a transient preview [`LayoutDocument`] placing a `DROP_SLOT` sentinel node at the active
/// drag target without mutating the committed `ws.doc`. Returns `None` when no drag is active.
pub fn preview_document(ws: &Workspace) -> Option<LayoutDocument> {
    let session = ws.dragger.session.as_ref().filter(|s| s.active)?;
    let mut doc = session.pdoc.clone();
    let placeholder = PanelNode {
        id: DROP_SLOT.to_string(),
        views: vec![DROP_SLOT.to_string()],
        selected: DROP_SLOT.to_string(),
    };

    match session.target.as_ref() {
        Some(DropTarget::Dock { spec }) => {
            let root = apply_dock_target(
                doc.root.clone(),
                spec,
                LayoutNode::Panel(placeholder),
                "__trellis-seam-preview".to_string(),
            );
            doc.root = Some(root);
        }
        Some(DropTarget::Stage { stage }) => {
            doc = insert_panel(
                &doc,
                placeholder,
                InsertTarget::Into { into: stage.clone(), index: None },
            );
        }
        Some(DropTarget::Tab { panel, index }) => {
            doc = insert_panel(
                &doc,
                placeholder,
                InsertTarget::Into { into: panel.clone(), index: *index },
            );
        }
        Some(DropTarget::Float) | None => {}
    }

    Some(doc)
}

/// Horizontal translation offset `(dx_px, is_dragged_tab)` for a tab while inline tab-strip
/// sorting is active in `panel_id`. Sibling tabs animate with `180 ms cubic-bezier(0.2, 0.8, 0.2, 1)`
/// (`motion::to_rune_tab_sort_anim`); the dragged tab moves directly (`transition: none`).
pub fn tab_sort_offset(ws: &Workspace, panel_id: &str, view_id: &str) -> Option<(f32, bool)> {
    let session = ws.dragger.session.as_ref()?;
    if session.active || session.lifted.id != panel_id {
        return None;
    }
    let sort = session.tab_sort.as_ref().filter(|s| s.started)?;
    let pending = session.pending_tab.as_deref()?;
    let start_x = sort.items.first()?.x;

    let mut x = start_x;
    for id in &sort.order {
        let Some(item) = sort.items.iter().find(|it| it.view_id == *id) else {
            continue;
        };
        if id == view_id {
            let is_dragged = id == pending;
            let target_x = if is_dragged { sort.dragged_left } else { x };
            return Some(((target_x - item.x) as f32, is_dragged));
        }
        x += item.width;
    }
    None
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn compute_layout_rects(ws: &Workspace, root: Option<&LayoutNode>) -> HashMap<String, Entry> {
    let tokens = ws.resolved_tokens();
    let gap = f64::from(tokens.gap);
    let tabbar_h = f64::from(tokens.tabbar_height);
    let min_fn = |node: &LayoutNode, axis: Axis| -> f64 {
        let base = match node {
            LayoutNode::Stage(st) if st.child.is_none() => 120.0,
            _ => match axis {
                Axis::X => PANEL_MIN_WIDTH,
                Axis::Y => tabbar_h + 28.0,
            },
        };
        base + gap
    };
    let metrics = LayoutMetrics {
        width: (ws.viewport.width - gap).max(0.0),
        height: (ws.viewport.height - gap).max(0.0),
        min: &min_fn,
    };
    layout_rects(root, Some(&metrics))
}

fn resolve_panel_screen(ws: &Workspace, panel_id: &str) -> Rect {
    if let Some(&r) = ws.last_rects.get(panel_id) {
        return r;
    }
    if let Some(entry) = ws.entries.get(panel_id) {
        return ws.panel_screen(entry.rect);
    }
    if let Some(f) = ws.doc.floating.iter().find(|f| f.panel.id == panel_id) {
        let c = match f.layer {
            FloatingLayer::Overlay => {
                Rect { x: 0.0, y: 0.0, w: ws.viewport.width, h: ws.viewport.height }
            }
            FloatingLayer::Stage => {
                let stage_world = find_stage(ws.doc.root.as_ref())
                    .and_then(|st| ws.entries.get(&st.id))
                    .map_or(Rect::UNIT, |e| e.rect);
                ws.to_screen(stage_world)
            }
        };
        return Rect {
            x: c.x + f.rect.x * c.w,
            y: c.y + f.rect.y * c.h,
            w: f.rect.w * c.w,
            h: f.rect.h * c.h,
        };
    }
    Rect::ZERO
}

fn is_frame_only(panel: &PanelNode, screen: Rect, tabbar_h: f64) -> bool {
    let extra = if panel.views.len() > 1 { tabbar_h } else { 0.0 };
    screen.w < FRAME_ONLY_SIZE.width || screen.h < FRAME_ONLY_SIZE.height + extra
}

fn min_size_of_views(ws: &Workspace, view_ids: &[String]) -> (f64, f64) {
    let mut w = 0.0_f64;
    let mut h = 0.0_f64;
    for id in view_ids {
        let Some(rec) = ws.doc.views.get(id) else {
            continue;
        };
        let min = match ws.options.types.get(&rec.view_type) {
            Some(def) if def.rules.scaling == ViewScaling::Disabled => None,
            Some(def) => def
                .rules
                .min_size
                .or_else(|| (ws.options.navigation == NavigationMode::Free).then_some(FREE_MIN_SIZE)),
            None => (ws.options.navigation == NavigationMode::Free).then_some(FREE_MIN_SIZE),
        };
        if let Some(sz) = min {
            w = w.max(sz.width);
            h = h.max(sz.height);
        }
    }
    (w, h)
}

fn float_world(
    ws: &Workspace,
    doc: &LayoutDocument,
    drop_base: &HashMap<String, Entry>,
    panel_id: &str,
) -> Option<Rect> {
    let float = doc.floating.iter().find(|f| f.panel.id == panel_id)?;
    if float.layer != FloatingLayer::Stage {
        return None;
    }
    let stage = find_stage(doc.root.as_ref());
    let s = stage
        .and_then(|st| drop_base.get(&st.id).or_else(|| ws.entries.get(&st.id)))
        .map_or(Rect::UNIT, |e| e.rect);
    Some(Rect {
        x: s.x + float.rect.x * s.w,
        y: s.y + float.rect.y * s.h,
        w: float.rect.w * s.w,
        h: float.rect.h * s.h,
    })
}

fn sort_tab_at_pointer(d: &mut DragSession, pointer_x: f64) {
    let Some(pending) = d.pending_tab.as_deref() else {
        return;
    };
    let Some(sort) = d.tab_sort.as_mut() else {
        return;
    };
    let Some(dragged_width) = sort
        .items
        .iter()
        .find(|item| item.view_id == pending)
        .map(|item| item.width)
    else {
        return;
    };

    sort.started = true;
    let max_left = (sort.row.x + sort.row.w - dragged_width).max(sort.row.x);
    sort.dragged_left = (pointer_x - sort.grab_offset).clamp(sort.row.x, max_left);

    let start_x = sort.items.first().map_or(sort.row.x, |i| i.x);
    let mut x = start_x;
    let mut index = 0usize;
    for id in &sort.order {
        if let Some(item) = sort.items.iter().find(|it| it.view_id == *id) {
            if id != pending && pointer_x > x + item.width / 2.0 {
                index += 1;
            }
            x += item.width;
        }
    }

    sort.order.retain(|id| id != pending);
    let insert_at = index.min(sort.order.len());
    sort.order.insert(insert_at, pending.to_string());
}

fn activate_drag(ws: &mut Workspace, d: &mut DragSession, now_ms: f64) {
    // Close any open context menu (`drag.ts:1215`).
    ws.menu.open_request = None;
    ws.menu.focused_index = None;
    ws.menu.open_submenu_index = None;
    ws.menu.submenu_focused_index = None;

    d.active = true;
    let mut doc = ws.doc.clone();

    if let Some(pending_tab) = d.pending_tab.take() {
        let origin = ws
            .last_rects
            .get(&d.lifted.id)
            .copied()
            .unwrap_or(d.source_screen);
        let host_panel = d.lifted.clone();
        let order = d
            .tab_sort
            .as_ref()
            .map(|s| s.order.clone())
            .unwrap_or_else(|| host_panel.views.clone());
        doc = reorder_tabs(&doc, &host_panel.id, order);
        doc = detach_view(&doc, &pending_tab);

        d.lifted = PanelNode {
            id: uid("panel"),
            views: vec![pending_tab.clone()],
            selected: pending_tab,
        };
        d.in_doc = false;
        d.excluded_host = Some(host_panel.id);
        d.tab_origin = Some(origin);
        d.tab_rollback = true;
        d.from_float = d.from_float.or(Some(FloatingLayer::Stage));
        d.from_frame = false;
        d.source_screen = origin;
        d.tab_sort = None;

        ws.doc = doc.clone();
        ws.sync();
    }

    d.pdoc = doc.clone();
    d.drop_base = compute_layout_rects(ws, doc.root.as_ref());
    d.base = d
        .drop_base
        .iter()
        .map(|(id, entry)| (id.clone(), entry.rect))
        .collect();
    d.layout_targets = resting_layout(ws, d);
    d.pickup_at_ms = now_ms;
    d.size_tick_ms = now_ms;
    d.floating_rect = d.source_screen;
    ws.settled = false;
}

fn tab_target(
    ws: &Workspace,
    session: &DragSession,
    panel: &PanelNode,
    p: Point,
    screen: Rect,
    tokens: &ThemeTokens,
) -> Option<DropTarget> {
    let bar = bar_height(ws, panel, tokens);
    if bar <= 0.0
        || !(p.x >= screen.x
            && p.x <= screen.x + screen.w
            && p.y >= screen.y
            && p.y <= screen.y + bar)
    {
        return None;
    }

    let n = panel.views.len();
    if n == 0 {
        return Some(DropTarget::Tab { panel: panel.id.clone(), index: Some(0) });
    }

    // If measured tab geometry is available on an active sort matching this panel, use it directly.
    if let Some(sort) = session
        .tab_sort
        .as_ref()
        .filter(|_| session.lifted.id == panel.id && !sort_items_empty(session))
    {
        let mut index = n;
        for (i, view_id) in panel.views.iter().enumerate() {
            if let Some(item) = sort.items.iter().find(|it| it.view_id == *view_id) {
                if p.x < item.x + item.width / 2.0 {
                    index = i;
                    break;
                }
            }
        }
        return Some(DropTarget::Tab { panel: panel.id.clone(), index: Some(index) });
    }

    // Deterministic tab slot geometry matching `style.css:263-298` and `tabs.rs`.
    let tab_inset = f64::from(tokens.tab_inset);
    let menu_reserve = if ws.options.panel_menu_enabled { 24.0 } else { 0.0 };
    let strip_w = (screen.w - tab_inset * 2.0 - menu_reserve).max(1.0);
    let total_gaps = TAB_GAP_PX * (n.saturating_sub(1) as f64);

    let tab_w = if ws.options.tabs.fill {
        ((strip_w - total_gaps) / (n as f64)).max(TAB_FLOOR_WIDTH_PX)
    } else {
        let min_w = f64::from(tokens.tab_min_width).max(TAB_FLOOR_WIDTH_PX);
        let max_w = f64::from(tokens.tab_max_width).max(min_w);
        let even = (strip_w - total_gaps) / (n as f64);
        even.clamp(min_w.min(even.max(TAB_FLOOR_WIDTH_PX)), max_w)
    };

    let mut cur_x = screen.x + tab_inset;
    let mut index = n;
    for i in 0..n {
        if p.x < cur_x + tab_w * 0.5 {
            index = i;
            break;
        }
        cur_x += tab_w + TAB_GAP_PX;
    }

    Some(DropTarget::Tab { panel: panel.id.clone(), index: Some(index) })
}

#[inline]
fn sort_items_empty(session: &DragSession) -> bool {
    session.tab_sort.as_ref().is_none_or(|s| s.items.is_empty())
}

fn overlay_edge(p: Point, r: Rect) -> Option<Edge> {
    if r.w <= 0.0 || r.h <= 0.0 {
        return None;
    }
    let x = (p.x - r.x) / r.w;
    let y = (p.y - r.y) / r.h;
    let mut edges = [
        (Edge::Left, x),
        (Edge::Right, 1.0 - x),
        (Edge::Top, y),
        (Edge::Bottom, 1.0 - y),
    ];
    edges.sort_by(|a, b| a.1.total_cmp(&b.1));
    if edges[0].1 <= OVERLAY_EDGE_BAND {
        Some(edges[0].0)
    } else {
        None
    }
}

fn filter_target(ws: &Workspace, session: &DragSession, next: Option<DropTarget>) -> Option<DropTarget> {
    let next = next?;
    let views = &session.lifted.views;
    let layer = ws.options.floating;

    match &next {
        DropTarget::Float => {
            if layer.is_some() && ws.allowed(views, Region::Floating) {
                Some(next)
            } else {
                None
            }
        }
        DropTarget::Stage { .. } => {
            if ws.allowed(views, Region::Stage) {
                Some(next)
            } else {
                None
            }
        }
        DropTarget::Tab { panel, .. } => {
            let doc = &session.pdoc;
            let stage = find_stage(doc.root.as_ref());
            let is_float = doc.floating.iter().any(|f| f.panel.id == *panel);
            let region = if is_float {
                Region::Floating
            } else if in_stage(stage, panel) {
                Region::Stage
            } else {
                Region::Side
            };
            if ws.allowed(views, region) {
                Some(next)
            } else {
                None
            }
        }
        DropTarget::Dock { spec } => {
            let doc = &session.pdoc;
            let stage = find_stage(doc.root.as_ref());
            let region = if let Some(seam) = &spec.seam {
                if !seam.leaves.is_empty()
                    && seam.leaves.iter().all(|id| in_stage(stage, id))
                    && in_stage(stage, &spec.id)
                {
                    Region::Stage
                } else {
                    Region::Side
                }
            } else if in_stage(stage, &spec.id) {
                Region::Stage
            } else {
                Region::Side
            };
            if ws.allowed(views, region) {
                Some(next)
            } else {
                None
            }
        }
    }
}

fn in_stage(stage: Option<&crate::model::StageNode>, id: &str) -> bool {
    let Some(st) = stage else {
        return false;
    };
    let Some(child) = st.child.as_deref() else {
        return false;
    };
    id != st.id && contains_node(child, id)
}

fn settle_candidate(d: &mut DragSession, next: Option<DropTarget>, now_ms: f64) {
    if same_target(next.as_ref(), d.candidate.as_ref()) {
        return;
    }
    d.candidate = next.clone();
    if same_target(next.as_ref(), d.target.as_ref()) {
        d.candidate_since_ms = None;
        return;
    }
    d.candidate_since_ms = Some(now_ms);
}

fn world_of(ws: &Workspace, id: &str) -> Option<Rect> {
    ws.last_rects.get(id).copied().map(|r| ws.from_screen_rect(r))
}

fn current_world(ws: &Workspace, d: &DragSession, id: &str) -> Option<Rect> {
    if let Some(own) = world_of(ws, id) {
        return Some(own);
    }
    let node = find_node(d.pdoc.root.as_ref(), id);
    let rects: Vec<Rect> = leaf_ids(node)
        .into_iter()
        .filter_map(|lid| world_of(ws, &lid))
        .collect();
    if rects.is_empty() {
        return d.drop_base.get(id).map(|e| e.rect);
    }
    let min_x = rects.iter().map(|r| r.x).fold(f64::INFINITY, f64::min);
    let min_y = rects.iter().map(|r| r.y).fold(f64::INFINITY, f64::min);
    let max_x = rects
        .iter()
        .map(|r| r.x + r.w)
        .fold(f64::NEG_INFINITY, f64::max);
    let max_y = rects
        .iter()
        .map(|r| r.y + r.h)
        .fold(f64::NEG_INFINITY, f64::max);
    Some(Rect { x: min_x, y: min_y, w: max_x - min_x, h: max_y - min_y })
}

fn seam_origin(
    ws: &Workspace,
    d: &DragSession,
    preview: &HashMap<String, Entry>,
    slot: Rect,
) -> Rect {
    let parent_id = preview.get(DROP_SLOT).and_then(|e| e.parent.as_deref());
    let parent = parent_id
        .and_then(|pid| preview.get(pid))
        .map(|e| &e.node);

    let collapsed_at_center = match parent {
        Some(LayoutNode::Split(s)) if s.axis == Axis::Y => {
            Rect { x: slot.x, y: slot.y + slot.h / 2.0, w: slot.w, h: 0.0 }
        }
        _ => Rect { x: slot.x + slot.w / 2.0, y: slot.y, w: 0.0, h: slot.h },
    };

    let Some(LayoutNode::Split(split)) = parent else {
        return collapsed_at_center;
    };

    let Some(index) = split.children.iter().position(|c| c.id() == DROP_SLOT) else {
        return collapsed_at_center;
    };
    let after = split.children.get(index + 1);
    let before = index.checked_sub(1).and_then(|i| split.children.get(i));
    let neighbour = after
        .and_then(|c| current_world(ws, d, c.id()))
        .or_else(|| before.and_then(|c| current_world(ws, d, c.id())));
    let Some(n) = neighbour else {
        return collapsed_at_center;
    };

    match split.axis {
        Axis::X => {
            let x = if after.is_some() { n.x } else { n.x + n.w };
            Rect { x, w: 0.0, ..slot }
        }
        Axis::Y => {
            let y = if after.is_some() { n.y } else { n.y + n.h };
            Rect { y, h: 0.0, ..slot }
        }
    }
}

fn collapsed_source(ws: &Workspace, d: &DragSession) -> Rect {
    let origin_entries = compute_layout_rects(ws, d.origin.root.as_ref());
    let entry = origin_entries.get(&d.lifted.id);
    let mut rect = d
        .base
        .get(&d.lifted.id)
        .copied()
        .or_else(|| entry.map(|e| e.rect))
        .unwrap_or(Rect::ZERO);
    let parent = entry
        .and_then(|e| e.parent.as_deref())
        .and_then(|pid| origin_entries.get(pid))
        .map(|e| &e.node);

    let Some(LayoutNode::Split(split)) = parent else {
        rect.w = 0.0;
        return rect;
    };

    let has_next = split
        .children
        .iter()
        .position(|c| c.id() == d.lifted.id)
        .is_some_and(|idx| idx + 1 < split.children.len());

    match split.axis {
        Axis::X => {
            if !has_next {
                rect.x += rect.w;
            }
            rect.w = 0.0;
        }
        Axis::Y => {
            if !has_next {
                rect.y += rect.h;
            }
            rect.h = 0.0;
        }
    }
    rect
}

fn resting_layout(ws: &Workspace, d: &DragSession) -> HashMap<String, Rect> {
    let mut rects = d.base.clone();
    for (id, entry) in &d.drop_base {
        rects.insert(id.clone(), entry.rect);
    }
    if d.collapsed {
        rects.insert(SOURCE_SLOT.to_string(), collapsed_source(ws, d));
    } else if d.in_doc && d.from_float.is_none() {
        if let Some(&base_rect) = d.base.get(&d.lifted.id) {
            rects.insert(SOURCE_SLOT.to_string(), base_rect);
        }
    }
    rects
}

fn apply_target(ws: &mut Workspace, d: &mut DragSession, next: Option<DropTarget>, now_ms: f64) {
    if same_target(next.as_ref(), d.target.as_ref()) {
        return;
    }

    let mut previous = ws.last_rects.clone();
    let origin_entries = compute_layout_rects(ws, d.origin.root.as_ref());
    let has_parent = origin_entries
        .get(&d.lifted.id)
        .and_then(|e| e.parent.as_ref())
        .is_some();

    if next.is_some() && d.in_doc && d.from_float.is_none() && !d.collapsed && has_parent {
        d.collapsed = true;
        d.pdoc = remove_panel(&d.pdoc, &d.lifted.id);
        d.drop_base = compute_layout_rects(ws, d.pdoc.root.as_ref());
    }

    d.layout_targets = resting_layout(ws, d);
    d.drop_label.clear();

    match next.as_ref() {
        Some(DropTarget::Tab { panel, .. }) => {
            let world = d
                .drop_base
                .get(panel)
                .map(|e| e.rect)
                .or_else(|| float_world(ws, &d.pdoc, &d.drop_base, panel))
                .or_else(|| world_of(ws, panel));
            if let Some(w) = world {
                d.layout_targets.insert(DROP_SLOT.to_string(), w);
                previous.insert(DROP_SLOT.to_string(), ws.panel_screen(w));
            } else if let Some(&screen) = ws.last_rects.get(panel) {
                d.layout_targets
                    .insert(DROP_SLOT.to_string(), ws.from_screen_rect(screen));
                previous.insert(DROP_SLOT.to_string(), screen);
            }
            d.drop_label = "Add as tab".to_string();
        }
        Some(DropTarget::Stage { stage }) => {
            if let Some(world) = d.drop_base.get(stage).map(|e| e.rect) {
                d.layout_targets.insert(DROP_SLOT.to_string(), world);
                let center = Rect {
                    x: world.x + world.w / 2.0,
                    y: world.y + world.h / 2.0,
                    w: 0.0,
                    h: 0.0,
                };
                previous.insert(DROP_SLOT.to_string(), ws.panel_screen(center));
            }
        }
        Some(DropTarget::Dock { spec }) => {
            let placeholder = LayoutNode::Panel(PanelNode {
                id: DROP_SLOT.to_string(),
                views: vec![DROP_SLOT.to_string()],
                selected: DROP_SLOT.to_string(),
            });
            if spec.seam.is_some() || !d.drop_base.contains_key(&spec.id) {
                let preview_root = apply_dock_target(
                    d.pdoc.root.clone(),
                    spec,
                    placeholder,
                    "__trellis-seam-preview".to_string(),
                );
                let preview = compute_layout_rects(ws, Some(&preview_root));
                for (id, entry) in &preview {
                    d.layout_targets.insert(id.clone(), entry.rect);
                }
                if let Some(slot) = preview.get(DROP_SLOT).map(|e| e.rect) {
                    let origin = seam_origin(ws, d, &preview, slot);
                    previous.insert(DROP_SLOT.to_string(), ws.panel_screen(origin));
                }
            } else if let Some(target_rect) = d.drop_base.get(&spec.id).map(|e| e.rect) {
                let r = drop_rects(target_rect, spec.edge);
                d.layout_targets.insert(spec.id.clone(), r.remaining);
                d.layout_targets.insert(DROP_SLOT.to_string(), r.slot);
                let origin = current_world(ws, d, &spec.id)
                    .map(|cur| drop_rects(cur, spec.edge).collapsed)
                    .unwrap_or(r.collapsed);
                previous.insert(DROP_SLOT.to_string(), ws.panel_screen(origin));
            }
        }
        Some(DropTarget::Float) => {}
        None => {
            if let Some(prev_target) = d.target.as_ref() {
                if !matches!(prev_target, DropTarget::Float) {
                    if let Some(&slot_screen) = previous.get(DROP_SLOT) {
                        let world = ws.from_screen_rect(slot_screen);
                        let edge = match prev_target {
                            DropTarget::Dock { spec } => spec.edge,
                            _ => Edge::Left,
                        };
                        let collapsed = match edge {
                            Edge::Left | Edge::Right => Rect {
                                x: world.x + world.w / 2.0,
                                y: world.y,
                                w: 0.0,
                                h: world.h,
                            },
                            Edge::Top | Edge::Bottom => Rect {
                                x: world.x,
                                y: world.y + world.h / 2.0,
                                w: world.w,
                                h: 0.0,
                            },
                        };
                        d.layout_targets.insert(DROP_SLOT.to_string(), collapsed);
                    }
                }
            }
        }
    }

    if d.collapsed && !previous.contains_key(SOURCE_SLOT) {
        if let Some(&base) = d.base.get(&d.lifted.id) {
            previous.insert(SOURCE_SLOT.to_string(), ws.panel_screen(base));
        }
    }

    d.target = next;
    if !ws.reduced_motion {
        ws.tween.begin(previous, now_ms);
    }
}

/// Update `d.floating_rect` following `liftedRect()` in `drag.ts:1550-1581`.
/// Returns `true` if compacting or desktop-size interpolation is still animating.
fn update_lifted_rect(ws: &Workspace, d: &mut DragSession, now_ms: f64) -> bool {
    let original = d.source_screen;
    let stage = find_stage(d.pdoc.root.as_ref());
    let desktop = stage
        .filter(|st| st.child.is_none() && ws.options.floating == Some(FloatingLayer::Stage))
        .and_then(|st| d.drop_base.get(&st.id))
        .map(|e| ws.panel_screen(e.rect));

    let full_viewport = Rect { x: 0.0, y: 0.0, w: ws.viewport.width, h: ws.viewport.height };
    let source = if d.collapsed {
        None
    } else if let Some(tab_origin) = d.tab_origin {
        Some(tab_origin)
    } else if let Some(from_float) = d.from_float {
        if !d.from_frame {
            Some(desktop.unwrap_or_else(|| {
                if from_float == FloatingLayer::Overlay {
                    full_viewport
                } else {
                    original
                }
            }))
        } else {
            Some(original)
        }
    } else {
        Some(original)
    };

    let dt = (now_ms - d.size_tick_ms).max(0.0);
    d.size_tick_ms = now_ms;
    let amount = if ws.reduced_motion {
        1.0
    } else {
        1.0 - (-dt / 60.0).exp()
    };

    let desktop_target = if desktop.is_some_and(|r| r.contains(d.pointer)) {
        1.0
    } else {
        0.0
    };
    d.desktop_amount += (desktop_target - d.desktop_amount) * amount;

    let compact_to = if source.is_some_and(|r| r.contains(d.pointer))
        || (!d.from_frame && desktop.is_some_and(|r| r.contains(d.pointer)))
    {
        0.0
    } else {
        1.0
    };
    if (compact_to - d.compact_to).abs() > f64::EPSILON {
        d.compact_from = d.compact_amount;
        d.compact_to = compact_to;
        d.pickup_at_ms = now_ms;
    }

    let progress = if ws.reduced_motion {
        1.0
    } else {
        ((now_ms - d.pickup_at_ms) / PICKUP_MS).clamp(0.0, 1.0)
    };
    // easeOutCubic = 1 - (1 - t)^3
    let eased = 1.0 - (1.0 - progress).powi(3);
    d.compact_amount = d.compact_from + (d.compact_to - d.compact_from) * eased;

    let target_scale = 1.0_f64
        .min(COMPACT_W / original.w.max(1.0))
        .min(COMPACT_H / original.h.max(1.0));
    let scale = 1.0 + (target_scale - 1.0) * d.compact_amount;

    let mut w = if d.from_frame {
        original.w + (COMPACT_W - original.w) * d.compact_amount
    } else {
        original.w * scale
    };
    let mut h = if d.from_frame {
        original.h + (COMPACT_H - original.h) * d.compact_amount
    } else {
        original.h * scale
    };

    let tokens = ws.resolved_tokens();
    let (min_w, min_h) = min_size_of_views(ws, &d.lifted.views);
    let bar = bar_height(ws, &d.lifted, &tokens);
    let inset_px = f64::from(tokens.gap) / 2.0;

    w += (w.max(min_w + inset_px * 2.0) - w) * d.desktop_amount;
    h += (h.max(min_h + bar + inset_px * 2.0) - h) * d.desktop_amount;

    let grab_y = d.grab_y + (d.grab_y.min(18.0) - d.grab_y) * d.compact_amount;
    let next = Rect { x: d.pointer.x - w * d.grab_x, y: d.pointer.y - grab_y, w, h };

    let prev = d.floating_rect;
    d.floating_rect = next;

    if ws.reduced_motion {
        return false;
    }
    let rect_moved = (next.x - prev.x).abs() > 0.05
        || (next.y - prev.y).abs() > 0.05
        || (next.w - prev.w).abs() > 0.05
        || (next.h - prev.h).abs() > 0.05;
    let compact_moving = progress < 1.0 && (d.compact_to - d.compact_from).abs() > 1e-4;
    let desktop_moving = (desktop_target - d.desktop_amount).abs() > 1e-4;
    rect_moved || compact_moving || desktop_moving
}

fn compute_float_rect(
    ws: &Workspace,
    d: &DragSession,
    next: &LayoutDocument,
    layer: FloatingLayer,
) -> Rect {
    let container = match layer {
        FloatingLayer::Overlay => {
            Rect { x: 0.0, y: 0.0, w: ws.viewport.width, h: ws.viewport.height }
        }
        FloatingLayer::Stage => {
            let stage = find_stage(next.root.as_ref());
            let world = stage.and_then(|st| {
                compute_layout_rects(ws, next.root.as_ref())
                    .get(&st.id)
                    .map(|e| e.rect)
            });
            ws.to_screen(world.unwrap_or(Rect::UNIT))
        }
    };

    let current = if d.from_float.is_some() && !d.tab_rollback {
        ws.last_rects.get(&d.lifted.id).copied()
    } else {
        None
    };
    let original = if d.from_frame {
        d.floating_rect
    } else {
        current.unwrap_or(d.source_screen)
    };

    let tokens = ws.resolved_tokens();
    let (min_w, min_h) = min_size_of_views(ws, &d.lifted.views);
    let bar = bar_height(ws, &d.lifted, &tokens);
    let inset_px = f64::from(tokens.gap) / 2.0;

    let (mut w, mut h) = if d.from_float.is_some() && !d.from_frame && !d.tab_rollback {
        (original.w, original.h)
    } else {
        (
            (container.w * (2.0 / 3.0)).min(original.w),
            (container.h * (2.0 / 3.0)).min(original.h),
        )
    };

    w = w.max(min_w + inset_px * 2.0);
    h = h.max(min_h + bar + inset_px * 2.0);

    let grab_y = d
        .grab_y
        .min(18.0 + (d.grab_y - 18.0) * (1.0 - d.compact_amount));
    let x = d.pointer.x - w * d.grab_x;
    let y = d.pointer.y - grab_y;

    let cw = container.w.max(1.0);
    let ch = container.h.max(1.0);
    Rect { x: (x - container.x) / cw, y: (y - container.y) / ch, w: w / cw, h: h / ch }
}

fn end_pending(ws: &mut Workspace, d: DragSession, commit: bool, now_ms: f64) {
    if !commit {
        return;
    }
    let Some(sort) = d.tab_sort.as_ref().filter(|s| s.started) else {
        return;
    };
    let Some(pending_tab) = d.pending_tab.as_deref() else {
        return;
    };

    ws.dragger.suppress_clicks_until_ms = now_ms + CLICK_SUPPRESS_MS;
    let next = reorder_tabs(&ws.doc, &d.lifted.id, sort.order.clone());
    let next = select_view(&next, pending_tab);
    ws.commit(next, false);
}
