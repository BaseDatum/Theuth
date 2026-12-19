//! Core `Workspace` runtime coordinator and `workspace_view` entry point mirroring
//! `@danfessler/trellis` `src/runtime/workspace.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::{BTreeMap, HashMap, HashSet};

use rune::{Cx, El, GesturePhase, Key, KeyEvent, MagnifyEvent, Tx, WheelEvent, el};

use crate::dnd::{DragController, end_drag, tick_drag};
use crate::document::{
    InsertTarget, PanelLocation, all_panels, clamp_float, close_view, detach_view, empty_document,
    float_panel, hide_panel, insert_panel, locate_panel, panel_of_view, raise_float, remove_panel,
    restore_panel, select_view, uid, view_ids,
};
use crate::gestures::{ModifierFlags, is_notched_wheel, matches_chord};
use crate::keymap::{Command, matches_key, merge_keymap};
use crate::layout::{Entry, LayoutMetrics, layout_rects};
use crate::menu::{MenuAlign, MenuRequest, MenuState, menu_keydown, panel_menu_entries, view_menu};
use crate::model::{
    Axis, Edge, FloatingLayer, HiddenPanel, HiddenPanelInfo, LayoutDocument, LayoutNode,
    OpenOptions, PanelNode, Params, Placement, Point, Rect, Region, RestoreTarget, ReusePolicy,
    Size, SplitNode, ViewBadge, ViewInfo, ViewPlacement, ViewRecord, ViewRenderer, ViewScaling,
    ViewState, ViewTypeDefinition, WorkspaceEvent, WorkspaceOptions, WorkspaceSnapshot,
};
use crate::motion::{
    DOCK_HIDE_MS, DOCK_RESTORE_MS, EnteringPanel, LAYOUT_MS, LayoutTween, LeavingPanel, RectSpring,
    dock_ease, lerp_rect,
};
use crate::navigation::{NavigationMode, Navigator};
use crate::panel::{
    compute_collapsed, view_collapsed_groups, view_dividers, view_float_handles, view_panel,
};
use crate::persist::{
    StorageBackend, load_persisted, prepare_document, save_persisted, stable_json,
};
use crate::popout_hooks::PopoutHook;
use crate::resize::{
    BoundaryDrag, FloatResizeDir, FloatResizeSession, apply_float_resize, drag_boundary,
    equalize_split_with_entries, keyboard_resize_step,
};
use crate::spatial::{HierarchyDirection, hierarchy_step};
use crate::style::{MotionPref, ThemeTokens, resolve_tokens};
use crate::tabs::bar_height;
use crate::tree::{find_node, find_stage, panels_of};
use crate::view::ViewController;

pub const DEFAULT_FLOAT_SIZE: Size = Size { width: 560.0, height: 400.0 };
pub const FRAME_ONLY_SIZE: Size = Size { width: 160.0, height: 64.0 };
pub const PANEL_MIN_WIDTH: f64 = 80.0;
pub const FREE_MIN_SIZE: Size = Size { width: 480.0, height: 320.0 };

const PERSIST_DEBOUNCE_MS: f64 = 120.0;
const WHEEL_GESTURE_SETTLE_MS: f64 = 180.0;
const STEP_WHEEL_RESET_MS: f64 = 260.0;
const STEP_WHEEL_COOLDOWN_MS: f64 = 140.0;
const STEP_WHEEL_THRESHOLD: f64 = 12.0;

/// Accessor pair letting `trellis` mutate its embedded [`Workspace`] inside any host app state `S`
/// without `trellis` knowing anything about `S`.
pub struct WorkspaceAccess<S: 'static> {
    pub get: fn(&S) -> &Workspace,
    pub get_mut: fn(&mut S) -> &mut Workspace,
}

impl<S: 'static> Clone for WorkspaceAccess<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: 'static> Copy for WorkspaceAccess<S> {}

/// Standalone Trellis workspace instance. Embed one (or many) in any Rune app state.
pub struct Workspace {
    pub options: WorkspaceOptions,
    pub doc: LayoutDocument,
    pub entries: HashMap<String, Entry>,
    pub views: BTreeMap<String, ViewController>,
    pub badges: HashMap<String, ViewBadge>,
    pub focused_panel: Option<String>,
    pub focused_view: Option<String>,
    pub last_stage_panel: Option<String>,
    pub viewport: Size,
    pub camera: RectSpring,
    pub tween: LayoutTween,
    pub nav: Navigator,
    pub dragger: DragController,
    pub menu: MenuState,
    pub active_divider: Option<BoundaryDrag>,
    pub active_float_resize: Option<FloatResizeSession>,
    pub last_rects: HashMap<String, Rect>,
    pub leaving: HashMap<String, LeavingPanel>,
    pub entering: HashMap<String, EnteringPanel>,
    pub settling: HashSet<String>,
    pub remembered_floats: HashMap<String, Rect>,
    pub collapsed_of: HashMap<String, String>,
    pub collapsed_groups: HashSet<String>,
    pub hidden_splits: HashSet<String>,
    pub tab_scroll_left: HashMap<String, f32>,
    pub held_keys: HashSet<String>,
    pub pending_events: Vec<WorkspaceEvent>,
    pub popout_hook: Option<PopoutHook>,
    pub storage: Option<Box<dyn StorageBackend>>,
    pub last_tick_ms: f64,
    pub settled: bool,
    pub is_dark: bool,
    pub reduced_motion: bool,
    pub forced_colors: bool,
    pub first_panel_start_inset: f32,

    // Private internal runtime state
    pub(crate) root_origin: (f64, f64),
    open_counter: usize,
    persist_dirty_since_ms: Option<f64>,
    wheel_last_ms: f64,
    wheel_stepped_ms: f64,
    wheel_total: f64,
    wheel_dir: i8,
    wheel_gesture_until_ms: Option<f64>,
}

impl Workspace {
    pub fn new(options: WorkspaceOptions, initial: Option<LayoutDocument>) -> Self {
        let nav_mode = options.navigation;
        let doc = prepare_document(
            initial.unwrap_or_else(empty_document),
            &options.types,
            options.on_missing_type,
        );
        let initial_nav = doc.navigation.clone();
        let mut ws = Self {
            options,
            doc,
            entries: HashMap::new(),
            views: BTreeMap::new(),
            badges: HashMap::new(),
            focused_panel: None,
            focused_view: None,
            last_stage_panel: None,
            viewport: Size { width: 0.0, height: 0.0 },
            camera: RectSpring::new(Rect::UNIT),
            tween: LayoutTween::default(),
            nav: Navigator { mode: nav_mode, ..Navigator::default() },
            dragger: DragController::default(),
            menu: MenuState::default(),
            active_divider: None,
            active_float_resize: None,
            last_rects: HashMap::new(),
            leaving: HashMap::new(),
            entering: HashMap::new(),
            settling: HashSet::new(),
            remembered_floats: HashMap::new(),
            collapsed_of: HashMap::new(),
            collapsed_groups: HashSet::new(),
            hidden_splits: HashSet::new(),
            tab_scroll_left: HashMap::new(),
            held_keys: HashSet::new(),
            pending_events: Vec::new(),
            popout_hook: None,
            storage: None,
            last_tick_ms: 0.0,
            settled: true,
            is_dark: false,
            reduced_motion: false,
            forced_colors: false,
            first_panel_start_inset: 0.0,
            root_origin: (0.0, 0.0),
            open_counter: 0,
            persist_dirty_since_ms: None,
            wheel_last_ms: f64::NEG_INFINITY,
            wheel_stepped_ms: f64::NEG_INFINITY,
            wheel_total: 0.0,
            wheel_dir: 0,
            wheel_gesture_until_ms: None,
        };
        ws.sync();
        let reduced = ws.is_reduced_motion();
        ws.nav.restore(&ws.doc, initial_nav.as_ref(), &mut ws.camera, reduced);
        ws.camera.finish();
        ws.ensure_initial_focus();
        ws
    }

    pub fn with_storage(mut self, storage: Box<dyn StorageBackend>) -> Self {
        let loaded = self
            .options
            .persist
            .as_ref()
            .and_then(|cfg| load_persisted(storage.as_ref(), cfg));
        self.storage = Some(storage);
        if let Some(persisted) = loaded {
            let prepared = prepare_document(
                persisted,
                &self.options.types,
                self.options.on_missing_type,
            );
            let saved_nav = prepared.navigation.clone();
            self.doc = prepared;
            self.sync();
            let reduced = self.is_reduced_motion();
            self.nav.restore(&self.doc, saved_nav.as_ref(), &mut self.camera, reduced);
            self.camera.finish();
            self.ensure_initial_focus();
        }
        self
    }

    pub fn resolved_tokens(&self) -> ThemeTokens {
        resolve_tokens(
            self.options.theme,
            self.is_dark,
            self.options.tokens.as_ref(),
            self.forced_colors,
        )
    }

    #[inline]
    pub fn is_reduced_motion(&self) -> bool {
        match self.options.motion {
            MotionPref::Reduced => true,
            MotionPref::Full => false,
            MotionPref::System => self.reduced_motion,
        }
    }

    #[inline]
    pub fn pad(&self) -> f64 {
        f64::from(self.resolved_tokens().gap) * 0.5
    }

    #[inline]
    pub fn inset_rect(r: Rect, d: f64) -> Rect {
        Rect {
            x: r.x + d,
            y: r.y + d,
            w: (r.w - d * 2.0).max(0.0),
            h: (r.h - d * 2.0).max(0.0),
        }
    }

    /// Build `LayoutMetrics` using current viewport, gap, and tabbar height matching `workspace.ts:4812`.
    pub fn layout_metrics(&self) -> (f64, f64, f64, f64) {
        let tokens = self.resolved_tokens();
        let gap = f64::from(tokens.gap);
        let pad = gap * 0.5;
        let tabbar_h = f64::from(tokens.tabbar_height);
        let width = (self.viewport.width - pad * 2.0).max(0.0);
        let height = (self.viewport.height - pad * 2.0).max(0.0);
        (width, height, gap, tabbar_h)
    }

    fn compute_entries_for(&self, root: Option<&LayoutNode>) -> HashMap<String, Entry> {
        let (width, height, gap, tabbar_h) = self.layout_metrics();
        if width > 0.0 && height > 0.0 {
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
            let metrics = LayoutMetrics { width, height, min: &min_fn };
            layout_rects(root, Some(&metrics))
        } else {
            layout_rects(root, None)
        }
    }

    pub fn set_viewport(&mut self, width: f64, height: f64) {
        let w = if width.is_finite() && width >= 0.0 { width } else { 0.0 };
        let h = if height.is_finite() && height >= 0.0 { height } else { 0.0 };
        if (self.viewport.width - w).abs() < 0.5 && (self.viewport.height - h).abs() < 0.5 {
            return;
        }
        self.viewport = Size { width: w, height: h };
        self.tween.stop();
        self.sync();
    }

    pub fn type_of(&self, view_id: &str) -> ViewTypeDefinition {
        let view_type = self
            .doc
            .views
            .get(view_id)
            .map(|r| r.view_type.as_str())
            .unwrap_or("unknown");
        self.options
            .types
            .get(view_type)
            .cloned()
            .unwrap_or_else(|| ViewTypeDefinition::new(view_type))
    }

