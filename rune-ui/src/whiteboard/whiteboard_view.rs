//! Whiteboard detail shell (`/whiteboards/$id`, `TileKind::Whiteboard`).
//!
//! Ports `crates/desktop/ui/src/routes/whiteboards_.$id.tsx` and
//! `crates/desktop/ui/src/components/whiteboard/WhiteboardView.tsx`, and hosts the shared
//! chrome store and liquid-glass / pointer-swallowing helpers used across the `whiteboard-chrome`
//! lane.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, El, EscapeBand, Key, KeyEvent, LoopSpec, ScrollSpec, Tx, col, el, row,
    spacer, text,
};

use crate::app::{Route, State, navigate};
use crate::composer_meta::money::now_ms;
use crate::doc_sync::{DocConnectionState, SaveStatusKind};
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::lib_panes;
use crate::panes::tiles::open::{open_view_from_card, open_whiteboard_tile};
use crate::status::store::{push_notice, push_notice_with_actions};
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{Tok, radius, text_base, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonSize, ButtonVariant, DialogProps, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, button, dialog_with, dropdown_menu_item, dropdown_menu_separator,
    dropdown_menu_with,
};
use crate::wire::methods::{DocCreate, DocRename, ListArtifacts, WhiteboardSessions};
use crate::wire::types::{Artifact, DocSummary, Task, WhiteboardSession};

use super::model::{Board, Card, CardKind, CardState, FrameColour, InkColour, Viewport};
use super::{OpenBoardState, WhiteboardTool, add_to_whiteboard, bubble, canvas, card_sheet, cluster, composer, fit, ops, outline_view, store, tasks_picker, view_picker};

// ---------------------------------------------------------------------------
// Shared chrome sidecar state (frozen OpenBoardState / WhiteboardState)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BoardBg {
    #[default]
    Dots,
    Grid,
    Paper,
    None,
}

impl BoardBg {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Dots => "Dots",
            Self::Grid => "Grid",
            Self::Paper => "Paper",
            Self::None => "Plain",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChooserKind {
    Web,
    File,
    Artifact,
    Terminal,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ViewPickerStep {
    #[default]
    Views,
    Project,
    Path,
}

#[derive(Clone, Debug)]
pub(crate) struct AddDialogState {
    pub name: String,
    pub card: Card,
    pub creating: bool,
    pub busy_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct BoardChromeState {
    pub present_mode: bool,
    pub background: BoardBg,
    pub follow_agent: bool,
    pub show_answered_marks: bool,
    pub keep_controls_open: bool,
    pub finger_ink: bool,
    pub canvas_size: (f64, f64),
    pub outline_width: f32,
    pub chooser: Option<ChooserKind>,
    pub editing_title: bool,
    pub composer_collapsed: bool,
    pub include_offscreen_marks: bool,
    pub sessions_loaded: bool,
    pub sessions_loading: bool,
    pub reply_text: Option<String>,
    pub reply_session_id: Option<String>,
    pub reply_turn: Option<u32>,
    pub reply_expanded: bool,
    pub reply_dismissed: bool,
    pub artifacts: Vec<Artifact>,
    pub artifacts_loaded: bool,
    pub artifacts_loading: bool,
    pub ensure_requested: bool,
}

impl Default for BoardChromeState {
    fn default() -> Self {
        Self {
            present_mode: false,
            background: BoardBg::Dots,
            follow_agent: true,
            show_answered_marks: false,
            keep_controls_open: false,
            finger_ink: false,
            canvas_size: (1100.0, 720.0),
            outline_width: 300.0,
            chooser: None,
            editing_title: false,
            composer_collapsed: false,
            include_offscreen_marks: false,
            sessions_loaded: false,
            sessions_loading: false,
            reply_text: None,
            reply_session_id: None,
            reply_turn: None,
            reply_expanded: false,
            reply_dismissed: false,
            artifacts: Vec::new(),
            artifacts_loaded: false,
            artifacts_loading: false,
            ensure_requested: false,
        }
    }
}

#[derive(Default)]
pub(crate) struct ChromeStore {
    pub boards: BTreeMap<String, BoardChromeState>,
    pub drafts: BTreeMap<String, String>,
    pub focused_field: Option<String>,
    pub list_search: String,
    pub list_renaming_id: Option<String>,
    pub list_creating: bool,
    pub list_error: Option<String>,
    pub tasks: Vec<Task>,
    pub tasks_loaded: bool,
    pub tasks_loading: bool,
    pub tasks_error: Option<String>,
    pub tasks_project: Option<String>,
    pub tasks_selected: BTreeSet<String>,
    pub view_step: ViewPickerStep,
    pub add_dialog: Option<AddDialogState>,
}

pub(crate) fn chrome_store() -> &'static Mutex<ChromeStore> {
    static STORE: OnceLock<Mutex<ChromeStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(ChromeStore::default()))
}

pub(crate) fn with_chrome<R>(f: impl FnOnce(&ChromeStore) -> R) -> R {
    let g = chrome_store().lock().unwrap_or_else(|e| e.into_inner());
    f(&g)
}

pub(crate) fn with_chrome_mut<R>(f: impl FnOnce(&mut ChromeStore) -> R) -> R {
    let mut g = chrome_store().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

pub(crate) fn board_chrome(doc_id: &str) -> BoardChromeState {
    with_chrome(|c| c.boards.get(doc_id).cloned().unwrap_or_default())
}

pub(crate) fn with_board_chrome_mut<R>(doc_id: &str, f: impl FnOnce(&mut BoardChromeState) -> R) -> R {
    with_chrome_mut(|c| {
        let entry = c.boards.entry(doc_id.to_string()).or_default();
        f(entry)
    })
}

pub(crate) fn get_draft(key: &str) -> String {
    with_chrome(|c| c.drafts.get(key).cloned().unwrap_or_default())
}

pub(crate) fn set_draft(key: &str, val: impl Into<String>) {
    with_chrome_mut(|c| {
        c.drafts.insert(key.to_string(), val.into());
    });
}

pub(crate) fn is_field_focused(key: &str) -> bool {
    with_chrome(|c| c.focused_field.as_deref() == Some(key))
}

fn set_field_focused(key: &str, focused: bool) {
    with_chrome_mut(|c| {
        if focused {
            c.focused_field = Some(key.to_string());
        } else if c.focused_field.as_deref() == Some(key) {
            c.focused_field = None;
        }
    });
}

// ---------------------------------------------------------------------------
// Shared visual / geometry / notification helpers
// ---------------------------------------------------------------------------

/// Apply the floating liquid-glass chrome styling matching `whiteboard/glass.css` & `chat/floating/glass.css`.
pub(crate) fn wb_glass(cx: &Cx<State>, base: El) -> El {
    let t = tok(cx);
    let mut e = base
        .fill(t.lg_overlay_base.alpha(t.lg_alpha_overlay))
        .border(1.0, t.lg_hairline)
        .shadow(8.0, 30.0, t.lg_scrim);
    if cx.blur_allowed() {
        e = e.backdrop_blur(t.lg_blur_overlay);
    }
    e
}

/// Swallow pointer clicks, drags, hovers, and wheel events on floating overlays so interacting with
/// toolbars, header pills, selection bubbles, drawers, or composers never starts a canvas marquee
/// or ink stroke underneath.
pub(crate) fn swallow_pointer(base: El) -> El {
    base.hit()
        .on_background_press(|_s: &mut State, _tx: &mut Tx| {})
}

/// Map `FrameColour` to its theme token colour (zero hardcoded colour literals).
pub(crate) fn frame_colour_swatch(t: &Tok, c: FrameColour) -> Color {
    match c {
        FrameColour::Blue => t.wb_blue,
        FrameColour::Green => t.wb_green,
        FrameColour::Amber => t.wb_amber,
        FrameColour::Red => t.wb_red,
        FrameColour::Violet => t.wb_violet,
        FrameColour::Neutral => t.fg_tertiary,
    }
}

/// Map `InkColour` to its theme token colour (zero hardcoded colour literals).
pub(crate) fn ink_colour_swatch(t: &Tok, c: InkColour) -> Color {
    match c {
        InkColour::Ink => t.fg_primary,
        InkColour::Blue => t.wb_blue,
        InkColour::Green => t.wb_green,
        InkColour::Amber => t.wb_amber,
        InkColour::Red => t.wb_red,
        InkColour::Violet => t.wb_violet,
    }
}

pub(crate) const ALL_FRAME_COLOURS: [FrameColour; 6] = [
    FrameColour::Blue,
    FrameColour::Green,
    FrameColour::Amber,
    FrameColour::Red,
    FrameColour::Violet,
    FrameColour::Neutral,
];

pub(crate) const ALL_INK_COLOURS: [InkColour; 6] = [
    InkColour::Ink,
    InkColour::Blue,
    InkColour::Green,
    InkColour::Amber,
    InkColour::Red,
    InkColour::Violet,
];

pub(crate) fn frame_colour_name(c: FrameColour) -> &'static str {
    match c {
        FrameColour::Blue => "Blue",
        FrameColour::Green => "Green",
        FrameColour::Amber => "Amber",
        FrameColour::Red => "Red",
        FrameColour::Violet => "Violet",
        FrameColour::Neutral => "Neutral",
    }
}

pub(crate) fn ink_colour_name(c: InkColour) -> &'static str {
    match c {
        InkColour::Ink => "Ink",
        InkColour::Blue => "Blue",
        InkColour::Green => "Green",
        InkColour::Amber => "Amber",
        InkColour::Red => "Red",
        InkColour::Violet => "Violet",
    }
}

