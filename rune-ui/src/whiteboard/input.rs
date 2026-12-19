//! Whiteboard pointer routing, shared transient canvas runtime, snap guides,
//! live-overlay shape builders, inline editor widget, and keyboard controller.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/input.ts`
//! and the keyboard/gesture controller in `Canvas.tsx`.
//! Owned by lane `whiteboard-canvas`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{
    Color, Cursor, El, Key, KeyEvent, LineCap, LineJoin, Live, LiveShape, PointerButton,
    PointerKind as RunePointerKind, Shape, StrokeStyle, TextStyle, Tx, el, row, text,
};
use rune_kit::node_graph::{PortSide, cubic_bezier_controls, eval_cubic};

use crate::app::State;
use crate::theme::Tok;

use super::fit;
use super::geom::{screen_to_world, world_to_screen};
use super::lasso;
use super::model::{
    Board, Card, CardKind, CardState, Frame, FrameColour, InkColour, InkStroke, InkTool, Link,
    Port, Viewport,
};
use super::{OpenBoardState, WhiteboardTool, ops};

// ── Constants (exact parity with input.ts & Canvas.tsx) ─────────────────────

pub const PALM_MS: f64 = 500.0;
pub const TAP_MS: f64 = 300.0;
pub const TAP_SLOP: f64 = 12.0;
pub const MENU_SLOP: f64 = 4.0;
pub const ERASER_PX: f64 = 12.0;

pub const MIN_ZOOM: f64 = 0.08;
pub const MAX_ZOOM: f64 = 4.0;
pub const GRID_STEP: f64 = 24.0;
pub const SNAP_PX: f64 = 6.0;
pub const CULL_MARGIN_PX: f64 = 320.0;

pub const CARD_MIN_W: f64 = 80.0;
pub const CARD_MIN_H: f64 = 60.0;
pub const FRAME_MIN_W: f64 = 160.0;
pub const FRAME_MIN_H: f64 = 120.0;

const MAX_UNDO_SNAPSHOTS: usize = 80;

static NEXT_LOCAL_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_id(prefix: &str) -> String {
    let n = NEXT_LOCAL_ID.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{n}")
}

// ── input.ts pure routing & gesture helpers ─────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Mouse,
    Pen,
    Touch,
}

impl From<RunePointerKind> for PointerKind {
    fn from(k: RunePointerKind) -> Self {
        match k {
            RunePointerKind::Pen => Self::Pen,
            RunePointerKind::Touch => Self::Touch,
            _ => Self::Mouse,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerRoute {
    Ink,
    Erase,
    Lasso,
    Pan,
    Select,
    Ignore,
}

#[derive(Clone, Copy, Debug)]
pub struct RouteState {
    pub tool: WhiteboardTool,
    pub hand_override: bool,
    pub pen_active: bool,
    pub last_pen_up_ms: f64,
}

/// Returns `true` while palm rejection suppresses touch input after stylus contact.
pub fn palm_active(now_ms: f64, pen_active: bool, last_pen_up_ms: f64) -> bool {
    pen_active || (now_ms - last_pen_up_ms) < PALM_MS
}

/// Route a pointer-down event to an interaction mode (exact match with `input.ts`).
pub fn route_pointer(
    kind: PointerKind,
    button: PointerButton,
    barrel_eraser: bool,
    now_ms: f64,
    st: &RouteState,
) -> PointerRoute {
    if button == PointerButton::Middle {
        return PointerRoute::Pan;
    }
    if kind == PointerKind::Touch && palm_active(now_ms, st.pen_active, st.last_pen_up_ms) {
        return PointerRoute::Ignore;
    }
    if st.hand_override {
        return PointerRoute::Pan;
    }
    if kind == PointerKind::Pen {
        if barrel_eraser {
            return PointerRoute::Erase;
        }
        return match st.tool {
            WhiteboardTool::Eraser => PointerRoute::Erase,
            WhiteboardTool::Hand | WhiteboardTool::Link => PointerRoute::Select,
            WhiteboardTool::Lasso => PointerRoute::Lasso,
            WhiteboardTool::Pen | WhiteboardTool::FineLiner | WhiteboardTool::Marker => {
                PointerRoute::Ink
            }
            _ => PointerRoute::Ink,
        };
    }
    if kind == PointerKind::Touch {
        return match st.tool {
            WhiteboardTool::Pen | WhiteboardTool::FineLiner | WhiteboardTool::Marker => {
                PointerRoute::Ink
            }
            WhiteboardTool::Eraser => PointerRoute::Erase,
            WhiteboardTool::Lasso => PointerRoute::Lasso,
            _ => PointerRoute::Pan,
        };
    }
    match st.tool {
        WhiteboardTool::Hand => PointerRoute::Pan,
        WhiteboardTool::Pen | WhiteboardTool::FineLiner | WhiteboardTool::Marker => {
            PointerRoute::Ink
        }
        WhiteboardTool::Eraser => PointerRoute::Erase,
        WhiteboardTool::Lasso => PointerRoute::Lasso,
        WhiteboardTool::Select | WhiteboardTool::Frame | WhiteboardTool::Link => {
            PointerRoute::Select
        }
    }
}

/// Does a held press whose pointer moved `(dx, dy)` screen px since it went down still open its menu?
/// Exact parity with React `input.ts` (`Math.hypot(dx, dy) < MENU_SLOP`).
pub fn menu_opens(dx: f64, dy: f64) -> bool {
    dx.hypot(dy) < MENU_SLOP
}

/// Where a drag starts: the canvas (`Pane`), a card's title bar / caption (`Header`),
/// or a card's body (`Body`). Exact parity with React `input.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragFrom {
    Pane,
    Header,
    Body,
}

/// What a drag does once it passes the drag threshold (`input.ts` `DragIntent`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragIntent {
    Pan,
    Move,
    Marquee,
    Lasso,
    Frame,
}

/// Resolve drag intent from hit target, active tool, modifiers, button (`1` = middle), and
/// selection state. Exact parity with React `input.ts:108-116` (`dragIntent`).
///
/// - Space held, middle button (`button == 1`), and Hand pan everywhere (selected cards included).
/// - On the empty canvas (`Pane`): Lasso tool lassos, Frame tool draws a frame, otherwise plain
///   drag pans and Shift-drag draws a marquee.
/// - On a card: `Header` moves the card; `Body` moves it when already selected and pans the board
///   when unselected.
pub fn drag_intent(
    from: DragFrom,
    tool: WhiteboardTool,
    space: bool,
    button: u8,
    shift: bool,
    selected: bool,
) -> DragIntent {
    if space || button == 1 || tool == WhiteboardTool::Hand {
        return DragIntent::Pan;
    }
    if from == DragFrom::Pane {
        return match tool {
            WhiteboardTool::Lasso => DragIntent::Lasso,
            WhiteboardTool::Frame => DragIntent::Frame,
            _ => {
                if shift {
                    DragIntent::Marquee
                } else {
                    DragIntent::Pan
                }
            }
        };
    }
    if from == DragFrom::Header || selected {
        DragIntent::Move
    } else {
        DragIntent::Pan
    }
}

/// Accumulates world-space stroke samples `[x, y, pressure]`, deduplicating tiny jitters.
#[derive(Clone, Debug, Default)]
pub struct StrokeSamples {
    pts: Vec<[f64; 3]>,
}

impl StrokeSamples {
    pub fn new() -> Self {
        Self { pts: Vec::new() }
    }

    pub fn push(&mut self, wx: f64, wy: f64, pressure: f64) {
        let p = pressure.clamp(0.1, 1.0);
        if let Some(last) = self.pts.last() {
            let dx = wx - last[0];
            let dy = wy - last[1];
            if dx * dx + dy * dy < 0.25 {
                return;
            }
        }
        self.pts.push([wx, wy, p]);
    }

    pub fn points(&self) -> &[[f64; 3]] {
        &self.pts
    }

    pub fn into_points(self) -> Vec<[f64; 3]> {
        self.pts
    }

    pub fn clear(&mut self) {
        self.pts.clear();
    }
}

/// Multi-finger tap detector (2-finger undo, 3-finger redo) matching `input.ts`.
#[derive(Clone, Debug, Default)]
pub struct MultiTap {
    start_ms: f64,
    peak_fingers: usize,
    active: HashMap<u64, (f64, f64)>,
    cancelled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultiTapAction {
    Undo,
    Redo,
}

impl MultiTap {
    pub fn on_down(&mut self, id: u64, x: f64, y: f64, now_ms: f64) {
        if self.active.is_empty() {
            self.start_ms = now_ms;
            self.peak_fingers = 0;
            self.cancelled = false;
        }
        self.active.insert(id, (x, y));
        self.peak_fingers = self.peak_fingers.max(self.active.len());
    }

    pub fn on_move(&mut self, id: u64, x: f64, y: f64) {
        if let Some(&(sx, sy)) = self.active.get(&id) {
            let dx = x - sx;
            let dy = y - sy;
            if dx * dx + dy * dy > TAP_SLOP * TAP_SLOP {
                self.cancelled = true;
            }
        }
    }

