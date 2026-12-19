//! Camera navigation, framing, maximize, history, overview, saved framings, marquee, and
//! free-navigation zoom/pan gestures mirroring `src/runtime/navigation.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::HashMap;

use crate::layout::{Entry, LayoutMetrics};
use crate::model::{Framing, LayoutDocument, NavigationState, Point, Rect};
use crate::motion::RectSpring;
use crate::spatial::{MaximizeSession, Visit};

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
    pub fn sync(
        &mut self,
        doc: &LayoutDocument,
        metrics: Option<&LayoutMetrics<'_>>,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        todo!("trellis-layout-resize: Navigator::sync")
    }

    pub fn focus(
        &mut self,
        doc: &LayoutDocument,
        id: Option<&str>,
        record: bool,
        camera: &mut RectSpring,
        reduced: bool,
    ) -> bool {
        todo!("trellis-layout-resize: Navigator::focus")
    }

    pub fn toggle(
        &mut self,
        doc: &LayoutDocument,
        id: &str,
        camera: &mut RectSpring,
        reduced: bool,
    ) -> bool {
        todo!("trellis-layout-resize: Navigator::toggle")
    }

    pub fn step_out(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        todo!("trellis-layout-resize: Navigator::step_out")
    }

    pub fn step_in(
        &mut self,
        doc: &LayoutDocument,
        point: Point,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        todo!("trellis-layout-resize: Navigator::step_in")
    }

    pub fn back(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        todo!("trellis-layout-resize: Navigator::back")
    }

    pub fn forward(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        todo!("trellis-layout-resize: Navigator::forward")
    }

    pub fn overview(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        todo!("trellis-layout-resize: Navigator::overview")
    }

    pub fn toggle_overview(&mut self, doc: &LayoutDocument, camera: &mut RectSpring, reduced: bool) {
        todo!("trellis-layout-resize: Navigator::toggle_overview")
    }

    pub fn frame_leaves_or_id(
        &mut self,
        doc: &LayoutDocument,
        ids: &[String],
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        todo!("trellis-layout-resize: Navigator::frame_leaves_or_id")
    }

    pub fn ensure_visible(
        &mut self,
        doc: &LayoutDocument,
        panel_id: &str,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        todo!("trellis-layout-resize: Navigator::ensure_visible")
    }

    pub fn include(
        &mut self,
        doc: &LayoutDocument,
        ids: &[String],
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        todo!("trellis-layout-resize: Navigator::include")
    }

    pub fn save_framing(&mut self, doc: &LayoutDocument, name: &str) -> Option<Framing> {
        todo!("trellis-layout-resize: Navigator::save_framing")
    }

    pub fn go_framing(
        &mut self,
        doc: &LayoutDocument,
        framing_id: &str,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        todo!("trellis-layout-resize: Navigator::go_framing")
    }

    pub fn remove_framing(&mut self, framing_id: &str) {
        todo!("trellis-layout-resize: Navigator::remove_framing")
    }

    pub fn can_go_back(&self) -> bool {
        self.visit_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.visit_index + 1 < self.visits.len()
    }

    pub fn serialize(&self) -> NavigationState {
        todo!("trellis-layout-resize: Navigator::serialize")
    }

    pub fn restore(
        &mut self,
        doc: &LayoutDocument,
        nav: Option<&NavigationState>,
        camera: &mut RectSpring,
        reduced: bool,
    ) {
        todo!("trellis-layout-resize: Navigator::restore")
    }
}