pub(crate) fn gen_id(prefix: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{n}", now_ms())
}

/// Push a transient status notice toast.
pub(crate) fn notify(s: &mut State, kind: NoticeKind, msg: impl Into<String>, detail: Option<String>) {
    let now = now_ms();
    push_notice(
        s,
        NoticeItem {
            id: gen_id("wb-notice"),
            kind,
            text: msg.into(),
            detail,
            created_ms: now,
            expires_ms: Some(now.saturating_add(4_200)),
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Push a toast with an `"Open"` action button that navigates to `open_path`.
pub(crate) fn notify_with_open(
    s: &mut State,
    kind: NoticeKind,
    msg: impl Into<String>,
    detail: Option<String>,
    open_path: String,
) {
    let now = now_ms();
    let notice = NoticeItem {
        id: gen_id("wb-notice"),
        kind,
        text: msg.into(),
        detail,
        created_ms: now,
        expires_ms: Some(now.saturating_add(6_000)),
        action_label: Some("Open".to_string()),
        cancel_label: None,
    };
    let cb: Rc<dyn Fn(&mut State, &mut Tx)> = Rc::new(move |s: &mut State, tx: &mut Tx| {
        crate::app::navigate_view(s, open_path.clone(), tx);
    });
    push_notice_with_actions(s, notice, Some(cb), None);
}

/// Compute a non-overlapping world coordinate near the center of the current viewport.
pub(crate) fn free_spot(board: &Board, vp: Viewport, view_w: f64, view_h: f64, w: f64, h: f64) -> (f64, f64) {
    let zoom = vp.zoom.max(0.1);
    let cx_world = (view_w * 0.5 - vp.x) / zoom;
    let cy_world = (view_h * 0.5 - vp.y) / zoom;
    let mut x = cx_world - w * 0.5;
    let mut y = cy_world - h * 0.5;
    for _ in 0..16 {
        let overlaps = board.cards.values().any(|c| {
            x < c.x + c.w + 12.0 && x + w + 12.0 > c.x && y < c.y + c.h + 12.0 && y + h + 12.0 > c.y
        });
        if !overlaps {
            break;
        }
        x += 32.0;
        y += 28.0;
    }
    (x.round(), y.round())
}

/// Center viewport on a world bounding box, accounting for an open Outline drawer on the left.
pub(crate) fn focus_box(ob: &mut OpenBoardState, doc_id: &str, x: f64, y: f64, w: f64, h: f64) {
    let ch = board_chrome(doc_id);
    let (cw, ch_h) = ch.canvas_size;
    let left_inset = if ob.outline_open && !ch.present_mode {
        f64::from(ch.outline_width)
    } else {
        0.0
    };
    let avail_w = (cw - left_inset).max(240.0);
    let avail_h = ch_h.max(200.0);
    let zoom = ob.viewport.zoom.clamp(0.15, 3.0);
    let target_cx = x + w * 0.5;
    let target_cy = y + h * 0.5;
    ob.viewport.x = left_inset + avail_w * 0.5 - target_cx * zoom;
    ob.viewport.y = avail_h * 0.5 - target_cy * zoom;
}

/// Zoom around canvas center, clamping to `[0.15, 3.0]`.
pub(crate) fn zoom_to(ob: &mut OpenBoardState, doc_id: &str, next_zoom: f64) {
    let ch = board_chrome(doc_id);
    let (cw, ch_h) = ch.canvas_size;
    let old_zoom = ob.viewport.zoom.max(0.05);
    let clamped = next_zoom.clamp(0.15, 3.0);
    let cx = cw * 0.5;
    let cy = ch_h * 0.5;
    let world_x = (cx - ob.viewport.x) / old_zoom;
    let world_y = (cy - ob.viewport.y) / old_zoom;
    ob.viewport.zoom = clamped;
    ob.viewport.x = cx - world_x * clamped;
    ob.viewport.y = cy - world_y * clamped;
}

/// Fit the entire board into the visible canvas area (accounting for open Outline drawer).
pub(crate) fn fit_all_board(ob: &mut OpenBoardState, doc_id: &str) {
    let ch = board_chrome(doc_id);
    let (cw, ch_h) = ch.canvas_size;
    let left_inset = if ob.outline_open && !ch.present_mode {
        f64::from(ch.outline_width)
    } else {
        0.0
    };
    let avail_w = (cw - left_inset).max(240.0);
    let avail_h = ch_h.max(200.0);
    let mut vp = fit::fit_board(&ob.board, avail_w, avail_h);
    vp.x += left_inset;
    ob.viewport = vp;
}

/// Perform local undo on `OpenBoardState::undo_stack`.
pub(crate) fn do_undo(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let mut did = false;
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id)
        && let Some(snap) = ob.undo_stack.undo_snapshots.pop()
    {
        ob.undo_stack.redo_snapshots.push(snap);
        ob.yjs_revision = ob.yjs_revision.wrapping_add(1);
        did = true;
    }
    if did {
        notify(s, NoticeKind::Info, "Undid last change", None);
        tx.instant();
    }
}

/// Perform local redo on `OpenBoardState::undo_stack`.
pub(crate) fn do_redo(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let mut did = false;
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id)
        && let Some(snap) = ob.undo_stack.redo_snapshots.pop()
    {
        ob.undo_stack.undo_snapshots.push(snap);
        ob.yjs_revision = ob.yjs_revision.wrapping_add(1);
        did = true;
    }
    if did {
        notify(s, NoticeKind::Info, "Redid change", None);
        tx.instant();
    }
}

/// Fetch bound sessions for `doc_id` via `WhiteboardSessions`.
pub(crate) fn refresh_bound_sessions(s: &mut State, doc_id: &str) {
    let already_loading = board_chrome(doc_id).sessions_loading;
    if already_loading {
        return;
    }
    with_board_chrome_mut(doc_id, |c| {
        c.sessions_loading = true;
    });
    let id_for_cb = doc_id.to_string();
    s.rpc
        .call::<WhiteboardSessions>((doc_id.to_string(),), move |s, res, tx| {
            with_board_chrome_mut(&id_for_cb, |c| {
                c.sessions_loading = false;
                c.sessions_loaded = true;
            });
            if let Ok(sessions) = res {
                let ob = s
                    .whiteboard
                    .open
                    .entry(id_for_cb.clone())
                    .or_insert_with(|| OpenBoardState {
                        doc_id: id_for_cb.clone(),
                        ..OpenBoardState::default()
                    });
                ob.bound_sessions = sessions;
                if ob.active_session.is_none()
                    && let Some(first) = ob.bound_sessions.first()
                {
                    ob.active_session = Some(first.session.clone());
                }
            }
            tx.instant();
        });
}

/// Create a new note document populated with the board's outline markdown and show an Open toast.
pub(crate) fn export_brief_as_note(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let (title, outline, project) = {
        let board_title = resolved_board_title(s, doc_id);
        let outline = s
            .whiteboard
            .open
            .get(doc_id)
            .map(|ob| outline_view::outline_text(&ob.board, &board_title))
            .unwrap_or_else(|| format!("# {board_title}\n"));
        let project = s
            .whiteboard
            .list
            .iter()
            .find(|d| d.id == doc_id)
            .and_then(|d| d.project.clone());
        (format!("{board_title} — Brief"), outline, project)
    };
    tx.copy(outline.clone());
    s.rpc.call::<DocCreate>(
        ("note".to_string(), Some(title.clone()), project),
        move |s, res, tx| {
            match res {
                Ok(doc) => {
                    notify_with_open(
                        s,
                        NoticeKind::Done,
                        format!("Exported \"{}\" as note", doc.title),
                        Some("Outline copied to clipboard".to_string()),
                        format!("/notes/{}", doc.id),
                    );
                }
                Err(err) => {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Could not export brief as note",
                        Some(err.message),
                    );
                }
            }
            tx.instant();
        },
    );
}

