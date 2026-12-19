//! Selection payload pixel, token & byte budget estimator and UI gauge for Whiteboard Send-to-Chat.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/send/budget.ts` (4-stage pixel/image budget:
//! scale together to legibility floor -> drop zoom images -> merge per frame -> cap at 6 images)
//! and adds token/byte budget telemetry and a warning/over-budget UI gauge with `WbSkipped` items.
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::theme::{self, Tok};
use crate::wire::types::WbSkipped;

use super::ink_stroke::box_union;
use super::model::Board;

/// Maximum long side of any sent image in pixels (`budget.ts::LONG_SIDE`).
pub const LONG_SIDE: u32 = 768;

/// Maximum number of images per send (`budget.ts::MAX_IMAGES`).
pub const MAX_IMAGES: usize = 6;

/// Maximum total pixel budget across all images in one send (`budget.ts::MAX_PIXELS`).
pub const MAX_PIXELS: usize = 1_200_000;

/// Legibility floor when scaling images down together (`budget.ts::MIN_LONG`).
pub const MIN_LONG: u32 = 384;

/// Default token budget ceiling for a whiteboard send turn (text + vision tiles).
pub const DEFAULT_MAX_TOKENS: usize = 16_000;

/// Default byte budget ceiling for a whiteboard send payload (PNG images + text).
pub const DEFAULT_MAX_BYTES: usize = 4_000_000;

/// Ratio at which the budget gauge transitions from `Ok` to `Warning`.
pub const WARN_RATIO: f64 = 0.78;

/// Frozen seam: compact summary of send token budget and skipped count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendBudget {
    pub estimated_tokens: usize,
    pub max_tokens: usize,
    pub skipped_count: usize,
}

/// Optional screen-space rectangle matching DOM `DOMRect` in `budget.ts`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Candidate image before pixel budgeting (`budget.ts::BudgetImage`).
#[derive(Clone, Debug)]
pub struct BudgetImage {
    pub card: Option<String>,
    pub marks: Vec<String>,
    /// World bounding box `[x, y, w, h]`.
    pub world: [f64; 4],
    /// Window rect when fully on screen, else `None` (off-screen software composition).
    pub rect: Option<ScreenRect>,
    /// When set, this is a secondary zoomed crop of `zoom_of` mark.
    pub zoom_of: Option<String>,
    /// Frame containing this image's card (candidates in the same frame may merge).
    pub frame: Option<String>,
    /// Natural pixel dimensions `[width, height]`.
    pub px: [f64; 2],
}

/// Budgeted image with target raster dimensions `w` × `h` (`budget.ts::Sized`).
#[derive(Clone, Debug)]
pub struct SizedImage {
    pub image: BudgetImage,
    pub w: u32,
    pub h: u32,
}

impl SizedImage {
    #[inline]
    pub fn pixels(&self) -> usize {
        (self.w as usize).saturating_mul(self.h as usize)
    }
}

/// Output of `fit_budget` (`budget.ts::Budgeted`), extended with structured `WbSkipped` records.
#[derive(Clone, Debug, Default)]
pub struct BudgetedImages {
    pub images: Vec<SizedImage>,
    pub omitted: usize,
    pub omitted_why: Option<String>,
    pub skipped: Vec<WbSkipped>,
}

/// Visual status band for the token & byte budget gauge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BudgetStatus {
    #[default]
    Ok,
    Warning,
    OverBudget,
}

/// Full token, byte, pixel, and skipped-item breakdown for a whiteboard send.
#[derive(Clone, Debug, Default)]
pub struct DetailedSendBudget {
    pub summary: SendBudget,
    pub text_tokens: usize,
    pub image_tokens: usize,
    pub estimated_bytes: usize,
    pub max_bytes: usize,
    pub total_pixels: usize,
    pub max_pixels: usize,
    pub image_count: usize,
    pub max_images: usize,
    pub status: BudgetStatus,
    pub skipped: Vec<WbSkipped>,
    pub omitted_why: Option<String>,
}

fn cap_long(w: f64, h: f64, long: u32) -> (u32, u32) {
    let denom = w.max(h).max(1.0);
    let s = (long as f64 / denom).min(1.0);
    (
        ((w * s).round() as u32).max(1),
        ((h * s).round() as u32).max(1),
    )
}

fn total_pixels(xs: &[SizedImage]) -> usize {
    xs.iter().map(SizedImage::pixels).sum()
}

fn fits(xs: &[SizedImage]) -> bool {
    xs.len() <= MAX_IMAGES && total_pixels(xs) <= MAX_PIXELS
}

fn sized(img: BudgetImage) -> SizedImage {
    let (w, h) = cap_long(img.px[0], img.px[1], LONG_SIDE);
    SizedImage { image: img, w, h }
}