    pub fn on_up(&mut self, id: u64, now_ms: f64) -> Option<MultiTapAction> {
        self.active.remove(&id);
        if !self.active.is_empty() {
            return None;
        }
        if self.cancelled || (now_ms - self.start_ms) > TAP_MS {
            return None;
        }
        match self.peak_fingers {
            2 => Some(MultiTapAction::Undo),
            3 => Some(MultiTapAction::Redo),
            _ => None,
        }
    }
}

// ── Resize handles, snap guides, inline editing, and active gestures ────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeHandle {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl ResizeHandle {
    pub const ALL: [ResizeHandle; 8] = [
        ResizeHandle::NW,
        ResizeHandle::N,
        ResizeHandle::NE,
        ResizeHandle::E,
        ResizeHandle::SE,
        ResizeHandle::S,
        ResizeHandle::SW,
        ResizeHandle::W,
    ];

    pub fn key_suffix(self) -> &'static str {
        match self {
            ResizeHandle::N => "n",
            ResizeHandle::S => "s",
            ResizeHandle::E => "e",
            ResizeHandle::W => "w",
            ResizeHandle::NE => "ne",
            ResizeHandle::NW => "nw",
            ResizeHandle::SE => "se",
            ResizeHandle::SW => "sw",
        }
    }

    pub fn cursor(self) -> Cursor {
        match self {
            ResizeHandle::N | ResizeHandle::S => Cursor::ResizeNs,
            ResizeHandle::E | ResizeHandle::W => Cursor::ResizeEw,
            ResizeHandle::NW | ResizeHandle::SE => Cursor::ResizeNwse,
            ResizeHandle::NE | ResizeHandle::SW => Cursor::ResizeNesw,
        }
    }

