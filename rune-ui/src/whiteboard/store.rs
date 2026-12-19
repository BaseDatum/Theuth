//! Whiteboard RPC store, lifecycle, per-board view state, Yjs revision sync, and viewport
//! animation driver.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/store.ts`, `canvas/useBoard.ts`,
//! and `useWhiteboards.ts` while preserving the frozen lifecycle signatures
//! (`ensure_list_loaded`, `ensure_loaded`, `on_event`, `poll`).
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rune::Tx;

use crate::app::State;
use crate::bg::wake_keys;
use crate::doc_sync;
use crate::wire;
use crate::wire::types::{DocKind, StreamControl};

use super::binding::{board_from_wb, decode_wb_board};
use super::fit::{
    fit_board, fit_card, fit_selection, viewports_close, zoom_to_100, ViewportAnimation,
    DEFAULT_VIEWPORT_ANIM_MS,
};
use super::lod::LodBudgetState;
use super::model::{now_ms, InkColour, InkTool, Viewport, WbBoard};
use super::wire as wb_wire;
use super::{OpenBoardState, WhiteboardTool};

// ============================================================================
// Client-only view state (`canvas/store.ts` `WbMode`, `WbViewState`)
// ============================================================================

/// High-level canvas interaction mode (`canvas/store.ts` `Mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WbMode {
    #[default]
    Browse,
    Draw,
    Lasso,
    Erase,
}

impl WbMode {
    pub fn from_tool(tool: WhiteboardTool) -> Self {
        match tool {
            WhiteboardTool::Pen | WhiteboardTool::FineLiner | WhiteboardTool::Marker => Self::Draw,
            WhiteboardTool::Lasso => Self::Lasso,
            WhiteboardTool::Eraser => Self::Erase,
            _ => Self::Browse,
        }
    }
}

/// Client-only view state per open whiteboard (`canvas/store.ts`).
#[derive(Clone, Debug)]
pub struct WbViewState {
    pub mode: WbMode,
    /// Per-card 1-based scrubbed version index (absent = latest version).
    pub scrub: BTreeMap<String, usize>,
    /// Follow agent `meta.focus` spotlight targets automatically.
    pub follow: bool,
    /// Active drawing tool when in `WbMode::Draw`.
    pub draw_tool: InkTool,
    /// Active drawing colour.
    pub draw_colour: InkColour,
    /// Active stroke width (world px).
    pub draw_width: f64,
    /// Whether sent/answered ink marks are visible on the canvas.
    pub marks_visible: bool,
    /// Card currently focused/zoomed in the live LOD budget.
    pub focused_card: Option<String>,
}

impl Default for WbViewState {
    fn default() -> Self {
        Self {
            mode: WbMode::Browse,
            scrub: BTreeMap::new(),
            follow: false,
            draw_tool: InkTool::Pen,
            draw_colour: InkColour::Ink,
            draw_width: 2.5,
            marks_visible: true,
            focused_card: None,
        }
    }
}

/// Auxiliary per-board runtime state kept alongside the frozen [`OpenBoardState`].
#[derive(Clone, Debug, Default)]
struct BoardRuntime {
    wb_board: WbBoard,
    view: WbViewState,
    lod_budget: LodBudgetState,
    viewport_anim: Option<ViewportAnimation>,
    last_focus_at: i64,
    sessions_requested: bool,
}

fn runtime_map() -> &'static Mutex<BTreeMap<String, BoardRuntime>> {
    static MAP: OnceLock<Mutex<BTreeMap<String, BoardRuntime>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Read a clone of the cached full-fidelity [`WbBoard`] for `doc_id` (if open and synced).
pub fn cached_wb_board(doc_id: &str) -> Option<WbBoard> {
    runtime_map()
        .lock()
        .ok()?
        .get(doc_id)
        .map(|rt| rt.wb_board.clone())
}