    pub fn min_size_of(&self, view_id: &str) -> Option<Size> {
        let def = self.type_of(view_id);
        if def.rules.scaling == ViewScaling::Disabled {
            return None;
        }
        def.rules.min_size.or_else(|| {
            if self.options.navigation == NavigationMode::Free {
                Some(FREE_MIN_SIZE)
            } else {
                None
            }
        })
    }

    pub fn usable_at(&self, view_id: &str, scale: f64) -> bool {
        scale >= 0.999 || self.type_of(view_id).rules.scaling != ViewScaling::Inert
    }

    pub fn open(&mut self, view_type: &str, opts: OpenOptions) -> Result<ViewInfo, String> {
        let Some(def) = self.options.types.get(view_type).cloned() else {
            return Err(format!("Trellis: unknown view type \"{view_type}\""));
        };

        let reuse = opts.reuse.clone().unwrap_or_else(|| {
            if def.rules.singleton { ReusePolicy::Type } else { ReusePolicy::None }
        });

        if let Some(existing) = self.find_existing(view_type, &opts, &reuse) {
            self.reveal_view(&existing, opts.focus != Some(false));
            return self
                .view_info(&existing)
                .ok_or_else(|| format!("Trellis: existing view \"{existing}\" not found"));
        }

        if let Some(ref requested_id) = opts.id {
            if self.doc.views.contains_key(requested_id) {
                let existing = requested_id.clone();
                self.reveal_view(&existing, opts.focus != Some(false));
                return self
                    .view_info(&existing)
                    .ok_or_else(|| format!("Trellis: existing view \"{existing}\" not found"));
            }
        }

        let id = opts.id.unwrap_or_else(|| uid("view"));
        let mut with_record = self.doc.clone();
        with_record.views.insert(
            id.clone(),
            ViewRecord {
                view_type: view_type.to_string(),
                params: opts.params,
                title: opts.title,
            },
        );

        let panel = PanelNode {
            id: uid("panel"),
            views: vec![id.clone()],
            selected: id.clone(),
        };
        let placement = opts.placement.unwrap_or_else(|| self.default_placement(view_type));
        let next = self.place_panel(&with_record, panel.clone(), placement);

        let mut from_map = HashMap::new();
        if let Some(from_rect) = opts.from {
            from_map.insert(panel.id.clone(), from_rect);
        }
        self.commit_with_options(next, true, false, if from_map.is_empty() { None } else { Some(from_map) });

        if opts.focus != Some(false) {
            if let Some(target) = panel_of_view(&self.doc, &id) {
                if self.doc.floating.iter().any(|f| f.panel.id == target.id) {
                    let raised = raise_float(&self.doc, &target.id);
                    if raised != self.doc {
                        self.commit_with_options(raised, false, true, None);
                    }
                }
            }
            self.focus_view(&id);
            self.ensure_framed_visible(&id);
        }

        self.view_info(&id).ok_or_else(|| format!("Trellis: failed to open view \"{id}\""))
    }

    pub fn close(&mut self, view_id: &str, force: bool) -> bool {
        if !self.doc.views.contains_key(view_id) {
            return false;
        }
        if !force {
            if let Some(ctrl) = self.views.get(view_id) {
                if !ctrl.can_close() {
                    return false;
                }
            }
        }
        if !self.doc.views.contains_key(view_id) {
            return false;
        }
        let next = close_view(&self.doc, view_id);
        self.commit(next, true);
        true
    }

    pub fn focus(&mut self, id: &str) {
        if self.doc.views.contains_key(id) {
            self.reveal_view(id, true);
            return;
        }
        if let Some(panel) = self.find_panel(id) {
            let sel = panel.selected.clone();
            self.reveal_view(&sel, true);
        }
    }

    pub fn select(&mut self, view_id: &str) {
        self.select_and_focus(view_id);
    }

    pub fn select_and_focus(&mut self, view_id: &str) {
        let prev_panel = panel_of_view(&self.doc, view_id);
        let next = select_view(&self.doc, view_id);
        let changed = next != self.doc;
        if changed {
            self.commit(next, false);
            if let Some(panel) = prev_panel {
                self.pending_events.push(WorkspaceEvent::TabActivated {
                    panel_id: panel.id,
                    view_id: view_id.to_string(),
                });
            }
        }
        self.focus_view(view_id);
    }

    pub fn hide(&mut self, id: &str, toward: Option<Rect>) {
        // Single tab in a multi-tab panel: detach it into a hidden panel with RestoreTarget::Tab.
        let owner = if locate_panel(&self.doc, id).is_none() {
            panel_of_view(&self.doc, id)
        } else {
            None
        };
        if let Some(owner_panel) = owner {
            if owner_panel.views.len() > 1
                && !self.doc.hidden.iter().any(|h| h.panel.id == owner_panel.id)
            {
                let alone = PanelNode {
                    id: uid("panel"),
                    views: vec![id.to_string()],
                    selected: id.to_string(),
                };
                let mut detached = detach_view(&self.doc, id);
                if let Some(from) = self.last_rects.get(&owner_panel.id).copied() {
                    if !self.is_reduced_motion() {
                        let to = Self::toward_rect(toward, from);
                        self.leaving.insert(
                            alone.id.clone(),
                            LeavingPanel {
                                panel: alone.clone(),
                                from,
                                to,
                                start_ms: self.last_tick_ms,
                                duration_ms: DOCK_HIDE_MS,
                            },
                        );
                    }
                }
                detached.hidden.push(HiddenPanel {
                    panel: alone,
                    restore: RestoreTarget::Tab { panel: owner_panel.id },
                });
                self.commit(detached, true);
                return;
            }
        }

        let Some(panel) = self.resolve_panel(id) else {
            return;
        };
        if self.doc.hidden.iter().any(|h| h.panel.id == panel.id) {
            return;
        }
        let from = self.last_rects.get(&panel.id).copied().or_else(|| self.target_rect(&panel.id));
        let next = hide_panel(&self.doc, &panel.id);
        if let Some(from_rect) = from {
            if !self.is_reduced_motion() {
                let to = Self::toward_rect(toward, from_rect);
                self.leaving.insert(
                    panel.id.clone(),
                    LeavingPanel {
                        panel: panel.clone(),
                        from: from_rect,
                        to,
                        start_ms: self.last_tick_ms,
                        duration_ms: DOCK_HIDE_MS,
                    },
                );
            }
        }
        self.commit(next, true);
    }

    pub fn restore(&mut self, panel_id: &str, from: Option<Rect>) {
        let Some(hidden) = self.doc.hidden.iter().find(|h| h.panel.id == panel_id).cloned() else {
            return;
        };
        self.leaving.remove(panel_id);
        let fallback_layer = self.options.floating.unwrap_or(FloatingLayer::Overlay);
        let next = restore_panel(&self.doc, panel_id, fallback_layer);
        self.last_rects.remove(panel_id);
        if let Some(from_rect) = from {
            if !self.is_reduced_motion() {
                self.entering.insert(
                    panel_id.to_string(),
                    EnteringPanel { from: from_rect, start_ms: self.last_tick_ms },
                );
            }
        }
        self.commit(next, true);
        self.focus_view(&hidden.panel.selected);
    }

    pub fn float(&mut self, id: &str, rect: Option<Rect>) {
        let Some(layer) = self.options.floating else {
            return;
        };
        let loc = locate_panel(&self.doc, id);
        let mut d = self.doc.clone();
        let panel = if let Some(ref found) = loc {
            found.panel().clone()
        } else {
            let Some(owner) = panel_of_view(&self.doc, id) else {
                return;
            };
            if owner.views.len() > 1 {
                d = detach_view(&self.doc, id);
                PanelNode {
                    id: uid("panel"),
                    views: vec![id.to_string()],
                    selected: id.to_string(),
                }
            } else {
                owner
            }
        };

        if !self.allowed(&panel.views, Region::Floating) {
            return;
        }
        if matches!(locate_panel(&d, &panel.id), Some(PanelLocation::Floating(_))) && rect.is_none()
        {
            return;
        }

        let current = self
            .last_rects
            .get(&panel.id)
            .copied()
            .or_else(|| loc.as_ref().and_then(|l| self.last_rects.get(&l.panel().id).copied()));

        let target = match rect {
            Some(r) => r,
            None => {
                let base = match current {
                    Some(r) => r,
                    None => {
                        let cascade = self.cascade_rect(layer);
                        self.float_screen(cascade, layer)
                    }
                };
                let w = base.w.min(DEFAULT_FLOAT_SIZE.width);
                let h = base.h.min(DEFAULT_FLOAT_SIZE.height);
                self.screen_to_float(
                    Rect {
                        x: base.x + (base.w - w) * 0.5 + 24.0,
                        y: base.y + (base.h - h) * 0.5 + 24.0,
                        w,
                        h,
                    },
                    layer,
                )
            }
        };

        let mut from = HashMap::new();
        if let Some(cur) = current {
            from.insert(panel.id.clone(), cur);
        }
        if locate_panel(&d, &panel.id).is_some() {
            d = remove_panel(&d, &panel.id);
        }
        let next = float_panel(&d, panel.clone(), target, layer);
        self.commit_with_options(next, true, false, if from.is_empty() { None } else { Some(from) });
        self.focus_view(&panel.selected);
    }

    pub fn dock(&mut self, id: &str, target: Placement) {
        let Some(mut panel) = self.resolve_panel(id) else {
            return;
        };
        let d = if locate_panel(&self.doc, id).is_none() && panel.views.len() > 1 {
            let next_doc = detach_view(&self.doc, id);
            panel = PanelNode {
                id: uid("panel"),
                views: vec![id.to_string()],
                selected: id.to_string(),
            };
            next_doc
        } else {
            remove_panel(&self.doc, &panel.id)
        };

        let mut from = HashMap::new();
        if let Some(cur) = self.last_rects.get(&panel.id).copied() {
            from.insert(panel.id.clone(), cur);
        }
        let from_opt = if from.is_empty() { None } else { Some(from) };

        let resolved_target = match target {
            Placement::Stage => {
                let into = find_stage(d.root.as_ref())
                    .map(|s| s.id.clone())
                    .or_else(|| d.root.as_ref().map(|r| r.id().to_string()))
                    .unwrap_or_default();
                Some(InsertTarget::Into { into, index: None })
            }
            Placement::Into { into, index } => Some(InsertTarget::Into { into, index }),
            Placement::Beside { beside, edge, share } => {
                Some(InsertTarget::Beside { beside, edge, share })
            }
            other => {
                let placed = self.place_panel(&d, panel, other);
                self.commit_with_options(placed, true, false, from_opt);
                return;
            }
        };

        if let Some(t) = resolved_target {
            if let InsertTarget::Into { ref into, .. } = t {
                if find_node(d.root.as_ref(), into).is_none() && locate_panel(&d, into).is_none() {
                    let placed = self.place_panel(&d, panel, Placement::Side);
                    self.commit_with_options(placed, true, false, from_opt);
                    return;
                }
            }
            let next = if d.root.is_some() {
                insert_panel(&d, panel, t)
            } else {
                let mut next_doc = d;
                next_doc.root = Some(LayoutNode::Panel(panel));
                next_doc
            };
            self.commit_with_options(next, true, false, from_opt);
        }
    }

