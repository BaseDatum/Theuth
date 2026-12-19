//! AnnotationLayer (draw/pin/text/eraser strokes over images and media frames, synced via `media_notes` RPC).
//! Lane: `session-media`.
//! React source:
//! - `crates/desktop/ui/src/components/media/image/AnnotationLayer.tsx`
//! - `crates/desktop/ui/src/components/media/image/notesAdapter.ts`
//! - `crates/desktop/ui/src/components/media/image/controlBus.ts`
//! - `crates/desktop/ui/src/components/media/player/AnnotationBridge.tsx`

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{
    Color, Cursor, Cx, Drag, El, Key, KeyEvent, LineCap, Live, Phase, Shape, Tx, canvas_with, col,
    el, row, spacer, text,
};
use rune_kit::media_viewer::{
    AnnotationId, AnnotationKind, AnnotationStroke, MediaRect, MediaSlot, NormPoint, ViewerCamera,
    media_to_screen, screen_to_media_clamped,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::wire::{methods, types};

// ---------------------------------------------------------------------------
// Tool palette & domain types
// ---------------------------------------------------------------------------

/// Drawing/inspection tools supported by `AnnotationLayer` (covers both React's
/// `select | rectangle | polygon | freehand` and Rune's `Select | Pen | Pin | Text | Eraser` palette).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AnnotationToolKind {
    #[default]
    Select,
    Rect,
    Polygon,
    Pen,
    Pin,
    Text,
    Eraser,
}

impl AnnotationToolKind {
    pub const ALL: [Self; 7] = [
        Self::Select,
        Self::Rect,
        Self::Polygon,
        Self::Pen,
        Self::Pin,
        Self::Text,
        Self::Eraser,
    ];

    pub const COMPACT: [Self; 5] = [
        Self::Select,
        Self::Pen,
        Self::Pin,
        Self::Text,
        Self::Eraser,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Rect => "Rect",
            Self::Polygon => "Poly",
            Self::Pen => "Pen",
            Self::Pin => "Pin",
            Self::Text => "Text",
            Self::Eraser => "Eraser",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Select => "Select & inspect notes (V)",
            Self::Rect => "Draw rectangle region (R)",
            Self::Polygon => "Draw polygon region (G)",
            Self::Pen => "Freehand pen stroke (P)",
            Self::Pin => "Drop pin marker (M)",
            Self::Text => "Place text callout (T)",
            Self::Eraser => "Erase overlapping annotation (E)",
        }
    }

    pub fn icon(self, size: f32, color: Color) -> El {
        match self {
            Self::Select => icons::mouse_pointer_2(size, color),
            Self::Rect => icons::square(size, color),
            Self::Polygon => icons::pentagon(size, color),
            Self::Pen => icons::pencil(size, color),
            Self::Pin => icons::pin(size, color),
            Self::Text => icons::message_square_text(size, color),
            Self::Eraser => icons::eraser(size, color),
        }
    }
}

/// Control-bus action dispatched from engine (`media:control` -> `media_control_reply`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MediaControlAction {
    GetState,
    SetZoom { zoom: f32 },
    SetPan { x: f32, y: f32 },
    ResetView,
    SetCompare { position: f32, orientation: Option<String> },
    SelectIndex { index: usize },
    OpenLightbox,
    CloseLightbox,
    OpenAnnotations,
    CloseAnnotations,
    Snapshot,
}

/// Snapshot of image viewer state reported back via `MediaControlReply`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaImageControlState {
    pub mode: String,
    pub zoom: f32,
    pub pan: [f32; 2],
    pub compare_position: Option<f32>,
    pub active_index: usize,
    pub lightbox_open: bool,
    pub annotating: bool,
    pub note_count: usize,
}

/// Per-card interactive annotation state (stored in thread-local registry because `SessionState`
/// is frozen across lanes).
#[derive(Clone, Debug)]
pub struct CardAnnotationState {
    pub active: bool,
    pub tool: AnnotationToolKind,
    pub notes: Vec<types::MediaNote>,
    pub selected_note_id: Option<String>,
    /// Active drag rectangle in normalized `[0, 1]` coordinates `(start, current)`.
    pub draft_rect: Option<([f32; 2], [f32; 2])>,
    /// Active freehand / polygon polyline in normalized `[0, 1]` coordinates.
    pub draft_points: Vec<[f32; 2]>,
    /// Last hover position in normalized `[0, 1]` coordinates (for eraser preview ring).
    pub hover_norm: Option<[f32; 2]>,
    /// Live screen-space center for the eraser cursor preview ring (zero commits on hover move).
    pub(crate) eraser_pos: Live<[f32; 2]>,
    /// Live opacity (`0.0` hidden, `1.0` visible) for the eraser cursor preview ring.
    pub(crate) eraser_opacity: Live<f32>,
    /// Undo stack of previous note snapshots.
    pub undo_stack: Vec<Vec<types::MediaNote>>,
    /// Counter for deterministic local note IDs.
    pub next_seq: u64,
    /// Whether `media_notes_get` has already been dispatched for this card in live mode.
    pub rpc_loaded: bool,
    pub saving: bool,
    pub sent_feedback: bool,
    pub error: Option<String>,
    /// Optional paused video/audio timestamp (ms) when annotating a media frame.
    pub frame_t_ms: Option<u64>,
    /// Transient notice badge when an agent places or modifies annotations.
    pub agent_notice: Option<String>,
}

impl Default for CardAnnotationState {
    fn default() -> Self {
        Self {
            active: false,
            tool: AnnotationToolKind::default(),
            notes: Vec::new(),
            selected_note_id: None,
            draft_rect: None,
            draft_points: Vec::new(),
            hover_norm: None,
            eraser_pos: Live::new([0.0, 0.0]),
            eraser_opacity: Live::new(0.0),
            undo_stack: Vec::new(),
            next_seq: 0,
            rpc_loaded: false,
            saving: false,
            sent_feedback: false,
            error: None,
            frame_t_ms: None,
            agent_notice: None,
        }
    }
}

thread_local! {
    static ANNOTATION_STORE: RefCell<BTreeMap<String, CardAnnotationState>> =
        const { RefCell::new(BTreeMap::new()) };
}

/// Run a closure with mutable access to the per-card annotation state.
pub(crate) fn with_card_state_mut<R>(
    key: &str,
    f: impl FnOnce(&mut CardAnnotationState) -> R,
) -> R {
    ANNOTATION_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let entry = map.entry(key.to_owned()).or_default();
        f(entry)
    })
}

/// Snapshot the current per-card annotation state (cheap clone for `view`).
/// Ensures the entry exists in `ANNOTATION_STORE` so `Live` handles stay shared with handlers.
pub(crate) fn snapshot_card_state(key: &str) -> CardAnnotationState {
    with_card_state_mut(key, |st| st.clone())
}

pub(crate) fn is_annotating(key: &str) -> bool {
    ANNOTATION_STORE.with(|store| store.borrow().get(key).is_some_and(|st| st.active))
}

pub(crate) fn set_annotating(key: &str, active: bool) {
    with_card_state_mut(key, |st| {
        st.active = active;
        if !active {
            st.draft_rect = None;
            st.draft_points.clear();
            st.eraser_opacity.set(0.0);
        }
    });
}

