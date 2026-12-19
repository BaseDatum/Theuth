//! Fullscreen image lightbox for document image blocks.
//!
//! Owned by lane `viewer-editor-chrome`.
//! Port of `crates/desktop/ui/src/components/editor/ImageLightbox.tsx` with multi-image
//! prev/next navigation across document images, `rune_kit::media_viewer` zoom/pan,
//! copy, download, caption pill, and keyboard shortcuts (`Escape`, `←`/`→`, `+`/`-`/`0`).

#![allow(dead_code, unused_imports, unused_variables)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

use rune::{
    Cursor, Cx, Drag, El, EscapeBand, FileDialogOptions, Key, KeyEvent, LineCap, Phase, Pixels,
    Shape, Side, SurfaceFit, Tx, WheelEvent, canvas_with, col, el, row, text,
};
use rune_kit::media_viewer::{
    MediaRect, ViewerCamera, media_to_screen, pan_camera_by, zoom_camera_at,
};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    OVERLAY_MODALS, TooltipOptions, apply_shadow_lg, overlay_fade_transition, scrim_color,
    tooltip_with,
};

use super::blocks::{DocBlock, DocBlockKind};
use super::guest_attachments;

// ---------------------------------------------------------------------------
// Frozen seam type: `ImageLightboxState`
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ImageLightboxState {
    pub open: bool,
    pub images: Vec<(String, String)>,
    pub index: usize,
}

// ---------------------------------------------------------------------------
// Constants & thread-local transient viewer state
// ---------------------------------------------------------------------------

const MIN_ZOOM: f32 = 0.5;
const MAX_ZOOM: f32 = 5.0;
const ZOOM_STEP: f32 = 0.25;
const FEEDBACK_MS: u64 = 1800;

#[derive(Clone)]
enum LocalDecodeState {
    Loading,
    Ready {
        pixels: Option<Pixels>,
        bytes: Vec<u8>,
    },
    Error(String),
}

struct LightboxLocal {
    camera: ViewerCamera,
    /// Document context for resolving relative `attachments/...` URLs via `guest_attachments`.
    doc_id: Option<String>,
    /// Stage rect from last render so keyboard zoom (`+`/`-`) anchors cleanly to center.
    stage_rect: MediaRect,
    /// Suppresses backdrop-click dismiss right after a pan drag ends.
    just_dragged: bool,
    /// Feedback deadlines (epoch ms) for Copy and Download checkmarks.
    copied_until_ms: u64,
    downloaded_until_ms: u64,
    /// Local / `data:` URI decoded image cache (attachment URLs use `guest_attachments`).
    decoded_by_url: BTreeMap<String, LocalDecodeState>,
}

impl Default for LightboxLocal {
    fn default() -> Self {
        Self {
            camera: ViewerCamera::default(),
            doc_id: None,
            stage_rect: MediaRect::new(0.0, 0.0, 960.0, 620.0),
            just_dragged: false,
            copied_until_ms: 0,
            downloaded_until_ms: 0,
            decoded_by_url: BTreeMap::new(),
        }
    }
}

thread_local! {
    static LIGHTBOX_LOCAL: RefCell<LightboxLocal> = RefCell::new(LightboxLocal::default());
}

fn with_local_mut<R>(f: impl FnOnce(&mut LightboxLocal) -> R) -> R {
    LIGHTBOX_LOCAL.with(|cell| f(&mut cell.borrow_mut()))
}

fn reset_camera() {
    with_local_mut(|loc| {
        loc.camera = ViewerCamera::default();
        loc.just_dragged = false;
    });
}

/// Applies zoom to `camera` while preserving `0.5..=5.0` parity with `ImageLightbox.tsx`
/// (`rune_kit::media_viewer::zoom_camera_at` handles anchored zoom for `>= 1.0`, while
/// `< 1.0` scales down cleanly about center with zero pan).
fn apply_zoom(
    camera: ViewerCamera,
    next_zoom: f32,
    anchor: [f32; 2],
    stage: MediaRect,
) -> ViewerCamera {
    let clamped = next_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    if clamped < 1.0 {
        ViewerCamera {
            zoom: clamped,
            pan: [0.0, 0.0],
        }
    } else if camera.zoom < 1.0 {
        zoom_camera_at(
            ViewerCamera::default(),
            clamped,
            anchor,
            stage,
            1.0,
            MAX_ZOOM,
        )
    } else {
        zoom_camera_at(camera, clamped, anchor, stage, 1.0, MAX_ZOOM)
    }
}

fn is_default_camera(cam: ViewerCamera) -> bool {
    (cam.zoom - 1.0).abs() < 0.01 && cam.pan[0].abs() < 1e-3 && cam.pan[1].abs() < 1e-3
}

