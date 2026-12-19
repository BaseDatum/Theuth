//! Core `Workspace` runtime coordinator and `workspace_view` entry point mirroring
//! `@danfessler/trellis` `src/runtime/workspace.ts` 1:1.
//! Owned by lane `trellis-layout-resize`.

use std::collections::{BTreeMap, HashMap, HashSet};

use rune::{Cx, El, KeyEvent};

use crate::dnd::DragController;
use crate::keymap::Command;
use crate::layout::Entry;
use crate::menu::MenuState;
use crate::model::{
    FloatingLayer, LayoutDocument, OpenOptions, PanelNode, Params, Placement, Point, Rect, Region,
    Size, ViewBadge, ViewInfo, ViewPlacement, ViewRenderer, WorkspaceEvent, WorkspaceOptions,
    WorkspaceSnapshot,
};
use crate::motion::{EnteringPanel, LayoutTween, LeavingPanel, RectSpring};
use crate::navigation::Navigator;
use crate::persist::StorageBackend;
use crate::popout_hooks::PopoutHook;
use crate::resize::{BoundaryDrag, FloatResizeSession};
use crate::style::ThemeTokens;
use crate::view::ViewController;

pub const DEFAULT_FLOAT_SIZE: Size = Size { width: 560.0, height: 400.0 };
pub const FRAME_ONLY_SIZE: Size = Size { width: 160.0, height: 64.0 };
pub const PANEL_MIN_WIDTH: f64 = 80.0;
pub const FREE_MIN_SIZE: Size = Size { width: 480.0, height: 320.0 };

/// Accessor pair letting `trellis` mutate its embedded [`Workspace`] inside any host app state `S`
/// without `trellis` knowing anything about `S`.
#[derive(Clone, Copy)]
pub struct WorkspaceAccess<S: 'static> {
    pub get: fn(&S) -> &Workspace,
    pub get_mut: fn(&mut S) -> &mut Workspace,
}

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
}

impl Workspace {
    pub fn new(options: WorkspaceOptions, initial: Option<LayoutDocument>) -> Self {
        todo!("trellis-layout-resize: Workspace::new")
    }

    pub fn with_storage(mut self, storage: Box<dyn StorageBackend>) -> Self {
        self.storage = Some(storage);
        self
    }

    pub fn resolved_tokens(&self) -> ThemeTokens {
        crate::style::resolve_tokens(
            self.options.theme,
            self.is_dark,
            self.options.tokens.as_ref(),
            self.forced_colors,
        )
    }

    pub fn set_viewport(&mut self, width: f64, height: f64) {
        todo!("trellis-layout-resize: Workspace::set_viewport")
    }

    pub fn open(&mut self, view_type: &str, opts: OpenOptions) -> Result<ViewInfo, String> {
        todo!("trellis-layout-resize: Workspace::open")
    }

    pub fn close(&mut self, view_id: &str, force: bool) -> bool {
        todo!("trellis-layout-resize: Workspace::close")
    }

    pub fn focus(&mut self, id: &str) {
        todo!("trellis-layout-resize: Workspace::focus")
    }

    pub fn select(&mut self, view_id: &str) {
        todo!("trellis-layout-resize: Workspace::select")
    }

    pub fn hide(&mut self, id: &str, toward: Option<Rect>) {
        todo!("trellis-layout-resize: Workspace::hide")
    }

    pub fn restore(&mut self, panel_id: &str, from: Option<Rect>) {
        todo!("trellis-layout-resize: Workspace::restore")
    }

    pub fn float(&mut self, id: &str, rect: Option<Rect>) {
        todo!("trellis-layout-resize: Workspace::float")
    }

    pub fn dock(&mut self, id: &str, target: Placement) {
        todo!("trellis-layout-resize: Workspace::dock")
    }

    pub fn toggle_dock(&mut self, id: &str) {
        todo!("trellis-layout-resize: Workspace::toggle_dock")
    }