/// Read a clone of the client-only [`WbViewState`] for `doc_id`.
pub fn view_state(doc_id: &str) -> WbViewState {
    runtime_map()
        .lock()
        .ok()
        .and_then(|m| m.get(doc_id).map(|rt| rt.view.clone()))
        .unwrap_or_default()
}

/// Mutate the client-only [`WbViewState`] for `doc_id`.
pub fn update_view_state(doc_id: &str, f: impl FnOnce(&mut WbViewState)) {
    if let Ok(mut map) = runtime_map().lock() {
        let rt = map.entry(doc_id.to_owned()).or_default();
        f(&mut rt.view);
    }
}

/// Access the per-board [`LodBudgetState`] for `doc_id`.
pub fn with_lod_budget<R>(doc_id: &str, f: impl FnOnce(&mut LodBudgetState) -> R) -> Option<R> {
    let mut map = runtime_map().lock().ok()?;
    let rt = map.entry(doc_id.to_owned()).or_default();
    Some(f(&mut rt.lod_budget))
}

// ============================================================================
// Frozen lifecycle entry points
// ============================================================================

/// Ensure the whiteboard list (`doc_list(kind = Whiteboard)`) has been requested.
pub fn ensure_list_loaded(s: &mut State) {
    if s.whiteboard.list_loaded || s.whiteboard.list_loading {
        return;
    }
    wb_wire::list_whiteboards(s);
}

/// Force a fresh `doc_list(kind = Whiteboard)` fetch.
pub fn refresh_list(s: &mut State) {
    s.whiteboard.list_loading = false;
    wb_wire::list_whiteboards(s);
}