// ---------------------------------------------------------------------------
// Public controller API (called by `image_block.rs`, `guest_attachments.rs`, `find_bar.rs`)
// ---------------------------------------------------------------------------

fn collect_doc_images(blocks: &[DocBlock], out: &mut Vec<(String, String)>) {
    for block in blocks {
        if let DocBlockKind::Image { url, caption } = &block.kind {
            if !url.is_empty() {
                out.push((url.clone(), caption.clone()));
            }
        }
        if !block.children.is_empty() {
            collect_doc_images(&block.children, out);
        }
    }
}

/// Opens the lightbox with an explicit list of `(url, caption)` images starting at `index`.
pub fn open(
    s: &mut State,
    images: Vec<(String, String)>,
    index: usize,
    doc_id: Option<&str>,
    tx: &mut Tx,
) {
    if images.is_empty() {
        return;
    }
    let idx = index.min(images.len() - 1);
    s.viewers.editor.lightbox.images = images;
    s.viewers.editor.lightbox.index = idx;
    s.viewers.editor.lightbox.open = true;
    with_local_mut(|loc| {
        loc.camera = ViewerCamera::default();
        loc.doc_id = doc_id.map(str::to_owned);
        loc.just_dragged = false;
        loc.copied_until_ms = 0;
        loc.downloaded_until_ms = 0;
    });
    if let Some((url, _)) = s.viewers.editor.lightbox.images.get(idx).cloned() {
        ensure_image_loaded(s, doc_id, &url);
    }
    tx.focus("editor-lightbox/modal", false);
    tx.instant();
}

/// Opens the lightbox on a single image `(url, caption)`.
pub fn open_single(
    s: &mut State,
    url: impl Into<String>,
    caption: impl Into<String>,
    doc_id: Option<&str>,
    tx: &mut Tx,
) {
    open(s, vec![(url.into(), caption.into())], 0, doc_id, tx);
}

/// Collects all image blocks in `doc_id` and opens the lightbox centered on `clicked_url`.
pub fn open_for_doc(s: &mut State, doc_id: &str, clicked_url: &str, tx: &mut Tx) {
    let mut images = Vec::new();
    if let Some(doc) = s.viewers.editor.docs.get(doc_id) {
        collect_doc_images(&doc.blocks, &mut images);
    }
    let idx = images
        .iter()
        .position(|(u, _)| u == clicked_url)
        .unwrap_or_else(|| {
            if !clicked_url.is_empty() {
                images.push((clicked_url.to_owned(), String::new()));
                images.len() - 1
            } else {
                0
            }
        });
    open(s, images, idx, Some(doc_id), tx);
}

/// Closes the fullscreen lightbox and resets camera state.
pub fn close(s: &mut State, tx: &mut Tx) {
    if !s.viewers.editor.lightbox.open {
        return;
    }
    s.viewers.editor.lightbox.open = false;
    reset_camera();
    tx.instant();
}

/// Steps to the previous document image (wrapping around) and resets zoom/pan.
pub fn step_prev(s: &mut State, tx: &mut Tx) {
    let count = s.viewers.editor.lightbox.images.len();
    if count <= 1 {
        return;
    }
    let cur = s.viewers.editor.lightbox.index.min(count - 1);
    let next = if cur == 0 { count - 1 } else { cur - 1 };
    s.viewers.editor.lightbox.index = next;
    reset_camera();
    let doc_id = LIGHTBOX_LOCAL.with(|c| c.borrow().doc_id.clone());
    if let Some((url, _)) = s.viewers.editor.lightbox.images.get(next).cloned() {
        ensure_image_loaded(s, doc_id.as_deref(), &url);
    }
    tx.instant();
}

/// Steps to the next document image (wrapping around) and resets zoom/pan.
pub fn step_next(s: &mut State, tx: &mut Tx) {
    let count = s.viewers.editor.lightbox.images.len();
    if count <= 1 {
        return;
    }
    let cur = s.viewers.editor.lightbox.index.min(count - 1);
    let next = (cur + 1) % count;
    s.viewers.editor.lightbox.index = next;
    reset_camera();
    let doc_id = LIGHTBOX_LOCAL.with(|c| c.borrow().doc_id.clone());
    if let Some((url, _)) = s.viewers.editor.lightbox.images.get(next).cloned() {
        ensure_image_loaded(s, doc_id.as_deref(), &url);
    }
    tx.instant();
}

