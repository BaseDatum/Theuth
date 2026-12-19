//! Whiteboard selection & ink marks -> Chat session dispatch (`WhiteboardSendContext`,
//! `WbBlobPut`, `WhiteboardSessions`, `WhiteboardBind`, `WhiteboardTurn`, `PutAttachment` /
//! `PutSessionAttachment`, `SendInput` / `Steer`).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/send/send.ts`, `canvas/send.ts`,
//! `canvas/compose.ts`, and `WhiteboardComposer.tsx`'s marks tray.
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

use base64::Engine as _;
use rune::{Color, Cx, El, Tx, col, el, row, spacer, text};
use serde_json::{Value, json};

use crate::app::State;
use crate::bg;
use crate::composer_meta::money::now_ms;
use crate::doc_sync::{self, DocOrigin};
use crate::icons;
use crate::theme::{self, Tok};
use crate::wire::methods;
use crate::wire::types::{WbSendContext, WbSentImage, WbTurnInfo};

use super::ink::{
    self, InkLife, StrokeMeta, cached_stroke_outline, card_transform_for_stroke, cluster_strokes,
    flush_pending_ink, fresh_strokes, ink_color, life_of, stroke_meta_snapshot, stroke_world_box,
    tool_alpha,
};
use super::ink_pack::generate_ulid;
use super::ink_stroke::{box_at_least, box_intersects, box_pad, box_union, card_box};
use super::model::{Board, Card, CardKind, Frame, FrameColour, InkColour, InkStroke, Viewport};
use super::send_budget::{
    BudgetImage, BudgetedImages, DEFAULT_MAX_BYTES, DEFAULT_MAX_TOKENS, DetailedSendBudget,
    ScreenRect, SizedImage, budget_gauge_view, estimate_selection_budget, fit_budget_with_aliases,
};

/// A card mark occupying less than 15% of its card's area gets a secondary zoomed crop (`canvas/send.ts::ZOOM_SHARE`).
pub const ZOOM_SHARE: f64 = 0.15;

/// Padding around free-floating marks and zoomed crops in world px (`canvas/send.ts::FREE_PAD`).
pub const FREE_PAD: f64 = 24.0;

/// Minimum side of a free-floating or zoomed crop in world px (`canvas/send.ts::FREE_MIN`).
pub const FREE_MIN: f64 = 160.0;

/// Maximum `in_view` ULIDs sent in `WbSendContext` (`send/send.ts::IN_VIEW_CAP`).
pub const IN_VIEW_CAP: usize = 12;

/// Minimum handwriting recognition confidence (`send/send.ts::HW_CONFIDENCE`).
pub const HW_CONFIDENCE: f64 = 0.5;

/// Default logical viewport size fallback when computing visible world bounds without a measured rect.
const DEFAULT_VIEW_W: f64 = 1280.0;
const DEFAULT_VIEW_H: f64 = 800.0;

// ---------------------------------------------------------------------------
// Send plan types (`canvas/api.ts` & `canvas/send.ts`)
// ---------------------------------------------------------------------------

/// One mark cluster staged to become `sent` (`canvas/api.ts::PlannedMark`).
#[derive(Clone, Debug)]
pub struct PlannedMark {
    pub id: String,
    pub strokes: Vec<String>,
    pub card: Option<String>,
    pub ver: Option<u32>,
    pub bb: [f64; 4],
    pub world: [f64; 4],
}

/// One crop image staged for composition & upload (`canvas/api.ts::PlannedImage`).
#[derive(Clone, Debug)]
pub struct PlannedImage {
    pub card: Option<String>,
    pub marks: Vec<String>,
    pub world: [f64; 4],
    pub rect: Option<ScreenRect>,
    pub zoom_of: Option<String>,
}

/// Output of `plan_send` (`canvas/api.ts::SendPlan`).
#[derive(Clone, Debug, Default)]
pub struct SendPlan {
    pub marks: Vec<PlannedMark>,
    pub images: Vec<PlannedImage>,
    pub off_screen: usize,
}

/// Stable identity key for a planned image across re-plans (`send/send.ts::imageKey`).
pub fn image_key(img: &PlannedImage) -> String {
    let card = img.card.as_deref().unwrap_or("canvas");
    let zoom = img.zoom_of.as_deref().unwrap_or("");
    format!("{card}:{zoom}:{}", img.marks.join(","))
}

/// Remove one planned image from `plan` along with its marks and any secondary zoom crops
/// (`send/send.ts::withoutImage`).
pub fn without_image(plan: &SendPlan, index: usize) -> SendPlan {
    let Some(gone) = plan.images.get(index) else {
        return plan.clone();
    };
    let removed_marks: BTreeSet<&str> = gone.marks.iter().map(String::as_str).collect();
    let marks = plan
        .marks
        .iter()
        .filter(|m| !removed_marks.contains(m.id.as_str()))
        .cloned()
        .collect();
    let images = plan
        .images
        .iter()
        .enumerate()
        .filter(|(k, img)| {
            if *k == index {
                return false;
            }
            if img
                .zoom_of
                .as_deref()
                .is_some_and(|z| removed_marks.contains(z))
            {
                return false;
            }
            if img.card.is_none()
                && !img.marks.is_empty()
                && img
                    .marks
                    .iter()
                    .all(|m| removed_marks.contains(m.as_str()))
            {
                return false;
            }
            true
        })
        .map(|(_, img)| img.clone())
        .collect();
    SendPlan {
        marks,
        images,
        off_screen: plan.off_screen,
    }
}

/// Format the `[attached whiteboard ...]` header + body matching `lib/attach.ts::whiteboardRef` + `compose`.
pub fn send_body(doc_id: &str, title: &str, cards: usize, body_text: &str) -> String {
    let clean_title: String = title
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | '"'))
        .collect();
    let clean_title = clean_title.trim();
    let card_word = if cards == 1 { "card" } else { "cards" };
    let marker = if clean_title.is_empty() {
        format!("[attached whiteboard {doc_id} · {cards} {card_word}]")
    } else {
        format!("[attached whiteboard {doc_id} \"{clean_title}\" · {cards} {card_word}]")
    };
    let trimmed = body_text.trim();
    if trimmed.is_empty() {
        marker
    } else {
        format!("{marker}\n{trimmed}")
    }
}

/// Build concise text excerpts for selected cards & frames to accompany a send prompt.
pub fn selection_excerpt(
    board: &Board,
    selected_cards: &BTreeSet<String>,
    selected_frames: &BTreeSet<String>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    for fid in selected_frames {
        if let Some(frame) = board.frames.get(fid) {
            let alias = board.alias_of(&frame.id);
            let title = if frame.title.trim().is_empty() {
                "Untitled frame"
            } else {
                frame.title.trim()
            };
            lines.push(format!("- Frame {alias}: \"{title}\""));
        }
    }
    for cid in selected_cards {
        if let Some(card) = board.cards.get(cid) {
            let alias = board.alias_of(&card.id);
            let title = if card.title.trim().is_empty() {
                "Untitled card"
            } else {
                card.title.trim()
            };
            let snippet = card
                .body
                .trim()
                .lines()
                .take(4)
                .collect::<Vec<_>>()
                .join(" ");
            let snippet = if snippet.chars().count() > 240 {
                let mut s: String = snippet.chars().take(240).collect();
                s.push('…');
                s
            } else {
                snippet
            };
            if snippet.is_empty() {
                lines.push(format!("- Card {alias} ({title})"));
            } else {
                lines.push(format!("- Card {alias} ({title}): {snippet}"));
            }
        }
    }
    lines.join("\n")
}

