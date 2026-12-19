//! Camera navigation, framing, maximize, history, overview, saved framings, marquee, and
//! free-navigation zoom/pan gestures mirroring `src/runtime/navigation.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::HashMap;

use crate::document::uid;
use crate::layout::{Entry, LayoutMetrics};
use crate::model::{
    FloatingLayer, Framing, LayoutDocument, LayoutNode, NavigationState, Point, Rect,
};
use crate::motion::RectSpring;
use crate::spatial::{
    HierarchyDirection, MaximizeSession, Visit, best_fit, contains_node, focus_layout,
    frame_leaves, hierarchy_step, leaf_ids, maximize_transition, nav_node, nav_parent,
    record_visit, rectangle_camera, same_rect, saved_frame_destination,
};
use crate::tree::find_stage;

pub const MAX_HISTORY: usize = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NavigationMode {
    Off,
    #[default]
    Focus,
    Free,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeDragMode {
    Pan,
    Scale,
    Rect,
}

#[derive(Clone, Debug)]
pub struct MarqueeState {
    pub mode: FreeDragMode,
    pub start: Point,
    pub last: Point,
    pub view: Rect,
    pub viewport: Rect,
    pub marquee_screen: Rect,
    pub candidate_id: Option<String>,
    pub candidate_rect: Option<Rect>,
    pub candidate_label: String,
}

#[derive(Clone, Debug)]
pub struct SnapPreviewState {
    pub target_id: String,
    pub rect_screen: Rect,
}

#[derive(Clone, Debug)]
pub struct Navigator {
    pub mode: NavigationMode,
    pub entries: HashMap<String, Entry>,
    pub framed: Option<String>,
    pub framed_leaves: Vec<String>,
    pub visits: Vec<Visit>,
    pub visit_index: usize,
    pub maximize_session: Option<MaximizeSession>,
    pub overview_return: Option<Vec<String>>,
    pub framings: Vec<Framing>,
    pub gesture_active: bool,
    pub suppress_clicks_until_ms: f64,
    pub marquee: Option<MarqueeState>,
    pub snap_preview: Option<SnapPreviewState>,
}

impl Default for Navigator {
    fn default() -> Self {
        Self {
            mode: NavigationMode::Focus,
            entries: HashMap::new(),
            framed: None,
            framed_leaves: Vec::new(),
            visits: vec![Visit { id: String::new(), leaves: Vec::new() }],
            visit_index: 0,
            maximize_session: None,
            overview_return: None,
            framings: Vec::new(),
            gesture_active: false,
            suppress_clicks_until_ms: 0.0,
            marquee: None,
            snap_preview: None,
        }
    }
}

impl Navigator {
    #[inline]
    fn root_id(doc: &LayoutDocument) -> String {
        doc.root.as_ref().map(|r| r.id().to_string()).unwrap_or_default()
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.mode != NavigationMode::Off
    }

    #[inline]
    pub fn is_free(&self) -> bool {
        self.mode == NavigationMode::Free
    }

    #[inline]
    pub fn framed_node(&self) -> Option<&LayoutNode> {
        self.framed.as_deref().and_then(|id| self.entries.get(id)).map(|e| &e.node)
    }

    #[inline]
    pub fn suppress_clicks(&self, now_ms: f64) -> bool {
        now_ms < self.suppress_clicks_until_ms
    }

    fn rect_of(&self, id: Option<&str>) -> Rect {
        id.and_then(|key| self.entries.get(key)).map(|e| e.rect).unwrap_or(Rect::UNIT)
    }

    fn retarget(&self, camera: &mut RectSpring, reduced: bool) {
        let target = self.rect_of(self.framed.as_deref());
        if !same_rect(camera.target, target) {
            camera.target = target;
            if reduced {
                camera.finish();
            }
        }
    }

    fn end_gesture(&mut self) {
        self.snap_preview = None;
        self.gesture_active = false;
    }

    pub fn sync(
        &mut self,
        doc: &LayoutDocument,
        metrics: Option<&LayoutMetrics<'_>>,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        self.entries = focus_layout(doc.root.as_ref(), metrics);
        let root_id = Self::root_id(doc);

        if let Some(current) = self.framed.clone() {
            if !self.entries.contains_key(&current) {
                let surviving: Vec<String> = self
                    .framed_leaves
                    .iter()
                    .filter(|id| self.entries.contains_key(id.as_str()))
                    .cloned()
                    .collect();
                let next = if !surviving.is_empty() {
                    frame_leaves(doc.root.as_ref(), &surviving)
                } else {
                    None
                };
                self.framed = next.filter(|n| n != &root_id);
                self.framed_leaves = self
                    .framed
                    .as_deref()
                    .and_then(|id| self.entries.get(id))
                    .map(|e| leaf_ids(Some(&e.node)))
                    .unwrap_or_default();
            } else if let Some(entry) = self.entries.get(&current) {
                self.framed_leaves = leaf_ids(Some(&entry.node));
            }
        }

        if let Some(session) = &self.maximize_session {
            if !self.entries.contains_key(&session.id) {
                self.maximize_session = None;
            }
        }

        self.retarget(camera, reduced);
    }

    pub fn focus(
        &mut self,
        doc: &LayoutDocument,
        id: Option<&str>,
        record: bool,
        camera: &mut RectSpring,
        reduced: bool,
    ) -> bool {
        let root_id = Self::root_id(doc);
        let mut resolved: Option<String> = if self.is_enabled() {
            id.map(str::to_string)
        } else {
            None
        };

        if resolved
            .as_deref()
            .is_some_and(|c| doc.floating.iter().any(|f| f.panel.id == c))
        {
            resolved = find_stage(doc.root.as_ref()).map(|st| st.id.clone());
        }

        if resolved.as_deref().is_some_and(|c| !self.entries.contains_key(c)) {
            resolved = None;
        }

        if let Some(candidate) = resolved {
            let mapped = nav_node(&self.entries, &candidate);
            resolved = if mapped.is_empty() || mapped == root_id {
                None
            } else {
                Some(mapped)
            };
        }

        if let Some(ref session) = self.maximize_session {
            if resolved.as_deref() != Some(session.id.as_str()) {
                self.maximize_session = None;
            }
        }

        if record {
            let visit_node = resolved
                .as_deref()
                .and_then(|key| self.entries.get(key))
                .map(|e| &e.node)
                .or(doc.root.as_ref());
            let visit = Visit {
                id: resolved.clone().unwrap_or_else(|| root_id.clone()),
                leaves: leaf_ids(visit_node),
            };
            let prev_visits = std::mem::take(&mut self.visits);
            let (mut next_visits, mut next_index) =
                record_visit(prev_visits, self.visit_index, visit);
            if next_visits.len() > MAX_HISTORY {
                let trim = next_visits.len() - MAX_HISTORY;
                next_visits.drain(0..trim);
                next_index = next_visits.len().saturating_sub(1);
            }
            self.visits = next_visits;
            self.visit_index = next_index;
        }

        self.end_gesture();
        let changed = self.framed != resolved;
        self.framed = resolved;
        self.framed_leaves = self
            .framed
            .as_deref()
            .and_then(|key| self.entries.get(key))
            .map(|e| leaf_ids(Some(&e.node)))
            .unwrap_or_default();
        self.retarget(camera, reduced);
        changed
    }

    pub fn toggle(
        &mut self,
        doc: &LayoutDocument,
        id: &str,
        camera: &mut RectSpring,
        reduced: bool,
    ) -> bool {
        if !self.is_enabled() {
            return false;
        }
        if doc.floating.iter().any(|f| f.panel.id == id) {
            return false;
        }
        if !self.entries.contains_key(id) {
            return false;
        }
        let root_id = Self::root_id(doc);
        let current = self.framed.as_deref().unwrap_or(&root_id);
        let target_node = nav_node(&self.entries, id);
        let (destination, next_session) = maximize_transition(
            &self.entries,
            &root_id,
            current,
            &target_node,
            self.maximize_session.clone(),
        );
        let dest_opt = if destination.is_empty() { None } else { Some(destination.as_str()) };
        self.focus(doc, dest_opt, true, camera, reduced);
        self.maximize_session = next_session;
        true
    }

    pub fn step_out(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        let Some(current) = self.framed.clone() else {
            return;
        };
        let parent = nav_parent(&self.entries, &current);
        self.focus(doc, parent.as_deref(), true, camera, reduced);
    }

    pub fn step_in(
        &mut self,
        doc: &LayoutDocument,
        point: Point,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        let root_id = Self::root_id(doc);
        let current = self.framed.as_deref().unwrap_or(&root_id);
        let next = hierarchy_step(&self.entries, current, HierarchyDirection::In, point);
        let next_opt = if next.is_empty() { None } else { Some(next.as_str()) };
        self.focus(doc, next_opt, true, camera, reduced);
    }

    fn history_go(
        &mut self,
        doc: &LayoutDocument,
        direction: isize,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        let next_signed = self.visit_index as isize + direction;
        if next_signed < 0 || (next_signed as usize) >= self.visits.len() {
            return;
        }
        let next_idx = next_signed as usize;
        self.visit_index = next_idx;
        self.maximize_session = None;
        let leaves = self.visits[next_idx].leaves.clone();
        let destination = saved_frame_destination(doc.root.as_ref(), &leaves)
            .or_else(|| find_stage(doc.root.as_ref()).map(|st| st.id.clone()));
        self.focus(doc, destination.as_deref(), false, camera, reduced);
    }

    pub fn back(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        self.history_go(doc, -1, camera, reduced);
    }

    pub fn forward(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        self.history_go(doc, 1, camera, reduced);
    }

    pub fn overview(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        if self.framed.is_some() {
            self.overview_return = Some(self.framed_leaves.clone());
        }
        self.focus(doc, None, true, camera, reduced);
    }

    pub fn toggle_overview(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        if self.framed.is_none() {
            if let Some(leaves) = self.overview_return.take() {
                let dest = saved_frame_destination(doc.root.as_ref(), &leaves);
                self.focus(doc, dest.as_deref(), true, camera, reduced);
            }
        } else {
            self.overview_return = Some(self.framed_leaves.clone());
            self.focus(doc, None, true, camera, reduced);
        }
    }

    pub fn frame_all(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        self.focus(doc, None, true, camera, reduced);
    }

    pub fn frame_stage(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        let stage_id = find_stage(doc.root.as_ref()).map(|st| st.id.clone());
        self.focus(doc, stage_id.as_deref(), true, camera, reduced);
    }

    fn panel_of_view_in_tree(&self, doc: &LayoutDocument, view_id: &str) -> Option<String> {
        for id in leaf_ids(doc.root.as_ref()) {
            if let Some(entry) = self.entries.get(&id) {
                if let LayoutNode::Panel(panel) = &entry.node {
                    if panel.views.iter().any(|v| v == view_id) {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    pub fn frame_leaves_or_id(
        &mut self,
        doc: &LayoutDocument,
        ids: &[String],
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        let mut leaves = Vec::new();
        for id in ids {
            if let Some(entry) = self.entries.get(id) {
                leaves.extend(leaf_ids(Some(&entry.node)));
            } else if let Some(panel_id) = self.panel_of_view_in_tree(doc, id) {
                leaves.push(panel_id);
            }
        }
        if leaves.is_empty() {
            return;
        }
        let dest = frame_leaves(doc.root.as_ref(), &leaves);
        self.focus(doc, dest.as_deref(), true, camera, reduced);
    }

    pub fn ensure_visible(
        &mut self,
        doc: &LayoutDocument,
        panel_id: &str,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        let Some(current_id) = self.framed.as_deref() else {
            return;
        };
        let Some(current_node) = self.entries.get(current_id).map(|e| e.node.clone()) else {
            return;
        };

        if let Some(float) = doc.floating.iter().find(|f| f.panel.id == panel_id) {
            if float.layer == FloatingLayer::Overlay {
                return;
            }
            let stage = find_stage(doc.root.as_ref());
            if let Some(st) = stage {
                if leaf_ids(Some(&current_node)).iter().any(|id| id == &st.id) {
                    return;
                }
                if current_node.id() == st.id || contains_node(&current_node, &st.id) {
                    return;
                }
                let st_id = st.id.clone();
                self.focus(doc, Some(&st_id), true, camera, reduced);
            } else {
                self.focus(doc, None, true, camera, reduced);
            }
            return;
        }

        if contains_node(&current_node, panel_id) {
            return;
        }

        let mut combined = self.framed_leaves.clone();
        combined.push(panel_id.to_string());
        let dest = frame_leaves(doc.root.as_ref(), &combined);
        self.focus(doc, dest.as_deref(), true, camera, reduced);
    }

    pub fn include(
        &mut self,
        doc: &LayoutDocument,
        ids: &[String],
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        if self.framed.is_none() {
            return;
        }
        let mut combined: Vec<String> = self
            .framed_leaves
            .iter()
            .filter(|id| self.entries.contains_key(id.as_str()))
            .cloned()
            .collect();
        combined.extend(ids.iter().cloned());
        let dest = frame_leaves(doc.root.as_ref(), &combined);
        self.focus(doc, dest.as_deref(), true, camera, reduced);
    }

    pub fn save_framing(&mut self, doc: &LayoutDocument, name: &str) -> Option<Framing> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let frame = if self.framed.is_some() {
            self.framed_leaves.clone()
        } else {
            leaf_ids(doc.root.as_ref())
        };
        let framing = Framing { id: uid("framing"), name: trimmed.to_string(), frame };
        self.framings.push(framing.clone());
        Some(framing)
    }

    pub fn go_framing(
        &mut self,
        doc: &LayoutDocument,
        framing_id: &str,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        let Some(frame) =
            self.framings.iter().find(|f| f.id == framing_id).map(|f| f.frame.clone())
        else {
            return;
        };
        let dest = saved_frame_destination(doc.root.as_ref(), &frame);
        self.focus(doc, dest.as_deref(), true, camera, reduced);
    }

    pub fn remove_framing(&mut self, framing_id: &str) {
        self.framings.retain(|f| f.id != framing_id);
    }

    pub fn can_go_back(&self) -> bool {
        self.visit_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.visit_index + 1 < self.visits.len()
    }

    pub fn serialize(&self) -> NavigationState {
        NavigationState {
            frame: self.framed.as_ref().map(|_| self.framed_leaves.clone()),
            framings: if self.framings.is_empty() { None } else { Some(self.framings.clone()) },
        }
    }

    pub fn restore(
        &mut self,
        doc: &LayoutDocument,
        nav: Option<&NavigationState>,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        self.framings = nav.and_then(|n| n.framings.clone()).unwrap_or_default();
        let leaves = nav.and_then(|n| n.frame.as_deref()).unwrap_or(&[]);
        let destination = if !leaves.is_empty() {
            saved_frame_destination(doc.root.as_ref(), leaves)
        } else {
            None
        };
        self.visits = vec![Visit { id: Self::root_id(doc), leaves: leaf_ids(doc.root.as_ref()) }];
        self.visit_index = 0;
        self.maximize_session = None;
        self.overview_return = None;
        self.framed = None;
        self.framed_leaves.clear();
        if let Some(dest) = destination {
            if self.is_enabled() {
                self.focus(doc, Some(&dest), true, camera, reduced);
                return;
            }
        }
        self.retarget(camera, reduced);
    }

    // -----------------------------------------------------------------------
    // Free-navigation zoom, pan, marquee, and snap preview helpers
    // -----------------------------------------------------------------------

    /// Live zoom/pan around local viewport point `local`, updating `camera` and `snap_preview`.
    #[allow(clippy::too_many_arguments)]
    pub fn zoom_at(
        &mut self,
        factor: f64,
        local: Point,
        pan: Point,
        viewport: Rect,
        camera: &mut RectSpring,
        panel_screen_fn: impl Fn(Rect, Rect) -> Rect,
    ) {
        if self.entries.is_empty() || viewport.w <= 0.0 || viewport.h <= 0.0 {
            return;
        }
        self.gesture_active = true;
        camera.velocity = Rect::ZERO;

        let c = camera.value;
        let px = local.x / viewport.w;
        let py = local.y / viewport.h;
        let min_dim = self
            .entries
            .values()
            .map(|e| e.rect.w.min(e.rect.h))
            .fold(f64::INFINITY, f64::min);
        let min_bound = if min_dim.is_finite() { min_dim * 0.65 } else { 0.05 };
        let c_min = c.w.min(c.h).max(1e-6);
        let c_max = c.w.max(c.h).max(1e-6);
        let clamped_factor = factor.clamp(min_bound / c_min, 1.35 / c_max);

        let mut next = Rect {
            x: c.x + c.w * px * (1.0 - clamped_factor) - (pan.x / viewport.w) * c.w,
            y: c.y + c.h * py * (1.0 - clamped_factor) - (pan.y / viewport.h) * c.h,
            w: c.w * clamped_factor,
            h: c.h * clamped_factor,
        };
        next.x = next.x.clamp(-next.w * 0.3, 1.0 - next.w * 0.7);
        next.y = next.y.clamp(-next.h * 0.3, 1.0 - next.h * 0.7);
        camera.jump(next);

        let candidate_id = best_fit(camera.value, &self.entries);
        if let Some(entry) = self.entries.get(&candidate_id) {
            self.snap_preview = Some(SnapPreviewState {
                target_id: candidate_id,
                rect_screen: panel_screen_fn(entry.rect, camera.value),
            });
        } else {
            self.snap_preview = None;
        }
    }

    pub fn finish_gesture(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        if !self.gesture_active {
            return;
        }
        let target = best_fit(camera.value, &self.entries);
        let target_opt = if target.is_empty() { None } else { Some(target.as_str()) };
        self.focus(doc, target_opt, true, camera, reduced);
    }

    pub fn begin_free_drag(
        &mut self,
        mode: FreeDragMode,
        local: Point,
        viewport: Rect,
        camera: &RectSpring,
    ) {
        if !self.is_free() {
            return;
        }
        self.gesture_active = true;
        self.marquee = Some(MarqueeState {
            mode,
            start: local,
            last: local,
            view: camera.value,
            viewport,
            marquee_screen: Rect { x: local.x, y: local.y, w: 0.0, h: 0.0 },
            candidate_id: None,
            candidate_rect: None,
            candidate_label: String::new(),
        });
    }

    pub fn move_free_drag(
        &mut self,
        local: Point,
        camera: &mut RectSpring,
        panel_screen_fn: impl Fn(Rect, Rect) -> Rect,
        label_fn: impl Fn(&str) -> String,
    ) {
        let Some(state) = self.marquee.clone() else {
            return;
        };
        let dx = local.x - state.last.x;
        let dy = local.y - state.last.y;

        match state.mode {
            FreeDragMode::Rect => {
                let x = state.start.x.min(local.x);
                let y = state.start.y.min(local.y);
                let w = (local.x - state.start.x).abs();
                let h = (local.y - state.start.y).abs();
                let marquee_screen = Rect { x, y, w, h };

                let (candidate_id, candidate_rect, candidate_label) = if w >= 6.0 || h >= 6.0 {
                    let cam = rectangle_camera(state.start, local, state.viewport, state.view);
                    let id = best_fit(cam, &self.entries);
                    if let Some(entry) = self.entries.get(&id) {
                        let rect = panel_screen_fn(entry.rect, camera.value);
                        let label = label_fn(&id);
                        (Some(id), Some(rect), label)
                    } else {
                        (None, None, String::new())
                    }
                } else {
                    (None, None, String::new())
                };

                if let Some(m) = &mut self.marquee {
                    m.last = local;
                    m.marquee_screen = marquee_screen;
                    m.candidate_id = candidate_id;
                    m.candidate_rect = candidate_rect;
                    m.candidate_label = candidate_label;
                }
            }
            FreeDragMode::Pan => {
                if let Some(m) = &mut self.marquee {
                    m.last = local;
                }
                self.zoom_at(
                    1.0,
                    local,
                    Point { x: dx, y: dy },
                    state.viewport,
                    camera,
                    panel_screen_fn,
                );
            }
            FreeDragMode::Scale => {
                if let Some(m) = &mut self.marquee {
                    m.last = local;
                }
                let factor = ((dy - dx) * 6e-3).exp();
                self.zoom_at(
                    factor,
                    state.start,
                    Point::default(),
                    state.viewport,
                    camera,
                    panel_screen_fn,
                );
            }
        }
    }

    pub fn finish_free_drag(
        &mut self,
        doc: &LayoutDocument,
        commit: bool,
        now_ms: f64,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        let Some(state) = self.marquee.take() else {
            return;
        };
        self.suppress_clicks_until_ms = now_ms + 250.0;
        if !commit {
            self.end_gesture();
            self.retarget(camera, reduced);
            return;
        }
        match state.mode {
            FreeDragMode::Rect => {
                let candidate = state.candidate_id;
                self.end_gesture();
                if let Some(id) = candidate {
                    self.focus(doc, Some(&id), true, camera, reduced);
                }
            }
            FreeDragMode::Pan | FreeDragMode::Scale => {
                self.finish_gesture(doc, camera, reduced);
            }
        }
    }

    pub fn cancel_gestures(
        &mut self,
        doc: &LayoutDocument,
        now_ms: f64,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        if self.marquee.is_some() {
            self.finish_free_drag(doc, false, now_ms, camera, reduced);
        }
        self.end_gesture();
    }
}