pub(crate) fn toggle_annotating(key: &str) -> bool {
    with_card_state_mut(key, |st| {
        st.active = !st.active;
        if !st.active {
            st.draft_rect = None;
            st.draft_points.clear();
            st.eraser_opacity.set(0.0);
        }
        st.active
    })
}

pub(crate) fn set_tool(key: &str, tool: AnnotationToolKind) {
    with_card_state_mut(key, |st| {
        st.tool = tool;
        st.draft_rect = None;
        st.draft_points.clear();
        if tool != AnnotationToolKind::Eraser {
            st.eraser_opacity.set(0.0);
        }
    });
}

/// Seed fixture/output notes once if the card has not yet been initialized.
pub(crate) fn seed_notes_once(
    key: &str,
    initial_notes: Vec<types::MediaNote>,
    initial_active: Option<bool>,
) {
    ANNOTATION_STORE.with(|store| {
        let mut map = store.borrow_mut();
        if let Some(existing) = map.get_mut(key) {
            if existing.notes.is_empty() && !existing.rpc_loaded && !initial_notes.is_empty() {
                existing.notes = initial_notes;
            }
            return;
        }
        let mut st = CardAnnotationState::default();
        st.notes = initial_notes;
        if let Some(a) = initial_active {
            st.active = a;
        }
        map.insert(key.to_owned(), st);
    });
}

/// Apply live `Event::MediaNotes` updates to all mounted cards matching `card_id`.
pub(crate) fn replace_notes(card_id: &str, notes: &[types::MediaNote]) {
    ANNOTATION_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let mut updated_any = false;
        for (k, st) in map.iter_mut() {
            if k == card_id || k.ends_with(card_id) {
                st.notes = notes.to_vec();
                st.rpc_loaded = true;
                updated_any = true;
            }
        }
        if !updated_any {
            let mut st = CardAnnotationState::default();
            st.notes = notes.to_vec();
            st.rpc_loaded = true;
            map.insert(card_id.to_owned(), st);
        }
    });
}

/// Returns `(total_notes, agent_notes)`.
pub(crate) fn note_counts(key: &str) -> (usize, usize) {
    ANNOTATION_STORE.with(|store| {
        let map = store.borrow();
        let Some(st) = map.get(key) else {
            return (0, 0);
        };
        let total = st.notes.len();
        let agent = st
            .notes
            .iter()
            .filter(|n| n.author == types::MediaNoteAuthor::Agent)
            .count();
        (total, agent)
    })
}

/// Append a timeline-anchored note (used by `AudioCard` and `VideoCard`).
pub(crate) fn add_timeline_note(
    key: &str,
    card_id: &str,
    t_ms: u64,
    comment: String,
    tags: Option<Vec<String>>,
) -> types::MediaNote {
    with_card_state_mut(key, |st| {
        st.undo_stack.push(st.notes.clone());
        st.next_seq = st.next_seq.saturating_add(1);
        let id = format!("note-{}-{}-{}", card_id, t_ms, st.next_seq);
        let note = types::MediaNote {
            author: types::MediaNoteAuthor::User,
            body: types::MediaNoteBody {
                tags,
                text: comment,
            },
            card: card_id.to_owned(),
            created: "2026-01-01T00:00:00Z".to_owned(),
            id: id.clone(),
            t_ms: Some(t_ms),
            target: types::MediaNoteTarget {
                normalized: Some(json!({ "t_ms": t_ms })),
                selector: json!({
                    "type": "FragmentSelector",
                    "conformsTo": "http://www.w3.org/TR/media-frags/",
                    "value": format!("t={:.3}", t_ms as f64 / 1000.0),
                }),
                source: Some(card_id.to_owned()),
            },
        };
        st.selected_note_id = Some(id);
        st.notes.push(note.clone());
        st.sent_feedback = false;
        note
    })
}

/// Remove a note by ID, recording undo state.
pub(crate) fn delete_note(key: &str, note_id: &str) -> bool {
    with_card_state_mut(key, |st| {
        let before = st.notes.len();
        let snap = st.notes.clone();
        st.notes.retain(|n| n.id != note_id);
        if st.notes.len() != before {
            st.undo_stack.push(snap);
            if st.selected_note_id.as_deref() == Some(note_id) {
                st.selected_note_id = None;
            }
            st.sent_feedback = false;
            true
        } else {
            false
        }
    })
}

/// Undo the last annotation edit for `key`.
pub(crate) fn undo_notes(key: &str) -> bool {
    with_card_state_mut(key, |st| {
        if let Some(prev) = st.undo_stack.pop() {
            st.notes = prev;
            true
        } else {
            false
        }
    })
}

/// Clear all user-authored notes on `key` (or all notes if `include_agent`).
pub(crate) fn clear_notes(key: &str, include_agent: bool) -> bool {
    with_card_state_mut(key, |st| {
        if st.notes.is_empty() {
            return false;
        }
        st.undo_stack.push(st.notes.clone());
        if include_agent {
            st.notes.clear();
        } else {
            st.notes
                .retain(|n| n.author == types::MediaNoteAuthor::Agent);
        }
        st.selected_note_id = None;
        true
    })
}

// ---------------------------------------------------------------------------
// W3C Web Annotation selector helpers (port of `notesAdapter.ts`)
// ---------------------------------------------------------------------------

/// Format a normalized `[0, 1]` rectangle as a W3C Media Fragment `FragmentSelector`.
pub fn normalize_rect_to_selector(x: f32, y: f32, w: f32, h: f32) -> Value {
    let cx = x.clamp(0.0, 1.0);
    let cy = y.clamp(0.0, 1.0);
    let cw = w.clamp(0.002, 1.0 - cx);
    let ch = h.clamp(0.002, 1.0 - cy);
    json!({
        "type": "FragmentSelector",
        "conformsTo": "http://www.w3.org/TR/media-frags/",
        "value": format!(
            "xywh=percent:{:.2},{:.2},{:.2},{:.2}",
            cx * 100.0,
            cy * 100.0,
            cw * 100.0,
            ch * 100.0
        ),
    })
}