/// Compute the visible world bounding box from `Viewport`.
pub fn view_world_rect(vp: Viewport, view_w: f64, view_h: f64) -> [f64; 4] {
    let z = vp.zoom.max(0.05);
    let w = view_w.max(1.0) / z;
    let h = view_h.max(1.0) / z;
    [-vp.x / z, -vp.y / z, w, h]
}

/// Compute `in_view` frames (fully/partially visible) followed by visible cards, capped at `IN_VIEW_CAP`
/// (`canvas/send.ts::visible` + `send/send.ts`).
pub fn visible_entities(board: &Board, view_world: [f64; 4]) -> Vec<String> {
    let mut out = Vec::with_capacity(IN_VIEW_CAP);
    for frame in board.frames_in_reading_order() {
        if out.len() >= IN_VIEW_CAP {
            break;
        }
        if box_intersects(frame.rect(), view_world) {
            out.push(frame.id.clone());
        }
    }
    for card in board.cards_sorted_by_z() {
        if out.len() >= IN_VIEW_CAP {
            break;
        }
        if box_intersects(card.rect(), view_world) {
            out.push(card.id.clone());
        }
    }
    out
}

/// Plan marks & region crop images for a whiteboard send (`canvas/send.ts::planSend`).
pub fn plan_send(
    board: &Board,
    meta_map: &BTreeMap<String, StrokeMeta>,
    selected_cards: &BTreeSet<String>,
    selected_frames: &BTreeSet<String>,
    view_world: [f64; 4],
    include_off_screen: bool,
) -> SendPlan {
    let (in_view_ids, off_screen_ids) = fresh_strokes(board, view_world, meta_map);
    let off_clusters = cluster_strokes(board, &off_screen_ids, meta_map);
    let mut chosen_ids = in_view_ids;
    if include_off_screen {
        chosen_ids.extend(off_screen_ids);
    }
    let clusters = cluster_strokes(board, &chosen_ids, meta_map);

    let mut marks: Vec<PlannedMark> = Vec::with_capacity(clusters.len());
    let mut images: Vec<PlannedImage> = Vec::new();
    let mut by_card: BTreeMap<String, Vec<PlannedMark>> = BTreeMap::new();
    let mut free_marks: Vec<PlannedMark> = Vec::new();

    let base_ms = now_ms();
    for (idx, c) in clusters.into_iter().enumerate() {
        let pm = PlannedMark {
            id: generate_ulid(base_ms.saturating_add(idx as u64)),
            strokes: c.strokes,
            card: c.card.clone(),
            ver: c.ver,
            bb: c.bb,
            world: c.world,
        };
        marks.push(pm.clone());
        if let Some(cid) = pm.card.clone() {
            by_card.entry(cid).or_default().push(pm);
        } else {
            free_marks.push(pm);
        }
    }

    // 1. Anchored card marks -> full card image + optional zoomed crop for small marks (< 15% card area).
    for (cid, card_marks) in by_card {
        let Some(card) = board.cards.get(&cid) else {
            continue;
        };
        let cbox = card_box(card);
        let card_area = (card.w * card.h).max(1.0);
        let mark_ids: Vec<String> = card_marks.iter().map(|m| m.id.clone()).collect();
        images.push(PlannedImage {
            card: Some(cid.clone()),
            marks: mark_ids,
            world: cbox,
            rect: None,
            zoom_of: None,
        });
        for m in card_marks {
            let m_area = (m.world[2] * m.world[3]).max(0.0);
            if m_area < ZOOM_SHARE * card_area {
                let zoom_box = box_at_least(box_pad(m.world, FREE_PAD), FREE_MIN, FREE_MIN);
                images.push(PlannedImage {
                    card: Some(cid.clone()),
                    marks: vec![m.id.clone()],
                    world: zoom_box,
                    rect: None,
                    zoom_of: Some(m.id),
                });
            }
        }
    }

    // 2. Free-floating ink marks -> padded region crop (>= FREE_MIN).
    for m in free_marks {
        let region = box_at_least(box_pad(m.world, FREE_PAD), FREE_MIN, FREE_MIN);
        images.push(PlannedImage {
            card: None,
            marks: vec![m.id],
            world: region,
            rect: None,
            zoom_of: None,
        });
    }

    // 3. Selection fallback: when the user selected cards or frames without fresh ink on them,
    //    stage region crop images of those selected cards/frames so Send-to-Chat always ships a
    //    visual crop alongside the text excerpt.
    let covered_cards: BTreeSet<String> = images
        .iter()
        .filter_map(|img| img.card.clone())
        .collect();
    for cid in selected_cards {
        if covered_cards.contains(cid) {
            continue;
        }
        if let Some(card) = board.cards.get(cid) {
            images.push(PlannedImage {
                card: Some(cid.clone()),
                marks: Vec::new(),
                world: card_box(card),
                rect: None,
                zoom_of: None,
            });
        }
    }
    if images.is_empty() && !selected_frames.is_empty() {
        for fid in selected_frames {
            if let Some(frame) = board.frames.get(fid) {
                images.push(PlannedImage {
                    card: None,
                    marks: Vec::new(),
                    world: frame.rect(),
                    rect: None,
                    zoom_of: None,
                });
            }
        }
    }

    SendPlan {
        marks,
        images,
        off_screen: if include_off_screen {
            0
        } else {
            off_clusters.len()
        },
    }
}

/// Convert a `SendPlan` into `BudgetImage`s and solve the 4-stage pixel/image budget.
pub fn budget_for_plan(board: &Board, plan: &SendPlan) -> BudgetedImages {
    let inputs: Vec<BudgetImage> = plan
        .images
        .iter()
        .map(|p| {
            let frame = p
                .card
                .as_deref()
                .and_then(|cid| board.cards.get(cid))
                .and_then(|c| c.frame_id.clone());
            let px = if let Some(r) = p.rect {
                [r.width.max(1.0), r.height.max(1.0)]
            } else {
                [p.world[2].max(1.0), p.world[3].max(1.0)]
            };
            BudgetImage {
                card: p.card.clone(),
                marks: p.marks.clone(),
                world: p.world,
                rect: p.rect,
                zoom_of: p.zoom_of.clone(),
                frame,
                px,
            }
        })
        .collect();
    fit_budget_with_aliases(&inputs, &board.aliases)
}

// ---------------------------------------------------------------------------
// Per-doc Send UI runtime state (tray removals, off-screen toggle, status)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct SendUiState {
    pub include_off_screen: bool,
    pub removed_keys: BTreeSet<String>,
    pub sending: bool,
    pub last_error: Option<String>,
    pub last_budget: DetailedSendBudget,
    pub last_turn: Option<WbTurnInfo>,
}