    /// Apply a world-space delta `(dx, dy)` to `[x, y, w, h]` respecting minimum size.
    pub fn apply(self, orig: [f64; 4], dx: f64, dy: f64, min_w: f64, min_h: f64) -> [f64; 4] {
        let [mut x, mut y, mut w, mut h] = orig;
        match self {
            ResizeHandle::E | ResizeHandle::NE | ResizeHandle::SE => {
                w = (orig[2] + dx).max(min_w);
            }
            ResizeHandle::W | ResizeHandle::NW | ResizeHandle::SW => {
                let right = orig[0] + orig[2];
                w = (orig[2] - dx).max(min_w);
                x = right - w;
            }
            ResizeHandle::N | ResizeHandle::S => {}
        }
        match self {
            ResizeHandle::S | ResizeHandle::SE | ResizeHandle::SW => {
                h = (orig[3] + dy).max(min_h);
            }
            ResizeHandle::N | ResizeHandle::NE | ResizeHandle::NW => {
                let bottom = orig[1] + orig[3];
                h = (orig[3] - dy).max(min_h);
                y = bottom - h;
            }
            ResizeHandle::E | ResizeHandle::W => {}
        }
        [x, y, w, h]
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SnapGuide {
    Vertical { x: f64, y0: f64, y1: f64 },
    Horizontal { y: f64, x0: f64, x1: f64 },
}

#[derive(Clone, Debug)]
pub struct QuickConnectMenu {
    pub from_card_id: String,
    pub from_port: Port,
    pub world_xy: (f64, f64),
    pub screen_xy: (f32, f32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineEditTarget {
    CardBody { card_id: String },
    CardTitle { card_id: String },
    FrameTitle { frame_id: String },
    LinkLabel { link_id: String },
    DimCard { card_id: String },
    DimSelection,
}

#[derive(Clone, Debug)]
pub struct InlineEditSession {
    pub target: InlineEditTarget,
    pub draft: String,
    pub cursor: usize,
    pub multiline: bool,
    pub select_all: bool,
}

impl InlineEditSession {
    pub fn new(target: InlineEditTarget, initial: String, multiline: bool) -> Self {
        let cursor = initial.len();
        Self {
            target,
            draft: initial,
            cursor,
            multiline,
            select_all: !multiline,
        }
    }

    pub fn focus_key(&self, doc_id: &str) -> String {
        match &self.target {
            InlineEditTarget::CardBody { card_id } => format!("wb:{doc_id}:edit:body:{card_id}"),
            InlineEditTarget::CardTitle { card_id } => format!("wb:{doc_id}:edit:title:{card_id}"),
            InlineEditTarget::FrameTitle { frame_id } => {
                format!("wb:{doc_id}:edit:frame:{frame_id}")
            }
            InlineEditTarget::LinkLabel { link_id } => format!("wb:{doc_id}:edit:link:{link_id}"),
            InlineEditTarget::DimCard { card_id } => format!("wb:{doc_id}:edit:dim:{card_id}"),
            InlineEditTarget::DimSelection => format!("wb:{doc_id}:edit:dim-multi"),
        }
    }

    fn clamp_cursor(&mut self) {
        self.cursor = self.cursor.min(self.draft.len());
        while self.cursor > 0 && !self.draft.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
    }

    fn prev_char_boundary(&self, idx: usize) -> usize {
        if idx == 0 {
            return 0;
        }
        let mut i = idx - 1;
        while i > 0 && !self.draft.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn next_char_boundary(&self, idx: usize) -> usize {
        if idx >= self.draft.len() {
            return self.draft.len();
        }
        let mut i = idx + 1;
        while i < self.draft.len() && !self.draft.is_char_boundary(i) {
            i += 1;
        }
        i
    }
}

#[derive(Clone, Debug, Default)]
pub enum ActiveGesture {
    #[default]
    None,
    Pan {
        start_vp: Viewport,
        start_screen: (f64, f64),
    },
    CardDrag {
        card_ids: Vec<String>,
        frame_ids: Vec<String>,
        start_world: (f64, f64),
        orig_bounds: [f64; 4],
        last_delta: (f64, f64),
        moved: bool,
    },
    FrameDrag {
        frame_id: String,
        contained_cards: Vec<String>,
        start_world: (f64, f64),
        last_delta: (f64, f64),
        moved: bool,
    },
    CardResize {
        card_id: String,
        handle: ResizeHandle,
        start_world: (f64, f64),
        orig: [f64; 4],
        current: [f64; 4],
    },
    FrameResize {
        frame_id: String,
        handle: ResizeHandle,
        start_world: (f64, f64),
        orig: [f64; 4],
        current: [f64; 4],
    },
    Marquee {
        start_world: (f64, f64),
        current_world: (f64, f64),
        additive: bool,
    },
    Lasso {
        points: Vec<(f64, f64)>,
        additive: bool,
    },
    FrameCreate {
        start_world: (f64, f64),
        current_world: (f64, f64),
    },
    LinkDrag {
        from_card_id: String,
        from_port: Port,
        current_world: (f64, f64),
        hover_target: Option<(String, Port)>,
    },
    InkDraw {
        tool: InkTool,
        colour: InkColour,
        width: f64,
        samples: StrokeSamples,
    },
    InkErase {
        erased_ids: BTreeSet<String>,
    },
}

// ── Per-board transient CanvasRuntime (thread-local) ────────────────────────

pub struct CanvasRuntime {
    pub live_pan: Live<[f32; 2]>,
    pub live_zoom: Live<f32>,
    pub live_grid: LiveShape,
    pub live_drag_offset: Live<[f32; 2]>,
    pub live_overlay: LiveShape,
    pub live_wet_ink: LiveShape,
    pub live_hover_dot: LiveShape,

    pub live_vp: Viewport,
    pub committed_vp: Viewport,
    pub view_size: [f32; 2],
    pub canvas_origin: [f32; 2],

    // Cached theme palette (updated every view() from tok(cx) so live shape painters never hardcode colors)
    pub grid_dot_color: Color,
    pub accent_color: Color,
    pub danger_color: Color,
    pub surface_color: Color,
    pub border_color: Color,
    pub ink_palette: [Color; 6],

    pub space_held: bool,
    pub active_gesture: ActiveGesture,
    pub dragging_cards: BTreeSet<String>,
    pub dragging_frames: BTreeSet<String>,
    pub snap_guides: Vec<SnapGuide>,

    pub link_click_from: Option<(String, Port)>,
    pub quick_connect: Option<QuickConnectMenu>,
    pub selected_ink: BTreeSet<String>,
    pub dimmed_reasons: BTreeMap<String, String>,
    pub spotlight_card: Option<String>,
    pub inline_edit: Option<InlineEditSession>,
    pub multi_tap: MultiTap,
    pub pen_active: bool,
    pub last_pen_up_ms: f64,
}

impl CanvasRuntime {
    fn new(vp: Viewport) -> Self {
        Self {
            live_pan: Live::new([vp.x as f32, vp.y as f32]),
            live_zoom: Live::new(vp.zoom as f32),
            live_grid: LiveShape::new(Shape::new()),
            live_drag_offset: Live::new([0.0, 0.0]),
            live_overlay: LiveShape::new(Shape::new()),
            live_wet_ink: LiveShape::new(Shape::new()),
            live_hover_dot: LiveShape::new(Shape::new()),
            live_vp: vp,
            committed_vp: vp,
            view_size: [1200.0, 800.0],
            canvas_origin: [0.0, 0.0],
            grid_dot_color: Color::TRANSPARENT,
            accent_color: Color::TRANSPARENT,
            danger_color: Color::TRANSPARENT,
            surface_color: Color::TRANSPARENT,
            border_color: Color::TRANSPARENT,
            ink_palette: [Color::TRANSPARENT; 6],
            space_held: false,
            active_gesture: ActiveGesture::None,
            dragging_cards: BTreeSet::new(),
            dragging_frames: BTreeSet::new(),
            snap_guides: Vec::new(),
            link_click_from: None,
            quick_connect: None,
            selected_ink: BTreeSet::new(),
            dimmed_reasons: BTreeMap::new(),
            spotlight_card: None,
            inline_edit: None,
            multi_tap: MultiTap::default(),
            pen_active: false,
            last_pen_up_ms: -1e9,
        }
    }

    pub fn sync_theme(&mut self, t: &Tok) {
        self.grid_dot_color = t.border_strong.alpha(0.55);
        self.accent_color = t.fg_accent;
        self.danger_color = t.destructive;
        self.surface_color = t.bg_layer_1;
        self.border_color = t.border_default;
        self.ink_palette = [
            t.fg_primary,
            t.wb_blue,
            t.wb_green,
            t.wb_amber,
            t.wb_red,
            t.wb_violet,
        ];
    }

    pub fn ink_color(&self, colour: InkColour) -> Color {
        let idx = match colour {
            InkColour::Ink => 0,
            InkColour::Blue => 1,
            InkColour::Green => 2,
            InkColour::Amber => 3,
            InkColour::Red => 4,
            InkColour::Violet => 5,
        };
        self.ink_palette[idx]
    }

    pub fn apply_live_viewport(&mut self, vp: Viewport) {
        self.live_vp = vp;
        self.live_pan.set([vp.x as f32, vp.y as f32]);
        self.live_zoom.set(vp.zoom as f32);
        let grid = build_dot_grid_shape(vp, self.view_size, self.grid_dot_color);
        self.live_grid.set(grid);
    }

    pub fn sync_from_committed_viewport(&mut self, vp: Viewport) {
        let changed = (vp.x - self.committed_vp.x).abs() > 1e-4
            || (vp.y - self.committed_vp.y).abs() > 1e-4
            || (vp.zoom - self.committed_vp.zoom).abs() > 1e-5;
        if changed || self.live_grid.rev() == 0 {
            self.committed_vp = vp;
            self.apply_live_viewport(vp);
        }
    }

    pub fn clear_live_overlays(&mut self) {
        self.snap_guides.clear();
        self.live_drag_offset.set([0.0, 0.0]);
        self.dragging_cards.clear();
        self.dragging_frames.clear();
        self.live_overlay.set(Shape::new());
        self.live_wet_ink.set(Shape::new());
    }

    pub fn is_dragging(&self) -> bool {
        !matches!(self.active_gesture, ActiveGesture::None)
    }

    pub fn needs_cull_or_lod_commit(&self) -> bool {
        let lod_changed =
            super::lod::lod_for_zoom(self.live_vp.zoom) != super::lod::lod_for_zoom(self.committed_vp.zoom);
        let pan_dist = (self.live_vp.x - self.committed_vp.x)
            .hypot(self.live_vp.y - self.committed_vp.y);
        lod_changed || pan_dist > CULL_MARGIN_PX * 0.75
    }
}

thread_local! {
    static RUNTIMES: RefCell<HashMap<String, CanvasRuntime>> = RefCell::new(HashMap::new());
    static LAST_ACTIVE_DOC: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn with_runtime<R>(doc_id: &str, default_vp: Viewport, f: impl FnOnce(&mut CanvasRuntime) -> R) -> R {
    RUNTIMES.with(|map| {
        let mut guard = map.borrow_mut();
        let entry = guard
            .entry(doc_id.to_string())
            .or_insert_with(|| CanvasRuntime::new(default_vp));
        f(entry)
    })
}

pub fn set_active_doc(doc_id: &str) {
    LAST_ACTIVE_DOC.with(|cell| {
        *cell.borrow_mut() = Some(doc_id.to_string());
    });
}

pub fn active_doc_id(s: &State) -> Option<String> {
    let last = LAST_ACTIVE_DOC.with(|c| c.borrow().clone());
    if let Some(id) = last {
        if s.whiteboard.open.contains_key(&id) {
            return Some(id);
        }
    }
    s.whiteboard.open.keys().next().cloned()
}

// ── Theme colour mapping for FrameColour / InkColour ────────────────────────

pub fn frame_colour_token(t: &Tok, colour: FrameColour) -> Color {
    match colour {
        FrameColour::Blue => t.wb_blue,
        FrameColour::Green => t.wb_green,
        FrameColour::Amber => t.wb_amber,
        FrameColour::Red => t.wb_red,
        FrameColour::Violet => t.wb_violet,
        FrameColour::Neutral => t.border_strong,
    }
}

pub fn ink_colour_token(t: &Tok, colour: InkColour) -> Color {
    match colour {
        InkColour::Ink => t.fg_primary,
        InkColour::Blue => t.wb_blue,
        InkColour::Green => t.wb_green,
        InkColour::Amber => t.wb_amber,
        InkColour::Red => t.wb_red,
        InkColour::Violet => t.wb_violet,
    }
}

// ── Viewport culling ────────────────────────────────────────────────────────

/// World-space visible rectangle `[min_x, min_y, width, height]` expanded by `CULL_MARGIN_PX`.
pub fn visible_world_rect(vp: Viewport, view_size: [f32; 2]) -> [f64; 4] {
    let w = view_size[0].max(640.0) as f64;
    let h = view_size[1].max(480.0) as f64;
    let (x0, y0) = screen_to_world(vp, -CULL_MARGIN_PX, -CULL_MARGIN_PX);
    let (x1, y1) = screen_to_world(vp, w + CULL_MARGIN_PX, h + CULL_MARGIN_PX);
    [x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()]
}

/// Tight (unexpanded) screen viewport in world space — used for offscreen agent-card detection.
pub fn exact_world_rect(vp: Viewport, view_size: [f32; 2]) -> [f64; 4] {
    let w = view_size[0].max(320.0) as f64;
    let h = view_size[1].max(240.0) as f64;
    let (x0, y0) = screen_to_world(vp, 0.0, 0.0);
    let (x1, y1) = screen_to_world(vp, w, h);
    [x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()]
}

// ── Snap guide computation ──────────────────────────────────────────────────

/// Computes snapped `(dx, dy)` and visible alignment guides against stationary cards.
pub fn compute_snap_guides(
    board: &Board,
    dragging_ids: &BTreeSet<String>,
    orig_bounds: [f64; 4], // [min_x, min_y, max_x, max_y]
    raw_dx: f64,
    raw_dy: f64,
    zoom: f64,
    bypass_snap: bool,
) -> ((f64, f64), Vec<SnapGuide>) {
    if bypass_snap {
        return ((raw_dx, raw_dy), Vec::new());
    }
    let tol = SNAP_PX / zoom.max(MIN_ZOOM);
    let b_min_x = orig_bounds[0] + raw_dx;
    let b_min_y = orig_bounds[1] + raw_dy;
    let b_max_x = orig_bounds[2] + raw_dx;
    let b_max_y = orig_bounds[3] + raw_dy;
    let b_cx = (b_min_x + b_max_x) * 0.5;
    let b_cy = (b_min_y + b_max_y) * 0.5;

    let drag_xs = [b_min_x, b_cx, b_max_x];
    let drag_ys = [b_min_y, b_cy, b_max_y];

    let mut best_dx: Option<(f64, f64, f64, f64)> = None; // (abs_err, snap_delta, line_x, span_y0..y1)
    let mut best_dy: Option<(f64, f64, f64, f64)> = None;
    let mut best_x_span = (b_min_y, b_max_y);
    let mut best_y_span = (b_min_x, b_max_x);

    for card in board.cards.values() {
        if dragging_ids.contains(&card.id) {
            continue;
        }
        let c_xs = [card.x, card.x + card.w * 0.5, card.x + card.w];
        let c_ys = [card.y, card.y + card.h * 0.5, card.y + card.h];

        for &dx_val in &drag_xs {
            for &cx_val in &c_xs {
                let delta = cx_val - dx_val;
                let err = delta.abs();
                if err <= tol && best_dx.map_or(true, |(e, _, _, _)| err < e) {
                    best_dx = Some((err, delta, cx_val, 0.0));
                    best_x_span = (b_min_y.min(card.y) - 16.0, b_max_y.max(card.y + card.h) + 16.0);
                }
            }
        }
        for &dy_val in &drag_ys {
            for &cy_val in &c_ys {
                let delta = cy_val - dy_val;
                let err = delta.abs();
                if err <= tol && best_dy.map_or(true, |(e, _, _, _)| err < e) {
                    best_dy = Some((err, delta, cy_val, 0.0));
                    best_y_span = (b_min_x.min(card.x) - 16.0, b_max_x.max(card.x + card.w) + 16.0);
                }
            }
        }
    }

    let mut guides = Vec::new();
    let final_dx = if let Some((_, delta, line_x, _)) = best_dx {
        guides.push(SnapGuide::Vertical {
            x: line_x,
            y0: best_x_span.0,
            y1: best_x_span.1,
        });
        raw_dx + delta
    } else {
        raw_dx
    };
    let final_dy = if let Some((_, delta, line_y, _)) = best_dy {
        guides.push(SnapGuide::Horizontal {
            y: line_y,
            x0: best_y_span.0,
            x1: best_y_span.1,
        });
        raw_dy + delta
    } else {
        raw_dy
    };

    ((final_dx, final_dy), guides)
}

// ── Live vector shape builders (dot grid, overlays, wet ink, hover dot) ─────

/// Builds the infinite zoom-adaptive dot grid in canvas-local screen coordinates.
pub fn build_dot_grid_shape(vp: Viewport, view_size: [f32; 2], dot_color: Color) -> Shape {
    let w = view_size[0];
    let h = view_size[1];
    if w <= 1.0 || h <= 1.0 || dot_color.a <= 0.0 {
        return Shape::new();
    }
    let mut step = GRID_STEP * vp.zoom.max(MIN_ZOOM);
    while step < 12.0 {
        step *= 2.0;
    }
    while step > 96.0 {
        step *= 0.5;
    }
    let ox = vp.x.rem_euclid(step);
    let oy = vp.y.rem_euclid(step);

    let cols = ((w as f64 / step).ceil() as usize).min(200);
    let rows = ((h as f64 / step).ceil() as usize).min(200);
    let r = (1.15 * vp.zoom.clamp(0.65, 1.35)) as f32;
    let d = r * 2.0;

    let mut shape = Shape::with_capacity(cols.saturating_mul(rows).min(12_000));
    let mut y = oy;
    while y <= h as f64 + step {
        let mut x = ox;
        while x <= w as f64 + step {
            shape = shape.rounded_rect([x as f32 - r, y as f32 - r, d, d], r, dot_color);
            x += step;
        }
        y += step;
    }
    shape
}

/// Builds the live screen-space overlay vector shape for active gestures (marquee, lasso,
/// frame rubberband, resize preview, snap guides, rubberband link Bezier + arrowhead).
pub fn build_overlay_shape(rt: &CanvasRuntime, board: &Board) -> Shape {
    let vp = rt.live_vp;
    let accent = rt.accent_color;
    let mut shape = Shape::new();

    // 1. Snap guide lines
    for guide in &rt.snap_guides {
        match *guide {
            SnapGuide::Vertical { x, y0, y1 } => {
                let (sx, sy0) = world_to_screen(vp, x, y0);
                let (_, sy1) = world_to_screen(vp, x, y1);
                shape = shape.segment(
                    [sx as f32, sy0 as f32],
                    [sx as f32, sy1 as f32],
                    1.0,
                    LineCap::Butt,
                    accent.alpha(0.85),
                );
            }
            SnapGuide::Horizontal { y, x0, x1 } => {
                let (sx0, sy) = world_to_screen(vp, x0, y);
                let (sx1, _) = world_to_screen(vp, x1, y);
                shape = shape.segment(
                    [sx0 as f32, sy as f32],
                    [sx1 as f32, sy as f32],
                    1.0,
                    LineCap::Butt,
                    accent.alpha(0.85),
                );
            }
        }
    }

    // 2. Active gesture vector preview
    match &rt.active_gesture {
        ActiveGesture::Marquee {
            start_world,
            current_world,
            ..
        } => {
            let (x0, y0) = world_to_screen(vp, start_world.0, start_world.1);
            let (x1, y1) = world_to_screen(vp, current_world.0, current_world.1);
            let rx = x0.min(x1) as f32;
            let ry = y0.min(y1) as f32;
            let rw = (x1 - x0).abs() as f32;
            let rh = (y1 - y0).abs() as f32;
            if rw > 1.0 || rh > 1.0 {
                shape = shape.rounded_rect([rx, ry, rw, rh], 4.0, accent.alpha(0.11));
                let pts = [
                    [rx, ry],
                    [rx + rw, ry],
                    [rx + rw, ry + rh],
                    [rx, ry + rh],
                ];
                shape = shape.stroke_with(pts, true, 1.5, LineCap::Square, accent.alpha(0.85));
            }
        }
        ActiveGesture::Lasso { points, .. } => {
            if points.len() >= 2 {
                let screen_pts: Vec<[f32; 2]> = points
                    .iter()
                    .map(|&(wx, wy)| {
                        let (sx, sy) = world_to_screen(vp, wx, wy);
                        [sx as f32, sy as f32]
                    })
                    .collect();
                if screen_pts.len() >= 3 {
                    shape = shape.fill(screen_pts.clone(), accent.alpha(0.10));
                }
                let dash = StrokeStyle::new()
                    .with_cap(LineCap::Round)
                    .with_join(LineJoin::Round)
                    .with_dash_array([6.0, 4.0]);
                shape = shape.stroke_styled(screen_pts, true, 1.75, dash, accent.alpha(0.9));
            }
        }
        ActiveGesture::FrameCreate {
            start_world,
            current_world,
        } => {
            let (x0, y0) = world_to_screen(vp, start_world.0, start_world.1);
            let (x1, y1) = world_to_screen(vp, current_world.0, current_world.1);
            let rx = x0.min(x1) as f32;
            let ry = y0.min(y1) as f32;
            let rw = (x1 - x0).abs() as f32;
            let rh = (y1 - y0).abs() as f32;
            if rw > 2.0 || rh > 2.0 {
                shape = shape.rounded_rect([rx, ry, rw, rh], 16.0, accent.alpha(0.06));
                let pts = [
                    [rx, ry],
                    [rx + rw, ry],
                    [rx + rw, ry + rh],
                    [rx, ry + rh],
                ];
                let dash = StrokeStyle::new()
                    .with_cap(LineCap::Round)
                    .with_join(LineJoin::Round)
                    .with_dash_array([6.0, 5.0]);
                shape = shape.stroke_styled(pts, true, 1.5, dash, accent.alpha(0.75));
            }
        }
        ActiveGesture::CardResize { current, .. } | ActiveGesture::FrameResize { current, .. } => {
            let (x0, y0) = world_to_screen(vp, current[0], current[1]);
            let (x1, y1) = world_to_screen(vp, current[0] + current[2], current[1] + current[3]);
            let rx = x0 as f32;
            let ry = y0 as f32;
            let rw = (x1 - x0).max(1.0) as f32;
            let rh = (y1 - y0).max(1.0) as f32;
            shape = shape.rounded_rect([rx, ry, rw, rh], 10.0, accent.alpha(0.08));
            let pts = [
                [rx, ry],
                [rx + rw, ry],
                [rx + rw, ry + rh],
                [rx, ry + rh],
            ];
            let dash = StrokeStyle::new()
                .with_cap(LineCap::Round)
                .with_join(LineJoin::Round)
                .with_dash_array([5.0, 4.0]);
            shape = shape.stroke_styled(pts, true, 1.75, dash, accent);
        }
        ActiveGesture::LinkDrag {
            from_card_id,
            from_port,
            current_world,
            hover_target,
        } => {
            if let Some(from_card) = board.cards.get(from_card_id) {
                let (fx, fy) = super::link_edge::port_world_pos(from_card, *from_port);
                let (to_world, to_side) = if let Some((tid, tp)) = hover_target {
                    if let Some(tc) = board.cards.get(tid) {
                        (
                            super::link_edge::port_world_pos(tc, *tp),
                            super::link_edge::port_to_side(*tp),
                        )
                    } else {
                        (*current_world, infer_target_side((fx, fy), *current_world))
                    }
                } else {
                    (*current_world, infer_target_side((fx, fy), *current_world))
                };

                let (sx0, sy0) = world_to_screen(vp, fx, fy);
                let (sx1, sy1) = world_to_screen(vp, to_world.0, to_world.1);
                let p0 = [sx0 as f32, sy0 as f32];
                let p3 = [sx1 as f32, sy1 as f32];
                let (c1, c2) = cubic_bezier_controls(
                    p0,
                    super::link_edge::port_to_side(*from_port),
                    p3,
                    to_side,
                );
                let samples = sample_cubic(p0, c1, c2, p3, 28);
                let dash = StrokeStyle::new()
                    .with_cap(LineCap::Round)
                    .with_join(LineJoin::Round)
                    .with_dash_array([6.0, 4.0]);
                shape = shape.stroke_styled(samples, false, 2.0, dash, accent);

                // Arrowhead at end
                let arrow = arrowhead_poly(c2, p3, 9.0, 5.5);
                shape = shape.fill(arrow, accent);

                // Target port snap halo
                if hover_target.is_some() {
                    shape = shape.rounded_rect(
                        [p3[0] - 9.0, p3[1] - 9.0, 18.0, 18.0],
                        9.0,
                        accent.alpha(0.24),
                    );
                }
            }
        }
        _ => {}
    }

    shape
}

/// Builds the screen-space wet ink preview stroke during pen/highlighter drag.
pub fn build_wet_ink_shape(rt: &CanvasRuntime) -> Shape {
    let ActiveGesture::InkDraw {
        tool,
        colour,
        width,
        samples,
    } = &rt.active_gesture
    else {
        return Shape::new();
    };
    let pts = samples.points();
    if pts.is_empty() {
        return Shape::new();
    }
    let vp = rt.live_vp;
    let base = rt.ink_color(*colour);
    let (stroke_color, width_mult) = match tool {
        InkTool::Highlighter => (base.alpha(0.32), 4.5),
        _ => (base, 1.0),
    };
    let w_px = (*width * width_mult * vp.zoom).clamp(1.25, 64.0) as f32;
    if pts.len() == 1 {
        let (sx, sy) = world_to_screen(vp, pts[0][0], pts[0][1]);
        let r = w_px * 0.5;
        return Shape::new().rounded_rect([sx as f32 - r, sy as f32 - r, w_px, w_px], r, stroke_color);
    }
    let screen_pts: Vec<[f32; 2]> = pts
        .iter()
        .map(|p| {
            let (sx, sy) = world_to_screen(vp, p[0], p[1]);
            [sx as f32, sy as f32]
        })
        .collect();
    let style = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round);
    Shape::new().stroke_styled(screen_pts, false, w_px, style, stroke_color)
}

/// Builds the cursor hover ring for Pen, Marker, and Eraser tools.
pub fn build_hover_dot_shape(
    tool: WhiteboardTool,
    screen_xy: [f32; 2],
    ink_size: f32,
    zoom: f64,
    ink_color: Color,
    danger_color: Color,
) -> Shape {
    match tool {
        WhiteboardTool::Pen | WhiteboardTool::FineLiner => {
            let r = ((ink_size as f64 * zoom * 0.5).clamp(2.5, 24.0)) as f32;
            Shape::new().rounded_rect(
                [screen_xy[0] - r, screen_xy[1] - r, r * 2.0, r * 2.0],
                r,
                ink_color.alpha(0.55),
            )
        }
        WhiteboardTool::Marker => {
            let r = ((ink_size as f64 * 4.5 * zoom * 0.5).clamp(5.0, 36.0)) as f32;
            Shape::new().rounded_rect(
                [screen_xy[0] - r, screen_xy[1] - r, r * 2.0, r * 2.0],
                r,
                ink_color.alpha(0.24),
            )
        }
        WhiteboardTool::Eraser => {
            let r = ERASER_PX as f32;
            let mut ring_pts = Vec::with_capacity(24);
            for i in 0..24 {
                let a = (i as f32) * std::f32::consts::TAU / 24.0;
                ring_pts.push([screen_xy[0] + r * a.cos(), screen_xy[1] + r * a.sin()]);
            }
            Shape::new()
                .rounded_rect(
                    [screen_xy[0] - r, screen_xy[1] - r, r * 2.0, r * 2.0],
                    r,
                    danger_color.alpha(0.08),
                )
                .stroke_with(ring_pts, true, 1.25, LineCap::Round, danger_color.alpha(0.75))
        }
        _ => Shape::new(),
    }
}

pub fn sample_cubic(
    p0: [f32; 2],
    c1: [f32; 2],
    c2: [f32; 2],
    p3: [f32; 2],
    steps: usize,
) -> Vec<[f32; 2]> {
    let n = steps.max(4);
    let mut pts = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let t = i as f32 / n as f32;
        pts.push(eval_cubic(p0, c1, c2, p3, t));
    }
    pts
}

pub fn arrowhead_poly(from_tangent: [f32; 2], tip: [f32; 2], len: f32, half_w: f32) -> [[f32; 2]; 3] {
    let dx = tip[0] - from_tangent[0];
    let dy = tip[1] - from_tangent[1];
    let dist = dx.hypot(dy).max(1e-4);
    let ux = dx / dist;
    let uy = dy / dist;
    let px = -uy;
    let py = ux;
    let base = [tip[0] - ux * len, tip[1] - uy * len];
    [
        tip,
        [base[0] + px * half_w, base[1] + py * half_w],
        [base[0] - px * half_w, base[1] - py * half_w],
    ]
}

fn infer_target_side(from: (f64, f64), to: (f64, f64)) -> PortSide {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    if dx.abs() >= dy.abs() {
        if dx >= 0.0 {
            PortSide::Left
        } else {
            PortSide::Right
        }
    } else if dy >= 0.0 {
        PortSide::Top
    } else {
        PortSide::Bottom
    }
}

/// Find the closest card port within `snap_px` screen pixels of `world_xy`, excluding `exclude_card`.
pub fn find_nearest_port(
    board: &Board,
    vp: Viewport,
    world_xy: (f64, f64),
    exclude_card: &str,
    snap_px: f64,
) -> Option<(String, Port)> {
    let max_world = snap_px / vp.zoom.max(MIN_ZOOM);
    let max_d2 = max_world * max_world;
    let mut best: Option<(f64, String, Port)> = None;
    for card in board.cards.values() {
        if card.id == exclude_card {
            continue;
        }
        // Quick bbox reject
        if world_xy.0 < card.x - max_world
            || world_xy.0 > card.x + card.w + max_world
            || world_xy.1 < card.y - max_world
            || world_xy.1 > card.y + card.h + max_world
        {
            continue;
        }
        for port in [Port::North, Port::East, Port::South, Port::West] {
            let (px, py) = super::link_edge::port_world_pos(card, port);
            let d2 = (px - world_xy.0).powi(2) + (py - world_xy.1).powi(2);
            if d2 <= max_d2 && best.as_ref().map_or(true, |(bd, _, _)| d2 < *bd) {
                best = Some((d2, card.id.clone(), port));
            }
        }
    }
    best.map(|(_, id, p)| (id, p))
}

// ── Board mutation & undo/redo helpers ──────────────────────────────────────

pub fn push_undo_snapshot(ob: &mut OpenBoardState) {
    if let Ok(bytes) = serde_json::to_vec(&ob.board) {
        ob.undo_stack.undo_snapshots.push(bytes);
        if ob.undo_stack.undo_snapshots.len() > MAX_UNDO_SNAPSHOTS {
            let excess = ob.undo_stack.undo_snapshots.len() - MAX_UNDO_SNAPSHOTS;
            ob.undo_stack.undo_snapshots.drain(0..excess);
        }
        ob.undo_stack.redo_snapshots.clear();
    }
}

pub fn undo_board(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    ops::undo(s, doc_id, tx)
}

pub fn redo_board(s: &mut State, doc_id: &str, tx: &mut Tx) -> bool {
    ops::redo(s, doc_id, tx)
}

pub fn clear_all_selection(s: &mut State, doc_id: &str) {
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
    }
    with_runtime(doc_id, Viewport::default(), |rt| {
        rt.selected_ink.clear();
        rt.link_click_from = None;
        rt.quick_connect = None;
        rt.spotlight_card = None;
    });
}

/// Delete all selected cards, frames, links (via `ops::delete_selection`) and lassoed ink strokes.
pub fn delete_selected_all(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let ink_to_delete: Vec<String> = with_runtime(doc_id, Viewport::default(), |rt| {
        let ids: Vec<String> = rt.selected_ink.iter().cloned().collect();
        rt.selected_ink.clear();
        rt.link_click_from = None;
        rt.quick_connect = None;
        ids
    });

    let has_board_sel = s.whiteboard.open.get(doc_id).map_or(false, |ob| {
        !ob.selected_cards.is_empty()
            || !ob.selected_frames.is_empty()
            || !ob.selected_links.is_empty()
    });
    if !has_board_sel && ink_to_delete.is_empty() {
        return;
    }

    if !ink_to_delete.is_empty() {
        ops::erase_ink_strokes(s, doc_id, &ink_to_delete, tx);
    }
    if has_board_sel {
        ops::delete_selection(s, doc_id, tx);
    }
}

/// Duplicate currently selected cards via Yjs-synced `ops::duplicate_selection`.
pub fn duplicate_selection(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let _ = ops::duplicate_selection(s, doc_id, tx);
}

/// Nudge selected cards and frames by `(dx, dy)` world units via `ops::move_items`.
pub fn nudge_selection(s: &mut State, doc_id: &str, dx: f64, dy: f64, tx: &mut Tx) {
    let Some((card_ids, frame_ids)) = s.whiteboard.open.get(doc_id).map(|ob| {
        (ob.selected_cards.clone(), ob.selected_frames.clone())
    }) else {
        return;
    };
    if card_ids.is_empty() && frame_ids.is_empty() {
        return;
    }
    ops::move_items(s, doc_id, &card_ids, &frame_ids, dx, dy, tx);
}

/// Commit a card resize `[x, y, w, h]` via Yjs-synced `ops::resize_card`.
pub fn commit_card_resize(s: &mut State, doc_id: &str, card_id: &str, rect: [f64; 4], tx: &mut Tx) {
    ops::resize_card(
        s,
        doc_id,
        card_id,
        rect[0],
        rect[1],
        rect[2].max(CARD_MIN_W),
        rect[3].max(CARD_MIN_H),
        tx,
    );
}

/// Commit a frame resize `[x, y, w, h]` via Yjs-synced `ops::resize_frame`.
pub fn commit_frame_resize(
    s: &mut State,
    doc_id: &str,
    frame_id: &str,
    rect: [f64; 4],
    tx: &mut Tx,
) {
    ops::resize_frame(
        s,
        doc_id,
        frame_id,
        rect[0],
        rect[1],
        rect[2].max(FRAME_MIN_W),
        rect[3].max(FRAME_MIN_H),
        tx,
    );
}

/// Commit a frame drag (moving frame + contained cards) via Yjs-synced `ops::move_items`.
pub fn commit_frame_move(
    s: &mut State,
    doc_id: &str,
    frame_id: &str,
    contained_cards: &[String],
    dx: f64,
    dy: f64,
    tx: &mut Tx,
) {
    if dx.abs() < 1e-4 && dy.abs() < 1e-4 {
        return;
    }
    let card_set: BTreeSet<String> = contained_cards.iter().cloned().collect();
    let frame_set: BTreeSet<String> = BTreeSet::from([frame_id.to_string()]);
    ops::move_items(s, doc_id, &card_set, &frame_set, dx, dy, tx);
}

/// Recompute `frame_id` for moved cards after a card drag finishes.
pub fn recompute_card_frame_membership(s: &mut State, doc_id: &str, card_ids: &[String]) {
    let Some(ob) = s.whiteboard.open.get_mut(doc_id) else {
        return;
    };
    let frames: Vec<Frame> = ob.board.frames.values().cloned().collect();
    for cid in card_ids {
        if let Some(card) = ob.board.cards.get_mut(cid) {
            let best = frames
                .iter()
                .filter(|f| lasso::card_inside_frame(card, f))
                .max_by_key(|f| f.z)
                .map(|f| f.id.clone());
            card.frame_id = best;
        }
    }
}

/// Create a link between two cards, skipping self-links and duplicate edges.
pub fn create_link_if_valid(
    s: &mut State,
    doc_id: &str,
    from_id: &str,
    from_port: Port,
    to_id: &str,
    to_port: Port,
    tx: &mut Tx,
) {
    if from_id == to_id {
        return;
    }
    let duplicate = s.whiteboard.open.get(doc_id).map_or(true, |ob| {
        !ob.board.cards.contains_key(from_id)
            || !ob.board.cards.contains_key(to_id)
            || ob.board.links.values().any(|l| {
                (l.from_id == from_id && l.to_id == to_id)
                    || (l.from_id == to_id && l.to_id == from_id)
            })
    });
    if duplicate {
        return;
    }
    let link = Link {
        id: next_id("link"),
        from_id: from_id.to_string(),
        from_port,
        to_id: to_id.to_string(),
        to_port,
        label: None,
    };
    let lid = link.id.clone();
    ops::add_link(s, doc_id, link, tx);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        ob.selected_links.insert(lid);
    }
}

/// Create a new sticky card at `world_xy` and link `from_card_id:from_port` to it (Quick-Connect).
pub fn quick_connect_new_sticky(
    s: &mut State,
    doc_id: &str,
    from_card_id: &str,
    from_port: Port,
    world_xy: (f64, f64),
    tx: &mut Tx,
) {
    let max_z = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|ob| ob.board.cards.values().map(|c| c.z).max())
        .unwrap_or(0);
    let w = 220.0;
    let h = 140.0;
    let card_id = next_id("card");
    let card = Card {
        id: card_id.clone(),
        kind: CardKind::Sticky,
        x: world_xy.0 - w * 0.5,
        y: world_xy.1 - h * 0.5,
        w,
        h,
        z: max_z + 1,
        title: String::new(),
        body: String::new(),
        colour: None,
        frame_id: None,
        state: CardState::Idle,
    };
    let to_port = match from_port {
        Port::North => Port::South,
        Port::South => Port::North,
        Port::East => Port::West,
        Port::West => Port::East,
    };
    ops::add_card(s, doc_id, card, tx);
    let link = Link {
        id: next_id("link"),
        from_id: from_card_id.to_string(),
        from_port,
        to_id: card_id.clone(),
        to_port,
        label: None,
    };
    ops::add_link(s, doc_id, link, tx);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        ob.selected_cards.insert(card_id.clone());
    }
    start_inline_edit(
        s,
        doc_id,
        InlineEditTarget::CardBody { card_id },
        String::new(),
        true,
        tx,
    );
}