    pub fn toggle_dock(&mut self, id: &str) {
        let Some(panel) = self.resolve_panel(id) else {
            return;
        };
        if self.doc.hidden.iter().any(|h| h.panel.id == panel.id) {
            return;
        }
        let stage = find_stage(self.doc.root.as_ref()).cloned();
        let existing_float = self.doc.floating.iter().find(|f| f.panel.id == panel.id).cloned();

        let mut from = HashMap::new();
        if let Some(cur) = self.last_rects.get(&panel.id).copied() {
            from.insert(panel.id.clone(), cur);
        }
        let from_opt = if from.is_empty() { None } else { Some(from) };
        let without = remove_panel(&self.doc, &panel.id);

        if let Some(float_panel_rec) = existing_float {
            if !self.allowed(&panel.views, Region::Side) {
                return;
            }
            self.settling.insert(panel.id.clone());
            self.remembered_floats.insert(panel.id.clone(), float_panel_rec.rect);
            let s = self.stage_screen();
            let next = match (&stage, without.root.as_ref()) {
                (Some(st), Some(_)) if find_node(without.root.as_ref(), &st.id).is_some() => {
                    let edge = match s {
                        Some(sr) if sr.w < sr.h => Edge::Bottom,
                        _ => Edge::Right,
                    };
                    insert_panel(
                        &without,
                        panel.clone(),
                        InsertTarget::Beside { beside: st.id.clone(), edge, share: None },
                    )
                }
                _ => self.place_panel(&without, panel.clone(), Placement::Side),
            };
            self.commit_with_options(next, true, false, from_opt);
            let include_ids = match &stage {
                Some(st) => vec![st.id.clone(), panel.id.clone()],
                None => vec![panel.id.clone()],
            };
            let reduced = self.is_reduced_motion();
            self.nav.include(&self.doc, &include_ids, &mut self.camera, reduced);
        } else {
            let Some(layer) = self.options.floating else {
                return;
            };
            if !self.allowed(&panel.views, Region::Floating) {
                return;
            }
            self.settling.insert(panel.id.clone());
            let rect = self
                .remembered_floats
                .get(&panel.id)
                .copied()
                .unwrap_or_else(|| self.cascade_rect(layer));
            let next = float_panel(&without, panel.clone(), rect, layer);
            self.commit_with_options(next, true, false, from_opt);
            if let Some(st) = &stage {
                let reduced = self.is_reduced_motion();
                self.nav.include(&self.doc, &[st.id.clone()], &mut self.camera, reduced);
            }
        }
        self.focus_view(&panel.selected);
    }

    pub fn set_title(&mut self, view_id: &str, title: String) {
        let Some(record) = self.doc.views.get_mut(view_id) else {
            return;
        };
        if record.title.as_deref() == Some(title.as_str()) {
            return;
        }
        record.title = Some(title);
        let resolved = self.title_of(view_id);
        if let Some(ctrl) = self.views.get_mut(view_id) {
            let mut next_state = ctrl.state.clone();
            next_state.title = resolved;
            ctrl.update(next_state);
        }
        self.emit_change();
    }

    pub fn set_params(&mut self, view_id: &str, patch: Params) {
        let Some(record) = self.doc.views.get_mut(view_id) else {
            return;
        };
        let merged = match record.params.take() {
            Some(mut existing) => {
                for (k, v) in patch {
                    existing.insert(k, v);
                }
                existing
            }
            None => patch,
        };
        record.params = Some(merged.clone());
        let resolved_title = self.title_of(view_id);
        if let Some(ctrl) = self.views.get_mut(view_id) {
            let mut next_state = ctrl.state.clone();
            next_state.params = merged;
            next_state.title = resolved_title;
            ctrl.update(next_state);
        }
        self.emit_change();
    }

    pub fn set_badge(&mut self, view_id: &str, badge: Option<ViewBadge>) {
        if let Some(ref b) = badge {
            self.badges.insert(view_id.to_string(), b.clone());
        } else {
            self.badges.remove(view_id);
        }
        if let Some(ctrl) = self.views.get_mut(view_id) {
            ctrl.set_badge(badge);
        }
    }

    pub fn run_command(&mut self, command: Command) {
        let panel_id = self.focused_panel.clone();
        let panel = panel_id.as_deref().and_then(|id| self.find_panel(id));
        let reduced = self.is_reduced_motion();

        match command {
            Command::FrameToggle => {
                if let Some(pid) = panel_id {
                    self.toggle_frame(&pid);
                }
            }
            Command::NavigationBack => {
                let prev = self.nav.framed.clone();
                self.nav.back(&self.doc, &mut self.camera, reduced);
                if self.nav.framed != prev {
                    self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
                    self.emit_change();
                }
            }
            Command::NavigationForward => {
                let prev = self.nav.framed.clone();
                self.nav.forward(&self.doc, &mut self.camera, reduced);
                if self.nav.framed != prev {
                    self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
                    self.emit_change();
                }
            }
            Command::NavigationOverview => {
                let prev = self.nav.framed.clone();
                self.nav.toggle_overview(&self.doc, &mut self.camera, reduced);
                if self.nav.framed != prev {
                    self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
                    self.emit_change();
                }
            }
            Command::NavigationStepOut => {
                let prev = self.nav.framed.clone();
                self.nav.step_out(&self.doc, &mut self.camera, reduced);
                if self.nav.framed != prev {
                    self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
                    self.emit_change();
                }
            }
            Command::PanelNext | Command::PanelPrevious => {
                let mut order = panels_of(self.doc.root.as_ref());
                order.extend(self.doc.floating.iter().map(|f| f.panel.clone()));
                if order.is_empty() {
                    return;
                }
                let cur = panel_id
                    .as_deref()
                    .and_then(|pid| order.iter().position(|p| p.id == pid))
                    .unwrap_or(0);
                let len = order.len();
                let next_idx = if command == Command::PanelNext {
                    (cur + 1) % len
                } else {
                    (cur + len - 1) % len
                };
                let next_view = order[next_idx].selected.clone();
                self.focus_view(&next_view);
                self.ensure_framed_visible(&next_view);
            }
            Command::TabNext | Command::TabPrevious => {
                let Some(p) = panel else {
                    return;
                };
                if p.views.len() < 2 {
                    return;
                }
                let cur = p.views.iter().position(|v| v == &p.selected).unwrap_or(0);
                let len = p.views.len();
                let next_idx = if command == Command::TabNext {
                    (cur + 1) % len
                } else {
                    (cur + len - 1) % len
                };
                let next_view = p.views[next_idx].clone();
                self.select_and_focus(&next_view);
            }
            Command::ViewClose => {
                let Some(view_id) = self.focused_view.clone() else {
                    return;
                };
                if self.type_of(&view_id).rules.closable {
                    self.close(&view_id, false);
                }
            }
            Command::PanelFloat => {
                if let Some(pid) = panel_id {
                    self.toggle_dock(&pid);
                }
            }
            Command::PanelHide => {
                if let Some(pid) = panel_id {
                    self.hide(&pid, None);
                }
            }
        }
    }

    pub fn handle_key(&mut self, event: &KeyEvent, in_text_input: bool) -> bool {
        if self.menu.open_request.is_some() && menu_keydown(self, event) {
            return true;
        }
        if event.key == Key::Escape {
            if self.nav.marquee.is_some() {
                let reduced = self.is_reduced_motion();
                self.nav.finish_free_drag(
                    &self.doc,
                    false,
                    self.last_tick_ms,
                    &mut self.camera,
                    reduced,
                );
                return true;
            }
            if self.dragger.active() {
                let now = self.last_tick_ms;
                end_drag(self, false, now);
                return true;
            }
        }
        if self.dragger.active() {
            return false;
        }

        let is_mac = cfg!(target_os = "macos");
        let merged = merge_keymap(&self.options.keymap);
        let has_modifier = event.mods.ctrl || event.mods.cmd || event.mods.logo || event.mods.alt;

        for (command, combo_opt) in merged {
            let Some(combo) = combo_opt else {
                continue;
            };
            if in_text_input && !has_modifier {
                continue;
            }
            if command == Command::NavigationStepOut
                && (self.nav.framed.is_none() || in_text_input)
            {
                continue;
            }
            if matches_key(event, &combo, is_mac) {
                self.run_command(command);
                return true;
            }
        }
        false
    }

    pub fn get_document(&self) -> LayoutDocument {
        let mut out = self.doc.clone();
        let nav_state = self.nav.serialize();
        out.navigation =
            if nav_state.frame.is_some() || nav_state.framings.is_some() {
                Some(nav_state)
            } else {
                None
            };
        out
    }

    pub fn set_document(&mut self, next: LayoutDocument, animate: bool) {
        let prepared =
            prepare_document(next, &self.options.types, self.options.on_missing_type);
        let saved_nav = prepared.navigation.clone();
        self.commit(prepared, animate);
        let reduced = self.is_reduced_motion();
        self.nav.restore(&self.doc, saved_nav.as_ref(), &mut self.camera, reduced);
        if !animate {
            self.camera.finish();
        }
    }

    pub fn reset(&mut self, default_doc: LayoutDocument) {
        if let (Some(storage), Some(cfg)) = (self.storage.as_mut(), self.options.persist.as_ref()) {
            storage.remove_item(&cfg.key);
        }
        self.persist_dirty_since_ms = None;
        self.set_document(default_doc, true);
    }

    pub fn views(&self, filter_type: Option<&str>) -> Vec<ViewInfo> {
        view_ids(&self.doc)
            .into_iter()
            .filter_map(|id| {
                let info = self.view_info(&id)?;
                if let Some(ft) = filter_type {
                    if info.view_type != ft {
                        return None;
                    }
                }
                Some(info)
            })
            .collect()
    }

    pub fn view_info(&self, view_id: &str) -> Option<ViewInfo> {
        let record = self.doc.views.get(view_id)?;
        let panel = panel_of_view(&self.doc, view_id).or_else(|| {
            self.dragger
                .lifted_panel()
                .filter(|p| p.views.iter().any(|v| v == view_id))
                .cloned()
        });
        let selected = panel.as_ref().is_some_and(|p| p.selected == view_id);
        let panel_id = panel.map(|p| p.id).unwrap_or_default();
        Some(ViewInfo {
            id: view_id.to_string(),
            view_type: record.view_type.clone(),
            params: record.params.clone().unwrap_or_default(),
            title: self.title_of(view_id),
            panel_id,
            placement: self.placement_of(view_id),
            selected,
        })
    }

    pub fn snapshot(&self) -> WorkspaceSnapshot {
        let hidden = self
            .doc
            .hidden
            .iter()
            .map(|h| HiddenPanelInfo {
                panel_id: h.panel.id.clone(),
                views: h
                    .panel
                    .views
                    .iter()
                    .filter_map(|v| self.view_info(v))
                    .collect(),
            })
            .collect();
        WorkspaceSnapshot {
            document: self.get_document(),
            focused_panel: self.focused_panel.clone(),
            focused_view: self.focused_view.clone(),
            views: self.views(None),
            hidden,
            framed: self.nav.framed.clone(),
            can_go_back: self.nav.can_go_back(),
            can_go_forward: self.nav.can_go_forward(),
            framings: self.nav.framings.clone(),
            dragging: self.dragger.active(),
        }
    }