/// Format normalized `[0, 1]` points as a W3C `SvgSelector`.
pub fn normalize_points_to_svg_selector(points: &[[f32; 2]], closed: bool) -> Value {
    let pts_str = points
        .iter()
        .map(|[x, y]| format!("{:.4},{:.4}", x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
        .collect::<Vec<_>>()
        .join(" ");
    let tag = if closed { "polygon" } else { "polyline" };
    json!({
        "type": "SvgSelector",
        "value": format!(
            "<svg viewBox=\"0 0 1 1\"><{tag} points=\"{pts_str}\" /></svg>"
        ),
    })
}

/// Format a pin or text callout at a single normalized `[0, 1]` point.
pub fn normalize_point_to_selector(pt: [f32; 2], kind: &str) -> Value {
    let x = pt[0].clamp(0.0, 1.0);
    let y = pt[1].clamp(0.0, 1.0);
    json!({
        "type": "PointSelector",
        "kind": kind,
        "x": x,
        "y": y,
    })
}

/// Parse a W3C `FragmentSelector` (`xywh=percent:x,y,w,h` or `xywh=pixel:...`) into normalized `[x, y, w, h]`.
pub fn parse_normalized_fragment(selector: &Value) -> Option<[f32; 4]> {
    let val = selector.get("value")?.as_str()?;
    if let Some(rest) = val.strip_prefix("xywh=percent:") {
        let nums: Vec<f32> = rest
            .split(',')
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .collect();
        if nums.len() == 4 {
            return Some([
                (nums[0] / 100.0).clamp(0.0, 1.0),
                (nums[1] / 100.0).clamp(0.0, 1.0),
                (nums[2] / 100.0).clamp(0.0, 1.0),
                (nums[3] / 100.0).clamp(0.0, 1.0),
            ]);
        }
    }
    None
}

/// Parse a W3C `SvgSelector` (`<polygon|polyline points="x,y ...">`) into `(points, closed)`.
pub fn parse_normalized_svg_points(selector: &Value) -> Option<(Vec<[f32; 2]>, bool)> {
    let val = selector.get("value")?.as_str()?;
    let closed = val.contains("<polygon");
    let marker = "points=\"";
    let start = val.find(marker)? + marker.len();
    let end = val[start..].find('"')? + start;
    let body = &val[start..end];
    let mut pts = Vec::new();
    for pair in body.split_whitespace() {
        let mut it = pair.split(',');
        if let (Some(xs), Some(ys)) = (it.next(), it.next())
            && let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>())
        {
            pts.push([x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]);
        }
    }
    if pts.is_empty() {
        None
    } else {
        Some((pts, closed))
    }
}

/// Parsed drawable geometry extracted from a [`types::MediaNote`].
#[derive(Clone, Debug, PartialEq)]
pub enum ParsedGeometry {
    Rect([f32; 4]),
    Path { points: Vec<[f32; 2]>, closed: bool },
    Pin([f32; 2]),
    TextCallout { pt: [f32; 2], label: String },
    TimelineOnly,
}

/// Extract normalized geometry from a W3C [`types::MediaNote`].
pub fn parse_note_geometry(note: &types::MediaNote) -> ParsedGeometry {
    let sel = &note.target.selector;
    let sel_type = sel.get("type").and_then(Value::as_str).unwrap_or("");
    if sel_type == "PointSelector" {
        if let (Some(x), Some(y)) = (
            sel.get("x").and_then(Value::as_f64),
            sel.get("y").and_then(Value::as_f64),
        ) {
            let pt = [(x as f32).clamp(0.0, 1.0), (y as f32).clamp(0.0, 1.0)];
            if sel.get("kind").and_then(Value::as_str) == Some("text") {
                return ParsedGeometry::TextCallout {
                    pt,
                    label: note.body.text.clone(),
                };
            }
            return ParsedGeometry::Pin(pt);
        }
    }
    if let Some(rect) = parse_normalized_fragment(sel) {
        return ParsedGeometry::Rect(rect);
    }
    if let Some((points, closed)) = parse_normalized_svg_points(sel) {
        return ParsedGeometry::Path { points, closed };
    }
    if let Some(norm) = &note.target.normalized {
        if let (Some(x), Some(y), Some(w), Some(h)) = (
            norm.get("x").and_then(Value::as_f64),
            norm.get("y").and_then(Value::as_f64),
            norm.get("w").and_then(Value::as_f64),
            norm.get("h").and_then(Value::as_f64),
        ) {
            return ParsedGeometry::Rect([x as f32, y as f32, w as f32, h as f32]);
        }
        if let (Some(x), Some(y)) = (
            norm.get("x").and_then(Value::as_f64),
            norm.get("y").and_then(Value::as_f64),
        ) {
            return ParsedGeometry::Pin([x as f32, y as f32]);
        }
    }
    ParsedGeometry::TimelineOnly
}

/// Convert a [`types::MediaNote`] into a `rune_kit::media_viewer::AnnotationStroke` when it has
/// spatial geometry (rect or polyline/polygon).
pub fn note_to_viewer_stroke(
    note: &types::MediaNote,
    seq: u64,
    user_color: Color,
    agent_color: Color,
) -> Option<AnnotationStroke> {
    let color = match note.author {
        types::MediaNoteAuthor::User => user_color,
        types::MediaNoteAuthor::Agent => agent_color,
    };
    let kind = match parse_note_geometry(note) {
        ParsedGeometry::Rect([x, y, w, h]) => AnnotationKind::Rect {
            min: NormPoint::new(x, y),
            max: NormPoint::new((x + w).min(1.0), (y + h).min(1.0)),
        },
        ParsedGeometry::Path { points, .. } if !points.is_empty() => AnnotationKind::Freehand(
            points
                .into_iter()
                .map(|[x, y]| NormPoint::new(x, y))
                .collect(),
        ),
        ParsedGeometry::Pin([x, y]) | ParsedGeometry::TextCallout { pt: [x, y], .. } => {
            AnnotationKind::Ellipse {
                center: NormPoint::new(x, y),
                radius: [0.014, 0.014],
            }
        }
        _ => return None,
    };
    Some(AnnotationStroke::new(AnnotationId(seq), 0, kind, color, 0.006).slot(MediaSlot::Shared))
}

/// Extract any notes pre-populated inside a tool entry's `output` or `meta` JSON (for headless scenes).
pub(crate) fn extract_initial_notes(
    card_id: &str,
    output: Option<&Value>,
    meta: &Value,
) -> Vec<types::MediaNote> {
    let raw_list = output
        .and_then(|o| o.get("notes").or_else(|| o.get("annotations")))
        .or_else(|| meta.get("notes").or_else(|| meta.get("annotations")))
        .and_then(Value::as_array);
    let Some(arr) = raw_list else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        if let Ok(note) = serde_json::from_value::<types::MediaNote>(item.clone()) {
            out.push(note);
            continue;
        }
        // Tolerant fallback for lightweight fixture objects `{ id, author, text, x, y, w, h, t_ms }`.
        let text_val = item
            .get("text")
            .or_else(|| item.get("comment"))
            .or_else(|| item.get("body").and_then(|b| b.get("text")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let author = match item.get("author").and_then(Value::as_str) {
            Some("agent") => types::MediaNoteAuthor::Agent,
            _ => types::MediaNoteAuthor::User,
        };
        let t_ms = item.get("t_ms").and_then(Value::as_u64);
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{card_id}-note-{idx}"));
        let selector = if let Some(s) = item.get("selector") {
            s.clone()
        } else if let (Some(x), Some(y), Some(w), Some(h)) = (
            item.get("x").and_then(Value::as_f64),
            item.get("y").and_then(Value::as_f64),
            item.get("w").and_then(Value::as_f64),
            item.get("h").and_then(Value::as_f64),
        ) {
            normalize_rect_to_selector(x as f32, y as f32, w as f32, h as f32)
        } else if let (Some(x), Some(y)) = (
            item.get("x").and_then(Value::as_f64),
            item.get("y").and_then(Value::as_f64),
        ) {
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("pin");
            normalize_point_to_selector([x as f32, y as f32], kind)
        } else {
            json!({
                "type": "FragmentSelector",
                "conformsTo": "http://www.w3.org/TR/media-frags/",
                "value": format!("t={:.3}", t_ms.unwrap_or(0) as f64 / 1000.0),
            })
        };
        let tags = item
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            });
        out.push(types::MediaNote {
            author,
            body: types::MediaNoteBody {
                tags,
                text: text_val,
            },
            card: card_id.to_owned(),
            created: "2026-01-01T00:00:00Z".to_owned(),
            id,
            t_ms,
            target: types::MediaNoteTarget {
                normalized: item.get("normalized").cloned(),
                selector,
                source: Some(card_id.to_owned()),
            },
        });
    }
    out
}