thread_local! {
    static SEND_UI: RefCell<BTreeMap<String, SendUiState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn with_send_ui<R>(doc_id: &str, f: impl FnOnce(&mut SendUiState) -> R) -> R {
    SEND_UI.with(|map| {
        let mut guard = map.borrow_mut();
        let entry = guard.entry(doc_id.to_owned()).or_default();
        f(entry)
    })
}

pub fn is_sending(doc_id: &str) -> bool {
    with_send_ui(doc_id, |st| st.sending)
}

pub fn last_error(doc_id: &str) -> Option<String> {
    with_send_ui(doc_id, |st| st.last_error.clone())
}

pub fn last_turn(doc_id: &str) -> Option<WbTurnInfo> {
    with_send_ui(doc_id, |st| st.last_turn.clone())
}

pub fn toggle_include_off_screen(doc_id: &str) {
    with_send_ui(doc_id, |st| {
        st.include_off_screen = !st.include_off_screen;
    });
}

pub fn remove_tray_image(doc_id: &str, key: String) {
    with_send_ui(doc_id, |st| {
        st.removed_keys.insert(key);
    });
}

pub fn clear_tray_removals(doc_id: &str) {
    with_send_ui(doc_id, |st| {
        st.removed_keys.clear();
    });
}

/// Apply user tray removals (`removed_keys`) to a freshly planned `SendPlan`.
fn apply_removals(mut plan: SendPlan, removed_keys: &BTreeSet<String>) -> SendPlan {
    if removed_keys.is_empty() {
        return plan;
    }
    let mut i = 0;
    while i < plan.images.len() {
        let k = image_key(&plan.images[i]);
        if removed_keys.contains(&k) {
            plan = without_image(&plan, i);
        } else {
            i += 1;
        }
    }
    plan
}

/// Compute the live `SendPlan`, `BudgetedImages`, and `DetailedSendBudget` for `doc_id`.
pub fn inspect_send_plan(
    s: &State,
    doc_id: &str,
    prompt_override: Option<&str>,
) -> Option<(SendPlan, BudgetedImages, DetailedSendBudget)> {
    let ob = s.whiteboard.open.get(doc_id)?;
    let meta = stroke_meta_snapshot(doc_id);
    let view_world = view_world_rect(ob.viewport, DEFAULT_VIEW_W, DEFAULT_VIEW_H);
    let (include_off, removed) = with_send_ui(doc_id, |st| {
        (st.include_off_screen, st.removed_keys.clone())
    });
    let raw_plan = plan_send(
        &ob.board,
        &meta,
        &ob.selected_cards,
        &ob.selected_frames,
        view_world,
        include_off,
    );
    let plan = apply_removals(raw_plan, &removed);
    let budgeted = budget_for_plan(&ob.board, &plan);
    let prompt = prompt_override.unwrap_or(ob.composer_draft.as_str());
    let detailed = estimate_selection_budget(
        &ob.board,
        &ob.selected_cards,
        &ob.selected_frames,
        prompt,
        &budgeted,
        DEFAULT_MAX_TOKENS,
        DEFAULT_MAX_BYTES,
    );
    Some((plan, budgeted, detailed))
}

/// Convenience helper for `whiteboard-chrome` to read the current `DetailedSendBudget`.
pub fn current_budget(s: &State, doc_id: &str) -> DetailedSendBudget {
    inspect_send_plan(s, doc_id, None)
        .map(|(_, _, b)| b)
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Off-UI-thread Software RGBA PNG Region Compositor (`canvas/compose.ts`)
// ---------------------------------------------------------------------------

#[inline]
fn linear_to_srgb_u8(c: f32) -> u8 {
    let clamped = c.clamp(0.0, 1.0);
    let s = if clamped <= 0.0031308 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
fn color_to_rgba8(c: Color) -> [u8; 4] {
    [
        linear_to_srgb_u8(c.r),
        linear_to_srgb_u8(c.g),
        linear_to_srgb_u8(c.b),
        (c.a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[derive(Clone)]
struct RenderPalette {
    bg_page: [u8; 4],
    card_bg: [u8; 4],
    card_border: [u8; 4],
    card_header: [u8; 4],
    sticky_bg: [u8; 4],
    sticky_border: [u8; 4],
    fg_muted: [u8; 4],
    frame_blue: [u8; 4],
    frame_green: [u8; 4],
    frame_amber: [u8; 4],
    frame_red: [u8; 4],
    frame_violet: [u8; 4],
    frame_neutral: [u8; 4],
}

impl RenderPalette {
    fn from_tok(t: &Tok) -> Self {
        Self {
            bg_page: color_to_rgba8(t.bg_page),
            card_bg: color_to_rgba8(t.bg_layer_1),
            card_border: color_to_rgba8(t.border_default),
            card_header: color_to_rgba8(t.bg_layer_2),
            sticky_bg: color_to_rgba8(t.wb_sticky_bg),
            sticky_border: color_to_rgba8(t.wb_sticky_border),
            fg_muted: color_to_rgba8(t.fg_tertiary),
            frame_blue: color_to_rgba8(t.wb_blue),
            frame_green: color_to_rgba8(t.wb_green),
            frame_amber: color_to_rgba8(t.wb_amber),
            frame_red: color_to_rgba8(t.wb_red),
            frame_violet: color_to_rgba8(t.wb_violet),
            frame_neutral: color_to_rgba8(t.border_strong),
        }
    }

    fn frame_color(&self, colour: FrameColour) -> [u8; 4] {
        match colour {
            FrameColour::Blue => self.frame_blue,
            FrameColour::Green => self.frame_green,
            FrameColour::Amber => self.frame_amber,
            FrameColour::Red => self.frame_red,
            FrameColour::Violet => self.frame_violet,
            FrameColour::Neutral => self.frame_neutral,
        }
    }
}

#[derive(Clone)]
struct RenderStrokeSnap {
    world_box: [f64; 4],
    world_poly: Vec<(f64, f64)>,
    rgba: [u8; 4],
}

#[derive(Clone)]
struct RenderCardSnap {
    rect: [f64; 4],
    is_sticky: bool,
    colour: Option<FrameColour>,
    image_png: Option<Vec<u8>>,
    has_text: bool,
}

#[derive(Clone)]
struct RenderFrameSnap {
    rect: [f64; 4],
    colour: FrameColour,
}

#[derive(Clone)]
struct SendRenderSnapshot {
    palette: RenderPalette,
    frames: Vec<RenderFrameSnap>,
    cards: Vec<RenderCardSnap>,
    strokes: Vec<RenderStrokeSnap>,
}

fn capture_render_snapshot(
    doc_id: &str,
    board: &Board,
    blob_cache: &BTreeMap<String, Vec<u8>>,
    t: &Tok,
) -> SendRenderSnapshot {
    let meta_map = stroke_meta_snapshot(doc_id);
    let palette = RenderPalette::from_tok(t);

    let frames = board
        .frames_in_reading_order()
        .into_iter()
        .map(|f| RenderFrameSnap {
            rect: f.rect(),
            colour: f.colour,
        })
        .collect();

    let cards = board
        .cards_sorted_by_z()
        .into_iter()
        .map(|c| {
            let image_png = match &c.kind {
                CardKind::Image {
                    blob_id: Some(bid), ..
                } => blob_cache.get(bid).cloned(),
                _ => None,
            };
            RenderCardSnap {
                rect: c.rect(),
                is_sticky: matches!(c.kind, CardKind::Sticky),
                colour: c.colour,
                image_png,
                has_text: !c.title.trim().is_empty() || !c.body.trim().is_empty(),
            }
        })
        .collect();

    let mut ordered_strokes: Vec<(&InkStroke, Option<&StrokeMeta>, u64)> = board
        .ink
        .values()
        .map(|st| {
            let m = meta_map.get(&st.id);
            let at = m.map(|x| x.at_ms).unwrap_or(0);
            (st, m, at)
        })
        .collect();
    ordered_strokes.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.id.cmp(&b.0.id)));

    let mut strokes = Vec::with_capacity(ordered_strokes.len());
    for (st, meta, _) in ordered_strokes {
        let life = life_of(board, &st.id);
        let life_alpha = match life {
            InkLife::Fresh | InkLife::Pinned => 1.0_f32,
            InkLife::Sent => ink::SENT_OPACITY,
            InkLife::Answered => 0.0_f32,
        };
        if life_alpha <= 0.0 {
            continue;
        }
        let Some(wb) = stroke_world_box(board, st, meta) else {
            continue;
        };
        let outline = cached_stroke_outline(doc_id, st);
        if outline.is_empty() {
            continue;
        }
        let world_poly: Vec<(f64, f64)> = if let Some((cx, cy, sx, sy)) =
            card_transform_for_stroke(board, meta)
        {
            outline
                .into_iter()
                .map(|(lx, ly)| (cx + lx * sx, cy + ly * sy))
                .collect()
        } else {
            outline
        };
        let rgba = color_to_rgba8(ink_color(st.colour, t).alpha(life_alpha * tool_alpha(st.tool)));
        strokes.push(RenderStrokeSnap {
            world_box: wb,
            world_poly,
            rgba,
        });
    }

    SendRenderSnapshot {
        palette,
        frames,
        cards,
        strokes,
    }
}

#[inline]
fn blend_pixel(buf: &mut [u8], idx: usize, src: [u8; 4]) {
    let sa = src[3] as u32;
    if sa == 0 {
        return;
    }
    if sa == 255 {
        buf[idx] = src[0];
        buf[idx + 1] = src[1];
        buf[idx + 2] = src[2];
        buf[idx + 3] = 255;
        return;
    }
    let inv = 255 - sa;
    buf[idx] = ((src[0] as u32 * sa + buf[idx] as u32 * inv + 127) / 255) as u8;
    buf[idx + 1] = ((src[1] as u32 * sa + buf[idx + 1] as u32 * inv + 127) / 255) as u8;
    buf[idx + 2] = ((src[2] as u32 * sa + buf[idx + 2] as u32 * inv + 127) / 255) as u8;
    buf[idx + 3] = (sa + (buf[idx + 3] as u32 * inv + 127) / 255).min(255) as u8;
}

fn fill_rect_rgba(
    buf: &mut [u8],
    bw: u32,
    bh: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: [u8; 4],
) {
    let cx0 = x0.max(0).min(bw as i32) as u32;
    let cy0 = y0.max(0).min(bh as i32) as u32;
    let cx1 = x1.max(0).min(bw as i32) as u32;
    let cy1 = y1.max(0).min(bh as i32) as u32;
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    for y in cy0..cy1 {
        let row_off = (y * bw) as usize;
        for x in cx0..cx1 {
            blend_pixel(buf, (row_off + x as usize) * 4, color);
        }
    }
}

fn stroke_rect_rgba(
    buf: &mut [u8],
    bw: u32,
    bh: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    thickness: i32,
    color: [u8; 4],
) {
    let t = thickness.max(1);
    fill_rect_rgba(buf, bw, bh, x0, y0, x1, y0 + t, color);
    fill_rect_rgba(buf, bw, bh, x0, y1 - t, x1, y1, color);
    fill_rect_rgba(buf, bw, bh, x0, y0 + t, x0 + t, y1 - t, color);
    fill_rect_rgba(buf, bw, bh, x1 - t, y0 + t, x1, y1 - t, color);
}

/// Decode a cached PNG byte slice to RGBA and blit nearest-neighbor into `(x0..x1, y0..y1)`.
fn blit_png_into(
    buf: &mut [u8],
    bw: u32,
    bh: u32,
    png_bytes: &[u8],
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    let dw = (x1 - x0).max(0);
    let dh = (y1 - y0).max(0);
    if dw <= 0 || dh <= 0 {
        return;
    }
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let Ok(mut reader) = decoder.read_info() else {
        return;
    };
    let Some(buf_size) = reader.output_buffer_size() else {
        return;
    };
    let mut raw = vec![0u8; buf_size];
    let Ok(info) = reader.next_frame(&mut raw) else {
        return;
    };
    let sw = info.width;
    let sh = info.height;
    if sw == 0 || sh == 0 {
        return;
    }
    let bytes = &raw[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes
            .chunks_exact(3)
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => bytes
            .chunks_exact(2)
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => bytes.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        _ => return,
    };

    let cy0 = y0.max(0).min(bh as i32);
    let cy1 = y1.max(0).min(bh as i32);
    let cx0 = x0.max(0).min(bw as i32);
    let cx1 = x1.max(0).min(bw as i32);
    for py in cy0..cy1 {
        let sy = (((py - y0) as u64 * sh as u64) / (dh as u64)).min((sh - 1) as u64) as usize;
        let dst_row = (py as u32 * bw) as usize;
        for px in cx0..cx1 {
            let sx = (((px - x0) as u64 * sw as u64) / (dw as u64)).min((sw - 1) as u64) as usize;
            let si = (sy * sw as usize + sx) * 4;
            if si + 4 <= rgba.len() {
                blend_pixel(
                    buf,
                    (dst_row + px as usize) * 4,
                    [rgba[si], rgba[si + 1], rgba[si + 2], rgba[si + 3]],
                );
            }
        }
    }
}

/// Scanline rasterize a closed polygon (in pixel coordinates) into RGBA `buf`.
fn fill_polygon_rgba(
    buf: &mut [u8],
    bw: u32,
    bh: u32,
    poly: &[(f64, f64)],
    color: [u8; 4],
) {
    let n = poly.len();
    if n < 3 || color[3] == 0 {
        return;
    }
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(_, y) in poly {
        if y < min_y {
            min_y = y;
        }
        if y > max_y {
            max_y = y;
        }
    }
    let y_start = (min_y.floor() as i32).max(0);
    let y_end = (max_y.ceil() as i32).min(bh as i32 - 1);
    if y_start > y_end {
        return;
    }

    let mut xs: Vec<f64> = Vec::with_capacity(16);
    for py in y_start..=y_end {
        let sy = py as f64 + 0.5;
        xs.clear();
        let mut j = n - 1;
        for i in 0..n {
            let (xi, yi) = poly[i];
            let (xj, yj) = poly[j];
            if (yi > sy) != (yj > sy) {
                let x = xi + (sy - yi) * (xj - xi) / (yj - yi);
                xs.push(x);
            }
            j = i;
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        let row_off = (py as u32 * bw) as usize;
        for pair in xs.chunks_exact(2) {
            let x0 = (pair[0].floor() as i32).max(0);
            let x1 = (pair[1].ceil() as i32).min(bw as i32);
            for px in x0..x1 {
                blend_pixel(buf, (row_off + px as usize) * 4, color);
            }
        }
    }
}

/// Rasterize one `SizedImage` region of `snap` into PNG bytes + base64 (`canvas/compose.ts`).
fn compose_sized_image_png(snap: &SendRenderSnapshot, item: &SizedImage) -> Option<(Vec<u8>, String)> {
    let w = item.w.max(1);
    let h = item.h.max(1);
    let world = item.image.world;
    let scale_x = (w as f64) / world[2].max(1.0);
    let scale_y = (h as f64) / world[3].max(1.0);

    let to_px = |wx: f64, wy: f64| -> (f64, f64) {
        ((wx - world[0]) * scale_x, (wy - world[1]) * scale_y)
    };

    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for px in rgba.chunks_exact_mut(4) {
        px.copy_from_slice(&snap.palette.bg_page);
        px[3] = 255;
    }

    // 1. Frames intersecting `world`.
    for f in &snap.frames {
        if !box_intersects(f.rect, world) {
            continue;
        }
        let (x0, y0) = to_px(f.rect[0], f.rect[1]);
        let (x1, y1) = to_px(f.rect[0] + f.rect[2], f.rect[1] + f.rect[3]);
        let mut c = snap.palette.frame_color(f.colour);
        let fill_c = [c[0], c[1], c[2], 24];
        c[3] = 140;
        fill_rect_rgba(&mut rgba, w, h, x0 as i32, y0 as i32, x1 as i32, y1 as i32, fill_c);
        stroke_rect_rgba(&mut rgba, w, h, x0 as i32, y0 as i32, x1 as i32, y1 as i32, 2, c);
    }

    // 2. Cards intersecting `world` (back-to-front by z).
    for card in &snap.cards {
        if !box_intersects(card.rect, world) {
            continue;
        }
        let (x0, y0) = to_px(card.rect[0], card.rect[1]);
        let (x1, y1) = to_px(card.rect[0] + card.rect[2], card.rect[1] + card.rect[3]);
        let (ix0, iy0, ix1, iy1) = (x0.round() as i32, y0.round() as i32, x1.round() as i32, y1.round() as i32);
        let bg = if card.is_sticky {
            snap.palette.sticky_bg
        } else {
            snap.palette.card_bg
        };
        let border = if card.is_sticky {
            snap.palette.sticky_border
        } else if let Some(fc) = card.colour {
            snap.palette.frame_color(fc)
        } else {
            snap.palette.card_border
        };
        fill_rect_rgba(&mut rgba, w, h, ix0, iy0, ix1, iy1, bg);
        if let Some(ref png_bytes) = card.image_png {
            blit_png_into(&mut rgba, w, h, png_bytes, ix0 + 1, iy0 + 1, ix1 - 1, iy1 - 1);
        } else {
            // Subtle header strip + muted content bars for non-image cards.
            let header_h = ((iy1 - iy0) / 8).clamp(8, 22);
            if !card.is_sticky {
                fill_rect_rgba(
                    &mut rgba,
                    w,
                    h,
                    ix0 + 1,
                    iy0 + 1,
                    ix1 - 1,
                    (iy0 + header_h).min(iy1 - 1),
                    snap.palette.card_header,
                );
            }
            if card.has_text && (ix1 - ix0) > 24 && (iy1 - iy0) > 28 {
                let mut line_c = snap.palette.fg_muted;
                line_c[3] = 72;
                let pad_x = ((ix1 - ix0) / 14).clamp(6, 14);
                let mut ly = iy0 + header_h + 8;
                for row_i in 0..4 {
                    if ly + 4 >= iy1 - 6 {
                        break;
                    }
                    let frac = match row_i {
                        0 => 0.72,
                        1 => 0.85,
                        2 => 0.64,
                        _ => 0.45,
                    };
                    let lw = (((ix1 - ix0 - pad_x * 2) as f64) * frac) as i32;
                    fill_rect_rgba(&mut rgba, w, h, ix0 + pad_x, ly, ix0 + pad_x + lw, ly + 4, line_c);
                    ly += 10;
                }
            }
        }
        stroke_rect_rgba(&mut rgba, w, h, ix0, iy0, ix1, iy1, 1, border);
    }

    // 3. Vector ink strokes intersecting `world` (scanline-filled with exact pen/highlighter alpha).
    for st in &snap.strokes {
        if !box_intersects(st.world_box, world) {
            continue;
        }
        let px_poly: Vec<(f64, f64)> = st.world_poly.iter().map(|&(wx, wy)| to_px(wx, wy)).collect();
        fill_polygon_rgba(&mut rgba, w, h, &px_poly, st.rgba);
    }

    // 4. Encode RGBA -> PNG -> base64.
    let mut out = Vec::with_capacity((w as usize) * (h as usize) / 2);
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&out);
    Some((out, b64))
}

// ---------------------------------------------------------------------------
// Async RPC dispatch pipeline (`send/send.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ComposedImage {
    card: Option<String>,
    marks: Vec<String>,
    png_bytes: Vec<u8>,
    b64: String,
}

#[derive(Clone)]
struct DispatchCtx {
    doc_id: String,
    title: String,
    card_count: usize,
    target_session: Option<String>,
    body: String,
    client_id: String,
    plan: SendPlan,
    in_view: Vec<String>,
    selected: Vec<String>,
    omitted: u32,
    omitted_why: Option<String>,
    composed: Vec<ComposedImage>,
    stored_marks: Vec<String>,
    uploaded_files: Vec<String>,
    sent_images: Vec<WbSentImage>,
    /// `(mark_id, b64, png_bytes)` queue for `WbBlobPut`.
    blob_queue: Vec<(String, String, Vec<u8>)>,
    /// Index into `composed` for `PutSessionAttachment` / `PutAttachment`.
    attach_idx: usize,
}

/// Commit newly sent marks in `OpenBoardState::board.marks` and Yjs `"marks"` map (`canvas/send.ts::commitSend`).
/// Transitions prior `"sent"` marks for `session` to `"answered"`, and writes new marks as `"sent"`.
pub fn commit_send(
    s: &mut State,
    doc_id: &str,
    plan: &SendPlan,
    session_id: &str,
    stored_marks: &[String],
    tx: &mut Tx,
) {
    let now = now_ms();
    let stored_set: BTreeSet<&str> = stored_marks.iter().map(String::as_str).collect();

    // Identify prior `sent` marks bound to `session_id` to mark `answered`.
    let mut to_answer: Vec<String> = Vec::new();
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        for (mid, val) in ob.board.marks.iter_mut() {
            let is_sent = val.get("state").and_then(Value::as_str) == Some("sent");
            let same_sess = val.get("sent_to").and_then(Value::as_str) == Some(session_id);
            if is_sent && same_sess {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("state".to_owned(), Value::String("answered".to_owned()));
                }
                to_answer.push(mid.clone());
            }
        }
        for m in &plan.marks {
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_owned(), json!(m.id));
            obj.insert("strokes".to_owned(), json!(m.strokes));
            if let Some(ref c) = m.card {
                obj.insert("card".to_owned(), json!(c));
            }
            if let Some(v) = m.ver {
                obj.insert("ver".to_owned(), json!(v));
            }
            obj.insert("bb".to_owned(), json!(m.bb));
            obj.insert("state".to_owned(), json!("sent"));
            obj.insert("sent_to".to_owned(), json!(session_id));
            obj.insert("sent_at".to_owned(), json!(now));
            if stored_set.contains(m.id.as_str()) {
                obj.insert("blob".to_owned(), json!(format!("mark/{}", m.id)));
            }
            ob.board.marks.insert(m.id.clone(), Value::Object(obj));
        }
        ob.yjs_revision = ob.yjs_revision.wrapping_add(1);
    }

    // Mirror into Yjs `"marks"` map in one `DocOrigin::Local` transaction (B3).
    let plan_marks = plan.marks.clone();
    let stored_owned: BTreeSet<String> = stored_marks.iter().cloned().collect();
    let sess_owned = session_id.to_owned();
    let _ = doc_sync::transact_local(
        s,
        doc_id,
        DocOrigin::Local,
        |txn| {
            use yrs::types::map::MapPrelim;
            use yrs::{Any, In, Map as _, Out, WriteTxn as _};

            let marks_map = txn.get_or_insert_map("marks");
            for mid in &to_answer {
                if let Some(Out::YMap(mref)) = marks_map.get(txn, mid.as_str()) {
                    mref.insert(txn, "state", In::from(Any::from("answered")));
                }
            }
            for m in &plan_marks {
                let mut pairs: Vec<(String, Any)> = Vec::with_capacity(9);
                pairs.push(("id".to_owned(), Any::from(m.id.as_str())));
                let strokes_any: Vec<Any> =
                    m.strokes.iter().map(|sid| Any::from(sid.as_str())).collect();
                pairs.push(("strokes".to_owned(), Any::Array(strokes_any.into())));
                if let Some(ref cid) = m.card {
                    pairs.push(("card".to_owned(), Any::from(cid.as_str())));
                }
                if let Some(ver) = m.ver {
                    pairs.push(("ver".to_owned(), Any::from(ver as f64)));
                }
                pairs.push((
                    "bb".to_owned(),
                    Any::Array(
                        vec![
                            Any::from(m.bb[0]),
                            Any::from(m.bb[1]),
                            Any::from(m.bb[2]),
                            Any::from(m.bb[3]),
                        ]
                        .into(),
                    ),
                ));
                pairs.push(("state".to_owned(), Any::from("sent")));
                pairs.push(("sent_to".to_owned(), Any::from(sess_owned.as_str())));
                pairs.push(("sent_at".to_owned(), Any::from(now as f64)));
                if stored_owned.contains(&m.id) {
                    let key = format!("mark/{}", m.id);
                    pairs.push(("blob".to_owned(), Any::from(key.as_str())));
                }
                marks_map.insert(txn, m.id.as_str(), In::from(MapPrelim::from_iter(pairs)));
            }
        },
        tx,
    );
}