    pub fn region_of(&self, panel_id: &str) -> Region {
        if self.doc.floating.iter().any(|f| f.panel.id == panel_id) {
            return Region::Floating;
        }
        if let Some(stage) = find_stage(self.doc.root.as_ref()) {
            let stage_node = LayoutNode::Stage(stage.clone());
            if find_node(Some(&stage_node), panel_id).is_some() {
                return Region::Stage;
            }
        }
        Region::Side
    }

    pub fn placement_of(&self, view_id: &str) -> ViewPlacement {
        let panel = panel_of_view(&self.doc, view_id).or_else(|| {
            self.dragger
                .lifted_panel()
                .filter(|p| p.views.iter().any(|v| v == view_id))
                .cloned()
        });
        let Some(panel) = panel else {
            return ViewPlacement::Docked;
        };
        if self.doc.hidden.iter().any(|h| h.panel.id == panel.id) {
            return ViewPlacement::Hidden;
        }
        match self.region_of(&panel.id) {
            Region::Floating => ViewPlacement::Floating,
            Region::Stage => ViewPlacement::Stage,
            Region::Side => ViewPlacement::Docked,
        }
    }

    pub fn title_of(&self, view_id: &str) -> String {
        let Some(record) = self.doc.views.get(view_id) else {
            return String::new();
        };
        if let Some(ref title) = record.title {
            if !title.is_empty() {
                return title.clone();
            }
        }
        if let Some(def) = self.options.types.get(&record.view_type) {
            if let Some(ref title) = def.title {
                if !title.is_empty() {
                    return title.clone();
                }
            }
        }
        record.view_type.clone()
    }

    pub fn allowed(&self, view_ids_list: &[String], region: Region) -> bool {
        view_ids_list.iter().all(|id| {
            let allow = self.type_of(id).rules.allow;
            match region {
                Region::Stage => allow.stage,
                Region::Side => allow.side,
                Region::Floating => allow.floating && self.options.floating.is_some(),
            }
        })
    }

    pub fn to_screen(&self, world: Rect) -> Rect {
        self.to_screen_with_camera(world, self.camera.value, self.viewport)
    }

    pub fn to_screen_with_camera(&self, world: Rect, cam: Rect, viewport: Size) -> Rect {
        let p = self.pad();
        let w = (viewport.width - p * 2.0).max(0.0);
        let h = (viewport.height - p * 2.0).max(0.0);
        let cw = if cam.w.abs() > 1e-9 { cam.w } else { 1.0 };
        let ch = if cam.h.abs() > 1e-9 { cam.h } else { 1.0 };
        Rect {
            x: p + (world.x - cam.x) / cw * w,
            y: p + (world.y - cam.y) / ch * h,
            w: world.w / cw * w,
            h: world.h / ch * h,
        }
    }

    pub fn from_screen(&self, screen: Point) -> Point {
        let c = self.camera.value;
        let q = self.pad();
        let w = (self.viewport.width - q * 2.0).max(1e-6);
        let h = (self.viewport.height - q * 2.0).max(1e-6);
        Point {
            x: c.x + (screen.x - q) / w * c.w,
            y: c.y + (screen.y - q) / h * c.h,
        }
    }

    pub fn panel_screen(&self, world: Rect) -> Rect {
        Self::inset_rect(self.to_screen(world), self.pad())
    }

    pub fn from_screen_rect(&self, screen: Rect) -> Rect {
        let p = self.pad();
        let a = self.from_screen(Point { x: screen.x - p, y: screen.y - p });
        let b =
            self.from_screen(Point { x: screen.x + screen.w + p, y: screen.y + screen.h + p });
        Rect { x: a.x, y: a.y, w: b.x - a.x, h: b.y - a.y }
    }

    pub fn stage_world(&self) -> Rect {
        find_stage(self.doc.root.as_ref())
            .and_then(|st| self.entries.get(&st.id))
            .map(|e| e.rect)
            .unwrap_or(Rect::UNIT)
    }

    pub fn stage_screen(&self) -> Option<Rect> {
        let stage = find_stage(self.doc.root.as_ref())?;
        let entry = self.entries.get(&stage.id)?;
        Some(self.panel_screen(entry.rect))
    }

    pub fn float_container(&self, layer: FloatingLayer) -> Rect {
        self.float_container_for(layer, self.viewport)
    }

    pub fn float_container_for(&self, layer: FloatingLayer, viewport: Size) -> Rect {
        match layer {
            FloatingLayer::Overlay => Rect { x: 0.0, y: 0.0, w: viewport.width, h: viewport.height },
            FloatingLayer::Stage => {
                self.to_screen_with_camera(self.stage_world(), self.camera.value, viewport)
            }
        }
    }

    pub fn float_screen(&self, rect: Rect, layer: FloatingLayer) -> Rect {
        let c = self.float_container(layer);
        Rect {
            x: c.x + rect.x * c.w,
            y: c.y + rect.y * c.h,
            w: rect.w * c.w,
            h: rect.h * c.h,
        }
    }

    pub fn screen_to_float(&self, screen: Rect, layer: FloatingLayer) -> Rect {
        let c = self.float_container(layer);
        let cw = if c.w.abs() > 1e-6 { c.w } else { 1.0 };
        let ch = if c.h.abs() > 1e-6 { c.h } else { 1.0 };
        Rect {
            x: (screen.x - c.x) / cw,
            y: (screen.y - c.y) / ch,
            w: screen.w / cw,
            h: screen.h / ch,
        }
    }

    pub fn target_rect(&self, panel_id: &str) -> Option<Rect> {
        if let Some(session) = self.dragger.session.as_ref().filter(|s| s.active) {
            if session.lifted.id == panel_id {
                return Some(session.floating_rect);
            }
            if let Some(&preview) = session.layout_targets.get(panel_id) {
                if !self.doc.floating.iter().any(|f| f.panel.id == panel_id) {
                    return Some(self.panel_screen(preview));
                }
            }
        }
        if let Some(f) = self.doc.floating.iter().find(|f| f.panel.id == panel_id) {
            return Some(self.float_screen(f.rect, f.layer));
        }
        self.entries.get(panel_id).map(|e| self.panel_screen(e.rect))
    }

    pub fn rest_rect(&self, panel_id: &str) -> Option<Rect> {
        let target_cam = self.camera.target;
        if let Some(f) = self.doc.floating.iter().find(|f| f.panel.id == panel_id) {
            let c = match f.layer {
                FloatingLayer::Overlay => {
                    Rect { x: 0.0, y: 0.0, w: self.viewport.width, h: self.viewport.height }
                }
                FloatingLayer::Stage => {
                    self.to_screen_with_camera(self.stage_world(), target_cam, self.viewport)
                }
            };
            return Some(Rect {
                x: c.x + f.rect.x * c.w,
                y: c.y + f.rect.y * c.h,
                w: f.rect.w * c.w,
                h: f.rect.h * c.h,
            });
        }
        self.entries.get(panel_id).map(|e| {
            Self::inset_rect(
                self.to_screen_with_camera(e.rect, target_cam, self.viewport),
                self.pad(),
            )
        })
    }

    /// Top-leftmost visible docked panel ID, used for macOS traffic-light `CornerTabs` inset.
    pub fn first_panel_id(&self) -> Option<String> {
        let docked = panels_of(self.doc.root.as_ref());
        if docked.is_empty() {
            return None;
        }
        let mut best: Option<(f64, f64, f64, String)> = None;
        for panel in &docked {
            if self.collapsed_of.contains_key(&panel.id) {
                continue;
            }
            let Some(rect) = self.target_rect(&panel.id) else {
                continue;
            };
            if self.viewport.width > 0.0 && self.viewport.height > 0.0 {
                let on_screen = rect.x < self.viewport.width - 1.0
                    && rect.y < self.viewport.height - 1.0
                    && rect.x + rect.w > 1.0
                    && rect.y + rect.h > 1.0;
                if !on_screen {
                    continue;
                }
            }
            let x = rect.x.max(0.0);
            let y = rect.y.max(0.0);
            let score = x + y;
            let replace = match &best {
                None => true,
                Some((bs, bx, by, _)) => {
                    score < *bs - 0.5
                        || ((score - *bs).abs() <= 0.5
                            && (y < *by - 0.5 || ((y - *by).abs() <= 0.5 && x < *bx)))
                }
            };
            if replace {
                best = Some((score, x, y, panel.id.clone()));
            }
        }
        best.map(|(_, _, _, id)| id).or_else(|| docked.first().map(|p| p.id.clone()))
    }

    pub fn drain_events(&mut self) -> Vec<WorkspaceEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// Advance springs, layout tween, hide/restore transitions, and drag compacting.
    /// Returns `true` while motion is active and another animation frame is required.
    pub fn tick(&mut self, now_ms: f64) -> bool {
        let dt_secs = if self.last_tick_ms > 0.0 && now_ms > self.last_tick_ms {
            (now_ms - self.last_tick_ms) / 1000.0
        } else {
            1.0 / 60.0
        };
        self.last_tick_ms = now_ms;

        if self.camera.moving() {
            let prev_cam = self.camera.value;
            self.camera.step(dt_secs);
            if self.camera.value != prev_cam {
                self.pending_events.push(WorkspaceEvent::Camera(self.camera.value));
            }
        }

        if self.tween.active() {
            self.tween.step(now_ms, LAYOUT_MS);
        }

        let drag_changed = tick_drag(self, now_ms);

        self.leaving.retain(|_, l| now_ms - l.start_ms < l.duration_ms);
        self.entering.retain(|_, e| now_ms - e.start_ms < DOCK_RESTORE_MS);

        if let Some(until) = self.wheel_gesture_until_ms {
            if now_ms >= until {
                self.wheel_gesture_until_ms = None;
                let reduced = self.is_reduced_motion();
                self.nav.finish_gesture(&self.doc, &mut self.camera, reduced);
            }
        }

        if let Some(since) = self.persist_dirty_since_ms {
            if now_ms - since >= PERSIST_DEBOUNCE_MS {
                self.persist_dirty_since_ms = None;
                self.flush_persist();
            }
        }

        self.update_last_rects(now_ms);
        compute_collapsed(self);

        let moving =
            self.is_moving() || drag_changed || self.wheel_gesture_until_ms.is_some();
        if !moving && !self.settled {
            self.settling.clear();
            self.settled = true;
            self.sync_view_states(true);
        } else if moving {
            self.settled = false;
            self.sync_view_states(false);
        }

        moving || self.persist_dirty_since_ms.is_some()
    }