/// Resolve the display title for a whiteboard (`board.title` -> `doc_sync` meta -> `list` -> fallback).
pub(crate) fn resolved_board_title(s: &State, doc_id: &str) -> String {
    if let Some(ob) = s.whiteboard.open.get(doc_id)
        && !ob.board.title.trim().is_empty()
    {
        return ob.board.title.clone();
    }
    if let Some(ch) = s.doc_sync.channels.get(doc_id)
        && let Some(meta) = &ch.meta
        && !meta.title.trim().is_empty()
    {
        return meta.title.clone();
    }
    if let Some(row) = s.whiteboard.list.iter().find(|d| d.id == doc_id)
        && !row.title.trim().is_empty()
    {
        return row.title.clone();
    }
    "Untitled whiteboard".to_string()
}

/// Commit a whiteboard title rename (`DocRename` RPC + optimistic local update).
pub(crate) fn commit_board_rename(s: &mut State, doc_id: &str, raw_title: &str, tx: &mut Tx) {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return;
    }
    let next = trimmed.to_string();
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.board.title = next.clone();
    }
    if let Some(row) = s.whiteboard.list.iter_mut().find(|d| d.id == doc_id) {
        row.title = next.clone();
    }
    let id = doc_id.to_string();
    s.rpc.call::<DocRename>((id, next), move |s, res, tx| {
        if let Err(err) = res {
            notify(
                s,
                NoticeKind::Error,
                "Could not rename whiteboard",
                Some(err.message),
            );
        }
        tx.instant();
    });
    tx.instant();
}

/// Keyboard-editable single-line or multi-line input backed by `CHROME.drafts`.
///
/// Mirrors the proven `session/message_peer.rs::editable_field` pattern for frozen-state lanes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn editable_field(
    cx: &Cx<State>,
    key: impl Into<String>,
    value: &str,
    placeholder: &str,
    multiline: bool,
    compact: bool,
    on_change: Option<Rc<dyn Fn(&mut State, String, &mut Tx)>>,
    on_submit: Option<Rc<dyn Fn(&mut State, String, &mut Tx)>>,
    on_escape: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
) -> El {
    let t = tok(cx);
    let key_str = key.into();
    let focused = is_field_focused(&key_str);
    let empty = value.is_empty();
    let display = if empty {
        if focused {
            format!("▏{placeholder}")
        } else {
            placeholder.to_string()
        }
    } else if focused {
        format!("{value}▏")
    } else {
        value.to_string()
    };

    let bg = if compact {
        if focused {
            t.bg_layer_2
        } else {
            t.bg_layer_1.alpha(0.6)
        }
    } else if cx.system_dark() {
        t.input.alpha(0.32)
    } else {
        t.bg_layer_1
    };
    let border_col = if focused { t.ring } else { t.border_subtle };
    let text_col = if empty { t.muted_foreground } else { t.fg_primary };

    let k_click = key_str.clone();
    let k_focus = key_str.clone();
    let k_key = key_str.clone();
    let k_paste = key_str.clone();
    let on_change_paste = on_change.clone();
    let on_change_key = on_change;

    let label_el = if multiline {
        text(display)
            .font(text_sm(weight::NORMAL))
            .color(text_col)
            .w_full()
            .wrap()
    } else {
        text(display)
            .font(if compact {
                text_xs(weight::NORMAL)
            } else {
                text_sm(weight::NORMAL)
            })
            .color(text_col)
            .single_line()
            .truncate()
            .w_full()
    };

    col()
        .key(key_str)
        .w_full()
        .min_w(0.0)
        .min_h(if multiline {
            58.0
        } else if compact {
            26.0
        } else {
            32.0
        })
        .px(if compact { 8.0 } else { 10.0 })
        .py(if multiline {
            7.0
        } else if compact {
            4.0
        } else {
            6.0
        })
        .justify_center()
        .radius(if compact { radius::SM } else { radius::MD })
        .fill(bg)
        .border(if focused { 1.5 } else { 1.0 }, border_col)
        .focus_ring(2.0, 1.0, t.ring)
        .focusable(true)
        .cursor(Cursor::Text)
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            tx.focus(k_click.clone(), true);
        })
        .on_focus_change(move |_s: &mut State, is_focused: bool, tx: &mut Tx| {
            set_field_focused(&k_focus, is_focused);
            tx.instant();
        })
        .on_paste(move |s: &mut State, pasted: &str, tx: &mut Tx| {
            let mut cur = get_draft(&k_paste);
            let clean = if multiline {
                pasted.to_string()
            } else {
                pasted.replace(['\r', '\n'], " ")
            };
            cur.push_str(&clean);
            set_draft(&k_paste, cur.clone());
            if let Some(cb) = &on_change_paste {
                cb(s, cur, tx);
            }
            tx.instant();
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
            Key::Text(ch) => {
                if ev.mods.cmd || ev.mods.ctrl {
                    return false;
                }
                if !multiline && (ch.contains('\n') || ch.contains('\r')) {
                    return false;
                }
                let mut cur = get_draft(&k_key);
                cur.push_str(ch);
                set_draft(&k_key, cur.clone());
                if let Some(cb) = &on_change_key {
                    cb(s, cur, tx);
                }
                tx.instant();
                true
            }
            Key::Backspace => {
                let mut cur = get_draft(&k_key);
                if cur.pop().is_some() {
                    set_draft(&k_key, cur.clone());
                    if let Some(cb) = &on_change_key {
                        cb(s, cur, tx);
                    }
                    tx.instant();
                }
                true
            }
            Key::Enter => {
                if multiline && !ev.mods.cmd && !ev.mods.ctrl {
                    if ev.mods.shift {
                        let mut cur = get_draft(&k_key);
                        cur.push('\n');
                        set_draft(&k_key, cur.clone());
                        if let Some(cb) = &on_change_key {
                            cb(s, cur, tx);
                        }
                        tx.instant();
                        return true;
                    }
                }
                if let Some(cb) = &on_submit {
                    let cur = get_draft(&k_key);
                    cb(s, cur, tx);
                    return true;
                }
                if multiline {
                    let mut cur = get_draft(&k_key);
                    cur.push('\n');
                    set_draft(&k_key, cur.clone());
                    if let Some(cb) = &on_change_key {
                        cb(s, cur, tx);
                    }
                    tx.instant();
                    return true;
                }
                false
            }
            Key::Escape => {
                set_field_focused(&k_key, false);
                if let Some(cb) = &on_escape {
                    cb(s, tx);
                }
                tx.instant();
                true
            }
            _ => false,
        })
        .child(label_el)
}