// ── Viewport navigation helpers ─────────────────────────────────────────────

pub fn set_committed_viewport(s: &mut State, doc_id: &str, vp: Viewport) {
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.viewport = vp;
    }
    with_runtime(doc_id, vp, |rt| {
        rt.committed_vp = vp;
        rt.apply_live_viewport(vp);
    });
}

pub fn fit_viewport(s: &mut State, doc_id: &str) {
    let view_size = with_runtime(doc_id, Viewport::default(), |rt| rt.view_size);
    let Some(vp) = s.whiteboard.open.get(doc_id).map(|ob| {
        fit::fit_board(
            &ob.board,
            view_size[0].max(320.0) as f64,
            view_size[1].max(240.0) as f64,
        )
    }) else {
        return;
    };
    set_committed_viewport(s, doc_id, vp);
}

pub fn reset_viewport_100(s: &mut State, doc_id: &str) {
    let (cur_vp, view_size) = with_runtime(doc_id, Viewport::default(), |rt| (rt.live_vp, rt.view_size));
    let cx = view_size[0].max(320.0) as f64 * 0.5;
    let cy = view_size[1].max(240.0) as f64 * 0.5;
    let (wx, wy) = screen_to_world(cur_vp, cx, cy);
    let vp = Viewport {
        x: cx - wx,
        y: cy - wy,
        zoom: 1.0,
    };
    set_committed_viewport(s, doc_id, vp);
}