    pub fn sync(&mut self) {
        self.entries = self.compute_entries_for(self.doc.root.as_ref());

        let (width, height, gap, tabbar_h) = self.layout_metrics();
        let reduced = self.is_reduced_motion();
        if width > 0.0 && height > 0.0 {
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
            let metrics = LayoutMetrics { width, height, min: &min_fn };
            self.nav.sync(&self.doc, Some(&metrics), &mut self.camera, reduced);
        } else {
            self.nav.sync(&self.doc, None, &mut self.camera, reduced);
        }

        // Reconcile per-view controllers with `self.doc.views`.
        let live_ids: HashSet<String> = self.doc.views.keys().cloned().collect();
        self.views.retain(|id, _| live_ids.contains(id));
        self.badges.retain(|id, _| live_ids.contains(id));
        for (id, rec) in &self.doc.views {
            if !self.views.contains_key(id) {
                let initial = self.initial_view_state(id);
                self.views.insert(
                    id.clone(),
                    ViewController::new(id.clone(), rec.view_type.clone(), initial),
                );
            }
        }

        self.update_last_rects(self.last_tick_ms);
        compute_collapsed(self);
        self.sync_view_states(!self.is_moving());
    }

    pub fn commit(&mut self, next: LayoutDocument, animate: bool) {
        self.commit_with_options(next, animate, false, None);
    }

    pub fn find_panel(&self, panel_id: &str) -> Option<PanelNode> {
        locate_panel(&self.doc, panel_id).map(|loc| loc.panel().clone())
    }

    pub fn toggle_frame(&mut self, panel_id: &str) -> bool {
        let prev = self.nav.framed.clone();
        let reduced = self.is_reduced_motion();
        let ok = self.nav.toggle(&self.doc, panel_id, &mut self.camera, reduced);
        if ok && self.nav.framed != prev {
            self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
            self.emit_change();
        }
        ok
    }

    pub fn is_moving(&self) -> bool {
        self.camera.moving()
            || self.tween.active()
            || self.dragger.active()
            || self.nav.gesture_active
            || !self.leaving.is_empty()
            || !self.entering.is_empty()
    }

    // -----------------------------------------------------------------------
    // Divider & floating-panel interactive resize controllers (for panel.rs)
    // -----------------------------------------------------------------------

    pub fn begin_divider_drag(
        &mut self,
        split_id: &str,
        index: usize,
        pointer_local: Point,
    ) -> bool {
        let Some(root) = self.doc.root.as_ref() else {
            return false;
        };
        let (width, height, gap, tabbar_h) = self.layout_metrics();
        if width <= 0.0 || height <= 0.0 {
            return false;
        }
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
        let metrics = LayoutMetrics { width, height, min: &min_fn };
        let Some(mut drag) = drag_boundary(root, &metrics, split_id, index) else {
            return false;
        };
        let world_pt = self.from_screen(pointer_local);
        drag.grab_world = match drag.axis {
            Axis::X => world_pt.x,
            Axis::Y => world_pt.y,
        };
        self.active_divider = Some(drag);
        self.nav.gesture_active = true;
        true
    }

    pub fn move_divider_drag(&mut self, pointer_local: Point) {
        let Some(drag) = self.active_divider.clone() else {
            return;
        };
        let Some(current_root) = self.doc.root.clone() else {
            return;
        };
        let (width, height, gap, tabbar_h) = self.layout_metrics();
        if width <= 0.0 || height <= 0.0 {
            return;
        }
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
        let metrics = LayoutMetrics { width, height, min: &min_fn };
        let world_pt = self.from_screen(pointer_local);
        let along = match drag.axis {
            Axis::X => world_pt.x,
            Axis::Y => world_pt.y,
        };
        let target = drag.start + (along - drag.grab_world);
        let base_root = if self.options.keep_pushed { &current_root } else { &drag.origin_root };
        let next_root = drag.solve_to(base_root, &metrics, target);
        self.doc.root = Some(next_root);
        self.entries = self.compute_entries_for(self.doc.root.as_ref());
        self.update_last_rects(self.last_tick_ms);
    }

    pub fn end_divider_drag(&mut self) {
        let Some(drag) = self.active_divider.take() else {
            return;
        };
        self.nav.gesture_active = false;
        let next = self.doc.clone();
        self.doc.root = Some(drag.origin_root);
        self.commit(next, false);
    }

    pub fn equalize_divider(&mut self, split_id: &str, index: usize) {
        let Some(root) = self.doc.root.as_ref() else {
            return;
        };
        let Some(next_root) = equalize_split_with_entries(root, &self.entries, split_id, index)
        else {
            return;
        };
        let mut next = self.doc.clone();
        next.root = Some(next_root);
        self.commit(next, true);
    }

    pub fn divider_keydown(
        &mut self,
        split_id: &str,
        index: usize,
        event: &KeyEvent,
    ) -> bool {
        let Some(root) = self.doc.root.clone() else {
            return false;
        };
        let Some(LayoutNode::Split(split)) = self.entries.get(split_id).map(|e| &e.node) else {
            return false;
        };
        let increase = match (split.axis, &event.key) {
            (Axis::X, Key::Right) | (Axis::Y, Key::Down) => Some(true),
            (Axis::X, Key::Left) | (Axis::Y, Key::Up) => Some(false),
            _ => None,
        };
        let Some(increase) = increase else {
            return false;
        };
        let (width, height, gap, tabbar_h) = self.layout_metrics();
        if width <= 0.0 || height <= 0.0 {
            return false;
        }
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
        let metrics = LayoutMetrics { width, height, min: &min_fn };
        if let Some(next_root) =
            keyboard_resize_step(&root, &metrics, split_id, index, increase, event.mods.shift)
        {
            let mut next = self.doc.clone();
            next.root = Some(next_root);
            self.commit(next, false);
        }
        true
    }

    pub fn begin_float_resize(
        &mut self,
        panel_id: &str,
        dir: FloatResizeDir,
        pointer_local: Point,
    ) -> bool {
        let Some(float_rec) = self.doc.floating.iter().find(|f| f.panel.id == panel_id).cloned()
        else {
            return false;
        };
        let raised = raise_float(&self.doc, panel_id);
        if raised != self.doc {
            self.commit_with_options(raised, false, true, None);
        }
        let start_rect = self.float_screen(float_rec.rect, float_rec.layer);
        self.active_float_resize = Some(FloatResizeSession {
            panel_id: panel_id.to_string(),
            dir,
            start_rect_screen: start_rect,
            start_pointer: pointer_local,
        });
        self.nav.gesture_active = true;
        true
    }

    pub fn move_float_resize(&mut self, pointer_local: Point) {
        let Some(session) = self.active_float_resize.clone() else {
            return;
        };
        let Some(idx) = self.doc.floating.iter().position(|f| f.panel.id == session.panel_id)
        else {
            return;
        };
        let layer = self.doc.floating[idx].layer;
        let tokens = self.resolved_tokens();
        let tab_h = bar_height(self, &self.doc.floating[idx].panel, &tokens);
        let screen_rect = apply_float_resize(&session, pointer_local, tab_h);
        let world_rect = clamp_float(self.screen_to_float(screen_rect, layer));
        self.doc.floating[idx].rect = world_rect;
        self.last_rects.insert(session.panel_id, self.float_screen(world_rect, layer));
    }

    pub fn end_float_resize(&mut self) {
        if self.active_float_resize.take().is_none() {
            return;
        }
        self.nav.gesture_active = false;
        self.emit_change();
    }

    pub fn open_panel_menu(&mut self, panel_id: &str, x: f64, y: f64, align: MenuAlign) {
        let Some(panel) = self.find_panel(panel_id) else {
            return;
        };
        let entries = panel_menu_entries(self, &panel);
        if entries.is_empty() {
            return;
        }
        let req = MenuRequest {
            entries,
            x,
            y,
            align,
            panel_id: panel_id.to_string(),
        };
        self.menu = MenuState {
            open_request: Some(req.clone()),
            focused_index: None,
            open_submenu_index: None,
            submenu_focused_index: None,
        };
        self.pending_events.push(WorkspaceEvent::MenuRequested(req));
    }

    pub fn close_menu(&mut self) {
        self.menu = MenuState::default();
    }

    pub fn focus_view(&mut self, view_id: &str) {
        if !self.doc.views.contains_key(view_id) {
            return;
        }
        self.set_focus(Some(view_id.to_string()), true);
        self.raise_if_floating(view_id);
        if let Some(panel) = panel_of_view(&self.doc, view_id) {
            if self.collapsed_of.contains_key(&panel.id) && !self.dragger.active() {
                let reduced = self.is_reduced_motion();
                let changed =
                    self.nav.focus(&self.doc, Some(&panel.id), true, &mut self.camera, reduced);
                if changed {
                    self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
                }
            }
        }
    }

    pub fn raise_if_floating(&mut self, view_id: &str) {
        if self.dragger.active() {
            return;
        }
        let Some(panel) = panel_of_view(&self.doc, view_id) else {
            return;
        };
        let raised = raise_float(&self.doc, &panel.id);
        if raised != self.doc {
            self.commit_with_options(raised, false, true, None);
        }
    }

    // -----------------------------------------------------------------------
    // Free-navigation wheel & magnify input handlers
    // -----------------------------------------------------------------------

    pub fn handle_wheel(&mut self, ev: WheelEvent) -> bool {
        if self.options.navigation != NavigationMode::Free {
            return false;
        }
        if self.menu.open_request.is_some()
            || self.dragger.active()
            || self.active_divider.is_some()
            || self.active_float_resize.is_some()
            || self.nav.marquee.is_some()
        {
            return false;
        }
        let is_mac = cfg!(target_os = "macos");
        let mods = ModifierFlags {
            ctrl: ev.mods.ctrl,
            meta: ev.mods.logo || (is_mac && ev.mods.cmd),
            alt: ev.mods.alt,
            shift: ev.mods.shift,
        };
        let local = Point { x: f64::from(ev.x), y: f64::from(ev.y) };
        let dx = f64::from(-ev.dx);
        let dy = f64::from(-ev.dy);

        if matches_chord(mods, &self.options.gesture_keys.step, &self.held_keys, is_mac) {
            return self.handle_step_wheel(dx, dy, local);
        }
        if ev.mods.ctrl {
            if ev.notch || is_notched_wheel(dx, dy, !ev.precise) {
                return self.handle_step_wheel(dx, dy, local);
            }
            let factor = (dy * 9e-3).clamp(-0.3, 0.3).exp();
            self.apply_free_zoom(factor, local, Point::default());
            self.wheel_gesture_until_ms = Some(self.last_tick_ms + WHEEL_GESTURE_SETTLE_MS);
            return true;
        }
        false
    }

    pub fn handle_magnify(&mut self, ev: MagnifyEvent) -> bool {
        if self.options.navigation != NavigationMode::Free {
            return false;
        }
        if self.dragger.active()
            || self.active_divider.is_some()
            || self.active_float_resize.is_some()
        {
            return false;
        }
        match ev.phase {
            GesturePhase::Ended => {
                self.wheel_gesture_until_ms = None;
                let reduced = self.is_reduced_motion();
                self.nav.finish_gesture(&self.doc, &mut self.camera, reduced);
                true
            }
            GesturePhase::Began | GesturePhase::Moved => {
                let scale = (1.0 + f64::from(ev.delta)).clamp(0.5, 2.0);
                let factor = 1.0 / scale;
                let local = Point { x: f64::from(ev.x), y: f64::from(ev.y) };
                self.apply_free_zoom(factor, local, Point::default());
                if ev.wheel {
                    self.wheel_gesture_until_ms = Some(self.last_tick_ms + WHEEL_GESTURE_SETTLE_MS);
                }
                true
            }
        }
    }