/// Helper to create & place a new card at a free spot near viewport center, selecting it.
pub(crate) fn spawn_card(
    s: &mut State,
    doc_id: &str,
    kind: CardKind,
    title: impl Into<String>,
    body: impl Into<String>,
    w: f64,
    h: f64,
    colour: Option<FrameColour>,
    tx: &mut Tx,
) -> String {
    let ch = board_chrome(doc_id);
    let (cw, ch_h) = ch.canvas_size;
    let (x, y, z) = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| {
            let (fx, fy) = free_spot(&ob.board, ob.viewport, cw, ch_h, w, h);
            let max_z = ob.board.cards.values().map(|c| c.z).max().unwrap_or(0);
            (fx, fy, max_z + 1)
        })
        .unwrap_or((120.0, 120.0, 1));
    let id = gen_id("card");
    let card = Card {
        id: id.clone(),
        kind,
        x,
        y,
        w,
        h,
        z,
        title: title.into(),
        body: body.into(),
        colour,
        frame_id: None,
        state: CardState::Idle,
    };
    ops::add_card(s, doc_id, card, tx);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_frames.clear();
        ob.selected_links.clear();
        ob.selected_cards.insert(id.clone());
        ob.tool = WhiteboardTool::Select;
    }
    tx.instant();
    id
}

/// Create and place a new Frame around the current selection, or at viewport center if none.
pub(crate) fn spawn_frame(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let ch = board_chrome(doc_id);
    let (cw, ch_h) = ch.canvas_size;
    let frame = {
        let Some(ob) = s.whiteboard.open.get(doc_id) else {
            return;
        };
        let sel_cards: Vec<&Card> = ob
            .selected_cards
            .iter()
            .filter_map(|id| ob.board.cards.get(id))
            .collect();
        let (x, y, w, h) = if !sel_cards.is_empty() {
            let min_x = sel_cards.iter().map(|c| c.x).fold(f64::INFINITY, f64::min);
            let min_y = sel_cards.iter().map(|c| c.y).fold(f64::INFINITY, f64::min);
            let max_x = sel_cards
                .iter()
                .map(|c| c.x + c.w)
                .fold(f64::NEG_INFINITY, f64::max);
            let max_y = sel_cards
                .iter()
                .map(|c| c.y + c.h)
                .fold(f64::NEG_INFINITY, f64::max);
            (
                min_x - 32.0,
                min_y - 52.0,
                (max_x - min_x + 64.0).max(260.0),
                (max_y - min_y + 84.0).max(180.0),
            )
        } else {
            let (fx, fy) = free_spot(&ob.board, ob.viewport, cw, ch_h, 460.0, 320.0);
            (fx, fy, 460.0, 320.0)
        };
        let z = ob.board.frames.values().map(|f| f.z).max().unwrap_or(0) + 1;
        super::model::Frame {
            id: gen_id("frame"),
            title: "Section".to_string(),
            x,
            y,
            w,
            h,
            z,
            colour: FrameColour::Blue,
        }
    };
    let fid = frame.id.clone();
    ops::add_frame(s, doc_id, frame, tx);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.selected_cards.clear();
        ob.selected_links.clear();
        ob.selected_frames.clear();
        ob.selected_frames.insert(fid);
        ob.tool = WhiteboardTool::Select;
    }
    tx.instant();
}

/// Open a new Note document (`DocCreate`) and place a `CardKind::Page` referencing it.
pub(crate) fn spawn_page_card(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let board_id = doc_id.to_string();
    let project = s
        .whiteboard
        .list
        .iter()
        .find(|d| d.id == doc_id)
        .and_then(|d| d.project.clone());
    s.rpc.call::<DocCreate>(
        ("note".to_string(), Some("Untitled page".to_string()), project),
        move |s, res, tx| {
            match res {
                Ok(doc) => {
                    spawn_card(
                        s,
                        &board_id,
                        CardKind::Page {
                            doc_id: doc.id.clone(),
                        },
                        doc.title,
                        "",
                        340.0,
                        260.0,
                        None,
                        tx,
                    );
                }
                Err(err) => {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Could not create page note",
                        Some(err.message),
                    );
                }
            }
            tx.instant();
        },
    );
    tx.instant();
}

/// Close the whiteboard (navigate back in FullWindow or close tile in Tile mode).
pub(crate) fn close_whiteboard(s: &mut State, host: &ViewHost, tx: &mut Tx) {
    match host {
        ViewHost::FullWindow => navigate(s, Route::View("/whiteboards".to_string()), tx),
        ViewHost::Tile { tile_id, .. } => {
            let leaf = lib_panes::tile_leaf(tile_id);
            lib_panes::close_pane(s, &leaf, tx);
        }
    }
}

// ---------------------------------------------------------------------------
// Top floating header pills
// ---------------------------------------------------------------------------

fn save_status_badge(cx: &Cx<State>, status: &SaveStatusKind) -> El {
    let t = tok(cx);
    let (dot_col, label) = match status {
        SaveStatusKind::Saved | SaveStatusKind::Idle => (t.status_success_fg, "Saved"),
        SaveStatusKind::Saving => (t.status_warning_fg, "Saving…"),
        SaveStatusKind::Offline(_) => (t.status_warning_fg, "Offline"),
        SaveStatusKind::Error(_) => (t.status_danger_fg, "Sync error"),
    };
    row()
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_2.alpha(0.55))
        .child(el().size(7.0, 7.0).radius(radius::FULL).fill(dot_col))
        .child(
            text(label)
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .single_line(),
        )
}