/// Format all annotations into a structured chat feedback message (exact port of `formatMediaFeedbackMessage`).
pub fn format_media_feedback_message(
    title: &str,
    notes: &[types::MediaNote],
    media_kind: &str,
) -> String {
    let mut lines = Vec::with_capacity(notes.len() + 2);
    lines.push(format!(
        "Feedback on {media_kind} \"{title}\" ({} annotation{}):",
        notes.len(),
        if notes.len() == 1 { "" } else { "s" }
    ));
    for (i, n) in notes.iter().enumerate() {
        let who = match n.author {
            types::MediaNoteAuthor::User => "user",
            types::MediaNoteAuthor::Agent => "agent",
        };
        let where_str = match parse_note_geometry(n) {
            ParsedGeometry::Rect([x, y, w, h]) => format!(
                "rect ({:.0}%, {:.0}%, {:.0}%×{:.0}%)",
                x * 100.0,
                y * 100.0,
                w * 100.0,
                h * 100.0
            ),
            ParsedGeometry::Path { points, closed } => format!(
                "{} ({} pts)",
                if closed { "polygon" } else { "stroke" },
                points.len()
            ),
            ParsedGeometry::Pin([x, y]) => format!("pin ({:.0}%, {:.0}%)", x * 100.0, y * 100.0),
            ParsedGeometry::TextCallout { pt: [x, y], .. } => {
                format!("callout ({:.0}%, {:.0}%)", x * 100.0, y * 100.0)
            }
            ParsedGeometry::TimelineOnly => "timeline".to_owned(),
        };
        let ts = n
            .t_ms
            .map(|ms| format!(" @ {}", format_short_ts(ms)))
            .unwrap_or_default();
        let tags = n
            .body
            .tags
            .as_ref()
            .filter(|t| !t.is_empty())
            .map(|t| format!(" [{}]", t.join(", ")))
            .unwrap_or_default();
        let comment = if n.body.text.trim().is_empty() {
            "(no comment)".to_owned()
        } else {
            n.body.text.trim().to_owned()
        };
        lines.push(format!("{}. [{who}]{ts} {where_str}: {comment}{tags}", i + 1));
    }
    lines.join("\n")
}