    fn handle_step_wheel(&mut self, dx: f64, dy: f64, local: Point) -> bool {
        let raw = if dy.abs() > 0.0 { dy } else { dx };
        let dir: i8 = if raw > 0.0 {
            1
        } else if raw < 0.0 {
            -1
        } else {
            return false;
        };
        let now = self.last_tick_ms;
        if now - self.wheel_last_ms > STEP_WHEEL_RESET_MS || dir != self.wheel_dir {
            self.wheel_last_ms = f64::NEG_INFINITY;
            self.wheel_stepped_ms = f64::NEG_INFINITY;
            self.wheel_total = 0.0;
            self.wheel_dir = dir;
        }
        self.wheel_last_ms = now;
        self.wheel_total += raw;
        if now - self.wheel_stepped_ms >= STEP_WHEEL_COOLDOWN_MS
            && self.wheel_total.abs() >= STEP_WHEEL_THRESHOLD
        {
            self.wheel_stepped_ms = now;
            let world_pt = self.from_screen(local);
            let root_id =
                self.doc.root.as_ref().map(|r| r.id().to_string()).unwrap_or_default();
            let current = self.nav.framed.as_deref().unwrap_or(&root_id).to_string();
            let direction = if self.wheel_total > 0.0 {
                HierarchyDirection::Out
            } else {
                HierarchyDirection::In
            };
            let next = hierarchy_step(&self.nav.entries, &current, direction, world_pt);
            self.wheel_total = 0.0;
            let reduced = self.is_reduced_motion();
            let next_opt = if next.is_empty() { None } else { Some(next.as_str()) };
            let changed = self.nav.focus(&self.doc, next_opt, true, &mut self.camera, reduced);
            if changed {
                self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
                self.emit_change();
            }
        }
        true
    }

    fn apply_free_zoom(&mut self, factor: f64, local: Point, pan: Point) {
        let vp = Rect { x: 0.0, y: 0.0, w: self.viewport.width, h: self.viewport.height };
        let pad = self.pad();
        let viewport = self.viewport;
        self.nav.zoom_at(factor, local, pan, vp, &mut self.camera, |world, cam| {
            let w = (viewport.width - pad * 2.0).max(0.0);
            let h = (viewport.height - pad * 2.0).max(0.0);
            let cw = if cam.w.abs() > 1e-9 { cam.w } else { 1.0 };
            let ch = if cam.h.abs() > 1e-9 { cam.h } else { 1.0 };
            Self::inset_rect(
                Rect {
                    x: pad + (world.x - cam.x) / cw * w,
                    y: pad + (world.y - cam.y) / ch * h,
                    w: world.w / cw * w,
                    h: world.h / ch * h,
                },
                pad,
            )
        });
    }

    // -----------------------------------------------------------------------
    // Private helpers
    // -----------------------------------------------------------------------

    fn commit_with_options(
        &mut self,
        next: LayoutDocument,
        animate: bool,
        silent: bool,
        extra_from: Option<HashMap<String, Rect>>,
    ) {
        let prev_views: HashSet<String> = self.doc.views.keys().cloned().collect();
        let next_views: HashSet<String> = next.views.keys().cloned().collect();

        if animate && !self.is_reduced_motion() {
            let mut from = self.last_rects.clone();
            if let Some(overrides) = extra_from {
                for (k, v) in overrides {
                    from.insert(k, v);
                }
            }
            if !from.is_empty() {
                self.tween.begin(from, self.last_tick_ms);
            }
        } else {
            self.tween.stop();
        }

        self.doc = next;
        self.sync();

        for id in &prev_views {
            if !next_views.contains(id) {
                self.pending_events.push(WorkspaceEvent::ViewClosed(id.clone()));
            }
        }
        for id in &next_views {
            if !prev_views.contains(id) {
                self.pending_events.push(WorkspaceEvent::ViewOpened(id.clone()));
            }
        }

        // Repair focus if focused view vanished or was hidden.
        let focus_missing = self.focused_view.as_deref().is_some_and(|fv| {
            !self.doc.views.contains_key(fv)
                || self.doc.hidden.iter().any(|h| h.panel.views.iter().any(|v| v == fv))
        });
        if focus_missing || self.focused_view.is_none() {
            let fallback = self
                .last_focus_fallback()
                .and_then(|vid| panel_of_view(&self.doc, &vid))
                .or_else(|| panels_of(self.doc.root.as_ref()).into_iter().next())
                .or_else(|| self.doc.floating.first().map(|f| f.panel.clone()));
            self.set_focus(fallback.map(|p| p.selected), false);
        } else if let Some(ref fv) = self.focused_view {
            if let Some(panel) = panel_of_view(&self.doc, fv) {
                self.focused_panel = Some(panel.id);
            }
        }

        if !silent {
            self.emit_change();
        }
    }

    fn ensure_initial_focus(&mut self) {
        if self.focused_view.is_some() {
            return;
        }
        let first = panels_of(self.doc.root.as_ref())
            .into_iter()
            .next()
            .or_else(|| self.doc.floating.first().map(|f| f.panel.clone()));
        if let Some(panel) = first {
            self.set_focus(Some(panel.selected), false);
        }
    }

    fn last_focus_fallback(&self) -> Option<String> {
        let id = self.last_stage_panel.as_deref()?;
        locate_panel(&self.doc, id).map(|loc| loc.panel().selected.clone())
    }

    fn set_focus(&mut self, view_id: Option<String>, emit: bool) {
        let next_panel = view_id.as_deref().and_then(|vid| panel_of_view(&self.doc, vid)).map(|p| p.id);
        if self.focused_view == view_id && self.focused_panel == next_panel {
            return;
        }
        self.focused_view = view_id.clone();
        self.focused_panel = next_panel.clone();
        if let Some(ref pid) = next_panel {
            if self.region_of(pid) == Region::Stage {
                self.last_stage_panel = Some(pid.clone());
            }
        }
        for (id, ctrl) in &mut self.views {
            let is_focused = view_id.as_deref() == Some(id.as_str());
            if ctrl.state.focused != is_focused {
                let mut next_state = ctrl.state.clone();
                next_state.focused = is_focused;
                ctrl.update(next_state);
            }
        }
        if emit {
            self.pending_events.push(WorkspaceEvent::Focus(view_id));
        }
    }

    fn emit_change(&mut self) {
        let snapshot_doc = self.get_document();
        self.pending_events.push(WorkspaceEvent::Change(snapshot_doc));
        if self.options.persist.is_some() {
            self.persist_dirty_since_ms = Some(self.last_tick_ms);
        }
    }

    fn flush_persist(&mut self) {
        let Some(cfg) = self.options.persist.clone() else {
            return;
        };
        let mut doc = self.get_document();
        if cfg.version.is_some() {
            doc.version = cfg.version.clone();
        }
        if let Some(storage) = self.storage.as_mut() {
            save_persisted(storage.as_mut(), &cfg, &doc);
        }
    }