fn peer_presence_avatars(s: &State, cx: &Cx<State>, doc_id: &str) -> Option<El> {
    let ch = s.doc_sync.channels.get(doc_id)?;
    if ch.awareness.peers.is_empty() {
        return None;
    }
    let t = tok(cx);
    let palette = [t.wb_blue, t.wb_green, t.wb_amber, t.wb_violet, t.wb_red];
    let mut avatars = row().items_center().gap(3.0);
    for (idx, peer) in ch.awareness.peers.values().take(4).enumerate() {
        let initial = peer
            .name
            .trim()
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_string());
        let bg = palette[idx % palette.len()];
        avatars = avatars.child(
            el()
                .key(format!("wb/{doc_id}/peer/{}", peer.client_id))
                .size(22.0, 22.0)
                .radius(radius::FULL)
                .fill(bg.alpha(0.2))
                .border(1.0, bg)
                .center()
                .label(peer.name.clone())
                .child(
                    text(initial)
                        .font(text_px(10.5, 13.0, weight::SEMIBOLD))
                        .color(bg)
                        .single_line(),
                ),
        );
    }
    let extra = ch.awareness.peers.len().saturating_sub(4);
    if extra > 0 {
        avatars = avatars.child(
            text(format!("+{extra}"))
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .single_line(),
        );
    }
    Some(avatars)
}

fn top_left_header_pill(s: &State, cx: &Cx<State>, doc_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let ch = board_chrome(doc_id);
    let title = resolved_board_title(s, doc_id);
    let save_stat = crate::doc_sync::save_status(s, doc_id);
    let draft_key = format!("wb/{doc_id}/title-draft");

    let mut pill = row()
        .key(format!("wb/{doc_id}/header-left"))
        .items_center()
        .gap(6.0)
        .h(38.0)
        .px(8.0)
        .radius(radius::FULL);

    // Back button (to /whiteboards in FullWindow, or compact chevron in Tile)
    let host_back = host.clone();
    pill = pill.child(
        el()
            .key(format!("wb/{doc_id}/back-btn"))
            .role("button")
            .label("All whiteboards")
            .size(26.0, 26.0)
            .radius(radius::FULL)
            .center()
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.5))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_back, "/whiteboards", tx);
            })
            .child(icons::arrow_left(14.0, t.fg_secondary)),
    );

    // Editable title
    if ch.editing_title {
        let draft = get_draft(&draft_key);
        let id_sub = doc_id.to_string();
        let id_esc = doc_id.to_string();
        pill = pill.child(
            el()
                .w(210.0)
                .child(editable_field(
                    cx,
                    draft_key.clone(),
                    &draft,
                    "Whiteboard title",
                    false,
                    true,
                    None,
                    Some(Rc::new(move |s: &mut State, val: String, tx: &mut Tx| {
                        with_board_chrome_mut(&id_sub, |c| c.editing_title = false);
                        commit_board_rename(s, &id_sub, &val, tx);
                    })),
                    Some(Rc::new(move |_s: &mut State, tx: &mut Tx| {
                        with_board_chrome_mut(&id_esc, |c| c.editing_title = false);
                        tx.instant();
                    })),
                )),
        );
    } else {
        let id_ed = doc_id.to_string();
        let cur_title = title.clone();
        let dk = draft_key.clone();
        pill = pill.child(
            row()
                .key(format!("wb/{doc_id}/title-trigger"))
                .role("button")
                .label("Rename whiteboard")
                .items_center()
                .gap(5.0)
                .px(8.0)
                .h(26.0)
                .max_w(260.0)
                .radius(radius::FULL)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.45))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    set_draft(&dk, cur_title.clone());
                    with_board_chrome_mut(&id_ed, |c| c.editing_title = true);
                    tx.focus(dk.clone(), true);
                    tx.instant();
                })
                .child(
                    text(title)
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .single_line()
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(icons::pencil(11.0, t.fg_tertiary)),
        );
    }

    // Sync dot pill
    pill = pill.child(save_status_badge(cx, &save_stat));

    // Peer presence avatars
    if let Some(peers) = peer_presence_avatars(s, cx, doc_id) {
        pill = pill.child(peers);
    }

    swallow_pointer(wb_glass(cx, pill))
}

