//! Per-view runtime controller, close guards, view-rule resolution, and LIFO cleanup utilities
//! mirroring `@danfessler/trellis` `src/runtime/view.ts` and `src/runtime/lifetime.ts` 1:1.
//! Owned by lane `trellis-model`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::model::{
    FloatingLayer, OpenOptions, Region, ReusePolicy, Size, ViewBadge, ViewRules, ViewState,
    ViewTypeDefinition,
};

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

impl fmt::Debug for ViewController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewController")
            .field("id", &self.id)
            .field("view_type", &self.view_type)
            .field("state", &self.state)
            .field("cached_layout", &self.cached_layout)
            .field("cached_size", &self.cached_size)
            .field("cached_scale", &self.cached_scale)
            .field("guards_count", &self.guards.len())
            .finish()
    }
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
        let token = self.next_guard_id;
        self.next_guard_id = self.next_guard_id.wrapping_add(1).max(1);
        self.guards.push((token, guard));
        token
    }

    pub fn remove_close_guard(&mut self, token: u64) {
        self.guards.retain(|(id, _)| *id != token);
    }

    pub fn can_close(&self) -> bool {
        for (_, guard) in &self.guards {
            if !guard() {
                return false;
            }
        }
        true
    }

    /// Apply a state patch and return all emitted `ViewEvent`s for changed fields only.
    pub fn update(&mut self, next: ViewState) -> Vec<ViewEvent> {
        if self.state == next {
            return Vec::new();
        }
        let prev = std::mem::replace(&mut self.state, next);
        let mut events = Vec::new();

        if self.state.size.width != prev.size.width || self.state.size.height != prev.size.height {
            events.push(ViewEvent::Resize(self.state.size));
        }
        if self.state.visible != prev.visible {
            events.push(ViewEvent::Visibility(self.state.visible));
        }
        if self.state.focused != prev.focused {
            events.push(ViewEvent::Focus(self.state.focused));
        }
        if self.state.interactive != prev.interactive {
            events.push(ViewEvent::Interactive(self.state.interactive));
        }
        if self.state.scale != prev.scale {
            events.push(ViewEvent::Scale(self.state.scale));
        }
        events.push(ViewEvent::Change(self.state.clone()));
        events
    }

    pub fn set_badge(&mut self, badge: Option<ViewBadge>) {
        self.state.badge = badge;
    }

    pub fn dispose(&mut self) {
        self.guards.clear();
    }
}

/// Resolve the effective [`ViewRules`] for `view_type`, falling back to Trellis defaults
/// (`closable: true`, all regions allowed, interactive scaling, always tabbar) if unregistered.
pub fn resolve_view_rules(
    types: &BTreeMap<String, ViewTypeDefinition>,
    view_type: &str,
) -> ViewRules {
    types
        .get(view_type)
        .map(|def| def.rules.clone())
        .unwrap_or_default()
}

/// Whether a view of `view_type` may be placed in `region` given the workspace's floating config.
pub fn is_region_allowed(
    types: &BTreeMap<String, ViewTypeDefinition>,
    view_type: &str,
    region: Region,
    floating: Option<FloatingLayer>,
) -> bool {
    let allow = types
        .get(view_type)
        .map(|def| def.rules.allow)
        .unwrap_or_default();
    match region {
        Region::Stage => allow.stage,
        Region::Side => allow.side,
        Region::Floating => allow.floating && floating.is_some(),
    }
}

/// Whether a view of `view_type` can be closed by the user (defaults to `true`).
pub fn is_view_closable(
    types: &BTreeMap<String, ViewTypeDefinition>,
    view_type: &str,
) -> bool {
    types
        .get(view_type)
        .map(|def| def.rules.closable)
        .unwrap_or(true)
}

/// Resolve the effective [`ReusePolicy`] for `open()` (`opts.reuse`, else `Type` if singleton,
/// else `None`), mirroring `workspace.ts`.
pub fn effective_reuse_policy(
    types: &BTreeMap<String, ViewTypeDefinition>,
    view_type: &str,
    opts: &OpenOptions,
) -> ReusePolicy {
    if let Some(policy) = opts.reuse {
        return policy;
    }
    if types.get(view_type).is_some_and(|def| def.rules.singleton) {
        ReusePolicy::Type
    } else {
        ReusePolicy::None
    }
}

/// LIFO cleanup registry mirroring `Lifetime::add` / `dispose` in `src/runtime/lifetime.ts`.
#[derive(Default)]
pub struct CleanupList {
    disposed: bool,
    cleanups: Vec<Box<dyn FnOnce() + Send>>,
}

impl CleanupList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn disposed(&self) -> bool {
        self.disposed
    }

    pub fn add(&mut self, cleanup: impl FnOnce() + Send + 'static) {
        if self.disposed {
            cleanup();
        } else {
            self.cleanups.push(Box::new(cleanup));
        }
    }

    pub fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        for cleanup in self.cleanups.drain(..).rev() {
            cleanup();
        }
    }
}

impl Drop for CleanupList {
    fn drop(&mut self) {
        self.dispose();
    }
}
