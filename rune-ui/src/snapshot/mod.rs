//! Offscreen diagram/fence snapshot renderer and HTML page preview runner (Gap #3).
//!
//! Ports:
//! - `crates/desktop/ui/src/lib/fence-snapshot.ts` (D4 queue, scale ladder, caps, timeout)
//! - `crates/desktop/ui/src/components/chat/FenceSnapshot.tsx` (isolated themed capture stage)
//! - `crates/desktop/ui/src/lib/page-preview.ts` (hidden HTML preview height/console/load probe)
//! - `crates/desktop/ui/src/lib/diagram-export.ts` (standalone SVG background + export helpers)
//!
//! All heavy rendering, SVG rasterization, PNG encoding, and file I/O happen off the UI thread.
//! `poll` returns `true` only when visible state changed and never arms timers while idle.

#![allow(dead_code)]

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use rune::{Color, Cx, El, Image, ImageCache, SvgRasterOptions, Tx, Waker};

use crate::app::State;
use crate::session::diagram_frame::color_hex;
use crate::theme::Tok;
use crate::wire::Event;

pub mod fence;
pub mod page_preview;
pub mod typst;

// ---------------------------------------------------------------------------
// D4 contract constants (mirrored from `fence-snapshot.ts` & `crates/artifact/src/snapshot.rs`)
// ---------------------------------------------------------------------------

/// Maximum concurrent fence snapshot renders (`fence-snapshot.ts`: `MAX_RUNNING = 2`).
pub const MAX_RUNNING: usize = 2;
/// Client-side render timeout in seconds (`fence-snapshot.ts`: `FAIL_MS = 15_000`, inside the
/// engine's 20 s timeout so failures surface cleanly rather than hanging).
pub const FAIL_SECS: f64 = 15.0;
/// Maximum encoded PNG payload size in bytes (`fence-snapshot.ts`: `4 * 1024 * 1024`).
pub const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
/// Maximum standalone SVG attachment size in bytes (`fence-snapshot.ts`: `2 * 1024 * 1024`).
pub const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
/// Maximum output PNG width or height in device pixels (`fence-snapshot.ts`: `MAX_SIDE = 8000`).
pub const MAX_SIDE: u32 = 8_000;
/// Maximum capture frame width in logical points (`fence-snapshot.ts`: `MAX_FRAME = 1600`).
pub const MAX_FRAME: u32 = 1_600;
/// Horizontal padding around rendered fence content (`FenceSnapshot.tsx`: `p-4` = 16 px).
pub const PAD_X: f32 = 16.0;

// ---------------------------------------------------------------------------
// Thread-local snapshot-mode flag (mirrors React `SnapshotContext` / `useSnapshot()`)
// ---------------------------------------------------------------------------

thread_local! {
    static SNAPSHOT_MODE: Cell<u32> = const { Cell::new(0) };
}

/// Returns `true` while building a view tree for an offscreen diagram/fence snapshot.
///
/// Components like [`crate::session::diagram_frame`] read this to omit interactive floating
/// toolbars and extra toolbar padding during snapshot capture (matching React `useSnapshot()`).
#[inline]
pub fn is_snapshot_mode() -> bool {
    SNAPSHOT_MODE.with(|c| c.get() > 0)
}

/// RAII guard that enables [`is_snapshot_mode`] on the current thread until dropped.
pub struct SnapshotModeGuard;

impl SnapshotModeGuard {
    pub fn enter() -> Self {
        SNAPSHOT_MODE.with(|c| c.set(c.get().saturating_add(1)));
        Self
    }
}

impl Drop for SnapshotModeGuard {
    fn drop(&mut self) {
        SNAPSHOT_MODE.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

// ---------------------------------------------------------------------------
// Global waker & async UI action bridge (clipboard image copy / save dialog)
// ---------------------------------------------------------------------------

fn waker_slot() -> &'static Mutex<Option<Waker>> {
    static SLOT: OnceLock<Mutex<Option<Waker>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub(crate) fn wake_ui() {
    let waker = waker_slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().cloned());
    if let Some(w) = waker {
        w();
    }
}

fn copy_image_cache() -> &'static ImageCache {
    static CACHE: OnceLock<ImageCache> = OnceLock::new();
    CACHE.get_or_init(|| ImageCache::new(Arc::new(wake_ui) as Waker))
}

enum PendingUiAction {
    CopyImage {
        image: Image,
        copied_key: String,
    },
    SaveBytes {
        default_name: String,
        filter_label: String,
        ext: String,
        bytes: Vec<u8>,
    },
}

fn ui_actions() -> &'static Mutex<VecDeque<PendingUiAction>> {
    static Q: OnceLock<Mutex<VecDeque<PendingUiAction>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Prepare an RGBA8 buffer as a decoded [`rune::Image`] on a background thread and deliver it to
