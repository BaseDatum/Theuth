//! Whiteboard ink engine state, WCAG 3:1 theme colour resolver (`ink/colour.ts`), ink lifecycle
//! (`ink/life.ts`), single-link mark clustering (`ink/marks.ts`), transient `LiveShape` capture
//! (`Tx::live_only()`), eraser preview, and 1500 ms idle Yjs commit timer
//! (`WakeKey::WHITEBOARD_INK_IDLE`).
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rune::{Color, LineCap, LiveShape, Path, Phase, Shape, Tx};

use crate::app::State;
use crate::bg::wake_keys;
use crate::composer_meta::money::now_ms;
use crate::doc_sync::{self, DocOrigin};
use crate::theme::Tok;

use super::WhiteboardTool;
use super::geom::{screen_to_world, world_to_screen};
use super::ink_pack::{Pt4, bbox_of3, rdp3};
use super::ink_stroke::{
    BuiltStroke, DEFAULT_HIGHLIGHTER_WIDTH, DEFAULT_PEN_WIDTH, box_gap, box_intersects, box_union,
    build_strokes, card_box, card_outline_to_screen_path, freehand_options, outline_to_screen_path,
    stroke_hits_point, stroke_hits_segment, stroke_outline_with_options, write_stroke_to_yjs,
};
use super::model::{Board, Card, InkColour, InkStroke, InkTool, Viewport};
use super::pencil_gestures::{
    PencilGesture, STRAIGHT_LINE_HOLD_MS, apply_gesture, classify_stroke,
    should_snap_straight_line, snapped_line_points,
};

/// Idle window (ms) before buffered ink strokes flush to Yjs (`WakeKey::WHITEBOARD_INK_IDLE`).
pub const INK_IDLE_MS: u64 = 1_500;

/// Highlighter stroke alpha (translucent wide flat stroke).
pub const HIGHLIGHTER_ALPHA: f32 = 0.35;

/// Sent / answered stroke opacity (`ink/life.ts::SENT_OPACITY`).
pub const SENT_OPACITY: f32 = 0.30;

/// Single-link mark clustering max spatial gap in world px (`ink/marks.ts::LINK_GAP`).
pub const LINK_GAP: f64 = 48.0;

/// Single-link mark clustering max time gap in ms (`ink/marks.ts::LINK_MS`).
pub const LINK_MS: u64 = 4_000;

/// Default screen-space eraser hit radius in logical px.
pub const ERASER_RADIUS_PX: f32 = 14.0;

/// WCAG 2 minimum contrast ratio for custom hex ink colours (`ink/colour.ts::MIN_CONTRAST`).
pub const MIN_CONTRAST: f64 = 3.0;

/// Frozen seam: simplify `[x, y, pressure]` polyline using iterative Ramer-Douglas-Peucker.
pub fn simplify_points(pts: &[[f64; 3]], epsilon: f64) -> Vec<[f64; 3]> {
    rdp3(pts, epsilon)
}

// ---------------------------------------------------------------------------
// Ink colour & contrast (`ink/colour.ts`)
// ---------------------------------------------------------------------------

/// Resolve a named `InkColour` to its `crate::theme::Tok` colour (zero colour literals).
pub fn ink_color(colour: InkColour, t: &Tok) -> Color {
    match colour {
        InkColour::Ink => t.fg_primary,
        InkColour::Blue => t.wb_blue,
        InkColour::Green => t.wb_green,
        InkColour::Amber => t.wb_amber,
        InkColour::Red => t.wb_red,
        InkColour::Violet => t.wb_violet,
    }
}

/// Base tool alpha multiplier (Pen opaque `1.0`, Highlighter `0.35`).
#[inline]
pub fn tool_alpha(tool: InkTool) -> f32 {
    match tool {
        InkTool::Highlighter => HIGHLIGHTER_ALPHA,
        _ => 1.0,
    }
}

/// Map `WhiteboardTool` to its drawing `InkTool` when active.
#[inline]
pub fn whiteboard_to_ink_tool(tool: WhiteboardTool) -> Option<InkTool> {
    match tool {
        WhiteboardTool::Pen => Some(InkTool::Pen),
        WhiteboardTool::Marker => Some(InkTool::Highlighter),
        WhiteboardTool::Eraser => Some(InkTool::Eraser),
        _ => None,
    }
}

/// Effective stroke width in world px for a tool & user size setting.
#[inline]
pub fn effective_width(tool: InkTool, size_setting: f32) -> f64 {
    if size_setting.is_finite() && size_setting > 0.4 {
        size_setting as f64
    } else {
        match tool {
            InkTool::Highlighter => DEFAULT_HIGHLIGHTER_WIDTH,
            _ => DEFAULT_PEN_WIDTH,
        }
    }
}