    pub fn set_title(&mut self, view_id: &str, title: String) {
        todo!("trellis-layout-resize: Workspace::set_title")
    }

    pub fn set_params(&mut self, view_id: &str, patch: Params) {
        todo!("trellis-layout-resize: Workspace::set_params")
    }

    pub fn set_badge(&mut self, view_id: &str, badge: Option<ViewBadge>) {
        todo!("trellis-layout-resize: Workspace::set_badge")
    }

    pub fn run_command(&mut self, command: Command) {
        todo!("trellis-layout-resize: Workspace::run_command")
    }

    pub fn handle_key(&mut self, event: &KeyEvent, in_text_input: bool) -> bool {
        todo!("trellis-layout-resize: Workspace::handle_key")
    }

    pub fn get_document(&self) -> LayoutDocument {
        todo!("trellis-layout-resize: Workspace::get_document")
    }

    pub fn set_document(&mut self, next: LayoutDocument, animate: bool) {
        todo!("trellis-layout-resize: Workspace::set_document")
    }

    pub fn reset(&mut self, default_doc: LayoutDocument) {
        todo!("trellis-layout-resize: Workspace::reset")
    }

    pub fn views(&self, filter_type: Option<&str>) -> Vec<ViewInfo> {
        todo!("trellis-layout-resize: Workspace::views")
    }

    pub fn view_info(&self, view_id: &str) -> Option<ViewInfo> {
        todo!("trellis-layout-resize: Workspace::view_info")
    }

    pub fn snapshot(&self) -> WorkspaceSnapshot {
        todo!("trellis-layout-resize: Workspace::snapshot")
    }

    pub fn region_of(&self, panel_id: &str) -> Region {
        todo!("trellis-layout-resize: Workspace::region_of")
    }

    pub fn placement_of(&self, view_id: &str) -> ViewPlacement {
        todo!("trellis-layout-resize: Workspace::placement_of")
    }

    pub fn title_of(&self, view_id: &str) -> String {
        todo!("trellis-layout-resize: Workspace::title_of")
    }

    pub fn allowed(&self, view_ids: &[String], region: Region) -> bool {
        todo!("trellis-layout-resize: Workspace::allowed")
    }

    pub fn to_screen(&self, world: Rect) -> Rect {
        todo!("trellis-layout-resize: Workspace::to_screen")
    }

    pub fn from_screen(&self, screen: Point) -> Point {
        todo!("trellis-layout-resize: Workspace::from_screen")
    }

    pub fn panel_screen(&self, world: Rect) -> Rect {
        todo!("trellis-layout-resize: Workspace::panel_screen")
    }

    pub fn from_screen_rect(&self, screen: Rect) -> Rect {
        todo!("trellis-layout-resize: Workspace::from_screen_rect")
    }

    pub fn drain_events(&mut self) -> Vec<WorkspaceEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// Advance springs, layout tween, hide/restore transitions, and drag compacting.
    /// Returns `true` while motion is active and another animation frame is required.
    pub fn tick(&mut self, now_ms: f64) -> bool {
        todo!("trellis-layout-resize: Workspace::tick")
    }

    pub fn sync(&mut self) {
        todo!("trellis-layout-resize: Workspace::sync")
    }

    pub fn commit(&mut self, next: LayoutDocument, animate: bool) {
        todo!("trellis-layout-resize: Workspace::commit")
    }

    pub fn find_panel(&self, panel_id: &str) -> Option<PanelNode> {
        todo!("trellis-layout-resize: Workspace::find_panel")
    }

    pub fn toggle_frame(&mut self, panel_id: &str) -> bool {
        todo!("trellis-layout-resize: Workspace::toggle_frame")
    }

    pub fn is_moving(&self) -> bool {
        self.camera.moving()
            || self.tween.active()
            || self.dragger.active()
            || self.nav.gesture_active
            || !self.leaving.is_empty()
            || !self.entering.is_empty()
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
    todo!("trellis-layout-resize: workspace_view")
}