/// the OS clipboard via [`Tx::copy_image_then`] on the next `poll`, without blocking the UI thread.
pub fn queue_copy_image_rgba(width: u32, height: u32, rgba: Vec<u8>, copied_key: String) {
    if width == 0 || height == 0 || rgba.len() != (width as usize) * (height as usize) * 4 {
        return;
    }
    thread::spawn(move || {
        let img = copy_image_cache().rgba(width, height, rgba);
        if img.wait().is_ok() {
            if let Ok(mut q) = ui_actions().lock() {
                q.push_back(PendingUiAction::CopyImage {
                    image: img,
                    copied_key,
                });
            }
            wake_ui();
        }
    });
}

/// Enqueue a Save File dialog for bytes prepared on a background thread.
pub fn queue_save_bytes(
    default_name: String,
    filter_label: String,
    ext: String,
    bytes: Vec<u8>,
) {
    if let Ok(mut q) = ui_actions().lock() {
        q.push_back(PendingUiAction::SaveBytes {
            default_name,
            filter_label,
            ext,
            bytes,
        });
    }
    wake_ui();
}

fn drain_ui_actions(tx: &mut Tx) -> bool {
    let actions: Vec<PendingUiAction> = {
        let Ok(mut q) = ui_actions().lock() else {
            return false;
        };
        if q.is_empty() {
            return false;
        }
        q.drain(..).collect()
    };
    for action in actions {
        match action {
            PendingUiAction::CopyImage { image, copied_key } => {
                tx.copy_image_then::<State>(&image, move |s, res, _tx| {
                    if res.is_ok() {
                        s.ui.open(&copied_key);
                        crate::session::schedule_copy_reset(s, copied_key);
                    }
                });
            }
            PendingUiAction::SaveBytes {
                default_name,
                filter_label,
                ext,
                bytes,
            } => {
                crate::session::diagram_frame::save_bytes_dialog(
                    tx,
                    &default_name,
                    &filter_label,
                    &ext,
                    bytes,
                );
            }
        }
    }
    // Opening dialogs / scheduling clipboard writes doesn't mutate view state synchronously.
    false
}

// ---------------------------------------------------------------------------
// Top-level app hooks
// ---------------------------------------------------------------------------

/// Register the Rune event-loop [`Waker`] so background snapshot workers wake `poll` cleanly.
///
/// Called once from `app::setup`.
pub fn setup(waker: Waker) {
    if let Ok(mut slot) = waker_slot().lock() {
        *slot = Some(waker);
    }
}

/// Dispatch incoming engine snapshot and page-preview events.
///
/// Safe to call from both `app::on_event` and `session::diagram_frame::on_event`: both sub-queues
/// deduplicate active requests by id.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    match ev {
        Event::ArtifactFenceSnapshotRequested(req) => fence::on_requested(s, req, tx),
        Event::ArtifactFenceSnapshotResolved(res) => fence::on_resolved(&res.id),
        Event::ArtifactPagePreviewRequested(req) => page_preview::on_requested(s, req, tx),
        Event::ArtifactPagePreviewResolved(res) => page_preview::on_resolved(&res.id),
        _ => {}
    }
}

/// Drive snapshot deadlines, page-preview settle/load timers, and async clipboard/save actions.
///
/// Called from `app::poll`. Returns `true` ONLY when visible state changed (e.g. a page-preview
/// offscreen host slot was added or removed). Arms zero timers when idle.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let ui_changed = drain_ui_actions(tx);
    let fence_changed = fence::poll(s, now, tx);
    let preview_changed = page_preview::poll(s, now, tx);
    ui_changed || fence_changed || preview_changed
}

/// Hidden offscreen host mounted inside `app::view` for active HTML page-preview web views.
///
/// Zero visual footprint and zero native views when no page-preview requests are active.
pub fn host_view(s: &State, cx: &mut Cx<State>) -> El {
    page_preview::host_view(s, cx)
}

// ---------------------------------------------------------------------------
// D4 sizing, PNG IHDR inspection, and standalone SVG helpers
// ---------------------------------------------------------------------------

/// Build the D4 scale ladder (`[first, 1.5, 1.0]` filtered to strictly descending steps).
pub fn scale_ladder(requested: u32) -> Vec<f32> {
    let first = (requested.clamp(1, 3)) as f32;
    let mut ladder = vec![first];
    for step in [1.5_f32, 1.0_f32] {
        if step < first - 0.01 {
            ladder.push(step);
        }
    }
    ladder
}

/// Attach standalone SVG only when non-empty and within `MAX_SVG_BYTES` (`fence-snapshot.ts::fitSvg`).
pub fn fit_svg(svg: Option<String>) -> Option<String> {
    let s = svg?;
    if s.is_empty() || s.len() > MAX_SVG_BYTES {
        None
    } else {
        Some(s)
    }
}