/// Ensure `doc_id` is open in `s.whiteboard.open`, hydrated & subscribed via `doc_sync`,
/// synced into `OpenBoardState.board`, and has its bound sessions fetched.
pub fn ensure_loaded(s: &mut State, doc_id: &str, tx: &mut Tx) {
    if doc_id.is_empty() {
        return;
    }

    let list_title = s
        .whiteboard
        .list
        .iter()
        .find(|d| d.id == doc_id)
        .map(|d| d.title.clone())
        .unwrap_or_default();

    let newly_opened = !s.whiteboard.open.contains_key(doc_id);
    if newly_opened {
        let mut ob = OpenBoardState::default();
        ob.doc_id = doc_id.to_owned();
        ob.board.schema = super::model::WB_SCHEMA;
        ob.board.title = list_title;
        ob.ink_size = 2.5;
        ob.viewport = Viewport::default();
        s.whiteboard.open.insert(doc_id.to_owned(), ob);
    }

    // Open the `doc_sync` channel once per open board (avoiding refcount inflation on re-renders).
    if newly_opened || !s.doc_sync.channels.contains_key(doc_id) {
        doc_sync::ensure_open(s, doc_id, tx);
    }

    // Fetch bound chat sessions once on open.
    let need_sessions = runtime_map()
        .lock()
        .ok()
        .map(|mut map| {
            let rt = map.entry(doc_id.to_owned()).or_default();
            if !rt.sessions_requested {
                rt.sessions_requested = true;
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if need_sessions {
        wb_wire::fetch_sessions(s, doc_id);
    }

    sync_from_yjs(s, doc_id);
}

/// Close an open whiteboard, releasing its `doc_sync` subscription and cached runtime state.
pub fn close_board(s: &mut State, doc_id: &str) {
    if s.whiteboard.open.remove(doc_id).is_some() {
        doc_sync::release(s, doc_id);
    }
    if let Ok(mut map) = runtime_map().lock() {
        map.remove(doc_id);
    }
    wb_wire::clear_inflight_for_doc(doc_id);
}

/// Sync `OpenBoardState.board` from `doc_sync.channels[doc_id].doc` whenever the Yjs revision
/// has advanced. Returns `true` if `OpenBoardState` changed.
pub fn sync_from_yjs(s: &mut State, doc_id: &str) -> bool {
    let Some(ch) = s.doc_sync.channels.get(doc_id) else {
        return false;
    };
    let doc_rev = ch.revision;
    let Some(ob_rev) = s.whiteboard.open.get(doc_id).map(|ob| ob.yjs_revision) else {
        return false;
    };

    // Note: `doc_rev == 0` with `ob_rev == 0` means the doc has not received any snapshot or edit
    // yet; once `doc_open` or `transact_local` runs, `ch.revision` becomes >= 1.
    if doc_rev == ob_rev {
        return false;
    }

    let wb = decode_wb_board(&ch.doc);
    let fallback_title = ch
        .meta
        .as_ref()
        .map(|m| m.title.clone())
        .filter(|t| !t.is_empty())
        .or_else(|| {
            s.whiteboard
                .list
                .iter()
                .find(|d| d.id == doc_id)
                .map(|d| d.title.clone())
                .filter(|t| !t.is_empty())
        })
        .or_else(|| {
            s.whiteboard
                .open
                .get(doc_id)
                .map(|ob| ob.board.title.clone())
        })
        .unwrap_or_default();

    let board = board_from_wb(&wb, &fallback_title);

    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        let had_content = !ob.board.cards.is_empty()
            || !ob.board.frames.is_empty()
            || !ob.board.ink.is_empty();
        ob.board = board;
        ob.yjs_revision = doc_rev;
        let has_content = !ob.board.cards.is_empty()
            || !ob.board.frames.is_empty()
            || !ob.board.ink.is_empty();
        if !had_content
            && has_content
            && !rune::is_headless()
            && ob.viewport == Viewport::default()
        {
            ob.viewport = fit_board(&ob.board, 1100.0, 760.0);
        }
        // Prune stale selections if remote/agent edits archived or deleted items.
        ob.selected_cards.retain(|id| ob.board.cards.contains_key(id));
        ob.selected_frames.retain(|id| ob.board.frames.contains_key(id));
        ob.selected_links.retain(|id| ob.board.links.contains_key(id));
        if ob
            .hovered_card
            .as_deref()
            .is_some_and(|id| !ob.board.cards.contains_key(id))
        {
            ob.hovered_card = None;
        }
        if ob
            .inspector_card
            .as_deref()
            .is_some_and(|id| !ob.board.cards.contains_key(id))
        {
            ob.inspector_card = None;
        }
    }

    if let Ok(mut map) = runtime_map().lock() {
        let rt = map.entry(doc_id.to_owned()).or_default();
        if let Some(ob) = s.whiteboard.open.get(doc_id) {
            rt.lod_budget.prune(&ob.board.cards);
        }
        rt.wb_board = wb;
    }

    wb_wire::prefetch_card_blobs(s, doc_id);
    true
}

/// Handle incoming engine bus events for whiteboards (`DocumentChanged`,
/// `ArtifactWhiteboardViewOpened`, `RpcStream::Lagged`).
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    match ev {
        wire::Event::DocumentChanged(dc) if dc.kind == DocKind::Whiteboard => {
            if dc.deleted {
                s.whiteboard.list.retain(|d| d.id != dc.doc);
                if s.whiteboard.open.contains_key(&dc.doc) {
                    close_board(s, &dc.doc);
                }
            } else {
                let mut found = false;
                for row in &mut s.whiteboard.list {
                    if row.id == dc.doc {
                        row.title = dc.title.clone();
                        row.updated_ms = dc.updated_ms;
                        found = true;
                        break;
                    }
                }
                if found {
                    s.whiteboard.list.sort_by(|a, b| {
                        b.updated_ms
                            .cmp(&a.updated_ms)
                            .then_with(|| a.id.cmp(&b.id))
                    });
                } else if s.whiteboard.list_loaded {
                    refresh_list(s);
                }
                if let Some(ob) = s.whiteboard.open.get_mut(&dc.doc) {
                    ob.board.title = dc.title.clone();
                }
            }
        }
        wire::Event::ArtifactWhiteboardViewOpened(opened) => {
            if s.whiteboard.list_loaded
                && !s.whiteboard.list.iter().any(|d| d.id == opened.doc)
            {
                refresh_list(s);
            }
            if let Some(ob) = s.whiteboard.open.get_mut(&opened.doc) {
                if !opened.title.is_empty() && ob.board.title.is_empty() {
                    ob.board.title = opened.title.clone();
                }
                if ob.active_session.is_none() && !opened.session.is_empty() {
                    ob.active_session = Some(opened.session.clone());
                }
                wb_wire::fetch_sessions(s, &opened.doc);
            }
        }
        wire::Event::TasksChanged(tc) => {
            super::cards::task_card::invalidate_task(&tc.id);
        }
        wire::Event::RpcStream(StreamControl::Lagged(_)) => {
            if s.whiteboard.list_loaded {
                refresh_list(s);
            }
            let open_ids: Vec<String> = s.whiteboard.open.keys().cloned().collect();
            for doc_id in open_ids {
                wb_wire::fetch_sessions(s, &doc_id);
            }
        }
        _ => {}
    }

    // Eagerly reflect any Yjs update applied by `doc_sync::on_event` on the same event tick.
    let open_ids: Vec<String> = s.whiteboard.open.keys().cloned().collect();
    for doc_id in open_ids {
        let _ = sync_from_yjs(s, &doc_id);
    }
    let _ = tx;
}

/// Poll open whiteboards:
/// 1. Sync any `doc_sync` revision changes into `OpenBoardState.board`.
/// 2. Step active animated viewport transitions (fit-all, fit-selection, zoom-to-100%, focus).
/// 3. Arm `WHITEBOARD_SHIMMER` at 16ms ONLY while an animation is running, and cancel when idle.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let mut dirty = false;

    // 1. Sync Yjs revisions for every open board.
    let open_ids: Vec<String> = s.whiteboard.open.keys().cloned().collect();
    for doc_id in &open_ids {
        if sync_from_yjs(s, doc_id) {
            dirty = true;
        }
    }

    // 2. Step viewport animations.
    let t_ms = now_ms() as f64;
    let mut still_animating = false;
    let mut any_finished = false;

    if let Ok(mut map) = runtime_map().lock() {
        for doc_id in &open_ids {
            let Some(rt) = map.get_mut(doc_id) else {
                continue;
            };
            let Some(anim) = rt.viewport_anim else {
                continue;
            };
            let (vp, done) = anim.step(t_ms);
            if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                if !viewports_close(ob.viewport, vp) || done {
                    ob.viewport = vp;
                    dirty = true;
                }
            }
            if done {
                rt.viewport_anim = None;
                any_finished = true;
            } else {
                still_animating = true;
            }
        }
    }

    let (present_dirty, present_pending) = super::whiteboard_view::poll_present_cursors();

    if still_animating {
        tx.wake_after_key(wake_keys::WHITEBOARD_SHIMMER, Duration::from_millis(16));
    } else if present_pending {
        tx.wake_after_key(wake_keys::WHITEBOARD_SHIMMER, Duration::from_millis(250));
    } else if any_finished || present_dirty {
        tx.cancel_wake(wake_keys::WHITEBOARD_SHIMMER);
    }

    let ink_dirty = super::ink::poll_ink_idle(s, _now, tx);

    dirty || present_dirty || ink_dirty
}