/// Parse `#rrggbb` into `[r, g, b]`.
pub fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let h = hex.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()?;
    let g = u8::from_str_radix(&h[2..4], 16).ok()?;
    let b = u8::from_str_radix(&h[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Format `[r, g, b]` as lowercase `#rrggbb`.
pub fn format_rgb_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// WCAG 2 relative luminance (`ink/colour.ts::luminance`).
pub fn relative_luminance(rgb: [u8; 3]) -> f64 {
    let lin = |v: u8| -> f64 {
        let s = (v as f64) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

/// WCAG 2 contrast ratio between two sRGB triples (`ink/colour.ts::contrast`).
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn rgb_to_hsl(rgb: [u8; 3]) -> (f64, f64, f64) {
    let r = (rgb[0] as f64) / 255.0;
    let g = (rgb[1] as f64) / 255.0;
    let b = (rgb[2] as f64) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    if (max - min).abs() < 1e-12 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() < 1e-12 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-12 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0, s, l)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [u8; 3] {
    if s <= 1e-12 {
        let v = (l.clamp(0.0, 1.0) * 255.0).round() as u8;
        return [v, v, v];
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |t: f64| -> f64 {
        let u = if t < 0.0 {
            t + 1.0
        } else if t > 1.0 {
            t - 1.0
        } else {
            t
        };
        if u < 1.0 / 6.0 {
            p + (q - p) * 6.0 * u
        } else if u < 0.5 {
            q
        } else if u < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - u) * 6.0
        } else {
            p
        }
    };
    [
        (hue(h + 1.0 / 3.0).clamp(0.0, 1.0) * 255.0).round() as u8,
        (hue(h).clamp(0.0, 1.0) * 255.0).round() as u8,
        (hue(h - 1.0 / 3.0).clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Adjust a free `#rrggbb` colour against canvas background until contrast >= 3:1 (`ink/colour.ts::readable`).
pub fn readable_hex(hex: &str, dark: bool) -> String {
    let Some(rgb) = parse_hex_rgb(hex) else {
        return if dark { "#e8dcc8" } else { "#1a1612" }.to_owned();
    };
    let bg = if dark { [0x12, 0x10, 0x0e] } else { [0xe8, 0xdc, 0xc8] };
    if contrast_ratio(rgb, bg) >= MIN_CONTRAST {
        return hex.to_ascii_lowercase();
    }
    let (h, s, l0) = rgb_to_hsl(rgb);
    for i in 1..=100 {
        let step = (i as f64) / 100.0;
        let l = if dark {
            (l0 + step).min(1.0)
        } else {
            (l0 - step).max(0.0)
        };
        let cand = hsl_to_rgb(h, s, l);
        if contrast_ratio(cand, bg) >= MIN_CONTRAST {
            return format_rgb_hex(cand);
        }
    }
    if dark { "#ffffff" } else { "#000000" }.to_owned()
}

/// Snap a picked `#rrggbb` colour to the nearest named `InkColour` when visibly close (`ink/colour.ts::nearestInk`).
pub fn nearest_ink(hex: &str) -> InkColour {
    let Some([r, g, b]) = parse_hex_rgb(hex) else {
        return InkColour::Ink;
    };
    let palette: [(InkColour, [[u8; 3]; 2]); 6] = [
        (InkColour::Ink, [[0x1a, 0x16, 0x12], [0xe8, 0xdc, 0xc8]]),
        (InkColour::Red, [[0x8f, 0x2f, 0x1f], [0xd9, 0x50, 0x38]]),
        (InkColour::Blue, [[0x1f, 0x6f, 0xeb], [0x6e, 0xa8, 0xff]]),
        (InkColour::Green, [[0x2a, 0x8e, 0x3d], [0x5f, 0xd2, 0x7a]]),
        (InkColour::Amber, [[0xaa, 0x70, 0x1d], [0xf2, 0xc1, 0x4e]]),
        (InkColour::Violet, [[0x70, 0x48, 0xe8], [0xa7, 0x8b, 0xfa]]),
    ];
    let mut best = InkColour::Ink;
    let mut best_dist = f64::INFINITY;
    for (name, pair) in palette {
        for [rr, gg, bb] in pair {
            let d = (((r as f64) - (rr as f64)).powi(2)
                + ((g as f64) - (gg as f64)).powi(2)
                + ((b as f64) - (bb as f64)).powi(2))
            .sqrt();
            if d < best_dist {
                best_dist = d;
                best = name;
            }
        }
    }
    best
}

// ---------------------------------------------------------------------------
// Ink lifecycle (`ink/life.ts`)
// ---------------------------------------------------------------------------

/// Lifecycle state of an ink stroke on the board (`canvas/model.ts::InkLife`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InkLife {
    Fresh,
    Sent,
    Answered,
    Pinned,
}

/// Visual appearance of a stroke (`ink/life.ts::InkLook`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InkLook {
    pub opacity: f32,
    pub pinned: bool,
}

/// Look up the lifecycle state of `stroke_id` by checking `board.marks`.
pub fn life_of(board: &Board, stroke_id: &str) -> InkLife {
    for mark in board.marks.values() {
        let has_stroke = mark
            .get("strokes")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some(stroke_id)));
        if has_stroke {
            return match mark.get("state").and_then(|v| v.as_str()) {
                Some("pinned") => InkLife::Pinned,
                Some("answered") => InkLife::Answered,
                Some("sent") => InkLife::Sent,
                _ => InkLife::Fresh,
            };
        }
    }
    InkLife::Fresh
}

/// Opacity for an `InkLife` state (`ink/life.ts::inkOpacity`).
pub fn ink_opacity(life: InkLife, show_answered: bool, scrubbed: bool) -> f32 {
    match life {
        InkLife::Fresh | InkLife::Pinned => 1.0,
        InkLife::Sent => SENT_OPACITY,
        InkLife::Answered => {
            if show_answered || scrubbed {
                SENT_OPACITY
            } else {
                0.0
            }
        }
    }
}

/// Compute `InkLook` of a stroke given `board`, optional `StrokeMeta`, and view flags (`ink/life.ts::lookOf`).
pub fn look_of(
    board: &Board,
    stroke_id: &str,
    meta: Option<&StrokeMeta>,
    show_answered: bool,
    scrubbed_ver: Option<u32>,
) -> InkLook {
    let life = life_of(board, stroke_id);
    let mut scrubbed = false;
    if let Some(cid) = meta.and_then(|m| m.card_id.as_deref()) {
        if !board.cards.contains_key(cid) {
            return InkLook {
                opacity: 0.0,
                pinned: false,
            };
        }
        if let Some(sv) = scrubbed_ver {
            let stroke_ver = meta.map(|m| m.card_ver).unwrap_or(0);
            if stroke_ver != sv {
                if life == InkLife::Pinned {
                    return InkLook {
                        opacity: 1.0,
                        pinned: true,
                    };
                }
                return InkLook {
                    opacity: 0.0,
                    pinned: false,
                };
            }
            scrubbed = true;
        }
    }
    InkLook {
        opacity: ink_opacity(life, show_answered, scrubbed),
        pinned: life == InkLife::Pinned,
    }
}

// ---------------------------------------------------------------------------
// Per-stroke metadata & single-link clustering (`ink/marks.ts`)
// ---------------------------------------------------------------------------

/// Sidecar metadata for a committed `InkStroke` (since frozen `model::InkStroke` does not carry
/// anchor card, capture card size, timestamp, or cached outline).
#[derive(Clone, Debug)]
pub struct StrokeMeta {
    pub card_id: Option<String>,
    pub card_ver: u32,
    pub card_size: Option<[f64; 2]>,
    pub at_ms: u64,
    pub by: String,
    pub has_pressure: bool,
    pub bb: [f64; 4],
    pub cached_outline: Vec<(f64, f64)>,
}

/// Resolve `(card_x, card_y, scale_x, scale_y)` for an anchored stroke (`canvas/geom.ts::scaleOf`).
pub fn card_transform_for_stroke(
    board: &Board,
    meta: Option<&StrokeMeta>,
) -> Option<(f64, f64, f64, f64)> {
    let m = meta?;
    let cid = m.card_id.as_deref()?;
    let card = board.cards.get(cid)?;
    let (sx, sy) = if let Some([cw, ch]) = m.card_size {
        (
            if cw > 1e-3 { card.w / cw } else { 1.0 },
            if ch > 1e-3 { card.h / ch } else { 1.0 },
        )
    } else {
        (1.0, 1.0)
    };
    Some((card.x, card.y, sx, sy))
}

/// World-space bounding box of a stroke (`canvas/geom.ts::strokeWorldBox`).
pub fn stroke_world_box(
    board: &Board,
    stroke: &InkStroke,
    meta: Option<&StrokeMeta>,
) -> Option<[f64; 4]> {
    let local_bb = meta
        .map(|m| m.bb)
        .unwrap_or_else(|| bbox_of3(&stroke.points, stroke.width * 0.5));
    if let Some(cid) = meta.and_then(|m| m.card_id.as_deref()) {
        let card = board.cards.get(cid)?;
        let (_, _, sx, sy) = card_transform_for_stroke(board, meta)?;
        Some([
            card.x + local_bb[0] * sx,
            card.y + local_bb[1] * sy,
            local_bb[2] * sx,
            local_bb[3] * sy,
        ])
    } else {
        Some(local_bb)
    }
}

/// A cluster of fresh strokes belonging to one planned mark (`ink/marks.ts::Cluster`).
#[derive(Clone, Debug)]
pub struct MarkCluster {
    pub strokes: Vec<String>,
    pub card: Option<String>,
    pub ver: Option<u32>,
    pub bb: [f64; 4],
    pub world: [f64; 4],
    pub at: u64,
}

/// Single-link clustering of strokes: same anchor `(card, ver)`, box gap <= 48 world px,
/// time gap <= 4 s (`ink/marks.ts::cluster`).
pub fn cluster_strokes(
    board: &Board,
    stroke_ids: &[String],
    meta_map: &BTreeMap<String, StrokeMeta>,
) -> Vec<MarkCluster> {
    struct Item<'a> {
        s: &'a InkStroke,
        meta: Option<&'a StrokeMeta>,
        world: [f64; 4],
        local_bb: [f64; 4],
        at: u64,
        key: String,
    }

    let mut items: Vec<Item<'_>> = stroke_ids
        .iter()
        .filter_map(|id| {
            let s = board.ink.get(id)?;
            let meta = meta_map.get(id);
            let world = stroke_world_box(board, s, meta)?;
            let local_bb = meta
                .map(|m| m.bb)
                .unwrap_or_else(|| bbox_of3(&s.points, s.width * 0.5));
            let at = meta.map(|m| m.at_ms).unwrap_or(0);
            let key = match meta.and_then(|m| m.card_id.as_deref()) {
                Some(cid) => format!("{cid}#{}", meta.map(|m| m.card_ver).unwrap_or(0)),
                None => String::new(),
            };
            Some(Item {
                s,
                meta,
                world,
                local_bb,
                at,
                key,
            })
        })
        .collect();

    if items.is_empty() {
        return Vec::new();
    }
    items.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.s.id.cmp(&b.s.id)));

    let n = items.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let find = |parent: &mut [usize], mut i: usize| -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    };

    for i in 0..n {
        for j in (i + 1)..n {
            if items[j].at.saturating_sub(items[i].at) > LINK_MS {
                break;
            }
            if items[i].key != items[j].key {
                continue;
            }
            if box_gap(items[i].world, items[j].world) > LINK_GAP {
                continue;
            }
            let ri = find(&mut parent, i);
            let rj = find(&mut parent, j);
            parent[rj] = ri;
        }
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }

    let mut clusters: Vec<MarkCluster> = groups
        .into_values()
        .map(|idxs| {
            let first = &items[idxs[0]];
            let mut bb = first.local_bb;
            let mut world = first.world;
            let mut strokes = Vec::with_capacity(idxs.len());
            for idx in idxs {
                let it = &items[idx];
                bb = box_union(bb, it.local_bb);
                world = box_union(world, it.world);
                strokes.push(it.s.id.clone());
            }
            MarkCluster {
                strokes,
                card: first.meta.and_then(|m| m.card_id.clone()),
                ver: first.meta.and_then(|m| m.card_id.as_ref().map(|_| m.card_ver)),
                bb,
                world,
                at: first.at,
            }
        })
        .collect();
    clusters.sort_by_key(|c| c.at);
    clusters
}