fn top_right_header_pill(s: &State, cx: &Cx<State>, doc_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let ob = s.whiteboard.open.get(doc_id);
    let outline_open = ob.is_some_and(|o| o.outline_open);
    let zoom_pct = ob
        .map(|o| (o.viewport.zoom * 100.0).round() as i32)
        .unwrap_or(100);

    let mut bar = row()
        .key(format!("wb/{doc_id}/header-right"))
        .items_center()
        .gap(4.0)
        .h(38.0)
        .px(6.0)
        .radius(radius::FULL);

    // Outline drawer toggle
    let id_out = doc_id.to_string();
    let out_btn = row()
        .key(format!("wb/{doc_id}/outline-toggle"))
        .role("button")
        .label("Toggle outline")
        .items_center()
        .gap(5.0)
        .h(26.0)
        .px(9.0)
        .radius(radius::FULL)
        .fill(if outline_open {
            t.primary.alpha(0.14)
        } else {
            Color::TRANSPARENT
        })
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.5))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&id_out) {
                ob.outline_open = !ob.outline_open;
            }
            tx.instant();
        })
        .child(icons::list_tree(
            13.5,
            if outline_open {
                t.fg_accent
            } else {
                t.fg_secondary
            },
        ))
        .child(
            text("Outline")
                .font(text_xs(weight::MEDIUM))
                .color(if outline_open {
                    t.fg_accent
                } else {
                    t.fg_primary
                })
                .single_line(),
        );
    bar = bar.child(out_btn);

    // Divider
    bar = bar.child(el().w(1.0).h(16.0).fill(t.border_subtle));

    // Zoom `-` / `100%` / `+` / `Fit all`
    let id_zm = doc_id.to_string();
    let zoom_out_btn = el()
        .key(format!("wb/{doc_id}/zoom-out"))
        .role("button")
        .label("Zoom out")
        .size(24.0, 24.0)
        .radius(radius::FULL)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.5))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&id_zm) {
                let next = ob.viewport.zoom / 1.2;
                zoom_to(ob, &id_zm, next);
            }
            tx.instant();
        })
        .child(icons::minus(12.0, t.fg_secondary));

    let id_z100 = doc_id.to_string();
    let zoom_pct_btn = el()
        .key(format!("wb/{doc_id}/zoom-100"))
        .role("button")
        .label("Reset zoom to 100%")
        .h(24.0)
        .px(6.0)
        .radius(radius::FULL)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.5))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&id_z100) {
                zoom_to(ob, &id_z100, 1.0);
            }
            tx.instant();
        })
        .child(
            text(format!("{zoom_pct}%"))
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_primary)
                .single_line(),
        );

    let id_zp = doc_id.to_string();
    let zoom_in_btn = el()
        .key(format!("wb/{doc_id}/zoom-in"))
        .role("button")
        .label("Zoom in")
        .size(24.0, 24.0)
        .radius(radius::FULL)
        .center()
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.5))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&id_zp) {
                let next = ob.viewport.zoom * 1.2;
                zoom_to(ob, &id_zp, next);
            }
            tx.instant();
        })
        .child(icons::plus(12.0, t.fg_secondary));

    let id_fit = doc_id.to_string();
    let fit_btn = row()
        .key(format!("wb/{doc_id}/fit-all"))
        .role("button")
        .label("Fit all")
        .items_center()
        .gap(4.0)
        .h(24.0)
        .px(8.0)
        .radius(radius::FULL)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.5))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(ob) = s.whiteboard.open.get_mut(&id_fit) {
                fit_all_board(ob, &id_fit);
            }
            tx.instant();
        })
        .child(icons::scan(12.0, t.fg_secondary))
        .child(
            text("Fit")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .single_line(),
        );

    bar = bar
        .child(zoom_out_btn)
        .child(zoom_pct_btn)
        .child(zoom_in_btn)
        .child(fit_btn);

    // Divider
    bar = bar.child(el().w(1.0).h(16.0).fill(t.border_subtle));

    // Share / Export dropdown menu
    let share_key = format!("wb/{doc_id}/share-menu");
    let share_open = s.ui.is_open(&share_key);
    let sk_trig = share_key.clone();
    let share_trigger = row()
        .key(format!("{share_key}/trigger"))
        .role("button")
        .label("Share or export")
        .items_center()
        .gap(4.0)
        .h(26.0)
        .px(9.0)
        .radius(radius::FULL)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(t.accent.alpha(0.5))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(&sk_trig);
            tx.instant();
        })
        .child(icons::share_2(13.0, t.fg_secondary))
        .child(
            text("Share")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .single_line(),
        );

    let id_cp = doc_id.to_string();
    let id_exp = doc_id.to_string();
    let id_lnk = doc_id.to_string();
    let id_pres = doc_id.to_string();
    let id_split = doc_id.to_string();
    let split_title = resolved_board_title(s, doc_id);

    let share_entries: Vec<DropdownEntry> = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &share_key,
            "copy-outline",
            "Copy outline",
            DropdownMenuItemProps::default().icon(icons::copy(13.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                let title = resolved_board_title(s, &id_cp);
                let md = s
                    .whiteboard
                    .open
                    .get(&id_cp)
                    .map(|ob| outline_view::outline_text(&ob.board, &title))
                    .unwrap_or_default();
                tx.copy(md);
                notify(s, NoticeKind::Done, "Outline copied", None);
                tx.instant();
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &share_key,
            "export-brief",
            "Export as note",
            DropdownMenuItemProps::default().icon(icons::file_text(13.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                export_brief_as_note(s, &id_exp, tx);
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &share_key,
            "copy-link",
            "Copy route path",
            DropdownMenuItemProps::default().icon(icons::link_2(13.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                tx.copy(format!("/whiteboards/{id_lnk}"));
                notify(s, NoticeKind::Done, "Whiteboard path copied", None);
                tx.instant();
            },
        )),
        DropdownEntry::Separator,
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &share_key,
            "open-split",
            "Open in split pane",
            DropdownMenuItemProps::default().icon(icons::columns_2(13.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                open_whiteboard_tile(s, "", &id_split, Some(&split_title), None, tx);
                tx.instant();
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            &share_key,
            "present",
            "Present mode",
            DropdownMenuItemProps::default().icon(icons::play(13.0, t.fg_secondary)),
            move |_s: &mut State, tx: &mut Tx| {
                with_board_chrome_mut(&id_pres, |c| c.present_mode = true);
                tx.instant();
            },
        )),
    ];

    let share_menu = dropdown_menu_with(
        cx,
        share_key,
        share_open,
        share_trigger,
        share_entries,
        DropdownMenuProps::default()
            .side(rune::Side::Bottom)
            .side_offset(6.0)
            .wire_trigger_toggle(false),
    );
    bar = bar.child(share_menu);

    // Close button in FullWindow mode
    if matches!(host, ViewHost::FullWindow) {
        let host_close = host.clone();
        bar = bar.child(
            el()
                .key(format!("wb/{doc_id}/close-btn"))
                .role("button")
                .label("Close whiteboard")
                .size(26.0, 26.0)
                .radius(radius::FULL)
                .center()
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.5))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    close_whiteboard(s, &host_close, tx);
                })
                .child(icons::x(13.5, t.fg_secondary)),
        );
    }

    swallow_pointer(wb_glass(cx, bar))
}

// ---------------------------------------------------------------------------
// Inline Chooser Dialog (Web URL / File excerpt / Session artifact / Terminal)
// ---------------------------------------------------------------------------