pub(crate) fn format_short_ts(ms: u64) -> String {
    let total_s = ms / 1000;
    let h = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

// ---------------------------------------------------------------------------
// Live RPC helpers (no-op in headless mode)
// ---------------------------------------------------------------------------

/// Fetch persisted notes for `card_id` via `media_notes_get` (once per card in live mode).
pub(crate) fn maybe_fetch_notes_rpc(
    s: &State,
    key: &str,
    card_id: &str,
    session_id: &str,
) {
    if rune::is_headless() || card_id.is_empty() {
        return;
    }
    let should_fetch = with_card_state_mut(key, |st| {
        if st.rpc_loaded {
            false
        } else {
            st.rpc_loaded = true;
            true
        }
    });
    if !should_fetch {
        return;
    }
    let key_owned = key.to_owned();
    let sid = if session_id.is_empty() {
        None
    } else {
        Some(session_id.to_owned())
    };
    s.rpc.call::<methods::MediaNotesGet>(
        (card_id.to_owned(), sid),
        move |_s, res, tx| {
            match res {
                Ok(notes) => {
                    with_card_state_mut(&key_owned, |st| {
                        st.notes = notes;
                        st.error = None;
                    });
                    tx.instant();
                }
                Err(err) => {
                    with_card_state_mut(&key_owned, |st| {
                        st.error = Some(err.to_string());
                    });
                    tx.instant();
                }
            }
        },
    );
}

/// Persist the full note list for `card_id` via `media_notes_put` in live mode.
pub(crate) fn save_notes_rpc(s: &State, key: &str, card_id: &str, session_id: &str) {
    if rune::is_headless() || card_id.is_empty() {
        return;
    }
    let notes = with_card_state_mut(key, |st| {
        st.saving = true;
        st.notes.clone()
    });
    let key_owned = key.to_owned();
    let sid = if session_id.is_empty() {
        None
    } else {
        Some(session_id.to_owned())
    };
    s.rpc.call::<methods::MediaNotesPut>(
        (card_id.to_owned(), notes, sid),
        move |_s, res, tx| {
            with_card_state_mut(&key_owned, |st| {
                st.saving = false;
                match res {
                    Ok(saved) => {
                        st.notes = saved;
                        st.error = None;
                    }
                    Err(err) => {
                        st.error = Some(err.to_string());
                    }
                }
            });
            tx.instant();
        },
    );
}

/// Send formatted annotation feedback to the active session via `SendInput` (or `Steer` if running).
pub(crate) fn send_feedback_rpc(
    s: &State,
    key: &str,
    session_id: &str,
    title: &str,
    media_kind: &str,
) {
    let notes = snapshot_card_state(key).notes;
    if notes.is_empty() {
        return;
    }
    let msg = format_media_feedback_message(title, &notes, media_kind);
    with_card_state_mut(key, |st| {
        st.sent_feedback = true;
    });
    if rune::is_headless() || session_id.is_empty() {
        return;
    }
    let running = s
        .session
        .slices
        .get(session_id)
        .is_some_and(|sl| sl.running);
    let sid = session_id.to_owned();
    if running {
        s.rpc.call::<methods::Steer>(
            (sid, msg, None, Vec::new(), None),
            |_s, _res, tx| tx.instant(),
        );
    } else {
        s.rpc.call::<methods::SendInput>(
            (Some(sid), msg, Vec::new(), None, None),
            |_s, _res, tx| tx.instant(),
        );
    }
}

/// Reply to an agent `media:control` request via `media_control_reply`.
pub(crate) fn send_control_reply_rpc(
    s: &State,
    request_id: String,
    session_id: Option<String>,
    ok: bool,
    result: Option<Value>,
    error: Option<String>,
) {
    if rune::is_headless() {
        return;
    }
    let reply = types::MediaControlReply {
        error,
        ok,
        request_id,
        result,
    };
    s.rpc
        .call::<methods::MediaControlReply>((reply, session_id), |_s, _res, _tx| {});
}

// ---------------------------------------------------------------------------
// Frozen seam: `view_toolbar`
// ---------------------------------------------------------------------------

/// Renders the `AnnotationLayer` tool palette strip (`Select`, `Rect`, `Poly`, `Pen`, `Pin`,
/// `Text`, `Eraser`, Undo, Clear, note count badge, and "Send feedback").
///
/// Frozen seam signature from `CONTRACT.md` / `src/session/media_annotations.rs`.
pub fn view_toolbar(s: &State, cx: &mut Cx<State>, key: &str) -> El {
    let t = tok(cx);
    let st = snapshot_card_state(key);
    let total = st.notes.len();
    let agent_count = st
        .notes
        .iter()
        .filter(|n| n.author == types::MediaNoteAuthor::Agent)
        .count();

    let mut tools_row = row().items_center().gap(2.0).flex_wrap();
    for tool in AnnotationToolKind::ALL {
        let active = st.tool == tool;
        let k_tool = key.to_owned();
        let bg = if active {
            t.fg_accent.alpha(0.16)
        } else {
            Color::TRANSPARENT
        };
        let fg = if active { t.fg_accent } else { t.fg_secondary };
        let bdr = if active {
            t.fg_accent.alpha(0.45)
        } else {
            Color::TRANSPARENT
        };

        let btn = row()
            .key(format!("{key}/ann-tool-{}", tool.label()))
            .role("button")
            .label(tool.tooltip())
            .help(tool.tooltip())
            .items_center()
            .gap(4.0)
            .px(7.0)
            .py(4.0)
            .radius(6.0)
            .fill(bg)
            .border(1.0, bdr)
            .hover_fill(if active {
                t.fg_accent.alpha(0.22)
            } else {
                t.bg_layer_2
            })
            .press_fill(t.bg_layer_3)
            .focusable(true)
            .press_on_return()
            .focus_ring(2.0, 1.0, t.ring)
            .cursor(Cursor::Pointer)
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                set_tool(&k_tool, tool);
                tx.instant();
            })
            .child(tool.icon(13.0, fg))
            .child(text(tool.label()).font(text_px(11.0, 14.0, weight::MEDIUM)).color(fg));
        tools_row = tools_row.child(btn);
    }

    // Undo button
    let can_undo = !st.undo_stack.is_empty();
    let k_undo = key.to_owned();
    let undo_fg = if can_undo {
        t.fg_secondary
    } else {
        t.fg_tertiary.alpha(0.5)
    };
    let mut undo_btn = row()
        .key(format!("{key}/ann-undo"))
        .role("button")
        .label("Undo annotation")
        .help("Undo last annotation")
        .items_center()
        .px(6.0)
        .py(4.0)
        .radius(6.0)
        .child(icons::rotate_ccw(13.0, undo_fg));
    if can_undo {
        undo_btn = undo_btn
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                if undo_notes(&k_undo) {
                    tx.instant();
                }
            });
    }

    // Clear user notes button
    let can_clear = total > 0;
    let k_clear = key.to_owned();
    let clear_fg = if can_clear {
        t.fg_secondary
    } else {
        t.fg_tertiary.alpha(0.5)
    };
    let mut clear_btn = row()
        .key(format!("{key}/ann-clear"))
        .role("button")
        .label("Clear annotations")
        .help("Clear annotations")
        .items_center()
        .px(6.0)
        .py(4.0)
        .radius(6.0)
        .child(icons::trash_2(13.0, clear_fg));
    if can_clear {
        clear_btn = clear_btn
            .hover_fill(t.status_danger_bg)
            .press_fill(t.status_danger_bg)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                if clear_notes(&k_clear, false) {
                    tx.instant();
                }
            });
    }

    // Count pill + agent pill
    let mut meta = row().items_center().gap(6.0);
    if total > 0 {
        meta = meta.child(
            row()
                .key(format!("{key}/ann-count"))
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .child(
                    text(format!("{total} note{}", if total == 1 { "" } else { "s" }))
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }
    if agent_count > 0 {
        meta = meta.child(
            row()
                .key(format!("{key}/ann-agent-count"))
                .items_center()
                .gap(3.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.16))
                .border(1.0, t.share_amber.alpha(0.4))
                .child(icons::bot(11.0, t.share_amber))
                .child(
                    text(format!("{agent_count}"))
                        .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                        .color(t.share_amber),
                ),
        );
    }

    // Done button to close annotation mode
    let k_done = key.to_owned();
    let done_btn = row()
        .key(format!("{key}/ann-done"))
        .role("button")
        .label("Done annotating")
        .items_center()
        .gap(4.0)
        .px(8.0)
        .py(4.0)
        .radius(6.0)
        .fill(t.bg_layer_2)
        .hover_fill(t.bg_layer_3)
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            set_annotating(&k_done, false);
            tx.instant();
        })
        .child(icons::check(12.0, t.fg_primary))
        .child(
            text("Done")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary),
        );

    row()
        .key(format!("{key}/ann-toolbar"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(6.0)
        .px(10.0)
        .py(6.0)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(tools_row)
        .child(
            el().w(1.0)
                .h(16.0)
                .fill(t.border_subtle),
        )
        .child(undo_btn)
        .child(clear_btn)
        .child(spacer())
        .child(meta)
        .child(done_btn)
}

// ---------------------------------------------------------------------------
// Interactive vector annotation overlay
// ---------------------------------------------------------------------------

/// Renders the normalized `[0, 1]` vector annotation layer over an image or paused video frame,
/// painting committed `AnnotationStroke`s + live draft geometry + pin/callout markers and handling
/// pointer drawing/erasing/selection.
#[allow(clippy::too_many_arguments)]
pub(crate) fn view_overlay(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    card_id: &str,
    session_id: &str,
    camera: ViewerCamera,
    read_only: bool,
    frame_t_ms: Option<u64>,
) -> El {
    let t = tok(cx);
    let st = snapshot_card_state(key);

    // Filter notes by frame timestamp when annotating video frames (within ±250ms).
    let visible_notes: Vec<types::MediaNote> = st
        .notes
        .iter()
        .filter(|n| match (frame_t_ms, n.t_ms) {
            (Some(target), Some(nt)) => target.abs_diff(nt) <= 250,
            (Some(_), None) => true,
            (None, _) => true,
        })
        .cloned()
        .collect();

    let user_color = t.fg_accent;
    let agent_color = t.share_amber;
    let selected_id = st.selected_note_id.clone();
    let draft_rect = st.draft_rect;
    let draft_points = st.draft_points.clone();
    let active_tool = st.tool;
    let badge_bg = t.bg_elevated;
    let badge_fg = t.fg_primary;

    // Build normalized strokes via `rune_kit::media_viewer::AnnotationStroke`.
    let strokes: Vec<(AnnotationStroke, bool)> = visible_notes
        .iter()
        .enumerate()
        .filter_map(|(idx, n)| {
            let stroke = note_to_viewer_stroke(n, idx as u64 + 1, user_color, agent_color)?;
            let is_sel = selected_id.as_deref() == Some(n.id.as_str());
            Some((stroke, is_sel))
        })
        .collect();

    let notes_for_canvas = visible_notes.clone();
    let paint_canvas = canvas_with(move |size: [f32; 2], _scale: f32| {
        let [w, h] = size;
        if w <= 1.0 || h <= 1.0 {
            return Shape::new();
        }
        let stage = MediaRect::new(0.0, 0.0, w, h);
        let mut sh = Shape::new();

        // 1. Paint committed normalized AnnotationStrokes
        for (stroke, is_sel) in &strokes {
            let sw = if *is_sel { 3.0 } else { 2.0 };
            match &stroke.kind {
                AnnotationKind::Rect { min, max } => {
                    let p0 = media_to_screen([min.x, min.y], stage, camera);
                    let p1 = media_to_screen([max.x, min.y], stage, camera);
                    let p2 = media_to_screen([max.x, max.y], stage, camera);
                    let p3 = media_to_screen([min.x, max.y], stage, camera);
                    let fill_alpha = if *is_sel { 0.22 } else { 0.12 };
                    sh = sh.fill(vec![p0, p1, p2, p3], stroke.color.alpha(fill_alpha));
                    sh = sh.stroke_with(
                        vec![p0, p1, p2, p3],
                        true,
                        sw,
                        LineCap::Round,
                        stroke.color,
                    );
                }
                AnnotationKind::Freehand(pts) => {
                    if pts.len() >= 2 {
                        let screen_pts: Vec<[f32; 2]> = pts
                            .iter()
                            .map(|p| media_to_screen(p.xy(), stage, camera))
                            .collect();
                        sh = sh.stroke_with(screen_pts, false, sw, LineCap::Round, stroke.color);
                    }
                }
                AnnotationKind::Ellipse { center, .. } => {
                    let c = media_to_screen(center.xy(), stage, camera);
                    let r = if *is_sel { 9.0 } else { 7.0 };
                    let ring = circle_pts(c, r, 20);
                    sh = sh.fill(ring.clone(), stroke.color.alpha(0.28));
                    sh = sh.stroke_with(ring, true, sw, LineCap::Round, stroke.color);
                    let inner = circle_pts(c, 3.0, 12);
                    sh = sh.fill(inner, stroke.color);
                }
                AnnotationKind::Line { start, end } | AnnotationKind::Arrow { start, end } => {
                    let a = media_to_screen(start.xy(), stage, camera);
                    let b = media_to_screen(end.xy(), stage, camera);
                    sh = sh.line(a, b, sw, LineCap::Round, stroke.color);
                }
            }
        }

        // 2. Paint closed polygon fills (if any note had Polygon SvgSelector)
        for note in &notes_for_canvas {
            if let ParsedGeometry::Path { points, closed: true } = parse_note_geometry(note)
                && points.len() >= 3
            {
                let c = match note.author {
                    types::MediaNoteAuthor::User => user_color,
                    types::MediaNoteAuthor::Agent => agent_color,
                };
                let spts: Vec<[f32; 2]> = points
                    .iter()
                    .map(|p| media_to_screen(*p, stage, camera))
                    .collect();
                sh = sh.fill(spts.clone(), c.alpha(0.14));
                sh = sh.stroke_with(spts, true, 2.0, LineCap::Round, c);
            }
        }

        // 3. Paint active draft rectangle or stroke
        if let Some((a, b)) = draft_rect {
            let min_x = a[0].min(b[0]);
            let min_y = a[1].min(b[1]);
            let max_x = a[0].max(b[0]);
            let max_y = a[1].max(b[1]);
            let p0 = media_to_screen([min_x, min_y], stage, camera);
            let p1 = media_to_screen([max_x, min_y], stage, camera);
            let p2 = media_to_screen([max_x, max_y], stage, camera);
            let p3 = media_to_screen([min_x, max_y], stage, camera);
            sh = sh.fill(vec![p0, p1, p2, p3], user_color.alpha(0.18));
            sh = sh.stroke_with(vec![p0, p1, p2, p3], true, 2.0, LineCap::Round, user_color);
        }
        if draft_points.len() >= 2 {
            let spts: Vec<[f32; 2]> = draft_points
                .iter()
                .map(|p| media_to_screen(*p, stage, camera))
                .collect();
            sh = sh.stroke_with(
                spts,
                active_tool == AnnotationToolKind::Polygon,
                2.25,
                LineCap::Round,
                user_color,
            );
        }

        sh
    })
    .key(format!("{key}/ann-canvas"))
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));

    // Render numbered pin/callout badges on top of the canvas for readability.
    let mut overlay = el()
        .key(format!("{key}/ann-overlay"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .paint_order(40)
        .child(paint_canvas);

    // Interactive pointer drawing when annotation mode is active and not read-only.
    if st.active && !read_only {
        if st.tool == AnnotationToolKind::Eraser {
            // Live-driven eraser cursor preview ring (0 view commits on mouse move).
            let eraser_ring = el()
                .key(format!("{key}/eraser-ring"))
                .absolute(-14.0, -14.0)
                .size(28.0, 28.0)
                .radius(radius::FULL)
                .fill(badge_bg.alpha(0.25))
                .border(1.5, badge_fg)
                .live_offset(&st.eraser_pos)
                .opacity(0.0)
                .live_opacity(&st.eraser_opacity)
                .a11y_hidden();
            overlay = overlay.child(eraser_ring);
        }

        let cursor = match st.tool {
            AnnotationToolKind::Select => Cursor::Pointer,
            _ => Cursor::Crosshair,
        };
        let k_drag = key.to_owned();
        let cid_drag = card_id.to_owned();
        let sid_drag = session_id.to_owned();
        let k_move = key.to_owned();
        let k_leave = key.to_owned();

        overlay = overlay
            .cursor(cursor)
            .on_pointer_move_local(move |_s: &mut State, ev, tx: &mut Tx| {
                tx.live_only();
                if ev.w <= 1.0 || ev.h <= 1.0 {
                    return;
                }
                let stage = MediaRect::new(0.0, 0.0, ev.w, ev.h);
                let norm = screen_to_media_clamped([ev.x, ev.y], stage, camera, 1.0).xy();
                with_card_state_mut(&k_move, |st| {
                    st.hover_norm = Some(norm);
                    if st.tool == AnnotationToolKind::Eraser {
                        let c = media_to_screen(norm, stage, camera);
                        st.eraser_pos.set(c);
                        st.eraser_opacity.set(1.0);
                    } else {
                        st.eraser_opacity.set(0.0);
                    }
                });
            })
            .on_hover_change(move |_s: &mut State, hovered: bool, tx: &mut Tx| {
                tx.live_only();
                if !hovered {
                    with_card_state_mut(&k_leave, |st| {
                        st.hover_norm = None;
                        st.eraser_opacity.set(0.0);
                    });
                }
            })
            .on_drag(move |s: &mut State, drag: &mut Drag, tx: &mut Tx| {
                if drag.w <= 1.0 || drag.h <= 1.0 {
                    tx.live_only();
                    return;
                }
                let stage = MediaRect::new(0.0, 0.0, drag.w, drag.h);
                let pt = screen_to_media_clamped([drag.x, drag.y], stage, camera, 1.0).xy();
                let start =
                    screen_to_media_clamped([drag.start_x, drag.start_y], stage, camera, 1.0).xy();
                let mut mutated_notes = false;
                let mut view_changed = false;

                with_card_state_mut(&k_drag, |st| match st.tool {
                    AnnotationToolKind::Select => {
                        if drag.phase == Phase::Down {
                            let next = hit_test_note(&st.notes, pt);
                            if next != st.selected_note_id {
                                st.selected_note_id = next;
                                view_changed = true;
                            }
                        }
                    }
                    AnnotationToolKind::Rect => match drag.phase {
                        Phase::Down | Phase::Move => {
                            let next = Some((start, pt));
                            if st.draft_rect != next {
                                st.draft_rect = next;
                                view_changed = true;
                            }
                        }
                        Phase::Up => {
                            if st.draft_rect.take().is_some() {
                                view_changed = true;
                            }
                            let min_x = start[0].min(pt[0]);
                            let min_y = start[1].min(pt[1]);
                            let w = (start[0] - pt[0]).abs();
                            let h = (start[1] - pt[1]).abs();
                            if w >= 0.015 && h >= 0.015 {
                                st.undo_stack.push(st.notes.clone());
                                st.next_seq = st.next_seq.saturating_add(1);
                                let id = format!("rect-{}-{}", cid_drag, st.next_seq);
                                let sel = normalize_rect_to_selector(min_x, min_y, w, h);
                                st.notes.push(types::MediaNote {
                                    author: types::MediaNoteAuthor::User,
                                    body: types::MediaNoteBody {
                                        tags: None,
                                        text: format!("Region #{}", st.notes.len() + 1),
                                    },
                                    card: cid_drag.clone(),
                                    created: "2026-01-01T00:00:00Z".to_owned(),
                                    id: id.clone(),
                                    t_ms: frame_t_ms,
                                    target: types::MediaNoteTarget {
                                        normalized: Some(json!({
                                            "x": min_x, "y": min_y, "w": w, "h": h
                                        })),
                                        selector: sel,
                                        source: Some(cid_drag.clone()),
                                    },
                                });
                                st.selected_note_id = Some(id);
                                st.sent_feedback = false;
                                mutated_notes = true;
                                view_changed = true;
                            }
                        }
                    },
                    AnnotationToolKind::Pen | AnnotationToolKind::Polygon => match drag.phase {
                        Phase::Down => {
                            st.draft_points.clear();
                            st.draft_points.push(pt);
                            view_changed = true;
                        }
                        Phase::Move => {
                            let should_push = st.draft_points.last().is_none_or(|last| {
                                let dx = last[0] - pt[0];
                                let dy = last[1] - pt[1];
                                dx * dx + dy * dy > 0.0001
                            });
                            if should_push {
                                st.draft_points.push(pt);
                                view_changed = true;
                            }
                        }
                        Phase::Up => {
                            let pts = std::mem::take(&mut st.draft_points);
                            if !pts.is_empty() {
                                view_changed = true;
                            }
                            if pts.len() >= 2 {
                                let closed = st.tool == AnnotationToolKind::Polygon;
                                st.undo_stack.push(st.notes.clone());
                                st.next_seq = st.next_seq.saturating_add(1);
                                let id = format!("stroke-{}-{}", cid_drag, st.next_seq);
                                let sel = normalize_points_to_svg_selector(&pts, closed);
                                st.notes.push(types::MediaNote {
                                    author: types::MediaNoteAuthor::User,
                                    body: types::MediaNoteBody {
                                        tags: None,
                                        text: if closed {
                                            format!("Polygon #{}", st.notes.len() + 1)
                                        } else {
                                            format!("Sketch #{}", st.notes.len() + 1)
                                        },
                                    },
                                    card: cid_drag.clone(),
                                    created: "2026-01-01T00:00:00Z".to_owned(),
                                    id: id.clone(),
                                    t_ms: frame_t_ms,
                                    target: types::MediaNoteTarget {
                                        normalized: None,
                                        selector: sel,
                                        source: Some(cid_drag.clone()),
                                    },
                                });
                                st.selected_note_id = Some(id);
                                st.sent_feedback = false;
                                mutated_notes = true;
                                view_changed = true;
                            }
                        }
                    },
                    AnnotationToolKind::Pin | AnnotationToolKind::Text => {
                        if drag.phase == Phase::Up {
                            let is_text = st.tool == AnnotationToolKind::Text;
                            st.undo_stack.push(st.notes.clone());
                            st.next_seq = st.next_seq.saturating_add(1);
                            let id = format!(
                                "{}-{}-{}",
                                if is_text { "callout" } else { "pin" },
                                cid_drag,
                                st.next_seq
                            );
                            let sel = normalize_point_to_selector(
                                pt,
                                if is_text { "text" } else { "pin" },
                            );
                            st.notes.push(types::MediaNote {
                                author: types::MediaNoteAuthor::User,
                                body: types::MediaNoteBody {
                                    tags: None,
                                    text: if is_text {
                                        format!("Callout #{}", st.notes.len() + 1)
                                    } else {
                                        format!("Pin #{}", st.notes.len() + 1)
                                    },
                                },
                                card: cid_drag.clone(),
                                created: "2026-01-01T00:00:00Z".to_owned(),
                                id: id.clone(),
                                t_ms: frame_t_ms,
                                target: types::MediaNoteTarget {
                                    normalized: Some(json!({ "x": pt[0], "y": pt[1] })),
                                    selector: sel,
                                    source: Some(cid_drag.clone()),
                                },
                            });
                            st.selected_note_id = Some(id);
                            st.sent_feedback = false;
                            mutated_notes = true;
                            view_changed = true;
                        }
                    }
                    AnnotationToolKind::Eraser => {
                        st.hover_norm = Some(pt);
                        let c = media_to_screen(pt, stage, camera);
                        st.eraser_pos.set(c);
                        st.eraser_opacity.set(1.0);
                        if matches!(drag.phase, Phase::Down | Phase::Move)
                            && let Some(hit_id) = hit_test_note(&st.notes, pt)
                        {
                            st.undo_stack.push(st.notes.clone());
                            st.notes.retain(|n| n.id != hit_id);
                            if st.selected_note_id.as_deref() == Some(hit_id.as_str()) {
                                st.selected_note_id = None;
                            }
                            st.sent_feedback = false;
                            mutated_notes = true;
                            view_changed = true;
                        }
                    }
                });

                if mutated_notes {
                    save_notes_rpc(s, &k_drag, &cid_drag, &sid_drag);
                }
                if view_changed || mutated_notes {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            });
    }

    overlay
}

// ---------------------------------------------------------------------------
// Compact notes list + "Send feedback to agent" footer
// ---------------------------------------------------------------------------

/// Renders the annotation notes summary strip & "Send feedback to agent" action bar.
/// If `on_seek_ms` is `Some`, clicking a note with `t_ms` invokes the callback to jump playback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn view_notes_footer(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    card_id: &str,
    session_id: &str,
    title: &str,
    media_kind: &str,
    read_only: bool,
    on_seek_ms: Option<std::rc::Rc<dyn Fn(u64, &mut Tx)>>,
) -> Option<El> {
    let t = tok(cx);
    let st = snapshot_card_state(key);
    if st.notes.is_empty() && st.error.is_none() {
        return None;
    }

    let mut list = col().w_full().min_w(0.0).gap(4.0);
    for (idx, note) in st.notes.iter().enumerate() {
        let is_agent = note.author == types::MediaNoteAuthor::Agent;
        let is_selected = st.selected_note_id.as_deref() == Some(note.id.as_str());
        let accent = if is_agent { t.share_amber } else { t.fg_accent };
        let row_bg = if is_selected {
            accent.alpha(0.12)
        } else {
            t.bg_layer_2.alpha(0.45)
        };
        let row_bdr = if is_selected {
            accent.alpha(0.5)
        } else {
            t.border_subtle
        };

        let mut item = row()
            .key(format!("{key}/note-row-{}", note.id))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(5.0)
            .radius(6.0)
            .fill(row_bg)
            .border(1.0, row_bdr);

        // Index + author icon badge
        item = item.child(
            row()
                .items_center()
                .gap(3.0)
                .px(5.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(accent.alpha(0.16))
                .child(if is_agent {
                    icons::bot(11.0, accent)
                } else {
                    icons::user(11.0, accent)
                })
                .child(
                    text(format!("{}", idx + 1))
                        .font(text_px(10.0, 12.0, weight::SEMIBOLD))
                        .color(accent),
                ),
        );

        // Optional timestamp jump chip
        if let Some(ms) = note.t_ms {
            let mut ts_chip = row()
                .key(format!("{key}/note-ts-{}", note.id))
                .items_center()
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.bg_layer_2)
                .child(
                    text(format!("@{}", format_short_ts(ms)))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_accent),
                );
            if let Some(seek_cb) = on_seek_ms.clone() {
                ts_chip = ts_chip
                    .role("button")
                    .label(format!("Seek to {}", format_short_ts(ms)))
                    .hover_fill(t.bg_layer_3)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        seek_cb(ms, tx);
                    });
            }
            item = item.child(ts_chip);
        }

        // Comment body
        let body_text = if note.body.text.trim().is_empty() {
            "(annotation)".to_owned()
        } else {
            note.body.text.clone()
        };
        item = item.child(
            text(body_text)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

        // Tags
        if let Some(tags) = &note.body.tags {
            for tag_label in tags.iter().take(2) {
                item = item.child(
                    row()
                        .items_center()
                        .gap(2.0)
                        .px(5.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(t.bg_layer_2)
                        .child(icons::tag(10.0, t.fg_tertiary))
                        .child(
                            text(tag_label.clone())
                                .font(text_px(10.0, 12.0, weight::MEDIUM))
                                .color(t.fg_secondary),
                        ),
                );
            }
        }

        // Select on press + delete button
        let k_sel = key.to_owned();
        let nid_sel = note.id.clone();
        item = item
            .cursor(Cursor::Pointer)
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                with_card_state_mut(&k_sel, |st| {
                    st.selected_note_id = Some(nid_sel.clone());
                });
                tx.instant();
            });

        if !read_only {
            let k_del = key.to_owned();
            let nid_del = note.id.clone();
            let cid_del = card_id.to_owned();
            let sid_del = session_id.to_owned();
            item = item.child(
                el().key(format!("{key}/note-del-{}", note.id))
                    .role("button")
                    .label("Delete annotation")
                    .padding(3.0)
                    .radius(4.0)
                    .hover_fill(t.status_danger_bg)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if delete_note(&k_del, &nid_del) {
                            save_notes_rpc(s, &k_del, &cid_del, &sid_del);
                            tx.instant();
                        }
                    })
                    .child(icons::x(11.0, t.fg_tertiary)),
            );
        }

        list = list.child(item);
    }

    let mut container = col()
        .key(format!("{key}/notes-footer"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(12.0)
        .py(8.0)
        .fill(t.bg_layer_1)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

    if let Some(err) = &st.error {
        container = container.child(
            text(err.clone())
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap(),
        );
    }

    container = container.child(list);

    // Send feedback action row
    if !read_only && !st.notes.is_empty() {
        let k_send = key.to_owned();
        let sid_send = session_id.to_owned();
        let title_send = title.to_owned();
        let kind_send = media_kind.to_owned();
        let sent = st.sent_feedback;
        let send_bg = if sent {
            t.status_success_fg.alpha(0.14)
        } else {
            t.fg_accent.alpha(0.14)
        };
        let send_fg = if sent {
            t.status_success_fg
        } else {
            t.fg_accent
        };
        let send_btn = row()
            .key(format!("{key}/send-feedback"))
            .role("button")
            .label("Send feedback to agent")
            .items_center()
            .gap(5.0)
            .px(10.0)
            .py(5.0)
            .radius(6.0)
            .fill(send_bg)
            .border(1.0, send_fg.alpha(0.35))
            .hover_fill(send_fg.alpha(0.22))
            .press_fill(send_fg.alpha(0.28))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                send_feedback_rpc(s, &k_send, &sid_send, &title_send, &kind_send);
                tx.instant();
            })
            .child(if sent {
                icons::check(12.0, send_fg)
            } else {
                icons::send(12.0, send_fg)
            })
            .child(
                text(if sent {
                    "Feedback sent"
                } else {
                    "Send feedback to agent"
                })
                .font(text_px(11.5, 15.0, weight::MEDIUM))
                .color(send_fg),
            );

        container = container.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    text(if st.saving { "Saving…" } else { "Synced" })
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(spacer())
                .child(send_btn),
        );
    }

    Some(container)
}