/// Split fresh strokes by whether their world bounding box intersects `view_world` (`ink/marks.ts::freshStrokes`).
pub fn fresh_strokes(
    board: &Board,
    view_world: [f64; 4],
    meta_map: &BTreeMap<String, StrokeMeta>,
) -> (Vec<String>, Vec<String>) {
    let mut in_view = Vec::new();
    let mut off_screen = Vec::new();
    for s in board.ink.values() {
        if life_of(board, &s.id) != InkLife::Fresh {
            continue;
        }
        let meta = meta_map.get(&s.id);
        let Some(wb) = stroke_world_box(board, s, meta) else {
            continue;
        };
        if box_intersects(wb, view_world) {
            in_view.push(s.id.clone());
        } else {
            off_screen.push(s.id.clone());
        }
    }
    (in_view, off_screen)
}

// ---------------------------------------------------------------------------
// Transient live stroke buffer + Eraser preview + Idle Yjs flush
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct LiveStrokeBuffer {
    tool: InkTool,
    colour: InkColour,
    width: f64,
    points: Vec<Pt4>,
    has_pressure: bool,
    started_ms: u64,
    last_move_ms: u64,
    snapped_line: Option<([f64; 2], [f64; 2])>,
    viewport: Viewport,
    ink_rgba: Color,
}