fn chooser_dialog(s: &State, cx: &Cx<State>, doc_id: &str) -> Option<El> {
    let kind = board_chrome(doc_id).chooser?;
    let t = tok(cx);
    let dialog_key = format!("wb/{doc_id}/chooser");
    let id_close = doc_id.to_string();

    let content = match kind {
        ChooserKind::Web => {
            let dk = format!("wb/{doc_id}/chooser-web-url");
            let val = get_draft(&dk);
            let id_add = doc_id.to_string();
            let dk_add = dk.clone();
            let id_sub = doc_id.to_string();
            col()
                .w_full()
                .gap(12.0)
                .child(
                    text("Add web card")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text("Enter a URL to embed a live or snapshot web card on this whiteboard.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                )
                .child(editable_field(
                    cx,
                    dk.clone(),
                    &val,
                    "https://example.com",
                    false,
                    false,
                    None,
                    Some(Rc::new(move |s: &mut State, raw: String, tx: &mut Tx| {
                        add_web_card_from_url(s, &id_sub, &raw, tx);
                    })),
                    None,
                ))
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .child(
                            button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                                move |_s: &mut State, tx: &mut Tx| {
                                    with_board_chrome_mut(&id_add, |c| c.chooser = None);
                                    tx.instant();
                                },
                            ),
                        )
                        .child({
                            let id_ok = doc_id.to_string();
                            button(cx, "Add web card", ButtonVariant::Default, ButtonSize::Sm)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    let raw = get_draft(&dk_add);
                                    add_web_card_from_url(s, &id_ok, &raw, tx);
                                })
                        }),
                )
        }
        ChooserKind::File => {
            let dk_path = format!("wb/{doc_id}/chooser-file-path");
            let dk_body = format!("wb/{doc_id}/chooser-file-body");
            let path_val = get_draft(&dk_path);
            let body_val = get_draft(&dk_body);
            let id_cancel = doc_id.to_string();
            let id_ok = doc_id.to_string();
            let dk_p = dk_path.clone();
            let dk_b = dk_body.clone();
            col()
                .w_full()
                .gap(10.0)
                .child(
                    text("Add file excerpt")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text("File path")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(editable_field(
                    cx,
                    dk_path,
                    &path_val,
                    "src/main.rs:1-40",
                    false,
                    false,
                    None,
                    None,
                    None,
                ))
                .child(
                    text("Excerpt (optional)")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(editable_field(
                    cx,
                    dk_body,
                    &body_val,
                    "Paste code or notes…",
                    true,
                    false,
                    None,
                    None,
                    None,
                ))
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .child(
                            button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                                move |_s: &mut State, tx: &mut Tx| {
                                    with_board_chrome_mut(&id_cancel, |c| c.chooser = None);
                                    tx.instant();
                                },
                            ),
                        )
                        .child(
                            button(cx, "Place card", ButtonVariant::Default, ButtonSize::Sm)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    let p = get_draft(&dk_p).trim().to_string();
                                    let b = get_draft(&dk_b);
                                    if p.is_empty() {
                                        return;
                                    }
                                    let content = if b.trim().is_empty() {
                                        format!("`{p}`")
                                    } else {
                                        format!("`{p}`\n\n```\n{b}\n```")
                                    };
                                    spawn_card(
                                        s,
                                        &id_ok,
                                        CardKind::Text,
                                        p,
                                        content,
                                        340.0,
                                        220.0,
                                        None,
                                        tx,
                                    );
                                    set_draft(&dk_p, "");
                                    set_draft(&dk_b, "");
                                    with_board_chrome_mut(&id_ok, |c| c.chooser = None);
                                }),
                        ),
                )
        }
        ChooserKind::Artifact => {
            let ch = board_chrome(doc_id);
            let id_cancel = doc_id.to_string();
            let id_ref = doc_id.to_string();
            let mut list_col = col().w_full().gap(4.0);
            if ch.artifacts_loading {
                list_col = list_col.child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .py(12.0)
                        .child(
                            icons::loader_circle(14.0, t.fg_tertiary)
                                .looping(LoopSpec::rotation(1.0).essential(true)),
                        )
                        .child(
                            text("Loading artifacts…")
                                .font(text_sm(weight::NORMAL))
                                .color(t.fg_secondary),
                        ),
                );
            } else if ch.artifacts.is_empty() {
                list_col = list_col.child(
                    text("No artifacts available yet.")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .py(12.0),
                );
            } else {
                for art in ch.artifacts.iter().take(40) {
                    let id_pick = doc_id.to_string();
                    let a_title = if art.title.trim().is_empty() {
                        art.name.clone()
                    } else {
                        art.title.clone()
                    };
                    let a_call = art.call_id.clone();
                    let a_mime = art.mime.clone();
                    let a_path = format!("/artifacts/{a_call}");
                    let is_img = a_mime.starts_with("image/");
                    let a_origin = art.origin.clone().or_else(|| Some(art.path.clone()));
                    let caption = a_title.clone();
                    list_col = list_col.child(
                        row()
                            .key(format!("wb/{doc_id}/art/{}", art.id))
                            .role("button")
                            .w_full()
                            .items_center()
                            .gap(8.0)
                            .px(10.0)
                            .py(7.0)
                            .radius(radius::MD)
                            .focusable(true)
                            .press_on_return()
                            .cursor(Cursor::Pointer)
                            .hover_fill(t.accent.alpha(0.6))
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                if is_img {
                                    spawn_card(
                                        s,
                                        &id_pick,
                                        CardKind::Image {
                                            blob_id: None,
                                            url: a_origin.clone(),
                                            caption: caption.clone(),
                                        },
                                        caption.clone(),
                                        "",
                                        340.0,
                                        240.0,
                                        None,
                                        tx,
                                    );
                                } else {
                                    spawn_card(
                                        s,
                                        &id_pick,
                                        CardKind::View {
                                            path: a_path.clone(),
                                            tile_kind: Some("artifact".to_string()),
                                        },
                                        caption.clone(),
                                        "",
                                        360.0,
                                        260.0,
                                        None,
                                        tx,
                                    );
                                }
                                with_board_chrome_mut(&id_pick, |c| c.chooser = None);
                            })
                            .child(if is_img {
                                icons::image(14.0, t.fg_secondary)
                            } else {
                                icons::file_code(14.0, t.fg_secondary)
                            })
                            .child(
                                text(a_title)
                                    .font(text_sm(weight::MEDIUM))
                                    .color(t.fg_primary)
                                    .single_line()
                                    .truncate()
                                    .grow(1.0)
                                    .min_w(0.0),
                            )
                            .child(
                                text(a_mime)
                                    .font(text_xs_mono(weight::NORMAL))
                                    .color(t.fg_tertiary)
                                    .single_line(),
                            ),
                    );
                }
            }
            col()
                .w_full()
                .gap(10.0)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .child(
                            text("Add artifact")
                                .font(text_base(weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(
                            button(cx, "Refresh", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                                move |s: &mut State, tx: &mut Tx| {
                                    fetch_artifacts_for_chooser(s, &id_ref, tx);
                                },
                            ),
                        ),
                )
                .child(
                    col()
                        .w_full()
                        .max_h(280.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec::default())
                        .child(list_col),
                )
                .child(
                    row().w_full().justify_end().child(
                        button(cx, "Close", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                            move |_s: &mut State, tx: &mut Tx| {
                                with_board_chrome_mut(&id_cancel, |c| c.chooser = None);
                                tx.instant();
                            },
                        ),
                    ),
                )
        }
        ChooserKind::Terminal => {
            let dk = format!("wb/{doc_id}/chooser-term-id");
            let val = get_draft(&dk);
            let id_cancel = doc_id.to_string();
            let id_ok = doc_id.to_string();
            let dk_ok = dk.clone();
            col()
                .w_full()
                .gap(12.0)
                .child(
                    text("Add terminal card")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text("Leave blank to embed the Terminals view, or enter a PTY id.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                )
                .child(editable_field(
                    cx,
                    dk,
                    &val,
                    "Optional PTY id (e.g. pty-1)",
                    false,
                    false,
                    None,
                    None,
                    None,
                ))
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .child(
                            button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Sm).on_press(
                                move |_s: &mut State, tx: &mut Tx| {
                                    with_board_chrome_mut(&id_cancel, |c| c.chooser = None);
                                    tx.instant();
                                },
                            ),
                        )
                        .child(
                            button(cx, "Add terminal", ButtonVariant::Default, ButtonSize::Sm)
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    let raw = get_draft(&dk_ok).trim().to_string();
                                    let (path, title) = if raw.is_empty() {
                                        ("/terminals".to_string(), "Terminals".to_string())
                                    } else {
                                        (
                                            format!("/terminals?pty={raw}"),
                                            format!("Terminal {raw}"),
                                        )
                                    };
                                    spawn_card(
                                        s,
                                        &id_ok,
                                        CardKind::View {
                                            path,
                                            tile_kind: Some("terminals".to_string()),
                                        },
                                        title,
                                        "",
                                        440.0,
                                        280.0,
                                        None,
                                        tx,
                                    );
                                    set_draft(&dk_ok, "");
                                    with_board_chrome_mut(&id_ok, |c| c.chooser = None);
                                }),
                        ),
                )
        }
    };

    Some(dialog_with(
        cx,
        dialog_key,
        true,
        content,
        DialogProps::default()
            .max_width(420.0)
            .padding(20.0)
            .on_close(move |_s: &mut State, tx: &mut Tx| {
                with_board_chrome_mut(&id_close, |c| c.chooser = None);
                tx.instant();
            }),
    ))
}

fn add_web_card_from_url(s: &mut State, doc_id: &str, raw: &str, tx: &mut Tx) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let title = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("Web")
        .to_string();
    spawn_card(
        s,
        doc_id,
        CardKind::Web {
            url: url.clone(),
            live: true,
        },
        title,
        "",
        460.0,
        340.0,
        None,
        tx,
    );
    set_draft(&format!("wb/{doc_id}/chooser-web-url"), "");
    with_board_chrome_mut(doc_id, |c| c.chooser = None);
}

pub(crate) fn fetch_artifacts_for_chooser(s: &mut State, doc_id: &str, tx: &mut Tx) {
    with_board_chrome_mut(doc_id, |c| c.artifacts_loading = true);
    let active_sess = s
        .whiteboard
        .open
        .get(doc_id)
        .and_then(|ob| ob.active_session.clone());
    let id_cb = doc_id.to_string();
    s.rpc.call::<ListArtifacts>(
        (active_sess, None, Some(40), None, None),
        move |_s, res, tx| {
            with_board_chrome_mut(&id_cb, |c| {
                c.artifacts_loading = false;
                c.artifacts_loaded = true;
                if let Ok(items) = res {
                    c.artifacts = items;
                }
            });
            tx.instant();
        },
    );
    tx.instant();
}