/// Scale all images together by one factor to meet `MAX_PIXELS` (`budget.ts::scaleTogether`).
fn scale_together(xs: Vec<SizedImage>, floor: bool) -> Vec<SizedImage> {
    let total = total_pixels(&xs);
    if total <= MAX_PIXELS {
        return xs;
    }
    let s = (MAX_PIXELS as f64 / total as f64).sqrt();
    xs.into_iter()
        .map(|mut item| {
            let long = item.w.max(item.h) as f64;
            let target = if floor {
                long.min(MIN_LONG as f64).max(long * s)
            } else {
                long * s
            };
            let (w, h) = cap_long(item.w as f64, item.h as f64, (target.floor() as u32).max(1));
            item.w = w;
            item.h = h;
            item
        })
        .collect()
}

fn union_rect(a: Option<ScreenRect>, b: Option<ScreenRect>) -> Option<ScreenRect> {
    let (a, b) = (a?, b?);
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = (a.x + a.width).max(b.x + b.width);
    let bottom = (a.y + a.height).max(b.y + b.height);
    Some(ScreenRect {
        x,
        y,
        width: (right - x).max(0.0),
        height: (bottom - y).max(0.0),
    })
}

/// Merge images belonging to the same frame into one union canvas image (`budget.ts::mergeFrames`).
pub fn merge_frames(xs: &[BudgetImage]) -> Vec<BudgetImage> {
    let mut out: Vec<BudgetImage> = Vec::with_capacity(xs.len());
    let mut at: BTreeMap<String, usize> = BTreeMap::new();

    for img in xs {
        let Some(frame_id) = img.frame.as_ref() else {
            out.push(img.clone());
            continue;
        };
        let Some(&idx) = at.get(frame_id) else {
            at.insert(frame_id.clone(), out.len());
            out.push(img.clone());
            continue;
        };
        let prev = &out[idx];
        let world = box_union(prev.world, img.world);
        let ppw = prev.px[0] / prev.world[2].max(1.0);
        let mut marks = prev.marks.clone();
        for m in &img.marks {
            if !marks.contains(m) {
                marks.push(m.clone());
            }
        }
        out[idx] = BudgetImage {
            card: None,
            marks,
            world,
            rect: union_rect(prev.rect, img.rect),
            zoom_of: None,
            frame: Some(frame_id.clone()),
            px: [world[2] * ppw, world[3] * ppw],
        };
    }

    out
}

fn skipped_record(
    img: &BudgetImage,
    aliases: &BTreeMap<String, String>,
    why: &str,
) -> WbSkipped {
    let id = img
        .zoom_of
        .clone()
        .or_else(|| img.card.clone())
        .or_else(|| img.marks.first().cloned())
        .unwrap_or_else(|| "region".to_owned());
    let alias = aliases.get(&id).cloned();
    WbSkipped {
        alias,
        id,
        why: why.to_owned(),
    }
}

/// Pure 4-stage pixel & image budget solver (`budget.ts::fitBudget`).
pub fn fit_budget(input: &[BudgetImage]) -> BudgetedImages {
    fit_budget_with_aliases(input, &BTreeMap::new())
}

/// 4-stage pixel & image budget solver with board alias lookup for `WbSkipped`.
pub fn fit_budget_with_aliases(
    input: &[BudgetImage],
    aliases: &BTreeMap<String, String>,
) -> BudgetedImages {
    if input.is_empty() {
        return BudgetedImages::default();
    }

    // 0. Check direct fit at LONG_SIDE cap.
    let xs: Vec<SizedImage> = input.iter().cloned().map(sized).collect();
    if fits(&xs) {
        return BudgetedImages {
            images: xs,
            omitted: 0,
            omitted_why: None,
            skipped: Vec::new(),
        };
    }

    // 1. Scale everything down together while keeping long side >= MIN_LONG.
    let xs = scale_together(xs, true);
    if fits(&xs) {
        return BudgetedImages {
            images: xs,
            omitted: 0,
            omitted_why: None,
            skipped: Vec::new(),
        };
    }

    // 2. Drop secondary zoom crops (their marks still appear on their card's image).
    let mut skipped: Vec<WbSkipped> = Vec::new();
    let mut unzoomed: Vec<BudgetImage> = Vec::with_capacity(input.len());
    for img in input {
        if img.zoom_of.is_some() {
            skipped.push(skipped_record(img, aliases, "zoom crop omitted (pixel budget)"));
        } else {
            unzoomed.push(img.clone());
        }
    }
    let dropped_zooms = skipped.len();
    let xs = scale_together(unzoomed.iter().cloned().map(sized).collect(), true);
    if fits(&xs) {
        return BudgetedImages {
            images: xs,
            omitted: dropped_zooms,
            omitted_why: (dropped_zooms > 0).then(|| "pixel budget".to_owned()),
            skipped,
        };
    }

    // 3. Merge images sharing a frame into one union image.
    let merged = merge_frames(&unzoomed);
    let xs = scale_together(merged.into_iter().map(sized).collect(), true);
    if fits(&xs) {
        return BudgetedImages {
            images: xs,
            omitted: dropped_zooms,
            omitted_why: (dropped_zooms > 0).then(|| "pixel budget (merged frames)".to_owned()),
            skipped,
        };
    }

    // 4. Keep the first MAX_IMAGES, scaling without a floor; record dropped tail in `WbSkipped`.
    let mut kept = Vec::with_capacity(MAX_IMAGES);
    for (idx, item) in xs.into_iter().enumerate() {
        if idx < MAX_IMAGES {
            kept.push(item);
        } else {
            skipped.push(skipped_record(
                &item.image,
                aliases,
                "exceeded 6-image send limit",
            ));
        }
    }
    let omitted = skipped.len();
    let final_images = scale_together(kept, false);
    BudgetedImages {
        images: final_images,
        omitted,
        omitted_why: (omitted > 0).then(|| "image/pixel budget".to_owned()),
        skipped,
    }
}