fn finish_send_error(doc_id: &str, msg: String) {
    with_send_ui(doc_id, |st| {
        st.sending = false;
        st.last_error = Some(msg);
    });
}

fn step_upload_blobs(s: &mut State, mut job: DispatchCtx, tx: &mut Tx) {
    if let Some((mark_id, b64, png_bytes)) = job.blob_queue.pop() {
        let key = format!("mark/{mark_id}");
        if let Some(ob) = s.whiteboard.open.get_mut(&job.doc_id) {
            ob.blob_cache.insert(key.clone(), png_bytes);
        }
        let doc_for_rpc = job.doc_id.clone();
        s.rpc.call::<methods::WbBlobPut>(
            (doc_for_rpc, key, "image/png".to_owned(), b64),
            move |s2, res, tx2| match res {
                Ok(_) => {
                    job.stored_marks.push(mark_id);
                    step_upload_blobs(s2, job, tx2);
                }
                Err(err) => {
                    finish_send_error(&job.doc_id, format!("Failed to upload mark snapshot: {err}"));
                }
            },
        );
    } else {
        step_upload_attachments(s, job, tx);
    }
}

fn step_upload_attachments(s: &mut State, mut job: DispatchCtx, tx: &mut Tx) {
    if job.attach_idx < job.composed.len() {
        let idx = job.attach_idx;
        let item = job.composed[idx].clone();
        job.attach_idx += 1;

        if let Some(ref sid) = job.target_session {
            let sid_owned = sid.clone();
            s.rpc.call::<methods::PutSessionAttachment>(
                (sid_owned, item.b64, "png".to_owned()),
                move |s2, res, tx2| match res {
                    Ok(path) => {
                        job.uploaded_files.push(path);
                        job.sent_images.push(WbSentImage {
                            card: item.card,
                            marks: item.marks,
                        });
                        step_upload_attachments(s2, job, tx2);
                    }
                    Err(err) => {
                        finish_send_error(&job.doc_id, format!("Failed to attach canvas crop: {err}"));
                    }
                },
            );
        } else {
            s.rpc.call::<methods::PutAttachment>(
                (item.b64, "png".to_owned()),
                move |s2, res, tx2| match res {
                    Ok(path) => {
                        job.uploaded_files.push(path);
                        job.sent_images.push(WbSentImage {
                            card: item.card,
                            marks: item.marks,
                        });
                        step_upload_attachments(s2, job, tx2);
                    }
                    Err(err) => {
                        finish_send_error(&job.doc_id, format!("Failed to attach canvas crop: {err}"));
                    }
                },
            );
        }
    } else {
        step_bind_and_send_context(s, job, tx);
    }
}

