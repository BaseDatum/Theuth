//! Per-view runtime controller & close guards mirroring `src/runtime/view.ts` 1:1.
//! Owned by lane `trellis-model`.

use std::sync::Arc;

use crate::model::{Size, ViewBadge, ViewState};

/// Close guard closure; returning `false` vetoes closing the view unless `force = true`.
pub type CloseGuard = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum ViewEvent {
    Resize(Size),
    Visibility(bool),
    Focus(bool),
    Interactive(bool),
    Scale(f64),
    Change(ViewState),
}

#[derive(Clone)]
pub struct ViewController {
    pub id: String,
    pub view_type: String,
    pub state: ViewState,
    pub cached_layout: Option<(f64, f64)>,
    pub cached_size: Option<Size>,
    pub cached_scale: f64,
    guards: Vec<(u64, CloseGuard)>,
    next_guard_id: u64,
}

impl ViewController {
    pub fn new(id: String, view_type: String, initial: ViewState) -> Self {
        Self {
            id,
            view_type,
            state: initial,
            cached_layout: None,
            cached_size: None,
            cached_scale: 1.0,
            guards: Vec::new(),
            next_guard_id: 1,
        }
    }

    pub fn add_close_guard(&mut self, guard: CloseGuard) -> u64 {
        todo!("trellis-model: ViewController::add_close_guard")
    }

    pub fn remove_close_guard(&mut self, token: u64) {
        todo!("trellis-model: ViewController::remove_close_guard")
    }

    pub fn can_close(&self) -> bool {
        todo!("trellis-model: ViewController::can_close")
    }

    /// Apply a state patch and return all emitted `ViewEvent`s for changed fields only.
    pub fn update(&mut self, next: ViewState) -> Vec<ViewEvent> {
        todo!("trellis-model: ViewController::update")
    }

    pub fn set_badge(&mut self, badge: Option<ViewBadge>) {
        self.state.badge = badge;
    }
}