#[derive(Clone, Debug, Default)]
struct EraserRuntime {
    pos_screen: Option<[f32; 2]>,
    dragging: bool,
    last_world: Option<(f64, f64)>,
    preview_hits: BTreeSet<String>,
    erased_ids: Vec<String>,
}

struct DocInkRuntime {
    live_shape: LiveShape,
    active: Option<LiveStrokeBuffer>,
    eraser: EraserRuntime,
    pending_yjs: Vec<BuiltStroke>,
    idle_deadline_ms: Option<u64>,
    stroke_meta: BTreeMap<String, StrokeMeta>,
    show_answered: bool,
    scrub_ver: BTreeMap<String, u32>,
}

impl Default for DocInkRuntime {
    fn default() -> Self {
        Self {
            live_shape: LiveShape::new(Shape::new()),
            active: None,
            eraser: EraserRuntime::default(),
            pending_yjs: Vec::new(),
            idle_deadline_ms: None,
            stroke_meta: BTreeMap::new(),
            show_answered: false,
            scrub_ver: BTreeMap::new(),
        }
    }
}

thread_local! {
    static INK_RUNTIMES: RefCell<BTreeMap<String, DocInkRuntime>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn with_runtime<R>(doc_id: &str, f: impl FnOnce(&mut DocInkRuntime) -> R) -> R {
    INK_RUNTIMES.with(|map| {
        let mut guard = map.borrow_mut();
        let entry = guard.entry(doc_id.to_owned()).or_default();
        f(entry)
    })
}

/// Obtain the cloned `LiveShape` handle for `doc_id` to mount via `rune::canvas_live`.
pub fn live_shape_handle(doc_id: &str) -> LiveShape {
    with_runtime(doc_id, |rt| rt.live_shape.clone())
}

/// Snapshot of per-stroke metadata for `doc_id` (used by `ink_layer`, `send`, and `pencil_gestures`).
pub fn stroke_meta_snapshot(doc_id: &str) -> BTreeMap<String, StrokeMeta> {
    with_runtime(doc_id, |rt| rt.stroke_meta.clone())
}

/// Whether answered strokes are currently shown for `doc_id`.
pub fn show_answered(doc_id: &str) -> bool {
    with_runtime(doc_id, |rt| rt.show_answered)
}

/// Toggle answered-ink visibility for `doc_id`.
pub fn set_show_answered(doc_id: &str, show: bool) {
    with_runtime(doc_id, |rt| rt.show_answered = show);
}

/// Currently scrubbed card version map for `doc_id`.
pub fn scrub_versions(doc_id: &str) -> BTreeMap<String, u32> {
    with_runtime(doc_id, |rt| rt.scrub_ver.clone())
}

/// Currently highlighted stroke IDs under the eraser preview for `doc_id`.
pub fn eraser_preview_hits(doc_id: &str) -> BTreeSet<String> {
    with_runtime(doc_id, |rt| rt.eraser.preview_hits.clone())
}

/// Return cached or freshly-built outline polygon for a committed stroke.
pub fn cached_stroke_outline(doc_id: &str, stroke: &InkStroke) -> Vec<(f64, f64)> {
    with_runtime(doc_id, |rt| {
        if let Some(m) = rt.stroke_meta.get(&stroke.id)
            && !m.cached_outline.is_empty()
        {
            return m.cached_outline.clone();
        }
        let has_pressure = rt
            .stroke_meta
            .get(&stroke.id)
            .map(|m| m.has_pressure)
            .unwrap_or_else(|| {
                stroke
                    .points
                    .iter()
                    .any(|p| (p[2] - 0.5).abs() > 1e-3 && p[2] > 0.0)
            });
        let outline = stroke_outline_with_options(
            &stroke.points,
            freehand_options(stroke.tool, stroke.width, has_pressure, true),
        );
        let entry = rt
            .stroke_meta
            .entry(stroke.id.clone())
            .or_insert_with(|| StrokeMeta {
                card_id: None,
                card_ver: 0,
                card_size: None,
                at_ms: 0,
                by: "owner".to_owned(),
                has_pressure,
                bb: bbox_of3(&stroke.points, stroke.width * 0.5),
                cached_outline: Vec::new(),
            });
        entry.cached_outline = outline.clone();
        outline
    })
}

fn circle_ring_pts(center: [f32; 2], r: f32, segments: usize) -> Vec<[f32; 2]> {
    let mut pts = Vec::with_capacity(segments);
    for i in 0..segments {
        let a = (i as f32) * std::f32::consts::TAU / (segments as f32);
        pts.push([center[0] + r * a.cos(), center[1] + r * a.sin()]);
    }
    pts
}

fn paint_live_stroke_into(mut shape: Shape, buf: &LiveStrokeBuffer) -> Shape {
    let pts3: Vec<[f64; 3]> = if let Some((a, b)) = buf.snapped_line {
        snapped_line_points(a, b, 0.5)
            .into_iter()
            .map(|[x, y, p, _]| [x, y, p])
            .collect()
    } else {
        buf.points.iter().map(|&[x, y, p, _]| [x, y, p]).collect()
    };
    if pts3.is_empty() {
        return shape;
    }
    let opts = freehand_options(buf.tool, buf.width, buf.has_pressure, false);
    let outline = stroke_outline_with_options(&pts3, opts);
    let path = outline_to_screen_path(&outline, buf.viewport);
    let color = buf.ink_rgba.alpha(tool_alpha(buf.tool));
    if !path.is_empty() {
        shape = shape.fill_path(&path, color);
    }
    // Subtle endpoint snap indicator dots when straight-line snap has engaged.
    if let Some((a, b)) = buf.snapped_line {
        let (ax, ay) = world_to_screen(buf.viewport, a[0], a[1]);
        let (bx, by) = world_to_screen(buf.viewport, b[0], b[1]);
        let dot_a = circle_ring_pts([ax as f32, ay as f32], 3.5, 12);
        let dot_b = circle_ring_pts([bx as f32, by as f32], 3.5, 12);
        shape = shape.fill(dot_a, buf.ink_rgba);
        shape = shape.fill(dot_b, buf.ink_rgba);
    }
    shape
}

fn paint_eraser_into(
    mut shape: Shape,
    eraser: &EraserRuntime,
    board: Option<&Board>,
    meta_map: &BTreeMap<String, StrokeMeta>,
    vp: Viewport,
    danger_color: Color,
    ring_border: Color,
) -> Shape {
    // Highlight any strokes intersected by the eraser with a translucent danger halo preview.
    if let Some(b) = board
        && !eraser.preview_hits.is_empty()
    {
        for sid in &eraser.preview_hits {
            if let Some(st) = b.ink.get(sid) {
                let meta = meta_map.get(sid);
                let outline = meta
                    .filter(|m| !m.cached_outline.is_empty())
                    .map(|m| m.cached_outline.clone())
                    .unwrap_or_else(|| {
                        stroke_outline_with_options(
                            &st.points,
                            freehand_options(st.tool, st.width, false, true),
                        )
                    });
                let path = if let Some((cx, cy, sx, sy)) = card_transform_for_stroke(b, meta) {
                    card_outline_to_screen_path(&outline, cx, cy, sx, sy, vp)
                } else {
                    outline_to_screen_path(&outline, vp)
                };
                if !path.is_empty() {
                    shape = shape.stroke_path(&path, 2.0, LineCap::Round, danger_color.alpha(0.85));
                }
            }
        }
    }
    // Paint the circular eraser cursor ring at pointer position.
    if let Some(pos) = eraser.pos_screen {
        let ring = circle_ring_pts(pos, ERASER_RADIUS_PX, 24);
        let fill_c = if eraser.dragging || !eraser.preview_hits.is_empty() {
            danger_color.alpha(0.18)
        } else {
            ring_border.alpha(0.10)
        };
        let stroke_c = if eraser.dragging || !eraser.preview_hits.is_empty() {
            danger_color.alpha(0.9)
        } else {
            ring_border.alpha(0.75)
        };
        shape = shape.fill(ring.clone(), fill_c);
        shape = shape.stroke_with(ring, true, 1.5, LineCap::Round, stroke_c);
    }
    shape
}

/// Start capturing a live ink stroke in the transient buffer (`Tx::live_only()`, 0 view commits).
pub fn begin_stroke(
    doc_id: &str,
    tool: InkTool,
    colour: InkColour,
    width: f64,
    sx: f32,
    sy: f32,
    pressure: Option<f32>,
    vp: Viewport,
    t: &Tok,
    tx: &mut Tx,
) {
    tx.live_only();
    let now = now_ms();
    let (wx, wy) = screen_to_world(vp, sx as f64, sy as f64);
    let has_pressure = pressure.is_some();
    let p = pressure.map(|v| v as f64).unwrap_or(0.5);
    let ink_rgba = ink_color(colour, t);

    with_runtime(doc_id, |rt| {
        let buf = LiveStrokeBuffer {
            tool,
            colour,
            width,
            points: vec![[wx, wy, p, 0.0]],
            has_pressure,
            started_ms: now,
            last_move_ms: now,
            snapped_line: None,
            viewport: vp,
            ink_rgba,
        };
        rt.live_shape.update(|sh| paint_live_stroke_into(sh, &buf));
        rt.active = Some(buf);
    });
    // Arm a gentle wake to evaluate hold-to-snap straight line if pointer holds still.
    tx.wake_after_key(
        wake_keys::WHITEBOARD_INK_IDLE,
        Duration::from_millis(STRAIGHT_LINE_HOLD_MS),
    );
}

/// Append a pointer sample to the active transient stroke (`Tx::live_only()`, 0 view commits,
/// never packs or writes to Yjs mid-stroke).
pub fn extend_stroke(
    doc_id: &str,
    sx: f32,
    sy: f32,
    pressure: Option<f32>,
    vp: Viewport,
    tx: &mut Tx,
) {
    tx.live_only();
    let now = now_ms();
    let (wx, wy) = screen_to_world(vp, sx as f64, sy as f64);

    let rearm_hold = with_runtime(doc_id, |rt| {
        let Some(buf) = rt.active.as_mut() else {
            return false;
        };
        buf.viewport = vp;
        if pressure.is_some() {
            buf.has_pressure = true;
        }
        let p = pressure.map(|v| v as f64).unwrap_or(0.5);
        let t_rel = now.saturating_sub(buf.started_ms) as f64;

        // If already snapped to a straight line, smoothly adjust the live endpoint.
        if let Some((start, _)) = buf.snapped_line {
            buf.snapped_line = Some((start, [wx, wy]));
            buf.last_move_ms = now;
            let snap_ref = buf.clone();
            rt.live_shape
                .update(|sh| paint_live_stroke_into(sh, &snap_ref));
            return false;
        }

        // Filter sub-pixel duplicates so point density stays clean at high polling rates.
        let moved = buf.points.last().is_none_or(|last| {
            let d = (wx - last[0]).hypot(wy - last[1]);
            d * vp.zoom >= 0.75
        });
        if moved {
            buf.points.push([wx, wy, p, t_rel]);
            buf.last_move_ms = now;
            let buf_ref = buf.clone();
            rt.live_shape
                .update(|sh| paint_live_stroke_into(sh, &buf_ref));
            return true;
        }
        false
    });

    if rearm_hold {
        tx.wake_after_key(
            wake_keys::WHITEBOARD_INK_IDLE,
            Duration::from_millis(STRAIGHT_LINE_HOLD_MS),
        );
    }
}

/// Finish the active transient stroke on `Phase::Up`:
/// - Evaluates pencil gestures (`CircleSelect`, `ScratchOut`, `StraightLine` hold-snap).
/// - Simplifies with RDP at capture zoom, anchors to card if >= 60% inside, splits at 4,000 pts,
///   adds to `OpenBoardState::board.ink`, and schedules the 1500 ms `WakeKey::WHITEBOARD_INK_IDLE`
///   batch commit to Yjs!
pub fn finish_stroke(s: &mut State, doc_id: &str, vp: Viewport, tx: &mut Tx) {
    let taken = with_runtime(doc_id, |rt| {
        rt.live_shape.set(Shape::new());
        rt.active.take()
    });
    let Some(buf) = taken else {
        tx.live_only();
        return;
    };
    if buf.points.is_empty() {
        tx.live_only();
        return;
    }

    // Check straight-line snap or geometric pencil gestures (Pen only — never swallow Highlighter).
    let final_pts: Vec<Pt4> = if let Some((a, b)) = buf.snapped_line {
        snapped_line_points(a, b, 0.5)
    } else {
        if buf.tool == InkTool::Pen {
            let pts3: Vec<[f64; 3]> = buf.points.iter().map(|&[x, y, p, _]| [x, y, p]).collect();
            let gesture = classify_stroke(&pts3);
            if matches!(
                gesture,
                PencilGesture::CircleSelect | PencilGesture::ScratchOut
            ) {
                let meta_snap = stroke_meta_snapshot(doc_id);
                let board_clone = s.whiteboard.open.get(doc_id).map(|ob| ob.board.clone());
                if let Some(board) = board_clone {
                    let consumed = apply_gesture(
                        s,
                        doc_id,
                        gesture,
                        &pts3,
                        |sid| card_transform_for_stroke(&board, meta_snap.get(sid)),
                        tx,
                    );
                    if consumed {
                        // Purge metadata of any scratched-out strokes.
                        with_runtime(doc_id, |rt| {
                            if let Some(ob) = s.whiteboard.open.get(doc_id) {
                                rt.stroke_meta.retain(|k, _| ob.board.ink.contains_key(k));
                            }
                        });
                        return;
                    }
                }
            }
        }
        buf.points
    };

    let cards = s
        .whiteboard
        .open
        .get(doc_id)
        .map(|ob| ob.board.cards.clone())
        .unwrap_or_default();

    let (built_list, _anchor_card) = build_strokes(
        &final_pts,
        buf.tool,
        buf.colour,
        buf.width,
        buf.has_pressure,
        buf.started_ms,
        vp.zoom,
        &cards,
        "owner",
    );

    if built_list.is_empty() {
        tx.live_only();
        return;
    }

    let deadline = now_ms().saturating_add(INK_IDLE_MS);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.active_stroke = None;
        for built in &built_list {
            ob.board
                .ink
                .insert(built.stroke.id.clone(), built.stroke.clone());
        }
        ob.yjs_revision = ob.yjs_revision.wrapping_add(1);
    }

    with_runtime(doc_id, |rt| {
        for built in built_list {
            let outline = stroke_outline_with_options(
                &built.stroke.points,
                freehand_options(built.stroke.tool, built.stroke.width, built.has_pressure, true),
            );
            rt.stroke_meta.insert(
                built.stroke.id.clone(),
                StrokeMeta {
                    card_id: built.card_id.clone(),
                    card_ver: built.card_ver,
                    card_size: built.card_size,
                    at_ms: built.at_ms,
                    by: built.by.clone(),
                    has_pressure: built.has_pressure,
                    bb: built.bb,
                    cached_outline: outline,
                },
            );
            rt.pending_yjs.push(built);
        }
        rt.idle_deadline_ms = Some(deadline);
    });

    // Arm the 1500 ms idle commit timer to flush pending strokes to Yjs.
    tx.wake_after_key(
        wake_keys::WHITEBOARD_INK_IDLE,
        Duration::from_millis(INK_IDLE_MS),
    );
}