/// Parse `(width, height)` in pixels from a valid PNG header (signature + IHDR chunk).
pub fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png.len() < 24 || png[..8] != SIG || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    if w == 0 || h == 0 {
        None
    } else {
        Some((w, h))
    }
}

/// Composite straight-alpha RGBA8 pixels onto an opaque solid background color in place.
pub fn composite_rgba_over(rgba: &mut [u8], bg: Color) {
    let br = (bg.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let bg_g = (bg.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let bb = (bg.b.clamp(0.0, 1.0) * 255.0).round() as u32;

    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = br as u8;
            px[1] = bg_g as u8;
            px[2] = bb as u8;
            px[3] = 255;
        } else {
            let inv = 255 - a;
            px[0] = ((px[0] as u32 * a + br * inv + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * a + bg_g * inv + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * a + bb * inv + 127) / 255) as u8;
            px[3] = 255;
        }
    }
}

/// Extract intrinsic `(width, height)` in CSS pixels from an `<svg ...>` root tag (`viewBox`,
/// `width`, `height`), if parseable.
pub fn parse_svg_dimensions(svg: &str) -> Option<(f32, f32)> {
    let start = svg.find("<svg")?;
    let rest = &svg[start..];
    let end = rest.find('>')?;
    let tag = &rest[..end];

    let w_attr = extract_svg_attr(tag, "width").and_then(parse_css_len);
    let h_attr = extract_svg_attr(tag, "height").and_then(parse_css_len);
    if let (Some(w), Some(h)) = (w_attr, h_attr)
        && w > 0.0
        && h > 0.0
    {
        return Some((w, h));
    }
    if let Some(vb) = extract_svg_attr(tag, "viewBox") {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            return Some((nums[2], nums[3]));
        }
    }
    None
}

fn extract_svg_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let needle = name.as_bytes();
    let mut i = 0;
    while i + needle.len() + 1 < bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
            let mut j = i + needle.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if prev_ok && j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    if let Some(rel_end) = bytes[val_start..].iter().position(|&b| b == quote) {
                        return Some(&tag[val_start..val_start + rel_end]);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_css_len(raw: &str) -> Option<f32> {
    let s = raw.trim();
    if s.ends_with('%') {
        return None;
    }
    let (num, factor) = if let Some(v) = s.strip_suffix("pt") {
        (v, 96.0 / 72.0)
    } else if let Some(v) = s.strip_suffix("px") {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix("mm") {
        (v, 96.0 / 25.4)
    } else if let Some(v) = s.strip_suffix("cm") {
        (v, 96.0 / 2.54)
    } else if let Some(v) = s.strip_suffix("in") {
        (v, 96.0)
    } else {
        (s, 1.0)
    };
    num.trim().parse::<f32>().ok().map(|v| v * factor)
}

/// Produce a self-contained SVG string with `xmlns` and an opaque background `<rect>` matching
/// React `diagram-export.ts::standalone`.
pub fn standalone_svg(raw_svg: &str, bg: Color) -> String {
    let Some(svg_start) = raw_svg.find("<svg") else {
        return raw_svg.to_owned();
    };
    let rest = &raw_svg[svg_start..];
    let Some(tag_end_rel) = rest.find('>') else {
        return raw_svg.to_owned();
    };
    let tag_end = svg_start + tag_end_rel;
    let open_tag = &raw_svg[svg_start..tag_end];
    let bg_hex = color_hex(bg);

    let mut out = String::with_capacity(raw_svg.len() + 128);
    out.push_str(&raw_svg[..svg_start]);
    out.push_str(open_tag);
    if !open_tag.contains("xmlns=") {
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
    }
    out.push('>');

    // Insert opaque background rect covering the full viewBox (handles non-zero viewBox origins).
    let bg_rect = if let Some(vb) = extract_svg_attr(open_tag, "viewBox") {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            format!(
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{bg_hex}\"/>",
                nums[0], nums[1], nums[2], nums[3]
            )
        } else {
            format!("<rect width=\"100%\" height=\"100%\" fill=\"{bg_hex}\"/>")
        }
    } else {
        format!("<rect width=\"100%\" height=\"100%\" fill=\"{bg_hex}\"/>")
    };
    out.push_str(&bg_rect);
    out.push_str(&raw_svg[tag_end + 1..]);
    out
}

/// Shared decoded SFNT (`.ttf`/`.otf`) bytes from `theme::font::FONTS` for isolated SVG `<text>`
/// rasterization (no host system font scans, works identically across platforms).
fn decoded_svg_fonts() -> &'static [Arc<[u8]>] {
    static FONTS: OnceLock<Vec<Arc<[u8]>>> = OnceLock::new();
    FONTS.get_or_init(|| {
        crate::theme::font::FONTS
            .iter()
            .filter_map(|raw| {
                if rune::text::is_woff2(raw) {
                    rune::text::decode_woff2(raw).ok().map(Arc::<[u8]>::from)
                } else {
                    Some(Arc::<[u8]>::from(*raw))
                }
            })
            .collect()
    })
}