// ---------------------------------------------------------------------------
// Frozen seam: WhiteboardView
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let ch = board_chrome(doc_id);
    let doc_channel = s.doc_sync.channels.get(doc_id);
    let conn_state = doc_channel
        .map(|c| c.conn.clone())
        .unwrap_or(DocConnectionState::Idle);
    let has_open_board = s.whiteboard.open.contains_key(doc_id);

    // Kick off `store::ensure_loaded` and `WhiteboardSessions` lazily on first layout if needed.
    let needs_ensure = !has_open_board && !ch.ensure_requested;
    let needs_sessions = !ch.sessions_loaded && !ch.sessions_loading;

    // Connection error screen
    if let DocConnectionState::Error(err_msg) = &conn_state
        && !has_open_board
    {
        let id_retry = doc_id.to_string();
        let host_back = host.clone();
        return col()
            .key(format!("wb/{doc_id}/error"))
            .w_full().h_full()
            .fill(t.bg_page)
            .center()
            .gap(12.0)
            .padding(24.0)
            .child(icons::presentation(28.0, t.status_danger_fg))
            .child(
                text("Could not open whiteboard")
                    .font(text_base(weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(
                text(err_msg.clone())
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_secondary)
                    .max_w(420.0)
                    .wrap(),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(
                        button(cx, "Back to whiteboards", ButtonVariant::Outline, ButtonSize::Sm)
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                navigate_in_host(s, &host_back, "/whiteboards", tx);
                            }),
                    )
                    .child(
                        button(cx, "Retry", ButtonVariant::Default, ButtonSize::Sm).on_press(
                            move |s: &mut State, tx: &mut Tx| {
                                store::ensure_loaded(s, &id_retry, tx);
                                tx.instant();
                            },
                        ),
                    ),
            );
    }

    // Loading skeleton when opening and no board hydrated yet
    if matches!(conn_state, DocConnectionState::Opening) && !has_open_board {
        let id_boot = doc_id.to_string();
        return col()
            .key(format!("wb/{doc_id}/loading"))
            .w_full().h_full()
            .fill(t.bg_page)
            .center()
            .gap(10.0)
            .on_layout_tx(move |s: &mut State, rect: [f32; 4], tx: &mut Tx| {
                with_board_chrome_mut(&id_boot, |c| {
                    c.canvas_size = (f64::from(rect[2]), f64::from(rect[3]));
                });
                if needs_ensure {
                    with_board_chrome_mut(&id_boot, |c| c.ensure_requested = true);
                    store::ensure_loaded(s, &id_boot, tx);
                }
            })
            .child(
                icons::loader_circle(20.0, t.fg_tertiary)
                    .looping(LoopSpec::rotation(1.0).essential(true)),
            )
            .child(
                text("Opening whiteboard…")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_secondary),
            );
    }

    // Main canvas + floating overlays shell
    let id_layout = doc_id.to_string();
    let mut root = col()
        .key(format!("wb/{doc_id}/root"))
        .w_full().h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .clip()
        .on_layout_tx(move |s: &mut State, rect: [f32; 4], tx: &mut Tx| {
            let w = f64::from(rect[2]).max(1.0);
            let h = f64::from(rect[3]).max(1.0);
            with_board_chrome_mut(&id_layout, |c| {
                if (c.canvas_size.0 - w).abs() > 0.5 || (c.canvas_size.1 - h).abs() > 0.5 {
                    c.canvas_size = (w, h);
                }
            });
            if needs_ensure {
                with_board_chrome_mut(&id_layout, |c| c.ensure_requested = true);
                store::ensure_loaded(s, &id_layout, tx);
            }
            if needs_sessions {
                refresh_bound_sessions(s, &id_layout);
            }
        });

    // Optional origin-back band in full-window mode (when navigated from another view)
    if !ch.present_mode
        && let Some(band) = origin_back_band(s, cx, host)
    {
        root = root.child(band);
    }

    // Canvas workspace container (relative parent for all pinned overlays)
    let mut stage = col()
        .key(format!("wb/{doc_id}/stage"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .clip()
        .child(
            col()
                .key(format!("wb/{doc_id}/canvas-host"))
                .w_full().h_full()
                .min_h(0.0)
                .min_w(0.0)
                .child(canvas::view(s, cx, doc_id, host)),
        );

    if ch.present_mode {
        // Present mode hides all chrome except a floating "Stop presenting" pill at top-right.
        let id_stop = doc_id.to_string();
        let stop_pill = swallow_pointer(wb_glass(
            cx,
            row()
                .key(format!("wb/{doc_id}/stop-present"))
                .role("button")
                .label("Stop presenting")
                .items_center()
                .gap(6.0)
                .h(34.0)
                .px(12.0)
                .radius(radius::FULL)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent.alpha(0.5))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_board_chrome_mut(&id_stop, |c| c.present_mode = false);
                    tx.instant();
                })
                .child(icons::x(13.0, t.fg_primary))
                .child(
                    text("Stop presenting")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .single_line(),
                ),
        ))
        .pin(None, Some(14.0), Some(14.0), None);

        stage = stage.child(stop_pill);
    } else {
        // 1. Outline side drawer (left)
        if let Some(outline) = outline_view::view(s, cx, doc_id) {
            stage = stage.child(outline);
        }

        // 2. Top-left floating header pill (shifts right when Outline drawer is open)
        let left_x = if s.whiteboard.open.get(doc_id).is_some_and(|o| o.outline_open) {
            ch.outline_width + 14.0
        } else {
            14.0
        };
        stage = stage.child(
            top_left_header_pill(s, cx, doc_id, host).pin(Some(left_x), Some(12.0), None, None),
        );

        // 3. Top-right floating header pill
        stage = stage.child(
            top_right_header_pill(s, cx, doc_id, host).pin(None, Some(12.0), Some(14.0), None),
        );

        // 4. Contextual selection Bubble + agent ReplyBubble
        if let Some(bub) = bubble::view(s, cx, doc_id) {
            stage = stage.child(bub);
        }

        // 5. Right-edge vertical glass tool cluster (Cluster.tsx)
        stage = stage.child(cluster::view_cluster(s, cx, doc_id, host));

        // 6. Bottom-center floating tool dock (Select, Hand, Pen, Highlighter, Eraser, Lasso | + Sticky/Frame/Page/Task/View/Web | Undo/Redo)
        stage = stage.child(cluster::view_bottom_dock(s, cx, doc_id));

        // 7. Bottom-right floating Composer dock
        stage = stage.child(composer::view(s, cx, doc_id));

        // 8. Right-side CardSheet inspector drawer
        if let Some(sheet) = card_sheet::view(s, cx, doc_id) {
            stage = stage.child(sheet);
        }

        // 9. Modals / Pickers
        if let Some(tp) = tasks_picker::view(s, cx, doc_id) {
            stage = stage.child(tp);
        }
        if let Some(vp) = view_picker::view(s, cx, doc_id) {
            stage = stage.child(vp);
        }
        if let Some(cd) = chooser_dialog(s, cx, doc_id) {
            stage = stage.child(cd);
        }
    }

    // Global AddToWhiteboard dialog if triggered while on a whiteboard view
    if let Some(add_dlg) = add_to_whiteboard::view_dialog(s, cx) {
        stage = stage.child(add_dlg);
    }

    root.child(stage)
}