pub fn zoom_about_point(vp: Viewport, screen_x: f64, screen_y: f64, factor: f64) -> Viewport {
    let next_zoom = (vp.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
    let ratio = next_zoom / vp.zoom.max(1e-6);
    Viewport {
        x: screen_x - (screen_x - vp.x) * ratio,
        y: screen_y - (screen_y - vp.y) * ratio,
        zoom: next_zoom,
    }
}

pub fn zoom_viewport_by(s: &mut State, doc_id: &str, factor: f64, anchor: Option<(f64, f64)>) {
    let (cur_vp, view_size) = with_runtime(doc_id, Viewport::default(), |rt| (rt.live_vp, rt.view_size));
    let (ax, ay) = anchor.unwrap_or((
        view_size[0].max(320.0) as f64 * 0.5,
        view_size[1].max(240.0) as f64 * 0.5,
    ));
    let next = zoom_about_point(cur_vp, ax, ay, factor);
    set_committed_viewport(s, doc_id, next);
}

pub fn pan_to_card(s: &mut State, doc_id: &str, card_id: &str) {
    let (cur_vp, view_size) = with_runtime(doc_id, Viewport::default(), |rt| (rt.live_vp, rt.view_size));
    let Some(card) = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|ob| ob.board.cards.get(card_id))
        .cloned()
    else {
        return;
    };
    let cx = view_size[0].max(320.0) as f64 * 0.5;
    let cy = view_size[1].max(240.0) as f64 * 0.5;
    let zoom = cur_vp.zoom.max(0.65);
    let next = Viewport {
        x: cx - (card.x + card.w * 0.5) * zoom,
        y: cy - (card.y + card.h * 0.5) * zoom,
        zoom,
    };
    set_committed_viewport(s, doc_id, next);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        ob.selected_cards.insert(card_id.to_string());
    }
    with_runtime(doc_id, next, |rt| {
        rt.spotlight_card = Some(card_id.to_string());
    });
}