/// Abort an in-flight stroke (e.g. Escape key or drag cancelled) without committing.
pub fn cancel_stroke(doc_id: &str, tx: &mut Tx) {
    tx.live_only();
    with_runtime(doc_id, |rt| {
        rt.active = None;
        rt.live_shape.set(Shape::new());
    });
}

/// Update eraser hover cursor & hit-test preview (`Tx::live_only()`, 0 view commits).
pub fn hover_eraser(
    doc_id: &str,
    sx: f32,
    sy: f32,
    vp: Viewport,
    board: Option<&Board>,
    t: &Tok,
    tx: &mut Tx,
) {
    tx.live_only();
    let (wx, wy) = screen_to_world(vp, sx as f64, sy as f64);
    let radius_world = (ERASER_RADIUS_PX as f64) / vp.zoom.max(1e-3);
    let danger = t.status_danger_fg;
    let ring_border = t.fg_secondary;

    with_runtime(doc_id, |rt| {
        rt.eraser.pos_screen = Some([sx, sy]);
        rt.eraser.preview_hits.clear();
        if let Some(b) = board {
            for stroke in b.ink.values() {
                let tf = card_transform_for_stroke(b, rt.stroke_meta.get(&stroke.id));
                if stroke_hits_point(stroke, wx, wy, radius_world, tf) {
                    rt.eraser.preview_hits.insert(stroke.id.clone());
                }
            }
        }
        let er = rt.eraser.clone();
        let meta = &rt.stroke_meta;
        rt.live_shape
            .update(|sh| paint_eraser_into(sh, &er, board, meta, vp, danger, ring_border));
    });
}