/// Paused-frame annotation banner (`AnnotationBridge.tsx` parity for `VideoCard`).
pub(crate) fn view_frame_bridge_header(
    cx: &mut Cx<State>,
    key: &str,
    frame_t_ms: u64,
    on_done: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    row()
        .key(format!("{key}/frame-bridge-banner"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(5.0)
        .fill(t.fg_accent.alpha(0.12))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.fg_accent.alpha(0.3))
        .child(icons::pencil(12.0, t.fg_accent))
        .child(
            text(format!("Annotating paused frame at {}", format_short_ts(frame_t_ms)))
                .font(text_px(11.5, 15.0, weight::MEDIUM))
                .color(t.fg_accent)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            row()
                .key(format!("{key}/frame-bridge-done"))
                .role("button")
                .label("Finish frame annotation")
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(t.bg_elevated)
                .border(1.0, t.border_default)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(on_done)
                .child(icons::check(11.0, t.fg_primary))
                .child(
                    text("Done")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_primary),
                ),
        )
}

/// Handle keyboard shortcuts when annotation mode is active (`V/R/G/P/M/T/E/Escape/Cmd+Z`).
pub(crate) fn handle_annotation_key(key: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_annotating(key) {
        return false;
    }
    if ev.is_command('z') {
        if undo_notes(key) {
            tx.instant();
        }
        return true;
    }
    match &ev.key {
        Key::Escape => {
            set_annotating(key, false);
            tx.instant();
            true
        }
        Key::Text(s) => {
            let next = match s.as_str() {
                "v" | "V" => Some(AnnotationToolKind::Select),
                "r" | "R" => Some(AnnotationToolKind::Rect),
                "g" | "G" => Some(AnnotationToolKind::Polygon),
                "p" | "P" => Some(AnnotationToolKind::Pen),
                "m" | "M" => Some(AnnotationToolKind::Pin),
                "t" | "T" => Some(AnnotationToolKind::Text),
                "e" | "E" => Some(AnnotationToolKind::Eraser),
                _ => None,
            };
            if let Some(tool) = next {
                set_tool(key, tool);
                tx.instant();
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Geometry helpers
// ---------------------------------------------------------------------------

fn hit_test_note(notes: &[types::MediaNote], pt: [f32; 2]) -> Option<String> {
    let slop = 0.04;
    for note in notes.iter().rev() {
        let hit = match parse_note_geometry(note) {
            ParsedGeometry::Rect([x, y, w, h]) => {
                pt[0] >= x - 0.01
                    && pt[0] <= x + w + 0.01
                    && pt[1] >= y - 0.01
                    && pt[1] <= y + h + 0.01
            }
            ParsedGeometry::Pin(p) | ParsedGeometry::TextCallout { pt: p, .. } => {
                let dx = pt[0] - p[0];
                let dy = pt[1] - p[1];
                dx * dx + dy * dy <= slop * slop
            }
            ParsedGeometry::Path { points, .. } => points.iter().any(|p| {
                let dx = pt[0] - p[0];
                let dy = pt[1] - p[1];
                dx * dx + dy * dy <= slop * slop
            }),
            ParsedGeometry::TimelineOnly => false,
        };
        if hit {
            return Some(note.id.clone());
        }
    }
    None
}

fn circle_pts(center: [f32; 2], radius_px: f32, segments: usize) -> Vec<[f32; 2]> {
    let n = segments.max(8);
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let theta = (i as f32 / n as f32) * std::f32::consts::TAU;
        let (sin, cos) = theta.sin_cos();
        pts.push([center[0] + radius_px * cos, center[1] + radius_px * sin]);
    }
    pts
}