    fn find_existing(
        &self,
        view_type: &str,
        opts: &OpenOptions,
        reuse: &ReusePolicy,
    ) -> Option<String> {
        if matches!(reuse, ReusePolicy::None) {
            return None;
        }
        let want_params = serde_json::Value::Object(opts.params.clone().unwrap_or_default());
        let want_json = if matches!(reuse, ReusePolicy::Params) {
            Some(stable_json(&want_params))
        } else {
            None
        };
        for id in view_ids(&self.doc) {
            let Some(record) = self.doc.views.get(&id) else {
                continue;
            };
            if record.view_type != view_type {
                continue;
            }
            match reuse {
                ReusePolicy::None => {}
                ReusePolicy::Type => return Some(id),
                ReusePolicy::Params => {
                    let rec_val =
                        serde_json::Value::Object(record.params.clone().unwrap_or_default());
                    if Some(stable_json(&rec_val)) == want_json {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    fn reveal_view(&mut self, view_id: &str, should_focus: bool) {
        let Some(panel) = panel_of_view(&self.doc, view_id) else {
            return;
        };
        if self.doc.hidden.iter().any(|h| h.panel.id == panel.id) {
            self.restore(&panel.id, None);
        }
        let mut next = select_view(&self.doc, view_id);
        if self.doc.floating.iter().any(|f| f.panel.id == panel.id) {
            next = raise_float(&next, &panel.id);
        }
        if next != self.doc {
            self.commit(next, false);
        }
        if should_focus {
            self.focus_view(view_id);
        }
        self.ensure_framed_visible(view_id);
    }

    fn ensure_framed_visible(&mut self, view_id: &str) {
        if let Some(panel) = panel_of_view(&self.doc, view_id) {
            let reduced = self.is_reduced_motion();
            let prev = self.nav.framed.clone();
            self.nav.ensure_visible(&self.doc, &panel.id, &mut self.camera, reduced);
            if self.nav.framed != prev {
                self.pending_events.push(WorkspaceEvent::Navigate(self.nav.framed.clone()));
            }
        }
    }

    fn resolve_panel(&self, id: &str) -> Option<PanelNode> {
        locate_panel(&self.doc, id)
            .map(|loc| loc.panel().clone())
            .or_else(|| panel_of_view(&self.doc, id))
    }

    fn toward_rect(toward: Option<Rect>, from: Rect) -> Rect {
        toward.unwrap_or(Rect {
            x: from.x + from.w * 0.25,
            y: from.y + from.h,
            w: from.w * 0.5,
            h: from.h * 0.1,
        })
    }

    fn default_placement(&self, view_type: &str) -> Placement {
        if let Some(def) = self.options.types.get(view_type) {
            if let Some(ref p) = def.rules.placement {
                return p.clone();
            }
        }
        if find_stage(self.doc.root.as_ref()).is_some() {
            return Placement::Stage;
        }
        if self.focused_panel.is_some() {
            return Placement::Tab;
        }
        Placement::Side
    }

    fn cascade_rect(&mut self, layer: FloatingLayer) -> Rect {
        let c = self.float_container(layer);
        let cw = if c.w > 1.0 { c.w } else { 1000.0 };
        let ch = if c.h > 1.0 { c.h } else { 700.0 };
        let w = DEFAULT_FLOAT_SIZE.width.min(cw * 0.6);
        let h = DEFAULT_FLOAT_SIZE.height.min(ch * 0.6);
        let step = ((self.open_counter % 6) as f64) * 28.0;
        self.open_counter = self.open_counter.wrapping_add(1);
        clamp_float(Rect {
            x: (cw * 0.5 - w * 0.5 + step - 70.0) / cw,
            y: (ch * 0.45 - h * 0.5 + step - 50.0) / ch,
            w: w / cw,
            h: h / ch,
        })
    }

    fn place_panel(
        &mut self,
        d: &LayoutDocument,
        panel: PanelNode,
        placement: Placement,
    ) -> LayoutDocument {
        let views = panel.views.clone();
        let stage = find_stage(d.root.as_ref()).cloned();
        let fl = self.options.floating;
        let focused = self
            .focused_panel
            .as_deref()
            .filter(|pid| locate_panel(d, pid).is_some())
            .map(str::to_string);

        let region_of_in = |id: &str| -> Region {
            if d.floating.iter().any(|f| f.panel.id == id) {
                return Region::Floating;
            }
            if let Some(ref st) = stage {
                let st_node = LayoutNode::Stage(st.clone());
                if find_node(Some(&st_node), id).is_some() {
                    return Region::Stage;
                }
            }
            Region::Side
        };

        let mut try_placements = vec![placement.clone()];
        if placement != Placement::Side {
            try_placements.push(Placement::Side);
        }

        for p in try_placements {
            match p {
                Placement::Float => {
                    let Some(layer) = fl else {
                        continue;
                    };
                    if !self.allowed(&views, Region::Floating) {
                        continue;
                    }
                    let rect = self.cascade_rect(layer);
                    return float_panel(d, panel, rect, layer);
                }
                Placement::FloatAt { rect, layer } => {
                    let Some(default_layer) = fl else {
                        continue;
                    };
                    if !self.allowed(&views, Region::Floating) {
                        continue;
                    }
                    let target_layer = layer.unwrap_or(default_layer);
                    return float_panel(d, panel, rect, target_layer);
                }
                Placement::Beside { beside, edge, share } => {
                    let target = find_node(d.root.as_ref(), &beside).map(|_| beside.clone());
                    let region = match (&target, &stage) {
                        (Some(t), Some(st))
                            if t != &st.id
                                && find_node(Some(&LayoutNode::Stage(st.clone())), t).is_some() =>
                        {
                            Region::Stage
                        }
                        _ => Region::Side,
                    };
                    if !self.allowed(&views, region) {
                        continue;
                    }
                    let target_id = target
                        .or_else(|| d.root.as_ref().map(|r| r.id().to_string()))
                        .unwrap_or_default();
                    if d.root.is_none() {
                        let mut out = d.clone();
                        out.root = Some(LayoutNode::Panel(panel));
                        return out;
                    }
                    return insert_panel(
                        d,
                        panel,
                        InsertTarget::Beside { beside: target_id, edge, share },
                    );
                }
                Placement::Into { into, index } => {
                    let loc = locate_panel(d, &into);
                    let node = find_node(d.root.as_ref(), &into);
                    let is_stage = matches!(node, Some(LayoutNode::Stage(_)));
                    let region = if is_stage {
                        Region::Stage
                    } else if loc.is_some() {
                        region_of_in(&into)
                    } else {
                        Region::Side
                    };
                    if !self.allowed(&views, region) || (loc.is_none() && !is_stage) {
                        continue;
                    }
                    return insert_panel(d, panel, InsertTarget::Into { into, index });
                }
                Placement::Stage => {
                    let Some(ref st) = stage else {
                        if let Some(ref f_id) = focused {
                            if self.allowed(&views, region_of_in(f_id)) {
                                return insert_panel(
                                    d,
                                    panel,
                                    InsertTarget::Into { into: f_id.clone(), index: None },
                                );
                            }
                        }
                        continue;
                    };
                    if !self.allowed(&views, Region::Stage) {
                        continue;
                    }
                    if st.child.is_none() {
                        return insert_panel(
                            d,
                            panel,
                            InsertTarget::Into { into: st.id.clone(), index: None },
                        );
                    }
                    let st_node = LayoutNode::Stage(st.clone());
                    let in_stage = panels_of(Some(&st_node));
                    let target = focused
                        .as_ref()
                        .filter(|fid| in_stage.iter().any(|x| &x.id == *fid))
                        .cloned()
                        .or_else(|| {
                            self.last_stage_panel
                                .as_ref()
                                .filter(|lsp| in_stage.iter().any(|x| &x.id == *lsp))
                                .cloned()
                        })
                        .or_else(|| in_stage.first().map(|x| x.id.clone()));
                    if let Some(tid) = target {
                        return insert_panel(
                            d,
                            panel,
                            InsertTarget::Into { into: tid, index: None },
                        );
                    }
                    continue;
                }
                Placement::Tab => {
                    if let Some(ref f_id) = focused {
                        if self.allowed(&views, region_of_in(f_id)) {
                            return insert_panel(
                                d,
                                panel,
                                InsertTarget::Into { into: f_id.clone(), index: None },
                            );
                        }
                    }
                    if stage.is_some() {
                        return self.place_panel(d, panel, Placement::Stage);
                    }
                    continue;
                }
                Placement::Side => {
                    if d.root.is_none() {
                        if self.allowed(&views, Region::Side) {
                            let mut out = d.clone();
                            out.root = Some(LayoutNode::Panel(panel));
                            return out;
                        }
                        continue;
                    }
                    if !self.allowed(&views, Region::Side) {
                        break;
                    }
                    let root_id = d.root.as_ref().map(|r| r.id().to_string()).unwrap_or_default();
                    if let Some(ref st) = stage {
                        if root_id != st.id {
                            return insert_panel(
                                d,
                                panel,
                                InsertTarget::Beside {
                                    beside: st.id.clone(),
                                    edge: Edge::Right,
                                    share: Some(0.25),
                                },
                            );
                        }
                    }
                    return insert_panel(
                        d,
                        panel,
                        InsertTarget::Beside {
                            beside: root_id,
                            edge: Edge::Right,
                            share: Some(if stage.is_some() { 0.25 } else { 0.35 }),
                        },
                    );
                }
            }
        }

        if let Some(layer) = fl {
            if d.root.is_some() {
                let rect = self.cascade_rect(layer);
                return float_panel(d, panel, rect, layer);
            }
        }
        if let Some(root) = d.root.as_ref() {
            insert_panel(
                d,
                panel,
                InsertTarget::Beside { beside: root.id().to_string(), edge: Edge::Right, share: None },
            )
        } else {
            let mut out = d.clone();
            out.root = Some(LayoutNode::Panel(panel));
            out
        }
    }

    fn initial_view_state(&self, view_id: &str) -> ViewState {
        let panel_id = panel_of_view(&self.doc, view_id).map(|p| p.id).unwrap_or_default();
        let params = self
            .doc
            .views
            .get(view_id)
            .and_then(|r| r.params.clone())
            .unwrap_or_default();
        ViewState {
            visible: false,
            focused: self.focused_view.as_deref() == Some(view_id),
            selected: false,
            placement: self.placement_of(view_id),
            interactive: true,
            size: Size { width: 0.0, height: 0.0 },
            scale: 1.0,
            title: self.title_of(view_id),
            badge: self.badges.get(view_id).cloned(),
            panel_id,
            params,
        }
    }

    fn update_last_rects(&mut self, now_ms: f64) {
        let mut live_panels = HashSet::new();
        for panel in panels_of(self.doc.root.as_ref()) {
            live_panels.insert(panel.id.clone());
            if let Some(target) = self.target_rect(&panel.id) {
                let r = self.animated_panel_rect(&panel.id, target, now_ms);
                self.last_rects.insert(panel.id, r);
            }
        }
        for f in &self.doc.floating {
            live_panels.insert(f.panel.id.clone());
            if let Some(target) = self.target_rect(&f.panel.id) {
                let r = self.animated_panel_rect(&f.panel.id, target, now_ms);
                self.last_rects.insert(f.panel.id.clone(), r);
            }
        }
        if let Some(lifted) = self.dragger.lifted_panel() {
            live_panels.insert(lifted.id.clone());
            if let Some(r) = self.target_rect(&lifted.id) {
                self.last_rects.insert(lifted.id.clone(), r);
            }
        }
        self.last_rects.retain(|id, _| live_panels.contains(id));
    }

    pub fn animated_panel_rect(&self, panel_id: &str, target: Rect, now_ms: f64) -> Rect {
        if let Some(enter) = self.entering.get(panel_id) {
            let t = ((now_ms - enter.start_ms) / DOCK_RESTORE_MS).clamp(0.0, 1.0);
            return lerp_rect(enter.from, target, dock_ease(t));
        }
        if self.tween.active() {
            return self.tween.apply(panel_id, target);
        }
        target
    }

    fn sync_view_states(&mut self, include_metrics: bool) {
        let tokens = self.resolved_tokens();
        let busy = self.dragger.active() || self.nav.gesture_active;
        let all = all_panels(&self.doc);
        let mut updates: Vec<(String, ViewState)> = Vec::new();

        for panel in &all {
            let hidden = self.doc.hidden.iter().any(|h| h.panel.id == panel.id);
            let concealed = hidden || self.collapsed_of.contains_key(&panel.id);
            let rect = self.last_rects.get(&panel.id).copied().unwrap_or(Rect::ZERO);
            let bar_h = bar_height(self, panel, &tokens);
            let body = Rect {
                x: rect.x,
                y: rect.y + bar_h,
                w: rect.w.max(0.0),
                h: (rect.h - bar_h).max(0.0),
            };
            let onscreen = self.viewport.width <= 0.0
                || self.viewport.height <= 0.0
                || (body.x < self.viewport.width - 1.0
                    && body.y < self.viewport.height - 1.0
                    && body.x + body.w > 1.0
                    && body.y + body.h > 1.0);

            for view_id in &panel.views {
                let Some(ctrl) = self.views.get(view_id) else {
                    continue;
                };
                let selected = panel.selected == *view_id;
                let min = self.min_size_of(view_id);
                let scale = match min {
                    Some(m) => {
                        let sx = body.w / m.width.max(1.0);
                        let sy = body.h / m.height.max(1.0);
                        1.0_f64.min(sx).min(sy).max(0.05)
                    }
                    None => 1.0,
                };
                let mut next = ctrl.state.clone();
                next.visible = selected && !concealed && onscreen && body.w > 1.0 && body.h > 1.0;
                next.selected = selected;
                next.focused = self.focused_view.as_deref() == Some(view_id.as_str());
                next.placement = self.placement_of(view_id);
                next.panel_id = panel.id.clone();
                next.interactive = !busy && self.usable_at(view_id, scale);
                next.title = self.title_of(view_id);
                next.badge = self.badges.get(view_id).cloned();
                if include_metrics {
                    next.size = Size {
                        width: (body.w / scale).round(),
                        height: (body.h / scale).round(),
                    };
                    next.scale = (scale * 1000.0).round() / 1000.0;
                }
                updates.push((view_id.clone(), next));
            }
        }

        for (id, next) in updates {
            if let Some(ctrl) = self.views.get_mut(&id) {
                ctrl.update(next);
            }
        }
    }
}

/// Top-level Rune view rendering a complete Trellis workspace:
/// backdrop -> stage-empty / empty -> docked panels & surfaces -> dividers -> collapsed LOD groups
/// -> floating panels & 8-dir resize handles -> drag source/drop slots & lifted panel ->
/// marquee & snap preview -> panel context menu -> custom chrome layer.
pub fn workspace_view<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
) -> El {
    workspace_view_with_tokens(state, cx, access, renderer, None)
}

pub fn workspace_view_with_tokens<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    tokens_override: Option<ThemeTokens>,
) -> El {
    let ws = (access.get)(state);
    let system_dark = cx.system_dark();
    let forced_colors = ws.forced_colors || cx.system_contrast().is_some();
    let tokens = resolve_tokens(
        ws.options.theme,
        system_dark,
        tokens_override.as_ref().or(ws.options.tokens.as_ref()),
        forced_colors,
    );

    // Determine effective viewport size for the first frame before `on_layout` fires.
    let effective_vp = if ws.viewport.width > 0.0 && ws.viewport.height > 0.0 {
        ws.viewport
    } else if let Some([w, h]) = cx.layout_size("trellis/root") {
        Size { width: f64::from(w), height: f64::from(h) }
    } else {
        let (ww, wh) = cx.window_size();
        Size { width: f64::from(ww), height: f64::from(wh) }
    };

    let pad = f64::from(tokens.gap) * 0.5;
    let now_ms = ws.last_tick_ms;
    let lifted_id = ws.dragger.lifted_panel().map(|p| p.id.clone());
    let first_panel = ws.first_panel_id();
    let stage = find_stage(ws.doc.root.as_ref());

    let mut children: Vec<El> = Vec::new();

    // 1. Backdrop slot (clipped to stage rect if a stage exists, else full workspace).
    if let Some(backdrop_el) = renderer.render_backdrop(state, cx) {
        let backdrop_rect = stage
            .and_then(|st| ws.entries.get(&st.id))
            .map(|e| {
                Workspace::inset_rect(
                    ws.to_screen_with_camera(e.rect, ws.camera.value, effective_vp),
                    pad,
                )
            })
            .unwrap_or(Rect { x: 0.0, y: 0.0, w: effective_vp.width, h: effective_vp.height });
        children.push(
            el().key("trellis/backdrop")
                .absolute(backdrop_rect.x as f32, backdrop_rect.y as f32)
                .size(backdrop_rect.w.max(0.0) as f32, backdrop_rect.h.max(0.0) as f32)
                .min_w(0.0)
                .min_h(0.0)
                .clip_soft(0.0)
                .child(backdrop_el),
        );
    }

    // 2. Stage-empty slot (when stage exists and has no child).
    if let Some(st) = stage {
        if st.child.is_none() {
            if let Some(stage_empty_el) = renderer.render_stage_empty(state, cx) {
                let rect = ws
                    .entries
                    .get(&st.id)
                    .map(|e| {
                        Workspace::inset_rect(
                            ws.to_screen_with_camera(e.rect, ws.camera.value, effective_vp),
                            pad,
                        )
                    })
                    .unwrap_or(Rect {
                        x: pad,
                        y: pad,
                        w: (effective_vp.width - pad * 2.0).max(0.0),
                        h: (effective_vp.height - pad * 2.0).max(0.0),
                    });
                children.push(
                    el().key("trellis/stage-empty")
                        .absolute(rect.x as f32, rect.y as f32)
                        .size(rect.w.max(0.0) as f32, rect.h.max(0.0) as f32)
                        .min_w(0.0)
                        .min_h(0.0)
                        .clip_soft(0.0)
                        .child(stage_empty_el),
                );
            }
        }
    }

    // 3. Empty workspace slot (no root, no floating, no lifted drag panel).
    if ws.doc.root.is_none() && ws.doc.floating.is_empty() && lifted_id.is_none() {
        if let Some(empty_el) = renderer.render_empty(state, cx) {
            children.push(
                el().key("trellis/empty")
                    .absolute(0.0, 0.0)
                    .size(effective_vp.width.max(0.0) as f32, effective_vp.height.max(0.0) as f32)
                    .min_w(0.0)
                    .min_h(0.0)
                    .clip_soft(0.0)
                    .child(empty_el),
            );
        }
    }

    // Helper to compute a panel's screen rect for this frame using `effective_vp`.
    let panel_rect_for = |panel_id: &str, floating: Option<(Rect, FloatingLayer)>| -> Option<Rect> {
        let target = if let Some((f_rect, layer)) = floating {
            let c = ws.float_container_for(layer, effective_vp);
            Rect {
                x: c.x + f_rect.x * c.w,
                y: c.y + f_rect.y * c.h,
                w: f_rect.w * c.w,
                h: f_rect.h * c.h,
            }
        } else if let Some(preview) =
            ws.dragger.layout_targets().and_then(|m| m.get(panel_id)).copied()
        {
            Workspace::inset_rect(
                ws.to_screen_with_camera(preview, ws.camera.value, effective_vp),
                pad,
            )
        } else {
            let entry = ws.entries.get(panel_id)?;
            Workspace::inset_rect(
                ws.to_screen_with_camera(entry.rect, ws.camera.value, effective_vp),
                pad,
            )
        };
        Some(ws.animated_panel_rect(panel_id, target, now_ms))
    };

    // 4. Docked panels (non-collapsed, non-settling).
    let docked_panels = panels_of(ws.doc.root.as_ref());
    let mut settling_panels: Vec<(PanelNode, Rect, bool)> = Vec::new();
    for panel in &docked_panels {
        if ws.collapsed_of.contains_key(&panel.id) {
            continue;
        }
        let Some(rect) = panel_rect_for(&panel.id, None) else {
            continue;
        };
        if ws.settling.contains(&panel.id) {
            settling_panels.push((panel.clone(), rect, false));
            continue;
        }
        let is_first = first_panel.as_deref() == Some(panel.id.as_str());
        children.push(view_panel(
            state,
            cx,
            access,
            renderer,
            panel,
            rect,
            false,
            false,
            is_first,
            1.0,
            &tokens,
        ));
    }

    // 5. Collapsed LOD split groups.
    if !ws.collapsed_groups.is_empty() {
        children.push(view_collapsed_groups(state, cx, access, &tokens));
    }

    // 6. Interactive split dividers (hidden while tweening, dragging, or gesturing — kept mounted during active divider resize).
    if !ws.tween.active()
        && !ws.dragger.active()
        && (!ws.nav.gesture_active || ws.active_divider.is_some())
    {
        children.push(view_dividers(state, cx, access, &tokens));
    }

    // 7. Drag source-slot & drop-slot previews (including 140 ms post-drop fade-out).
    if ws.dragger.active() || ws.last_rects.contains_key(crate::dnd::DROP_SLOT) {
        children.extend(crate::drop_overlay::view_drop_slots(ws, &tokens));
    }

    // 8 & 9. Floating panels sorted by `z` (Stage layer first, then Overlay layer).
    let mut stage_floats: Vec<_> = ws
        .doc
        .floating
        .iter()
        .filter(|f| f.layer == FloatingLayer::Stage)
        .collect();
    stage_floats.sort_by_key(|f| f.z);

    let mut overlay_floats: Vec<_> = ws
        .doc
        .floating
        .iter()
        .filter(|f| f.layer == FloatingLayer::Overlay)
        .collect();
    overlay_floats.sort_by_key(|f| f.z);

    for f in stage_floats.into_iter().chain(overlay_floats.into_iter()) {
        if lifted_id.as_deref() == Some(f.panel.id.as_str()) {
            continue;
        }
        let Some(rect) = panel_rect_for(&f.panel.id, Some((f.rect, f.layer))) else {
            continue;
        };
        if ws.settling.contains(&f.panel.id) {
            settling_panels.push((f.panel.clone(), rect, true));
            continue;
        }
        children.push(view_panel(
            state,
            cx,
            access,
            renderer,
            &f.panel,
            rect,
            true,
            false,
            false,
            1.0,
            &tokens,
        ));
        children.push(view_float_handles(state, cx, access, &f.panel.id, rect));
    }

    // 10. Settling panels (flying between dock <-> float above resting panels).
    for (panel, rect, is_floating) in settling_panels {
        let is_first = !is_floating && first_panel.as_deref() == Some(panel.id.as_str());
        children.push(view_panel(
            state,
            cx,
            access,
            renderer,
            &panel,
            rect,
            is_floating,
            false,
            is_first,
            1.0,
            &tokens,
        ));
    }

    // Leaving panels (hiding toward dock pill over 300 ms with DOCK_EASE and opacity 1 -> 0.1).
    for leaving in ws.leaving.values() {
        let t = if leaving.duration_ms > 0.0 {
            ((now_ms - leaving.start_ms) / leaving.duration_ms).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let e = dock_ease(t);
        let rect = lerp_rect(leaving.from, leaving.to, e);
        let opacity = (1.0 - 0.9 * e).clamp(0.0, 1.0) as f32;
        children.push(
            el().key(format!("trellis/leaving/{}", leaving.panel.id))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .inert()
                .child(view_panel(
                    state,
                    cx,
                    access,
                    renderer,
                    &leaving.panel,
                    rect,
                    false,
                    false,
                    false,
                    opacity,
                    &tokens,
                )),
        );
    }

    // 11. Lifted drag panel following the pointer.
    if let Some(lifted_el) =
        crate::drop_overlay::view_lifted_panel(state, cx, access, renderer, &tokens)
    {
        children.push(lifted_el);
    }

    // 12. Free-navigation marquee & snap preview overlays.
    if ws.nav.marquee.is_some() {
        children.extend(crate::drop_overlay::view_marquee(ws, &tokens));
    }
    if let Some(snap_el) = crate::drop_overlay::view_snap_preview(ws, &tokens) {
        children.push(snap_el);
    }

    // 13. Open panel context menu (and submenu).
    if let Some(menu_el) = view_menu(state, cx, access, &tokens) {
        children.push(menu_el);
    }

    // 14. Host chrome overlay slot.
    if let Some(chrome_el) = renderer.render_chrome(state, cx) {
        children.push(
            el().key("trellis/chrome")
                .absolute(0.0, 0.0)
                .size(effective_vp.width.max(0.0) as f32, effective_vp.height.max(0.0) as f32)
                .min_w(0.0)
                .min_h(0.0)
                .child(chrome_el),
        );
    }

    let label = ws.options.label.clone();
    let is_dark = system_dark;
    let is_reduced = cx.system_reduced_motion();
    let is_forced = forced_colors;

    el().key("trellis/root")
        .role("region")
        .label(label)
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(tokens.bg)
        .clip_soft(0.0)
        .on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            ws.root_origin = (
                if r[0].is_finite() { f64::from(r[0]) } else { 0.0 },
                if r[1].is_finite() { f64::from(r[1]) } else { 0.0 },
            );
            let w = if r[2].is_finite() && r[2] >= 0.0 {
                f64::from(r[2])
            } else {
                0.0
            };
            let h = if r[3].is_finite() && r[3] >= 0.0 {
                f64::from(r[3])
            } else {
                0.0
            };
            let vp_changed =
                (ws.viewport.width - w).abs() >= 0.5 || (ws.viewport.height - h).abs() >= 0.5;
            let flags_changed = ws.is_dark != is_dark
                || ws.reduced_motion != is_reduced
                || ws.forced_colors != is_forced;
            if !flags_changed && !vp_changed {
                tx.live_only();
                return;
            }
            ws.is_dark = is_dark;
            ws.reduced_motion = is_reduced;
            ws.forced_colors = is_forced;
            if vp_changed {
                ws.set_viewport(w, h);
            }
        })
        .on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            ws.handle_key(ev, false)
        })
        .on_background_press(move |s: &mut S, tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            if ws.menu.open_request.is_some() {
                ws.close_menu();
            } else {
                tx.live_only();
            }
        })
        .on_wheel(move |s: &mut S, ev: WheelEvent, tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            if !ws.handle_wheel(ev) {
                tx.live_only();
                return false;
            }
            true
        })
        .on_magnify(move |s: &mut S, ev: MagnifyEvent, tx: &mut Tx| {
            let ws = (access.get_mut)(s);
            if !ws.handle_magnify(ev) {
                tx.live_only();
                return false;
            }
            true
        })
        .children(children)
}