/// Estimate vision tokens for one rasterized image (standard 512px tile / 750 px-per-token model).
#[inline]
pub fn estimate_image_tokens(w: u32, h: u32) -> usize {
    let px = (w as usize).saturating_mul(h as usize);
    (px / 750).max(85)
}

/// Conservative PNG byte estimate for one rasterized image.
#[inline]
pub fn estimate_image_bytes(w: u32, h: u32) -> usize {
    let px = (w as usize).saturating_mul(h as usize);
    ((px * 3) / 4).max(4_096)
}

/// Estimate tokens for a UTF-8 text string (~4 chars/token).
#[inline]
pub fn estimate_text_tokens(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        (text.chars().count() + 3) / 4
    }
}

/// Compute a full token, byte, pixel, and skipped-item budget estimate for a selection + marks send.
pub fn estimate_selection_budget(
    board: &Board,
    selected_cards: &BTreeSet<String>,
    selected_frames: &BTreeSet<String>,
    prompt: &str,
    budgeted: &BudgetedImages,
    max_tokens: usize,
    max_bytes: usize,
) -> DetailedSendBudget {
    let max_tokens = max_tokens.max(1);
    let max_bytes = max_bytes.max(1);

    let mut text_bytes = prompt.len() + 64;
    let mut text_chars = prompt.chars().count() + 48;

    for cid in selected_cards {
        if let Some(card) = board.cards.get(cid) {
            let title_len = card.title.len();
            let body_excerpt_len = card.body.len().min(600);
            text_bytes += title_len + body_excerpt_len + 32;
            text_chars += card.title.chars().count() + card.body.chars().take(600).count() + 24;
        }
    }
    for fid in selected_frames {
        if let Some(frame) = board.frames.get(fid) {
            text_bytes += frame.title.len() + 24;
            text_chars += frame.title.chars().count() + 18;
        }
    }

    let text_tokens = (text_chars + 3) / 4;
    let image_tokens: usize = budgeted
        .images
        .iter()
        .map(|img| estimate_image_tokens(img.w, img.h))
        .sum();
    let image_bytes: usize = budgeted
        .images
        .iter()
        .map(|img| estimate_image_bytes(img.w, img.h))
        .sum();

    let estimated_tokens = text_tokens.saturating_add(image_tokens);
    let estimated_bytes = text_bytes.saturating_add(image_bytes);
    let pixels = total_pixels(&budgeted.images);
    let skipped_count = budgeted.omitted.max(budgeted.skipped.len());

    let tok_ratio = (estimated_tokens as f64) / (max_tokens as f64);
    let byte_ratio = (estimated_bytes as f64) / (max_bytes as f64);
    let status = if estimated_tokens > max_tokens || estimated_bytes > max_bytes || skipped_count > 0
    {
        if estimated_tokens > max_tokens || estimated_bytes > max_bytes {
            BudgetStatus::OverBudget
        } else {
            BudgetStatus::Warning
        }
    } else if tok_ratio >= WARN_RATIO || byte_ratio >= WARN_RATIO {
        BudgetStatus::Warning
    } else {
        BudgetStatus::Ok
    };

    DetailedSendBudget {
        summary: SendBudget {
            estimated_tokens,
            max_tokens,
            skipped_count,
        },
        text_tokens,
        image_tokens,
        estimated_bytes,
        max_bytes,
        total_pixels: pixels,
        max_pixels: MAX_PIXELS,
        image_count: budgeted.images.len(),
        max_images: MAX_IMAGES,
        status,
        skipped: budgeted.skipped.clone(),
        omitted_why: budgeted.omitted_why.clone(),
    }
}