/// Clear eraser cursor preview when pointer leaves the canvas (`Tx::live_only()`).
pub fn leave_eraser(doc_id: &str, tx: &mut Tx) {
    tx.live_only();
    with_runtime(doc_id, |rt| {
        if !rt.eraser.dragging {
            rt.eraser.pos_screen = None;
            rt.eraser.preview_hits.clear();
            rt.live_shape.set(Shape::new());
        }
    });
}

/// Interactive Eraser drag: live-highlights hit strokes on Down/Move (`Tx::live_only()`) and
/// deletes all swept strokes from `Board::ink` + Yjs on `Phase::Up`.
pub fn drag_eraser(
    s: &mut State,
    doc_id: &str,
    phase: Phase,
    sx: f32,
    sy: f32,
    vp: Viewport,
    t: &Tok,
    tx: &mut Tx,
) {
    let (wx, wy) = screen_to_world(vp, sx as f64, sy as f64);
    let radius_world = (ERASER_RADIUS_PX as f64) / vp.zoom.max(1e-3);
    let danger = t.status_danger_fg;
    let ring_border = t.fg_secondary;

    match phase {
        Phase::Down => {
            tx.live_only();
            let board = s.whiteboard.open.get(doc_id).map(|ob| &ob.board);
            with_runtime(doc_id, |rt| {
                rt.eraser.dragging = true;
                rt.eraser.pos_screen = Some([sx, sy]);
                rt.eraser.last_world = Some((wx, wy));
                rt.eraser.erased_ids.clear();
                rt.eraser.preview_hits.clear();
                if let Some(b) = board {
                    for stroke in b.ink.values() {
                        let tf = card_transform_for_stroke(b, rt.stroke_meta.get(&stroke.id));
                        if stroke_hits_point(stroke, wx, wy, radius_world, tf) {
                            rt.eraser.preview_hits.insert(stroke.id.clone());
                        }
                    }
                }
                let er = rt.eraser.clone();
                let meta = &rt.stroke_meta;
                rt.live_shape
                    .update(|sh| paint_eraser_into(sh, &er, board, meta, vp, danger, ring_border));
            });
        }
        Phase::Move => {
            tx.live_only();
            let board = s.whiteboard.open.get(doc_id).map(|ob| &ob.board);
            with_runtime(doc_id, |rt| {
                rt.eraser.pos_screen = Some([sx, sy]);
                let prev = rt.eraser.last_world.unwrap_or((wx, wy));
                rt.eraser.last_world = Some((wx, wy));
                if let Some(b) = board {
                    for stroke in b.ink.values() {
                        if rt.eraser.preview_hits.contains(&stroke.id) {
                            continue;
                        }
                        let tf = card_transform_for_stroke(b, rt.stroke_meta.get(&stroke.id));
                        if stroke_hits_segment(stroke, prev.0, prev.1, wx, wy, radius_world, tf) {
                            rt.eraser.preview_hits.insert(stroke.id.clone());
                        }
                    }
                }
                let er = rt.eraser.clone();
                let meta = &rt.stroke_meta;
                rt.live_shape
                    .update(|sh| paint_eraser_into(sh, &er, board, meta, vp, danger, ring_border));
            });
        }
        Phase::Up => {
            let to_erase: Vec<String> = with_runtime(doc_id, |rt| {
                rt.eraser.dragging = false;
                rt.eraser.last_world = None;
                rt.eraser.pos_screen = Some([sx, sy]);
                let ids: Vec<String> = rt.eraser.preview_hits.iter().cloned().collect();
                rt.eraser.preview_hits.clear();
                for id in &ids {
                    rt.stroke_meta.remove(id);
                    rt.pending_yjs.retain(|b| &b.stroke.id != id);
                }
                let er = rt.eraser.clone();
                let meta = &rt.stroke_meta;
                rt.live_shape
                    .update(|sh| paint_eraser_into(sh, &er, None, meta, vp, danger, ring_border));
                ids
            });
            if to_erase.is_empty() {
                tx.live_only();
                return;
            }
            if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
                for sid in &to_erase {
                    ob.board.ink.remove(sid);
                }
                ob.yjs_revision = ob.yjs_revision.wrapping_add(1);
            }
            let _ = doc_sync::transact_local(
                s,
                doc_id,
                DocOrigin::Owner,
                |txn| {
                    use yrs::{Map as _, WriteTxn as _};
                    let ink_map = txn.get_or_insert_map("ink");
                    for sid in &to_erase {
                        let _ = ink_map.remove(txn, sid);
                    }
                },
                tx,
            );
        }
    }
}