// ============================================================================
// Animated viewport controls (`fit.rs` integration)
// ============================================================================

/// Start a smooth animated viewport transition on `doc_id` to `target`.
pub fn animate_viewport(
    s: &mut State,
    doc_id: &str,
    target: Viewport,
    duration_ms: f64,
    tx: &mut Tx,
) {
    let Some(current) = s.whiteboard.open.get(doc_id).map(|ob| ob.viewport) else {
        return;
    };
    if viewports_close(current, target) || duration_ms <= 1.0 {
        if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
            ob.viewport = target;
        }
        cancel_viewport_animation(doc_id);
        return;
    }
    if let Ok(mut map) = runtime_map().lock() {
        let rt = map.entry(doc_id.to_owned()).or_default();
        rt.viewport_anim = Some(ViewportAnimation::new(
            current,
            target,
            now_ms() as f64,
            duration_ms,
        ));
    }
    tx.wake_after_key(wake_keys::WHITEBOARD_SHIMMER, Duration::from_millis(16));
}

/// Cancel any in-flight viewport animation on `doc_id` (e.g. when the user starts panning/zooming).
pub fn cancel_viewport_animation(doc_id: &str) {
    if let Ok(mut map) = runtime_map().lock() {
        if let Some(rt) = map.get_mut(doc_id) {
            rt.viewport_anim = None;
        }
    }
}