/// Build [`SvgRasterOptions`] preloaded with the app's bundled fonts so `<text>` elements in
/// Mermaid and Typst SVGs rasterize cleanly.
pub fn svg_raster_options(max_side: u32) -> SvgRasterOptions {
    let mut opts = SvgRasterOptions::new(max_side);
    for font in decoded_svg_fonts() {
        opts = opts.font_bytes(Arc::clone(font));
    }
    opts.fallback_family("Inter")
}

/// Rasterize an SVG document to PNG on the current (worker) thread using the D4 scale ladder and
/// opaque background compositing.
pub fn rasterize_svg_d4(
    svg: &str,
    requested_width: u32,
    requested_scale: u32,
    bg: Color,
) -> Result<(u32, u32, Vec<u8>), String> {
    let intrinsic = parse_svg_dimensions(svg);
    let base_max_side = match intrinsic {
        Some((iw, ih)) => {
            let max_w = (requested_width.clamp(320, MAX_FRAME)) as f32;
            let fit = if iw > max_w && iw > 0.0 {
                max_w / iw
            } else {
                1.0
            };
            (iw * fit).max(ih * fit).max(64.0)
        }
        None => (requested_width.clamp(320, MAX_FRAME)) as f32,
    };

    let mut last_err = String::from("PNG exceeded size limits at all scales");
    for scale in scale_ladder(requested_scale) {
        let target_side = ((base_max_side * scale).ceil() as u32).clamp(64, MAX_SIDE);
        let opts = svg_raster_options(target_side);
        match rune::svg_rgba_with_options(svg.as_bytes(), &opts) {
            Ok((w, h, mut rgba)) => {
                if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                    last_err = format!("rendered SVG dimensions {w}x{h} exceed limit");
                    continue;
                }
                composite_rgba_over(&mut rgba, bg);
                match rune::encode_png_rgba8(w, h, &rgba) {
                    Ok(png) if png.len() <= MAX_PNG_BYTES => return Ok((w, h, png)),
                    Ok(png) => {
                        last_err = format!(
                            "PNG size {} bytes exceeds {} byte cap",
                            png.len(),
                            MAX_PNG_BYTES
                        );
                    }
                    Err(err) => {
                        last_err = format!("PNG encode failed: {err}");
                    }
                }
            }
            Err(err) => {
                last_err = format!("SVG rasterization failed: {err}");
            }
        }
    }
    Err(last_err)
}

/// Inject an appearance-matched CSS theme override block into an HTML string so offscreen HTML
/// snapshots and page previews honor `ArtifactAppearance::{Dark, Light}` even when the live
/// desktop window is using the opposite theme.
pub fn inject_html_appearance_override(html: &str, dark: bool) -> String {
    let t: &Tok = if dark {
        crate::theme::dark()
    } else {
        crate::theme::light()
    };
    let scheme = if dark { "dark" } else { "light" };
    let bg = color_hex(t.bg_page);
    let fg = color_hex(t.fg_primary);
    let card = color_hex(t.bg_layer_1);
    let muted = color_hex(t.bg_layer_2);
    let muted_fg = color_hex(t.fg_secondary);
    let border = color_hex(t.border_default);
    let accent = color_hex(t.fg_accent);

    let style = format!(
        "<style data-theuth-snap-appearance>\
        :root{{color-scheme:{scheme};--background:{bg};--foreground:{fg};\
        --bg-page:{bg};--bg-layer-1:{card};--bg-layer-2:{muted};\
        --fg-primary:{fg};--fg-secondary:{muted_fg};--border:{border};\
        --card:{card};--card-foreground:{fg};--muted:{muted};--muted-foreground:{muted_fg};\
        --primary:{accent};--accent:{muted};--accent-foreground:{fg};}}\
        html,body{{background:{bg};color:{fg};}}\
        </style>"
    );

    let lower = html.to_ascii_lowercase();
    if let Some(pos) = lower.find("</head>") {
        let mut out = String::with_capacity(html.len() + style.len());
        out.push_str(&html[..pos]);
        out.push_str(&style);
        out.push_str(&html[pos..]);
        out
    } else if let Some(pos) = lower.find("<body") {
        let mut out = String::with_capacity(html.len() + style.len());
        out.push_str(&html[..pos]);
        out.push_str(&style);
        out.push_str(&html[pos..]);
        out
    } else {
        format!("{style}{html}")
    }
}