/// Format a byte count compactly (`12.4 KB`, `1.8 MB`).
pub fn format_bytes(bytes: usize) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", (bytes as f64) / 1_000_000.0)
    } else if bytes >= 1_000 {
        format!("{:.0} KB", (bytes as f64) / 1_000.0)
    } else {
        format!("{bytes} B")
    }
}

/// Format a token count compactly (`840 tok`, `4.2k tok`).
pub fn format_tokens(tokens: usize) -> String {
    if tokens >= 1_000 {
        format!("{:.1}k tok", (tokens as f64) / 1_000.0)
    } else {
        format!("{tokens} tok")
    }
}

/// Render the token & byte budget gauge with warning/over-budget banner and `WbSkipped` items list.
pub fn budget_gauge_view(budget: &DetailedSendBudget, cx: &Cx<State>, key: &str) -> El {
    let t: &'static Tok = theme::tok(cx);

    let (fg, bg, border, icon_el) = match budget.status {
        BudgetStatus::Ok => (
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
            icons::info(12.0, t.status_info_fg),
        ),
        BudgetStatus::Warning => (
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
            icons::alert_triangle(12.0, t.status_warning_fg),
        ),
        BudgetStatus::OverBudget => (
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
            icons::alert_triangle(12.0, t.status_danger_fg),
        ),
    };

    let bar_fill_color = match budget.status {
        BudgetStatus::Ok => t.status_info_fg,
        BudgetStatus::Warning => t.status_warning_fg,
        BudgetStatus::OverBudget => t.status_danger_fg,
    };

    let fill_frac = ((budget.summary.estimated_tokens as f64)
        / (budget.summary.max_tokens.max(1) as f64))
        .clamp(0.0, 1.0) as f32;

    let label = format!(
        "{} / {} · {} · {} img",
        format_tokens(budget.summary.estimated_tokens),
        format_tokens(budget.summary.max_tokens),
        format_bytes(budget.estimated_bytes),
        budget.image_count,
    );

    let status_tag = match budget.status {
        BudgetStatus::Ok => None,
        BudgetStatus::Warning if !budget.skipped.is_empty() => Some(format!(
            "{} skipped",
            budget.skipped.len()
        )),
        BudgetStatus::Warning => Some("Near budget".to_owned()),
        BudgetStatus::OverBudget => Some("Over budget".to_owned()),
    };

    let mut header = row()
        .items_center()
        .gap(6.0)
        .w_full()
        .child(icon_el)
        .child(
            text(label)
                .font(theme::text_xs_mono(theme::weight::MEDIUM))
                .color(fg)
                .nowrap(),
        )
        .child(spacer());

    if let Some(tag) = status_tag {
        header = header.child(
            text(tag)
                .font(theme::text_xs(theme::weight::SEMIBOLD))
                .color(fg)
                .nowrap(),
        );
    }

    // Progress bar track + fill.
    let bar = el()
        .w_full()
        .h(3.0)
        .radius(theme::radius::FULL)
        .fill(t.border_subtle)
        .child(
            el()
                .w_frac(fill_frac)
                .h_full()
                .radius(theme::radius::FULL)
                .fill(bar_fill_color),
        );

    let mut root = col()
        .key(key.to_owned())
        .w_full()
        .gap(5.0)
        .px(8.0)
        .py(6.0)
        .radius(theme::radius::SM)
        .fill(bg)
        .border(1.0, border)
        .child(header)
        .child(bar);

    // Render skipped items list (`WbSkipped`) when items were dropped by the budget solver.
    if !budget.skipped.is_empty() {
        let mut skipped_list = col().w_full().gap(3.0).pt(2.0);
        for (idx, item) in budget.skipped.iter().enumerate() {
            let name = item.alias.as_deref().unwrap_or(&item.id);
            skipped_list = skipped_list.child(
                row()
                    .key(format!("{key}-skip-{idx}"))
                    .items_center()
                    .gap(6.0)
                    .w_full()
                    .child(
                        text(name.to_owned())
                            .font(theme::text_xs_mono(theme::weight::SEMIBOLD))
                            .color(fg)
                            .nowrap(),
                    )
                    .child(
                        text(item.why.clone())
                            .font(theme::text_xs(theme::weight::NORMAL))
                            .color(t.fg_secondary)
                            .max_lines(1),
                    ),
            );
        }
        root = root.child(skipped_list);
    }

    root
}