/// Smoothly fit the entire board inside `view_w × view_h`.
pub fn fit_all_animated(s: &mut State, doc_id: &str, view_w: f64, view_h: f64, tx: &mut Tx) {
    let Some(target) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| fit_board(&ob.board, view_w, view_h))
    else {
        return;
    };
    animate_viewport(s, doc_id, target, DEFAULT_VIEWPORT_ANIM_MS, tx);
}

/// Smoothly fit the current selection inside `view_w × view_h` (falls back to fit-all when empty).
pub fn fit_selection_animated(
    s: &mut State,
    doc_id: &str,
    view_w: f64,
    view_h: f64,
    tx: &mut Tx,
) {
    let target = match s.whiteboard.open.get(doc_id) {
        Some(ob) => fit_selection(
            &ob.board,
            &ob.selected_cards,
            &ob.selected_frames,
            view_w,
            view_h,
        )
        .unwrap_or_else(|| fit_board(&ob.board, view_w, view_h)),
        None => return,
    };
    animate_viewport(s, doc_id, target, DEFAULT_VIEWPORT_ANIM_MS, tx);
}

/// Smoothly focus a single card into `view_w × view_h`.
pub fn focus_card_animated(
    s: &mut State,
    doc_id: &str,
    card_id: &str,
    view_w: f64,
    view_h: f64,
    tx: &mut Tx,
) {
    let target = match s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|ob| ob.board.cards.get(card_id))
    {
        Some(card) => fit_card(card, view_w, view_h),
        None => return,
    };
    update_view_state(doc_id, |v| {
        v.focused_card = Some(card_id.to_owned());
    });
    animate_viewport(s, doc_id, target, DEFAULT_VIEWPORT_ANIM_MS, tx);
}

/// Smoothly reset zoom to `100%` around the current viewport center.
pub fn zoom_to_100_animated(s: &mut State, doc_id: &str, view_w: f64, view_h: f64, tx: &mut Tx) {
    let Some(target) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| zoom_to_100(ob.viewport, view_w, view_h))
    else {
        return;
    };
    animate_viewport(s, doc_id, target, DEFAULT_VIEWPORT_ANIM_MS, tx);
}

// ============================================================================
// Selection & tool helpers
// ============================================================================

/// Clear all card, frame, and link selections on `doc_id`.
pub fn clear_selection(s: &mut State, doc_id: &str) {
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
    }
}

/// Select all cards and frames on `doc_id`.
pub fn select_all(s: &mut State, doc_id: &str) {
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards = ob.board.cards.keys().cloned().collect();
        ob.selected_frames = ob.board.frames.keys().cloned().collect();
        ob.selected_links.clear();
    }
}

/// Switch the active tool on `doc_id`, keeping `WbViewState.mode` in sync.
pub fn set_tool(s: &mut State, doc_id: &str, tool: WhiteboardTool) {
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.tool = tool;
    }
    update_view_state(doc_id, |v| {
        v.mode = WbMode::from_tool(tool);
        match tool {
            WhiteboardTool::Pen => v.draw_tool = InkTool::Pen,
            WhiteboardTool::FineLiner => v.draw_tool = InkTool::Monoline,
            WhiteboardTool::Marker => v.draw_tool = InkTool::Highlighter,
            _ => {}
        }
    });
}