fn step_bind_and_send_context(s: &mut State, job: DispatchCtx, tx: &mut Tx) {
    let already_bound = job.target_session.as_deref().is_some_and(|sid| {
        s.whiteboard
            .open
            .get(&job.doc_id)
            .is_some_and(|ob| ob.bound_sessions.iter().any(|bs| bs.session == sid))
    });

    if let Some(ref sid) = job.target_session
        && !already_bound
    {
        let sid_owned = sid.clone();
        let doc_owned = job.doc_id.clone();
        s.rpc.call::<methods::WhiteboardBind>(
            (sid_owned, doc_owned),
            move |s2, res, tx2| match res {
                Ok(()) => step_send_context(s2, job, tx2),
                Err(err) => {
                    finish_send_error(&job.doc_id, format!("Failed to bind session: {err}"));
                }
            },
        );
    } else {
        step_send_context(s, job, tx);
    }
}

fn step_send_context(s: &mut State, job: DispatchCtx, _tx: &mut Tx) {
    let ctx = WbSendContext {
        images: Some(job.sent_images.clone()),
        in_view: Some(job.in_view.clone()),
        omitted: Some(job.omitted),
        omitted_why: job.omitted_why.clone(),
        selected: Some(job.selected.clone()),
    };
    let sess = job.target_session.clone();
    let doc = job.doc_id.clone();
    s.rpc.call::<methods::WhiteboardSendContext>(
        (sess, doc, ctx),
        move |s2, res, tx2| match res {
            Ok(()) => step_dispatch_input(s2, job, tx2),
            Err(err) => {
                finish_send_error(&job.doc_id, format!("Failed to send whiteboard context: {err}"));
            }
        },
    );
}