// ── Inline editor lifecycle & reusable widget ───────────────────────────────

pub fn start_inline_edit(
    s: &mut State,
    doc_id: &str,
    target: InlineEditTarget,
    initial: String,
    multiline: bool,
    tx: &mut Tx,
) {
    if let InlineEditTarget::CardBody { ref card_id } | InlineEditTarget::CardTitle { ref card_id } =
        target
    {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            if let Some(c) = ob.board.cards.get_mut(card_id) {
                c.state = CardState::Editing;
            }
        }
    }
    let session = InlineEditSession::new(target, initial, multiline);
    let focus_key = session.focus_key(doc_id);
    with_runtime(doc_id, Viewport::default(), |rt| {
        rt.quick_connect = None;
        rt.inline_edit = Some(session);
    });
    tx.focus(focus_key, false);
}

pub fn commit_inline_edit(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let session = with_runtime(doc_id, Viewport::default(), |rt| rt.inline_edit.take());
    let Some(session) = session else {
        return;
    };
    let value = session.draft;
    match session.target {
        InlineEditTarget::CardBody { card_id } => {
            let updated = s
                .whiteboard
                .open
                .get(doc_id)
                .and_then(|ob| ob.board.cards.get(&card_id))
                .cloned();
            if let Some(mut card) = updated {
                let is_sticky = matches!(card.kind, CardKind::Sticky);
                let changed = card.body != value;
                card.body = value.clone();
                if card.state == CardState::Editing {
                    card.state = CardState::Idle;
                }
                if is_sticky && changed {
                    ops::set_sticky(s, doc_id, &card_id, &value, tx);
                    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                        if let Some(c) = ob.board.cards.get_mut(&card_id) {
                            c.state = CardState::Idle;
                        }
                    }
                } else {
                    ops::update_card(s, doc_id, card, tx);
                }
            }
        }
        InlineEditTarget::CardTitle { card_id } => {
            let updated = s
                .whiteboard
                .open
                .get(doc_id)
                .and_then(|ob| ob.board.cards.get(&card_id))
                .cloned();
            if let Some(mut card) = updated {
                card.title = value.trim().to_string();
                if card.state == CardState::Editing {
                    card.state = CardState::Idle;
                }
                ops::update_card(s, doc_id, card, tx);
            }
        }
        InlineEditTarget::FrameTitle { frame_id } => {
            let trimmed = value.trim();
            let next_title = if trimmed.is_empty() { "Frame" } else { trimmed };
            ops::patch_frame(s, doc_id, &frame_id, Some(next_title), None, tx);
        }
        InlineEditTarget::LinkLabel { link_id } => {
            let trimmed = value.trim();
            let next_lbl = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
            ops::patch_link(s, doc_id, &link_id, Some(next_lbl), None, None, tx);
        }
        InlineEditTarget::DimCard { card_id } => {
            let reason = value.trim().to_string();
            ops::dim_cards(s, doc_id, std::slice::from_ref(&card_id), true, tx);
            with_runtime(doc_id, Viewport::default(), |rt| {
                rt.dimmed_reasons.insert(card_id, reason);
            });
        }
        InlineEditTarget::DimSelection => {
            let reason = value.trim().to_string();
            let ids: Vec<String> = s
                .whiteboard
                .open
                .get(doc_id)
                .map(|ob| ob.selected_cards.iter().cloned().collect())
                .unwrap_or_default();
            if !ids.is_empty() {
                ops::dim_cards(s, doc_id, &ids, true, tx);
                with_runtime(doc_id, Viewport::default(), |rt| {
                    for cid in ids {
                        rt.dimmed_reasons.insert(cid, reason.clone());
                    }
                });
            }
        }
    }
    tx.blur();
}