/// Immediately flush all pending buffered strokes for `doc_id` into Yjs `"ink"` map in one
/// `DocOrigin::Owner` transaction. Returns the number of strokes committed.
pub fn flush_pending_ink(s: &mut State, doc_id: &str, tx: &mut Tx) -> usize {
    let batch: Vec<BuiltStroke> = with_runtime(doc_id, |rt| {
        rt.idle_deadline_ms = None;
        std::mem::take(&mut rt.pending_yjs)
    });
    if batch.is_empty() {
        return 0;
    }
    let count = batch.len();
    let _ = doc_sync::transact_local(
        s,
        doc_id,
        DocOrigin::Owner,
        |txn| {
            for built in &batch {
                write_stroke_to_yjs(txn, built);
            }
        },
        tx,
    );
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.yjs_revision = ob.yjs_revision.wrapping_add(1);
    }
    count
}

/// Poll hook driven by `WakeKey::WHITEBOARD_INK_IDLE`:
/// 1. Evaluates hold-to-snap straight-line on any active in-flight stroke (`LiveShape` update only, returns `false`).
/// 2. Flushes pending ink stroke batches to Yjs once the 1500 ms idle deadline elapses.
/// 3. Cancels `WakeKey::WHITEBOARD_INK_IDLE` as soon as all boards are idle (strict `poll` contract).
pub fn poll_ink_idle(s: &mut State, _now_secs: f64, tx: &mut Tx) -> bool {
    let now = now_ms();
    let mut due_docs: Vec<String> = Vec::new();
    let mut next_wait_ms: Option<u64> = None;

    INK_RUNTIMES.with(|map| {
        let mut guard = map.borrow_mut();
        for (doc_id, rt) in guard.iter_mut() {
            // 1. Check hold-to-snap on active stroke without committing view.
            if let Some(buf) = rt.active.as_mut()
                && buf.snapped_line.is_none()
                && buf.tool == InkTool::Pen
            {
                let held_ms = now.saturating_sub(buf.last_move_ms);
                if let Some(snap) =
                    should_snap_straight_line(&buf.points, held_ms, STRAIGHT_LINE_HOLD_MS)
                {
                    buf.snapped_line = Some(snap);
                    let snap_ref = buf.clone();
                    rt.live_shape
                        .update(|sh| paint_live_stroke_into(sh, &snap_ref));
                } else if held_ms < STRAIGHT_LINE_HOLD_MS {
                    let rem = STRAIGHT_LINE_HOLD_MS.saturating_sub(held_ms).max(50);
                    next_wait_ms = Some(next_wait_ms.map_or(rem, |cur| cur.min(rem)));
                }
            }

            // 2. Check 1500 ms idle commit deadline.
            if let Some(deadline) = rt.idle_deadline_ms
                && !rt.pending_yjs.is_empty()
            {
                if now >= deadline {
                    due_docs.push(doc_id.clone());
                } else {
                    let rem = deadline.saturating_sub(now).max(25);
                    next_wait_ms = Some(next_wait_ms.map_or(rem, |cur| cur.min(rem)));
                }
            }
        }
    });

    let mut view_changed = false;
    for doc_id in due_docs {
        if flush_pending_ink(s, &doc_id, tx) > 0 {
            view_changed = true;
        }
    }

    if let Some(wait_ms) = next_wait_ms {
        tx.wake_after_key(
            wake_keys::WHITEBOARD_INK_IDLE,
            Duration::from_millis(wait_ms),
        );
    } else {
        tx.cancel_wake(wake_keys::WHITEBOARD_INK_IDLE);
    }

    view_changed
}