fn step_dispatch_input(s: &mut State, job: DispatchCtx, _tx: &mut Tx) {
    let running = job.target_session.as_deref().is_some_and(|sid| {
        s.session
            .slices
            .get(sid)
            .is_some_and(|sl| sl.running)
    });

    if let Some(ref sid) = job.target_session
        && running
    {
        let sid_owned = sid.clone();
        let sid_done = sid.clone();
        let body = job.body.clone();
        let cid = job.client_id.clone();
        let files = job.uploaded_files.clone();
        s.rpc.call::<methods::Steer>(
            (sid_owned, body, Some(cid), files, None),
            move |s2, res, tx2| match res {
                Ok(_) => step_finalize(s2, job, sid_done, tx2),
                Err(err) => {
                    finish_send_error(&job.doc_id, format!("Failed to steer session: {err}"));
                }
            },
        );
    } else {
        let sess = job.target_session.clone();
        let body = job.body.clone();
        let cid = job.client_id.clone();
        let files = job.uploaded_files.clone();
        s.rpc.call::<methods::SendInput>(
            (sess, body, files, None, Some(cid)),
            move |s2, res, tx2| match res {
                Ok(resolved_session) => step_finalize(s2, job, resolved_session, tx2),
                Err(err) => {
                    finish_send_error(&job.doc_id, format!("Failed to send to session: {err}"));
                }
            },
        );
    }
}