/// Handles lightbox keyboard shortcuts when the lightbox is open:
/// `Escape` closes, `Left`/`Right` navigate images, `+`/`=` zooms in, `-`/`_` zooms out, `0` resets.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.viewers.editor.lightbox.open {
        return false;
    }
    match &k.key {
        Key::Escape => {
            close(s, tx);
            true
        }
        Key::Left => {
            step_prev(s, tx);
            true
        }
        Key::Right => {
            step_next(s, tx);
            true
        }
        Key::Text(ch) if ch == "+" || ch == "=" => {
            with_local_mut(|loc| {
                let next = (loc.camera.zoom + ZOOM_STEP).min(MAX_ZOOM);
                loc.camera = apply_zoom(loc.camera, next, loc.stage_rect.center(), loc.stage_rect);
            });
            tx.instant();
            true
        }
        Key::Text(ch) if ch == "-" || ch == "_" => {
            with_local_mut(|loc| {
                let next = (loc.camera.zoom - ZOOM_STEP).max(MIN_ZOOM);
                loc.camera = apply_zoom(loc.camera, next, loc.stage_rect.center(), loc.stage_rect);
            });
            tx.instant();
            true
        }
        Key::Text(ch) if ch == "0" => {
            reset_camera();
            tx.instant();
            true
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Image resolution (guest_attachments LRU -> data URI -> local file -> procedural preview)
// ---------------------------------------------------------------------------

fn infer_doc_id(s: &State) -> Option<String> {
    if let Some(id) = LIGHTBOX_LOCAL.with(|c| c.borrow().doc_id.clone()) {
        return Some(id);
    }
    // Fallback: match the active lightbox URL against any open document's image blocks.
    let lb = &s.viewers.editor.lightbox;
    let active_url = lb
        .images
        .get(lb.index.min(lb.images.len().saturating_sub(1)))
        .map(|(u, _)| u.as_str())?;
    for (doc_id, doc) in &s.viewers.editor.docs {
        let mut imgs = Vec::new();
        collect_doc_images(&doc.blocks, &mut imgs);
        if imgs.iter().any(|(u, _)| u == active_url) {
            return Some(doc_id.clone());
        }
    }
    s.viewers.editor.docs.keys().next().cloned()
}

fn ensure_image_loaded(s: &State, doc_id: Option<&str>, url: &str) {
    if url.is_empty() || rune::is_headless() {
        return;
    }
    if guest_attachments::is_attachment_path(url) {
        if let Some(did) = doc_id {
            guest_attachments::fetch_attachment(s, did, url);
        }
        return;
    }

    // Check if already loading or decoded in local map.
    let is_remote_http = url.starts_with("http://") || url.starts_with("https://");
    let should_decode = with_local_mut(|loc| {
        if loc.decoded_by_url.contains_key(url) {
            false
        } else if url.starts_with("data:")
            || url.starts_with("file://")
            || url.starts_with('/')
            || is_remote_http
        {
            loc.decoded_by_url
                .insert(url.to_owned(), LocalDecodeState::Loading);
            true
        } else {
            false
        }
    });
    if !should_decode {
        return;
    }

    let url_bg = url.to_owned();
    let url_done = url.to_owned();
    crate::bg::spawn_then(
        "theuth-lightbox-decode",
        move || -> Result<(Vec<u8>, Option<Pixels>), String> {
            if url_bg.starts_with("data:") {
                let (mime, bytes) = guest_attachments::decode_data_uri(&url_bg)
                    .ok_or_else(|| "Invalid data URI image".to_owned())?;
                let pixels = guest_attachments::decode_image_bytes(&bytes, &mime);
                Ok((bytes, pixels))
            } else if url_bg.starts_with("http://") || url_bg.starts_with("https://") {
                let out = std::process::Command::new("curl")
                    .args([
                        "-fsSL",
                        "--max-time",
                        "10",
                        "--max-filesize",
                        "20971520",
                        "--",
                        &url_bg,
                    ])
                    .output()
                    .map_err(|e| format!("Could not fetch remote image: {e}"))?;
                if !out.status.success() {
                    return Err(format!("Remote image fetch failed ({})", out.status));
                }
                let mime = guest_attachments::mime_for_path(&url_bg);
                let pixels = guest_attachments::decode_image_bytes(&out.stdout, mime);
                Ok((out.stdout, pixels))
            } else {
                let path = url_bg.strip_prefix("file://").unwrap_or(&url_bg);
                let bytes = std::fs::read(path)
                    .map_err(|e| format!("Could not read image file: {e}"))?;
                let mime = guest_attachments::mime_for_path(path);
                let pixels = guest_attachments::decode_image_bytes(&bytes, mime);
                Ok((bytes, pixels))
            }
        },
        move |_st, res, tx| {
            with_local_mut(|loc| match res {
                Ok((bytes, pixels)) => {
                    loc.decoded_by_url
                        .insert(url_done, LocalDecodeState::Ready { pixels, bytes });
                }
                Err(err) => {
                    loc.decoded_by_url
                        .insert(url_done, LocalDecodeState::Error(err));
                }
            });
            tx.instant();
        },
    );
}

enum ResolvedVisual {
    Pixels(Pixels),
    Loading,
    Error(String),
    Procedural,
}

fn resolve_visual(doc_id: Option<&str>, url: &str) -> ResolvedVisual {
    if guest_attachments::is_attachment_path(url) {
        if let Some(did) = doc_id {
            if let Some(px) = guest_attachments::resolve_cached_pixels(did, url) {
                return ResolvedVisual::Pixels(px);
            }
            if guest_attachments::is_loading(did, url) {
                return ResolvedVisual::Loading;
            }
            if let Some(err) = guest_attachments::last_error(did, url) {
                return ResolvedVisual::Error(err);
            }
        }
        return ResolvedVisual::Procedural;
    }

    LIGHTBOX_LOCAL.with(|c| {
        match c.borrow().decoded_by_url.get(url) {
            Some(LocalDecodeState::Ready {
                pixels: Some(px), ..
            }) => ResolvedVisual::Pixels(px.clone()),
            Some(LocalDecodeState::Loading) => ResolvedVisual::Loading,
            Some(LocalDecodeState::Error(err)) => ResolvedVisual::Error(err.clone()),
            _ => ResolvedVisual::Procedural,
        }
    })
}

fn resolve_raw_bytes(doc_id: Option<&str>, url: &str) -> Option<Vec<u8>> {
    if guest_attachments::is_attachment_path(url) {
        if let Some(did) = doc_id {
            return guest_attachments::resolve_cached_bytes(did, url);
        }
    }
    LIGHTBOX_LOCAL.with(|c| match c.borrow().decoded_by_url.get(url) {
        Some(LocalDecodeState::Ready { bytes, .. }) => Some(bytes.clone()),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Procedural fallback artwork (when bytes aren't available, e.g. headless scenes)
// ---------------------------------------------------------------------------

fn fnv1a_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn poly_circle(center: [f32; 2], r: f32, segments: usize) -> Vec<[f32; 2]> {
    let n = segments.max(8);
    (0..n)
        .map(|i| {
            let a = (i as f32) * std::f32::consts::TAU / (n as f32);
            [center[0] + a.cos() * r, center[1] + a.sin() * r]
        })
        .collect()
}

fn render_procedural_stage(
    t: &'static Tok,
    key: String,
    url: &str,
    caption: &str,
    camera: ViewerCamera,
) -> El {
    let seed = fnv1a_hash(url) ^ fnv1a_hash(caption);
    let c_bg = t.bg_layer_1;
    let c_card = t.bg_layer_2;
    let c_accent = t.fg_accent;
    let c_border = t.border_strong;
    let c_subtle = t.border_subtle;
    let palette = [t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5];
    let primary = palette[(seed as usize) % palette.len()];
    let secondary = palette[((seed >> 8) as usize) % palette.len()];

    canvas_with(move |size: [f32; 2], _scale: f32| {
        let [w, h] = size;
        if w <= 1.0 || h <= 1.0 {
            return Shape::new();
        }
        let stage = MediaRect::new(0.0, 0.0, w, h);
        let pt = |nx: f32, ny: f32| {
            if camera.zoom < 1.0 {
                let sx = (nx - 0.5) * camera.zoom + 0.5;
                let sy = (ny - 0.5) * camera.zoom + 0.5;
                [stage.x + sx * stage.width, stage.y + sy * stage.height]
            } else {
                media_to_screen([nx, ny], stage, camera)
            }
        };
        let rect_pts = |x: f32, y: f32, rw: f32, rh: f32| {
            vec![
                pt(x, y),
                pt(x + rw, y),
                pt(x + rw, y + rh),
                pt(x, y + rh),
            ]
        };

        let mut sh = Shape::new().rect([0.0, 0.0, w, h], c_bg);

        // Centered framed artwork canvas.
        let frame = rect_pts(0.12, 0.12, 0.76, 0.76);
        let tl = frame[0];
        let br = frame[2];
        let fw = (br[0] - tl[0]).max(2.0);
        let fh = (br[1] - tl[1]).max(2.0);
        sh = sh
            .fill(frame.clone(), c_card)
            .stroke_with(frame, true, 1.0, LineCap::Round, c_border);

        // Subtle grid lines.
        for i in 1..6 {
            let f = 0.12 + (i as f32) * (0.76 / 6.0);
            sh = sh.line(
                pt(f, 0.12),
                pt(f, 0.88),
                1.0,
                LineCap::Butt,
                c_subtle.alpha(0.45),
            );
            sh = sh.line(
                pt(0.12, f),
                pt(0.88, f),
                1.0,
                LineCap::Butt,
                c_subtle.alpha(0.45),
            );
        }

        // Stylized landscape / diagram silhouette.
        let sun = pt(0.72, 0.30);
        let sun_r = (fw.min(fh) * 0.09).max(6.0);
        sh = sh.fill(poly_circle(sun, sun_r, 24), secondary.alpha(0.35));
        sh = sh.fill(poly_circle(sun, sun_r * 0.55, 20), primary.alpha(0.65));

        let hill_a = vec![pt(0.14, 0.84), pt(0.36, 0.44), pt(0.58, 0.84)];
        sh = sh
            .fill(hill_a.clone(), primary.alpha(0.16))
            .stroke_with(hill_a, false, 2.0, LineCap::Round, primary.alpha(0.75));

        let hill_b = vec![pt(0.42, 0.84), pt(0.64, 0.52), pt(0.86, 0.84)];
        sh = sh
            .fill(hill_b.clone(), c_accent.alpha(0.18))
            .stroke_with(hill_b, false, 2.0, LineCap::Round, c_accent.alpha(0.85));

        sh
    })
    .key(key)
    .w_full()
    .h_full()
}

// ---------------------------------------------------------------------------
// Compact chrome button helper for the floating top pill
// ---------------------------------------------------------------------------

fn pill_icon_btn(
    t: &'static Tok,
    key: String,
    tip: &str,
    icon: El,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut btn = el()
        .key(key)
        .role("button")
        .label(tip.to_owned())
        .size(28.0, 28.0)
        .center()
        .radius(radius::MD)
        .disabled(disabled)
        .opacity(if disabled { 0.4 } else { 1.0 });

    if !disabled {
        btn = btn
            .hover(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(on_press);
    }

    tooltip_with(
        btn.child(icon),
        tip,
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    )
}

// ---------------------------------------------------------------------------
// Frozen seam: `image_lightbox::view`
// ---------------------------------------------------------------------------

/// Renders the fullscreen document image lightbox modal when `s.viewers.editor.lightbox.open` is true.
///
/// Portals into [`OVERLAY_MODALS`] with scrim + backdrop blur, top controls bar (zoom out,
/// zoom `%` reset, zoom in, fit reset, copy, download, close), interactive zoom/pan stage
/// (`rune_kit::media_viewer`), prev/next navigation across document images, and bottom caption pill.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let lb = &s.viewers.editor.lightbox;
    if !lb.open || lb.images.is_empty() {
        return None;
    }

    let t = tok(cx);
    let count = lb.images.len();
    let idx = lb.index.min(count - 1);
    let (url, caption) = lb.images[idx].clone();
    let filename = guest_attachments::basename_for_url(&url);
    let doc_id = infer_doc_id(s);

    // Trigger background load if needed.
    ensure_image_loaded(s, doc_id.as_deref(), &url);

    let (raw_w, raw_h) = cx.window_size();
    let (win_w, win_h) = (raw_w.max(640.0), raw_h.max(480.0));
    let stage_w = (win_w - 152.0).clamp(320.0, 1280.0);
    let stage_h = (win_h - 172.0).clamp(240.0, 860.0);
    let stage_rect = MediaRect::new(0.0, 0.0, stage_w, stage_h);

    let (camera, copied, downloaded) = with_local_mut(|loc| {
        loc.stage_rect = stage_rect;
        if loc.doc_id.is_none() {
            loc.doc_id = doc_id.clone();
        }
        let now = now_ms();
        (
            loc.camera,
            now < loc.copied_until_ms,
            now < loc.downloaded_until_ms,
        )
    });

    let zoom_pct = (camera.zoom * 100.0).round() as i32;
    let is_default = is_default_camera(camera);

    // ---- Top bar: filename + counter pill on left, controls pill on right ----
    let mut left_pill = row()
        .key("editor-lightbox/meta-pill")
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .radius(radius::LG)
        .fill(t.bg_elevated.alpha(0.88))
        .border(1.0, t.border_default)
        .backdrop_blur(8.0)
        .child(icons::image(14.0, t.fg_secondary))
        .child(
            text(filename.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .max_w(280.0)
                .truncate(),
        );

    if count > 1 {
        left_pill = left_pill.child(
            el()
                .px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(
                    text(format!("{} / {}", idx + 1, count))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

    let zoom_out_btn = pill_icon_btn(
        t,
        "editor-lightbox/zoom-out".to_owned(),
        "Zoom out (-)",
        icons::zoom_out(15.0, t.fg_primary),
        camera.zoom <= MIN_ZOOM + 1e-3,
        move |_s, tx| {
            with_local_mut(|loc| {
                let next = (loc.camera.zoom - ZOOM_STEP).max(MIN_ZOOM);
                loc.camera = apply_zoom(loc.camera, next, stage_rect.center(), stage_rect);
            });
            tx.instant();
        },
    );

    let zoom_pct_btn = tooltip_with(
        el()
            .key("editor-lightbox/zoom-pct")
            .role("button")
            .label("Reset zoom to 100%")
            .h(28.0)
            .min_w(46.0)
            .px(6.0)
            .center()
            .radius(radius::MD)
            .hover(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(|_s: &mut State, tx: &mut Tx| {
                reset_camera();
                tx.instant();
            })
            .child(
                text(format!("{zoom_pct}%"))
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_primary),
            ),
        "Reset zoom (0)",
        TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
    );

    let zoom_in_btn = pill_icon_btn(
        t,
        "editor-lightbox/zoom-in".to_owned(),
        "Zoom in (+)",
        icons::zoom_in(15.0, t.fg_primary),
        camera.zoom >= MAX_ZOOM - 1e-3,
        move |_s, tx| {
            with_local_mut(|loc| {
                let next = (loc.camera.zoom + ZOOM_STEP).min(MAX_ZOOM);
                loc.camera = apply_zoom(loc.camera, next, stage_rect.center(), stage_rect);
            });
            tx.instant();
        },
    );

    let url_copy = url.clone();
    let caption_copy = caption.clone();
    let copy_btn = pill_icon_btn(
        t,
        "editor-lightbox/copy".to_owned(),
        if copied { "Copied" } else { "Copy image" },
        if copied {
            icons::check(15.0, t.status_success_fg)
        } else {
            icons::copy(15.0, t.fg_primary)
        },
        false,
        move |_s, tx| {
            let payload = if !url_copy.is_empty() {
                url_copy.clone()
            } else {
                caption_copy.clone()
            };
            tx.copy(payload);
            with_local_mut(|loc| {
                loc.copied_until_ms = now_ms().saturating_add(FEEDBACK_MS);
            });
            tx.instant();
        },
    );

    let url_dl = url.clone();
    let name_dl = filename.clone();
    let doc_dl = doc_id.clone();
    let download_btn = pill_icon_btn(
        t,
        "editor-lightbox/download".to_owned(),
        if downloaded {
            "Saved"
        } else {
            "Download image"
        },
        if downloaded {
            icons::check(15.0, t.status_success_fg)
        } else {
            icons::download(15.0, t.fg_primary)
        },
        false,
        move |s, tx| {
            if let Some(ref did) = doc_dl {
                if guest_attachments::is_attachment_path(&url_dl) {
                    guest_attachments::save_attachment(s, did, &url_dl, &name_dl, tx);
                    with_local_mut(|loc| {
                        loc.downloaded_until_ms = now_ms().saturating_add(FEEDBACK_MS);
                    });
                    return;
                }
            }
            let mut opts = FileDialogOptions::new();
            opts.title = "Download image".to_owned();
            opts.file_name = Some(name_dl.clone());
            let src_url = url_dl.clone();
            let doc_cb = doc_dl.clone();
            tx.save_file::<State>(opts, move |_st_app, res, tx2| {
                tx2.live_only();
                if let Ok(Some(dest)) = res {
                    let cached_bytes = resolve_raw_bytes(doc_cb.as_deref(), &src_url);
                    let src_path = src_url
                        .strip_prefix("file://")
                        .unwrap_or(&src_url)
                        .to_owned();
                    crate::bg::spawn_then(
                        "theuth-lightbox-save",
                        move || {
                            let bytes = cached_bytes
                                .or_else(|| {
                                    if src_path.starts_with("data:") {
                                        guest_attachments::decode_data_uri(&src_path)
                                            .map(|(_, b)| b)
                                    } else {
                                        std::fs::read(&src_path).ok()
                                    }
                                })
                                .ok_or_else(|| "Image bytes are not loaded yet".to_owned())?;
                            std::fs::write(&dest, bytes)
                                .map_err(|e| format!("Save image failed: {e}"))
                        },
                        move |st_app, write_res, tx3| {
                            match write_res {
                                Ok(()) => {
                                    with_local_mut(|loc| {
                                        loc.downloaded_until_ms =
                                            now_ms().saturating_add(FEEDBACK_MS);
                                    });
                                }
                                Err(msg) => {
                                    st_app.new_chat.status_notice = Some(msg);
                                }
                            }
                            tx3.instant();
                        },
                    );
                }
            });
        },
    );

    let close_btn = pill_icon_btn(
        t,
        "editor-lightbox/close".to_owned(),
        "Close (Esc)",
        icons::x(15.0, t.fg_primary),
        false,
        close,
    );

    let divider = || {
        el().w(1.0)
            .h(16.0)
            .mx(2.0)
            .fill(t.border_default)
    };

    let mut controls_pill = row()
        .key("editor-lightbox/controls-pill")
        .items_center()
        .gap(2.0)
        .px(6.0)
        .py(4.0)
        .radius(radius::LG)
        .fill(t.bg_elevated.alpha(0.88))
        .border(1.0, t.border_default)
        .backdrop_blur(8.0)
        .child(zoom_out_btn)
        .child(zoom_pct_btn)
        .child(zoom_in_btn);

    if !is_default {
        controls_pill = controls_pill.child(pill_icon_btn(
            t,
            "editor-lightbox/reset".to_owned(),
            "Fit to viewport (0)",
            icons::rotate_ccw(14.0, t.fg_primary),
            false,
            |_s, tx| {
                reset_camera();
                tx.instant();
            },
        ));
    }

    controls_pill = controls_pill
        .child(divider())
        .child(copy_btn)
        .child(download_btn)
        .child(divider())
        .child(close_btn);

    let controls_pill = apply_shadow_lg(controls_pill);

    let top_bar = row()
        .key("editor-lightbox/top-bar")
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .px(20.0)
        .pt(38.0) // macOS overlay titlebar safe inset
        .pb(10.0)
        .child(apply_shadow_lg(left_pill))
        .child(controls_pill);

    // ---- Stage content (decoded Pixels, loading skeleton, error card, or procedural) ----
    let visual = resolve_visual(doc_id.as_deref(), &url);
    let stage_content = match visual {
        ResolvedVisual::Pixels(px) => {
            let tx_px = -camera.pan[0] * stage_w * camera.zoom;
            let ty_px = -camera.pan[1] * stage_h * camera.zoom;
            el()
                .key(format!("editor-lightbox/pixels-{idx}"))
                .w_full()
                .h_full()
                .pixels_fit(&px, SurfaceFit::Fit)
                .scale(camera.zoom)
                .offset(tx_px, ty_px)
        }
        ResolvedVisual::Loading => col()
            .key(format!("editor-lightbox/loading-{idx}"))
            .w_full()
            .h_full()
            .center()
            .gap(8.0)
            .child(icons::image(28.0, t.fg_tertiary))
            .child(
                text("Loading image…")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            ),
        ResolvedVisual::Error(err) => {
            let retry_url = url.clone();
            let retry_doc = doc_id.clone();
            col()
                .key(format!("editor-lightbox/error-{idx}"))
                .w_full()
                .h_full()
                .center()
                .gap(10.0)
                .child(icons::image(28.0, t.status_danger_fg))
                .child(
                    text("Could not load image")
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text(err)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .max_w(380.0),
                )
                .child(
                    el()
                        .key("editor-lightbox/retry")
                        .role("button")
                        .label("Retry loading image")
                        .px(12.0)
                        .py(6.0)
                        .radius(radius::MD)
                        .fill(t.bg_layer_2)
                        .border(1.0, t.border_default)
                        .hover(t.bg_layer_3)
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            with_local_mut(|loc| {
                                loc.decoded_by_url.remove(&retry_url);
                            });
                            ensure_image_loaded(s, retry_doc.as_deref(), &retry_url);
                            tx.instant();
                        })
                        .child(
                            text("Retry")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary),
                        ),
                )
        }
        ResolvedVisual::Procedural => render_procedural_stage(
            t,
            format!("editor-lightbox/procedural-{idx}"),
            &url,
            &caption,
            camera,
        ),
    };

    let center_stage = el()
        .key("editor-lightbox/stage")
        .size(stage_w, stage_h)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_soft(0.0)
        .cursor(if camera.zoom > 1.01 {
            Cursor::Grab
        } else {
            Cursor::Default
        })
        .on_wheel(move |_s: &mut State, ev: WheelEvent, tx: &mut Tx| {
            let factor = if ev.dy < 0.0 { 1.15 } else { 1.0 / 1.15 };
            let changed = with_local_mut(|loc| {
                let prev = loc.camera.zoom;
                let next = (prev * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                if (next - prev).abs() < 1e-4 {
                    return false;
                }
                loc.camera = apply_zoom(loc.camera, next, [ev.x, ev.y], stage_rect);
                (loc.camera.zoom - prev).abs() >= 1e-4
            });
            if changed {
                tx.instant();
            } else {
                tx.live_only();
            }
            true
        })
        .on_double_press(move |_s: &mut State, tx: &mut Tx| {
            with_local_mut(|loc| {
                if loc.camera.zoom > 1.05 {
                    loc.camera = ViewerCamera::default();
                } else {
                    loc.camera = apply_zoom(loc.camera, 2.0, stage_rect.center(), stage_rect);
                }
            });
            tx.instant();
        })
        .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| match drag.phase {
            Phase::Move => {
                let rect = MediaRect::new(0.0, 0.0, drag.w.max(1.0), drag.h.max(1.0));
                let changed = with_local_mut(|loc| {
                    if loc.camera.zoom <= 1.01 {
                        return false;
                    }
                    loc.just_dragged = true;
                    let prev_pan = loc.camera.pan;
                    loc.camera = pan_camera_by(
                        loc.camera,
                        [drag.dx * 0.14, drag.dy * 0.14],
                        rect,
                        1.0,
                        MAX_ZOOM,
                    );
                    (loc.camera.pan[0] - prev_pan[0]).abs() >= 1e-4
                        || (loc.camera.pan[1] - prev_pan[1]).abs() >= 1e-4
                });
                if changed {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            }
            Phase::End | Phase::Cancel => {
                tx.live_only();
            }
            _ => {
                tx.live_only();
            }
        })
        .child(stage_content);

    // ---- Prev / Next circular navigation buttons (when doc has multiple images) ----
    let prev_btn = if count > 1 {
        tooltip_with(
            el()
                .key("editor-lightbox/prev")
                .role("button")
                .label("Previous image")
                .size(40.0, 40.0)
                .center()
                .radius(radius::FULL)
                .fill(t.bg_elevated.alpha(0.86))
                .border(1.0, t.border_default)
                .hover(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(step_prev)
                .child(icons::chevron_left(20.0, t.fg_primary)),
            "Previous image (←)",
            TooltipOptions::default().side(Side::Right).delay_secs(0.35),
        )
    } else {
        el().size(40.0, 40.0)
    };

    let next_btn = if count > 1 {
        tooltip_with(
            el()
                .key("editor-lightbox/next")
                .role("button")
                .label("Next image")
                .size(40.0, 40.0)
                .center()
                .radius(radius::FULL)
                .fill(t.bg_elevated.alpha(0.86))
                .border(1.0, t.border_default)
                .hover(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(step_next)
                .child(icons::chevron_right(20.0, t.fg_primary)),
            "Next image (→)",
            TooltipOptions::default().side(Side::Left).delay_secs(0.35),
        )
    } else {
        el().size(40.0, 40.0)
    };

    let middle_row = row()
        .key("editor-lightbox/middle")
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        .items_center()
        .justify_center()
        .gap(16.0)
        .px(16.0)
        .child(prev_btn)
        .child(apply_shadow_lg(center_stage))
        .child(next_btn);

    // ---- Bottom caption pill (matches ImageLightbox.tsx) ----
    let bottom_bar = el()
        .key("editor-lightbox/bottom")
        .w_full()
        .min_h(48.0)
        .px(24.0)
        .py(10.0)
        .center()
        .child(if !caption.trim().is_empty() {
            apply_shadow_lg(
                el()
                    .key("editor-lightbox/caption-pill")
                    .px(14.0)
                    .py(6.0)
                    .radius(radius::LG)
                    .fill(t.bg_elevated.alpha(0.88))
                    .border(1.0, t.border_default)
                    .backdrop_blur(8.0)
                    .max_w(640.0)
                    .child(
                        text(caption.trim().to_owned())
                            .font(text_px(13.0, weight::NORMAL))
                            .color(t.fg_primary),
                    ),
            )
        } else {
            el().h(20.0)
        });

    let modal_shell = col()
        .key("editor-lightbox/modal")
        .role("dialog")
        .label(if caption.trim().is_empty() {
            format!("Image lightbox: {filename}")
        } else {
            format!("Image lightbox: {}", caption.trim())
        })
        .w_full()
        .h_full()
        .fill(scrim_color())
        .backdrop_blur(12.0)
        .no_focus_ring()
        .focusable(true)
        .escape_band(EscapeBand::MODAL)
        .modal_tx(true, |s: &mut State, tx: &mut Tx| {
            let suppress = with_local_mut(|loc| {
                let d = loc.just_dragged;
                loc.just_dragged = false;
                d
            });
            if !suppress {
                close(s, tx);
            }
        })
        .on_escape(close)
        .on_key(on_key)
        .child(top_bar)
        .child(middle_row)
        .child(bottom_bar);

    let overlay = el()
        .key("editor-lightbox/overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(overlay_fade_transition())
        .child(modal_shell);

    Some(
        el().key("editor-lightbox/host")
            .portal(OVERLAY_MODALS, overlay),
    )
}