pub fn cancel_inline_edit(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let session = with_runtime(doc_id, Viewport::default(), |rt| rt.inline_edit.take());
    if let Some(session) = session {
        if let InlineEditTarget::CardBody { card_id } | InlineEditTarget::CardTitle { card_id } =
            session.target
        {
            if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                if let Some(c) = ob.board.cards.get_mut(&card_id) {
                    if c.state == CardState::Editing {
                        c.state = CardState::Idle;
                    }
                }
            }
        }
        tx.blur();
    }
}

/// Handle a key event while an inline edit session is active for `doc_id`.
pub fn handle_inline_edit_key(s: &mut State, doc_id: &str, k: &KeyEvent, tx: &mut Tx) -> bool {
    let mut should_commit = false;
    let mut should_cancel = false;

    let handled = with_runtime(doc_id, Viewport::default(), |rt| {
        let Some(ed) = rt.inline_edit.as_mut() else {
            return false;
        };
        ed.clamp_cursor();
        if k.is_command('a') {
            ed.select_all = true;
            ed.cursor = ed.draft.len();
            return true;
        }
        match &k.key {
            Key::Escape => {
                should_cancel = true;
                true
            }
            Key::Enter => {
                if ed.multiline && (k.mods.shift || !k.mods.cmd) {
                    // In multiline sticky/text editing: Cmd+Enter commits, Enter inserts newline
                    if k.mods.cmd {
                        should_commit = true;
                    } else {
                        if ed.select_all {
                            ed.draft.clear();
                            ed.cursor = 0;
                            ed.select_all = false;
                        }
                        ed.draft.insert(ed.cursor, '\n');
                        ed.cursor += 1;
                    }
                } else {
                    should_commit = true;
                }
                true
            }
            Key::Backspace => {
                if ed.select_all {
                    ed.draft.clear();
                    ed.cursor = 0;
                    ed.select_all = false;
                } else if ed.cursor > 0 {
                    let prev = ed.prev_char_boundary(ed.cursor);
                    ed.draft.drain(prev..ed.cursor);
                    ed.cursor = prev;
                }
                true
            }
            Key::Delete => {
                if ed.select_all {
                    ed.draft.clear();
                    ed.cursor = 0;
                    ed.select_all = false;
                } else if ed.cursor < ed.draft.len() {
                    let next = ed.next_char_boundary(ed.cursor);
                    ed.draft.drain(ed.cursor..next);
                }
                true
            }
            Key::Left => {
                ed.select_all = false;
                ed.cursor = ed.prev_char_boundary(ed.cursor);
                true
            }
            Key::Right => {
                ed.select_all = false;
                ed.cursor = ed.next_char_boundary(ed.cursor);
                true
            }
            Key::Home => {
                ed.select_all = false;
                ed.cursor = 0;
                true
            }
            Key::End => {
                ed.select_all = false;
                ed.cursor = ed.draft.len();
                true
            }
            Key::Text(ch) if !k.mods.cmd && !k.mods.ctrl => {
                if ed.select_all {
                    ed.draft.clear();
                    ed.cursor = 0;
                    ed.select_all = false;
                }
                ed.draft.insert_str(ed.cursor, ch);
                ed.cursor += ch.len();
                true
            }
            _ => true,
        }
    });

    if should_commit {
        commit_inline_edit(s, doc_id, tx);
    } else if should_cancel {
        cancel_inline_edit(s, doc_id, tx);
    }
    handled
}

/// Render a focusable inline text editor backed by `CanvasRuntime::inline_edit`.
///
/// Works without requiring extra `TextEdit` fields on the frozen `OpenBoardState`.
pub fn view_inline_editor(
    doc_id: &str,
    session: &InlineEditSession,
    placeholder: &str,
    style: TextStyle,
    fg: Color,
    placeholder_fg: Color,
    caret_color: Color,
    selection_bg: Color,
) -> El {
    let key = session.focus_key(doc_id);
    let doc_key = doc_id.to_string();
    let doc_blur = doc_id.to_string();

    let display = if session.draft.is_empty() {
        row()
            .items_center()
            .child(el().size(1.5, style.size * 1.15).fill(caret_color))
            .child(text(placeholder).font(style).color(placeholder_fg).pl(2.0).nowrap())
    } else if session.select_all {
        let mut txt = text(session.draft.as_str()).font(style).color(fg);
        if !session.multiline {
            txt = txt.nowrap();
        }
        row().items_center().child(
            el().fill(selection_bg)
                .radius(2.0)
                .px(2.0)
                .child(txt),
        )
    } else {
        let mut idx = session.cursor.min(session.draft.len());
        while idx > 0 && !session.draft.is_char_boundary(idx) {
            idx -= 1;
        }
        let (before, after) = session.draft.split_at(idx);
        let mut r = row().items_start();
        if !before.is_empty() {
            let mut t_before = text(before).font(style).color(fg);
            if !session.multiline {
                t_before = t_before.nowrap();
            }
            r = r.child(t_before);
        }
        r = r.child(el().size(1.5, style.size * 1.15).fill(caret_color));
        if !after.is_empty() {
            let mut t_after = text(after).font(style).color(fg);
            if !session.multiline {
                t_after = t_after.nowrap();
            }
            r = r.child(t_after);
        }
        r
    };

    el()
        .key(key)
        .focusable(true)
        .cursor(Cursor::Text)
        .w_full()
        .on_key(move |s: &mut State, k: &KeyEvent, tx: &mut Tx| {
            handle_inline_edit_key(s, &doc_key, k, tx)
        })
        .on_focus_change(move |s: &mut State, focused: bool, tx: &mut Tx| {
            if !focused {
                commit_inline_edit(s, &doc_blur, tx);
            }
        })
        .child(display)
}

// ── Frozen keyboard entry point (`input::on_key`) + `on_key_up` ─────────────