fn step_finalize(s: &mut State, job: DispatchCtx, resolved_session: String, tx: &mut Tx) {
    // Only commit marks as `sent` after the RPC pipeline succeeds (218 review M2).
    commit_send(
        s,
        &job.doc_id,
        &job.plan,
        &resolved_session,
        &job.stored_marks,
        tx,
    );

    if let Some(ob) = s.whiteboard.open.get_mut(&job.doc_id) {
        ob.active_session = Some(resolved_session.clone());
        ob.composer_draft.clear();
    }

    with_send_ui(&job.doc_id, |st| {
        st.sending = false;
        st.last_error = None;
        st.removed_keys.clear();
    });

    // Refresh bound sessions list (`WhiteboardSessions`) & fetch latest turn metadata (`WhiteboardTurn`).
    refresh_sessions(s, &job.doc_id);
    fetch_turn_info(s, &job.doc_id, &resolved_session);
}

// ---------------------------------------------------------------------------
// Public entry points (frozen seam + CONTRACT.md seams + tray UI)
// ---------------------------------------------------------------------------

/// Refresh `OpenBoardState::bound_sessions` via `methods::WhiteboardSessions`.
pub fn refresh_sessions(s: &mut State, doc_id: &str) {
    let doc = doc_id.to_owned();
    let doc_cb = doc.clone();
    s.rpc
        .call::<methods::WhiteboardSessions>((doc,), move |s2, res, _tx| {
            let Ok(mut sessions) = res else {
                return;
            };
            sessions.sort_by(|a, b| {
                b.bound_ms
                    .cmp(&a.bound_ms)
                    .then_with(|| a.session.cmp(&b.session))
            });
            if let Some(ob) = s2.whiteboard.open.get_mut(&doc_cb) {
                let keep_active = ob
                    .active_session
                    .as_deref()
                    .is_some_and(|act| sessions.iter().any(|bs| bs.session == act));
                if !keep_active {
                    ob.active_session = sessions.first().map(|bs| bs.session.clone());
                }
                ob.bound_sessions = sessions;
            }
        });
}

/// Fetch latest turn summary (`WbTurnInfo`) for `(doc_id, session_id)` via `methods::WhiteboardTurn`.
pub fn fetch_turn_info(s: &mut State, doc_id: &str, session_id: &str) {
    let doc = doc_id.to_owned();
    let doc_cb = doc.clone();
    let sess = session_id.to_owned();
    s.rpc
        .call::<methods::WhiteboardTurn>((doc, sess), move |_s2, res, _tx| {
            if let Ok(info) = res {
                with_send_ui(&doc_cb, |st| {
                    st.last_turn = info;
                });
            }
        });
}

/// Contract seam (`CONTRACT.md § L.6.5`): open the Whiteboard Send-to-Chat composer bar, flush
/// any idle ink, refresh `WhiteboardSessions`, and stage the current send plan & budget.
pub fn open_send_bar(s: &mut State, doc_id: &str, tx: &mut Tx) {
    let _ = flush_pending_ink(s, doc_id, tx);
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.composer_open = true;
    }
    if let Some((_, _, detailed)) = inspect_send_plan(s, doc_id, None) {
        with_send_ui(doc_id, |st| {
            st.last_budget = detailed;
            st.last_error = None;
        });
    }
    refresh_sessions(s, doc_id);
}

/// Frozen seam: dispatch the current Whiteboard selection + ink marks + rendered PNG region crops
/// to `session_id` (or create a new session when `None`) via `WbBlobPut`, `PutAttachment` /
/// `PutSessionAttachment`, `WhiteboardBind`, `WhiteboardSendContext`, and `Steer` / `SendInput`.
pub fn send_selection_to_session(
    s: &mut State,
    doc_id: &str,
    session_id: Option<&str>,
    prompt: &str,
    tx: &mut Tx,
) {
    // 0. Flush any pending idle strokes to Yjs before planning so strokes and marks align.
    let _ = flush_pending_ink(s, doc_id, tx);

    let Some(ob) = s.whiteboard.open.get(doc_id) else {
        return;
    };
    let Some((plan, budgeted, detailed)) = inspect_send_plan(s, doc_id, Some(prompt)) else {
        return;
    };

    let title = ob.board.title.clone();
    let card_count = ob.board.cards.len();
    let view_world = view_world_rect(ob.viewport, DEFAULT_VIEW_W, DEFAULT_VIEW_H);
    let in_view = visible_entities(&ob.board, view_world);

    let mut selected: Vec<String> = Vec::new();
    selected.extend(ob.selected_frames.iter().cloned());
    selected.extend(ob.selected_cards.iter().cloned());

    let excerpt = selection_excerpt(&ob.board, &ob.selected_cards, &ob.selected_frames);
    let combined_prompt = if excerpt.is_empty() {
        prompt.trim().to_owned()
    } else if prompt.trim().is_empty() {
        format!("Selected on whiteboard:\n{excerpt}")
    } else {
        format!("{}\n\nSelected on whiteboard:\n{excerpt}", prompt.trim())
    };
    let body = send_body(doc_id, &title, card_count, &combined_prompt);
    let client_id = generate_ulid(now_ms());

    let target_session = session_id
        .filter(|sid| !sid.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| ob.active_session.clone());

    let omitted = budgeted.omitted as u32;
    let omitted_why = if omitted > 0 {
        Some("budget".to_owned())
    } else {
        None
    };

    with_send_ui(doc_id, |st| {
        st.sending = true;
        st.last_error = None;
        st.last_budget = detailed;
    });

    // Capture lightweight snapshot for off-thread software PNG composition.
    let t = theme::tok_for(false);
    let snap = capture_render_snapshot(doc_id, &ob.board, &ob.blob_cache, t);
    let sized_images = budgeted.images;

    let job_template = DispatchCtx {
        doc_id: doc_id.to_owned(),
        title,
        card_count,
        target_session,
        body,
        client_id,
        plan,
        in_view,
        selected,
        omitted,
        omitted_why,
        composed: Vec::new(),
        stored_marks: Vec::new(),
        uploaded_files: Vec::new(),
        sent_images: Vec::new(),
        blob_queue: Vec::new(),
        attach_idx: 0,
    };

    // If headless or no images to render, proceed directly to the RPC chain.
    if sized_images.is_empty() {
        step_bind_and_send_context(s, job_template, tx);
        return;
    }

    if rune::is_headless() {
        // Compose synchronously in headless mode where no background handle may be registered.
        let mut job = job_template;
        for item in &sized_images {
            if let Some((png_bytes, b64)) = compose_sized_image_png(&snap, item) {
                for m in &item.image.marks {
                    job.blob_queue.push((m.clone(), b64.clone(), png_bytes.clone()));
                }
                job.composed.push(ComposedImage {
                    card: item.image.card.clone(),
                    marks: item.image.marks.clone(),
                    png_bytes,
                    b64,
                });
            }
        }
        job.blob_queue.reverse();
        step_upload_blobs(s, job, tx);
        return;
    }

    // Off-UI-thread PNG rasterization & compression (`crate::bg::spawn_then`).
    bg::spawn_then(
        "wb-compose-send-png",
        move || {
            let mut composed = Vec::with_capacity(sized_images.len());
            let mut blob_queue = Vec::new();
            for item in &sized_images {
                if let Some((png_bytes, b64)) = compose_sized_image_png(&snap, item) {
                    for m in &item.image.marks {
                        blob_queue.push((m.clone(), b64.clone(), png_bytes.clone()));
                    }
                    composed.push(ComposedImage {
                        card: item.image.card.clone(),
                        marks: item.image.marks.clone(),
                        png_bytes,
                        b64,
                    });
                }
            }
            blob_queue.reverse();
            (composed, blob_queue)
        },
        move |s2, (composed, blob_queue), tx2| {
            let mut job = job_template;
            job.composed = composed;
            job.blob_queue = blob_queue;
            step_upload_blobs(s2, job, tx2);
        },
    );
}