/// Global keyboard controller for the active whiteboard canvas.
///
/// Frozen cross-lane seam signature — do not alter.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(doc_id) = active_doc_id(s) else {
        return false;
    };

    // 1. If an inline canvas editor is active, route keys to it exclusively.
    let has_inline = with_runtime(&doc_id, Viewport::default(), |rt| rt.inline_edit.is_some());
    if has_inline {
        return handle_inline_edit_key(s, &doc_id, k, tx);
    }

    // 2. Do not hijack keystrokes when another TextEdit (composer, inspector, omnibox) is focused.
    if tx.text_focused() {
        return false;
    }

    // 3. Command / Ctrl chords
    if k.is_command('z') {
        if k.mods.shift {
            return redo_board(s, &doc_id, tx);
        } else {
            return undo_board(s, &doc_id, tx);
        }
    }
    if k.is_command('y') {
        return redo_board(s, &doc_id, tx);
    }
    if k.is_command('d') {
        duplicate_selection(s, &doc_id, tx);
        return true;
    }
    if k.is_command('a') {
        if let Some(ob) = s.whiteboard.open.get_mut(&doc_id) {
            ob.selected_cards = ob.board.cards.keys().cloned().collect();
            ob.selected_frames = ob.board.frames.keys().cloned().collect();
            ob.selected_links.clear();
        }
        return true;
    }
    if k.is_command('0') {
        fit_viewport(s, &doc_id);
        return true;
    }
    if k.is_command('1') {
        reset_viewport_100(s, &doc_id);
        return true;
    }
    if k.is_command('=') || k.is_command('+') {
        zoom_viewport_by(s, &doc_id, 1.25, None);
        return true;
    }
    if k.is_command('-') {
        zoom_viewport_by(s, &doc_id, 1.0 / 1.25, None);
        return true;
    }

    // 4. Bare keys (skip if Cmd/Ctrl/Alt held)
    if k.mods.cmd || k.mods.ctrl || k.mods.alt {
        return false;
    }

    match &k.key {
        Key::Escape => {
            if super::whiteboard_view::board_chrome(&doc_id).present_mode {
                super::whiteboard_view::set_present_mode(&doc_id, false);
                tx.instant();
                return true;
            }
            let mut consumed = false;
            with_runtime(&doc_id, Viewport::default(), |rt| {
                if rt.quick_connect.take().is_some() {
                    consumed = true;
                } else if rt.link_click_from.take().is_some() {
                    consumed = true;
                } else if !matches!(rt.active_gesture, ActiveGesture::None) {
                    rt.active_gesture = ActiveGesture::None;
                    rt.clear_live_overlays();
                    consumed = true;
                } else if !rt.selected_ink.is_empty() {
                    rt.selected_ink.clear();
                    consumed = true;
                }
            });
            if consumed {
                return true;
            }
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_id) {
                if !ob.selected_cards.is_empty()
                    || !ob.selected_frames.is_empty()
                    || !ob.selected_links.is_empty()
                {
                    ob.selected_cards.clear();
                    ob.selected_frames.clear();
                    ob.selected_links.clear();
                    return true;
                }
                if ob.tool != WhiteboardTool::Select {
                    ob.tool = WhiteboardTool::Select;
                    return true;
                }
            }
            false
        }
        Key::Delete | Key::Backspace => {
            delete_selected_all(s, &doc_id, tx);
            true
        }
        Key::Left => {
            let step = if k.mods.shift { 10.0 } else { 1.0 };
            nudge_selection(s, &doc_id, -step, 0.0, tx);
            true
        }
        Key::Right => {
            let step = if k.mods.shift { 10.0 } else { 1.0 };
            nudge_selection(s, &doc_id, step, 0.0, tx);
            true
        }
        Key::Up => {
            let step = if k.mods.shift { 10.0 } else { 1.0 };
            nudge_selection(s, &doc_id, 0.0, -step, tx);
            true
        }
        Key::Down => {
            let step = if k.mods.shift { 10.0 } else { 1.0 };
            nudge_selection(s, &doc_id, 0.0, step, tx);
            true
        }
        Key::Enter => {
            let single_card = s.whiteboard.open.get(&doc_id).and_then(|ob| {
                if ob.selected_cards.len() == 1 {
                    let cid = ob.selected_cards.iter().next()?;
                    ob.board.cards.get(cid).map(|c| (c.id.clone(), c.body.clone()))
                } else {
                    None
                }
            });
            if let Some((card_id, body)) = single_card {
                start_inline_edit(
                    s,
                    &doc_id,
                    InlineEditTarget::CardBody { card_id },
                    body,
                    true,
                    tx,
                );
                return true;
            }
            false
        }
        Key::Text(ch) => {
            let lower = ch.to_ascii_lowercase();
            if k.mods.shift && lower == "p" {
                let next = !super::whiteboard_view::board_chrome(&doc_id).present_mode;
                super::whiteboard_view::set_present_mode(&doc_id, next);
                tx.instant();
                return true;
            }
            match lower.as_str() {
                " " => {
                    with_runtime(&doc_id, Viewport::default(), |rt| {
                        rt.space_held = true;
                    });
                    true
                }
                "v" => set_tool(s, &doc_id, WhiteboardTool::Select),
                "h" => set_tool(s, &doc_id, WhiteboardTool::Hand),
                "p" => set_tool(s, &doc_id, WhiteboardTool::Pen),
                "m" => set_tool(s, &doc_id, WhiteboardTool::Marker),
                "e" => set_tool(s, &doc_id, WhiteboardTool::Eraser),
                "l" => set_tool(s, &doc_id, WhiteboardTool::Lasso),
                "f" => set_tool(s, &doc_id, WhiteboardTool::Frame),
                "k" => set_tool(s, &doc_id, WhiteboardTool::Link),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Companion key-up handler for releasing transient Space-drag hand override.
pub fn on_key_up(s: &mut State, k: &KeyEvent, _tx: &mut Tx) -> bool {
    let Some(doc_id) = active_doc_id(s) else {
        return false;
    };
    if matches!(&k.key, Key::Text(ch) if ch == " ") {
        with_runtime(&doc_id, Viewport::default(), |rt| {
            rt.space_held = false;
        });
        return true;
    }
    false
}

fn set_tool(s: &mut State, doc_id: &str, tool: WhiteboardTool) -> bool {
    let Some(ob) = s.whiteboard.open.get_mut(doc_id) else {
        return false;
    };
    ob.tool = tool;
    with_runtime(doc_id, ob.viewport, |rt| {
        if tool != WhiteboardTool::Link {
            rt.link_click_from = None;
        }
        rt.quick_connect = None;
    });
    true
}

#[cfg(test)]
mod tests {
    use super::{DragFrom, DragIntent, drag_intent, menu_opens};
    use crate::whiteboard::WhiteboardTool;

    #[test]
    fn unselected_card_body_pans_header_moves() {
        assert_eq!(
            drag_intent(DragFrom::Body, WhiteboardTool::Select, false, 0, false, false),
            DragIntent::Pan
        );
        assert_eq!(
            drag_intent(DragFrom::Header, WhiteboardTool::Select, false, 0, false, false),
            DragIntent::Move
        );
    }

    #[test]
    fn selected_card_moves_by_body_too() {
        assert_eq!(
            drag_intent(DragFrom::Body, WhiteboardTool::Select, false, 0, false, true),
            DragIntent::Move
        );
    }

    #[test]
    fn space_middle_and_hand_pan_everywhere_selected_card_included() {
        for from in [DragFrom::Pane, DragFrom::Header, DragFrom::Body] {
            assert_eq!(
                drag_intent(from, WhiteboardTool::Select, true, 0, false, true),
                DragIntent::Pan
            );
            assert_eq!(
                drag_intent(from, WhiteboardTool::Lasso, false, 1, false, true),
                DragIntent::Pan
            );
            assert_eq!(
                drag_intent(from, WhiteboardTool::Hand, false, 0, false, true),
                DragIntent::Pan
            );
        }
    }

    #[test]
    fn pane_drag_plain_pans_shift_marquees_lasso_and_frame_keep_drag() {
        assert_eq!(
            drag_intent(DragFrom::Pane, WhiteboardTool::Select, false, 0, false, false),
            DragIntent::Pan
        );
        assert_eq!(
            drag_intent(DragFrom::Pane, WhiteboardTool::Link, false, 0, false, false),
            DragIntent::Pan
        );
        assert_eq!(
            drag_intent(DragFrom::Pane, WhiteboardTool::Select, false, 0, true, false),
            DragIntent::Marquee
        );
        assert_eq!(
            drag_intent(DragFrom::Pane, WhiteboardTool::Lasso, false, 0, false, false),
            DragIntent::Lasso
        );
        assert_eq!(
            drag_intent(DragFrom::Pane, WhiteboardTool::Frame, false, 0, false, false),
            DragIntent::Frame
        );
    }

    #[test]
    fn held_press_opens_menu_only_within_4px() {
        assert!(menu_opens(0.0, 0.0));
        assert!(menu_opens(2.0, 3.0));
        assert!(!menu_opens(3.0, 3.0));
        assert!(!menu_opens(4.0, 0.0));
    }
}