// ---------------------------------------------------------------------------
// Marks & Selection Tray View (for `whiteboard-chrome::composer`)
// ---------------------------------------------------------------------------

/// Render the staged marks/selection tray + off-screen toggle + token/byte budget gauge
/// (matching `WhiteboardComposer.tsx`'s marks tray above the prompt input).
pub fn marks_tray_view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let t: &'static Tok = theme::tok(cx);
    let (plan, _budgeted, detailed) = inspect_send_plan(s, doc_id, None)?;
    let ob = s.whiteboard.open.get(doc_id)?;

    let ui = with_send_ui(doc_id, |st| st.clone());
    let has_content = !plan.images.is_empty()
        || plan.off_screen > 0
        || !ob.selected_cards.is_empty()
        || !ob.selected_frames.is_empty()
        || ui.last_error.is_some();

    if !has_content {
        return None;
    }

    let mut root = col()
        .key(format!("wb-send-tray-{doc_id}"))
        .w_full()
        .gap(6.0);

    // 1. Staged crop chips row (with `×` removal button matching `withoutImage`).
    if !plan.images.is_empty() || plan.off_screen > 0 {
        let mut chips = row().w_full().flex_wrap().items_center().gap(6.0);

        for (idx, img) in plan.images.iter().enumerate() {
            let key = image_key(img);
            let label = match (&img.card, &img.zoom_of) {
                (Some(cid), Some(_)) => format!("{} zoom", ob.board.alias_of(cid)),
                (Some(cid), None) => {
                    let alias = ob.board.alias_of(cid);
                    if img.marks.is_empty() {
                        alias.to_owned()
                    } else {
                        format!("{alias} · {} mark", img.marks.len())
                    }
                }
                (None, _) => {
                    if img.marks.is_empty() {
                        "Region".to_owned()
                    } else {
                        format!("Ink · {}", img.marks.len())
                    }
                }
            };

            let doc_rm = doc_id.to_owned();
            let key_rm = key.clone();
            let chip = row()
                .key(format!("wb-tray-img-{doc_id}-{idx}-{key}"))
                .items_center()
                .gap(5.0)
                .px(7.0)
                .py(3.0)
                .radius(theme::radius::SM)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(icons::image(11.0, t.fg_secondary))
                .child(
                    text(label)
                        .font(theme::text_xs(theme::weight::MEDIUM))
                        .color(t.fg_primary)
                        .nowrap(),
                )
                .child(
                    el()
                        .key(format!("wb-tray-rm-{doc_id}-{idx}"))
                        .padding(2.0)
                        .radius(theme::radius::SM)
                        .cursor(rune::Cursor::Pointer)
                        .on_press(move |_s: &mut State, _tx: &mut Tx| {
                            remove_tray_image(&doc_rm, key_rm.clone());
                        })
                        .child(icons::x(10.0, t.fg_tertiary)),
                );
            chips = chips.child(chip);
        }

        if plan.off_screen > 0 || ui.include_off_screen {
            let doc_off = doc_id.to_owned();
            let off_label = if ui.include_off_screen {
                "Off-screen included".to_owned()
            } else {
                format!("+ {} off-screen", plan.off_screen)
            };
            let off_btn = row()
                .key(format!("wb-tray-offscreen-{doc_id}"))
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(3.0)
                .radius(theme::radius::SM)
                .fill(if ui.include_off_screen {
                    t.status_info_bg
                } else {
                    t.bg_layer_1
                })
                .border(
                    1.0,
                    if ui.include_off_screen {
                        t.status_info_border
                    } else {
                        t.border_subtle
                    },
                )
                .cursor(rune::Cursor::Pointer)
                .on_press(move |_s: &mut State, _tx: &mut Tx| {
                    toggle_include_off_screen(&doc_off);
                })
                .child(
                    text(off_label)
                        .font(theme::text_xs(theme::weight::MEDIUM))
                        .color(if ui.include_off_screen {
                            t.status_info_fg
                        } else {
                            t.fg_secondary
                        })
                        .nowrap(),
                );
            chips = chips.child(off_btn);
        }

        root = root.child(chips);
    }

    // 2. Token & byte budget gauge (including warning/over-budget banner & `WbSkipped` items).
    root = root.child(budget_gauge_view(
        &detailed,
        cx,
        &format!("wb-send-budget-{doc_id}"),
    ));

    // 3. Inline dispatch error banner, if the previous send failed (ink remains fresh for retry).
    if let Some(err) = ui.last_error {
        root = root.child(
            row()
                .key(format!("wb-send-err-{doc_id}"))
                .w_full()
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(5.0)
                .radius(theme::radius::SM)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(icons::alert_triangle(12.0, t.status_danger_fg))
                .child(
                    text(err)
                        .font(theme::text_xs(theme::weight::MEDIUM))
                        .color(t.status_danger_fg)
                        .max_lines(2),
                ),
        );
    }

    Some(root)
}
