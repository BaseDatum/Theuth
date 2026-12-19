//! ImageMediaCard (zoom/pan via `rune_kit::media_viewer`, caption, annotation toggle, open MediaTile).
//! Lane: `session-media`.
//! React source:
//! - `crates/desktop/ui/src/components/media/image/ImageMediaCard.tsx`
//! - `crates/desktop/ui/src/components/media/image/types.ts`

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

use rune::{
    Color, Cursor, Cx, Drag, El, FileDialogOptions, ImageLimits, Key, KeyEvent, LineCap, Phase,
    Pixels, Shape, SurfaceFit, Tx, WheelEvent, canvas_with, col, el, row, spacer, text,
};
use rune_kit::media_viewer::{
    AspectRatio, MediaRect, ViewerCamera, ViewerMode, compute_viewer_layout, media_to_screen,
    pan_camera_by, zoom_camera_at,
};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::session::{
    CardCtx, Entry, EntryKind, PaneOpenRequest, ToolStatus, media_annotations, media_compare,
    media_gallery,
};
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::wire::methods;

// ---------------------------------------------------------------------------
// Extracted media spec types (port of `media/image/types.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ImageMediaMode {
    #[default]
    Single,
    Compare,
    Gallery,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VisualVariant {
    #[default]
    Standard,
    Before,
    After,
    Slide(usize),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ImageSlide {
    pub path: String,
    pub title: String,
    pub caption: Option<String>,
    pub mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bytes: Option<u64>,
    pub artifact_id: Option<String>,
    pub variant: VisualVariant,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ImageMediaSpec {
    pub card_id: String,
    pub mode: ImageMediaMode,
    pub title: String,
    pub caption: Option<String>,
    pub primary: ImageSlide,
    pub compare_before: Option<ImageSlide>,
    pub before_label: String,
    pub after_label: String,
    pub gallery_items: Vec<ImageSlide>,
    pub initial_notes: Vec<crate::wire::types::MediaNote>,
    pub initial_annotating: Option<bool>,
    pub loading: bool,
    pub error: Option<String>,
    pub agent_notice: Option<String>,
}

// ---------------------------------------------------------------------------
// Per-card viewer state (thread-local store keyed by card key)
// ---------------------------------------------------------------------------

const MIN_ZOOM: f32 = 1.0;
const MAX_ZOOM: f32 = 8.0;

#[derive(Clone, Debug)]
pub(crate) struct ImageCardState {
    pub camera: ViewerCamera,
    pub one_to_one: bool,
    pub active_index: usize,
    pub copied: bool,
    pub downloaded: bool,
    pub loading_bytes: bool,
    pub fetch_dispatched: bool,
    pub fetch_error: Option<String>,
    pub fetched_mime: Option<String>,
    pub fetched_byte_len: Option<usize>,
    pub raw_bytes: Option<Vec<u8>>,
    pub pixels: Option<Pixels>,
}

impl Default for ImageCardState {
    fn default() -> Self {
        Self {
            camera: ViewerCamera::default(),
            one_to_one: false,
            active_index: 0,
            copied: false,
            downloaded: false,
            loading_bytes: false,
            fetch_dispatched: false,
            fetch_error: None,
            fetched_mime: None,
            fetched_byte_len: None,
            raw_bytes: None,
            pixels: None,
        }
    }
}

thread_local! {
    static IMAGE_STORE: RefCell<BTreeMap<String, ImageCardState>> =
        const { RefCell::new(BTreeMap::new()) };
}

pub(crate) fn with_image_state_mut<R>(
    key: &str,
    f: impl FnOnce(&mut ImageCardState) -> R,
) -> R {
    IMAGE_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let st = map.entry(key.to_owned()).or_default();
        f(st)
    })
}

pub(crate) fn snapshot_image_state(key: &str) -> ImageCardState {
    IMAGE_STORE.with(|store| store.borrow().get(key).cloned().unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Entry -> ImageMediaSpec extraction
// ---------------------------------------------------------------------------

pub(crate) fn extract_image_media_spec(entry: &Entry) -> ImageMediaSpec {
    match &entry.kind {
        EntryKind::Vision {
            caption,
            image_path,
            mime,
        } => {
            let path = image_path.clone().unwrap_or_else(|| "vision-capture.png".to_owned());
            let title = basename(&path);
            let slide = ImageSlide {
                path: path.clone(),
                title: title.clone(),
                caption: if caption.is_empty() {
                    None
                } else {
                    Some(caption.clone())
                },
                mime: mime.clone().or_else(|| Some("image/png".to_owned())),
                width: Some(1280),
                height: Some(800),
                bytes: None,
                artifact_id: Some(entry.id.clone()),
                variant: VisualVariant::Standard,
            };
            ImageMediaSpec {
                card_id: entry.id.clone(),
                mode: ImageMediaMode::Single,
                title,
                caption: slide.caption.clone(),
                primary: slide.clone(),
                compare_before: None,
                before_label: "Before".to_owned(),
                after_label: "After".to_owned(),
                gallery_items: vec![slide],
                initial_notes: Vec::new(),
                initial_annotating: None,
                loading: false,
                error: None,
                agent_notice: None,
            }
        }
        EntryKind::Tool {
            call_id,
            name,
            input,
            output,
            status,
            meta,
            ..
        } => {
            let out_val = output.as_ref();
            let card_id = if call_id.is_empty() {
                entry.id.clone()
            } else {
                call_id.clone()
            };
            let loading = *status == ToolStatus::Running && out_val.is_none();
            let error = if *status == ToolStatus::Error {
                out_val
                    .and_then(|o| {
                        o.get("error")
                            .or_else(|| o.get("message"))
                            .and_then(Value::as_str)
                    })
                    .map(str::to_owned)
                    .or_else(|| Some("Failed to load image artifact".to_owned()))
            } else {
                out_val
                    .and_then(|o| o.get("error").and_then(Value::as_str))
                    .map(str::to_owned)
            };

            let title = pick_str(out_val, input, meta, &["title", "name", "label"])
                .or_else(|| {
                    pick_str(out_val, input, meta, &["path", "src", "file"]).map(|p| basename(&p))
                })
                .unwrap_or_else(|| {
                    if name.is_empty() {
                        "Image".to_owned()
                    } else {
                        name.clone()
                    }
                });
            let caption = pick_str(out_val, input, meta, &["caption", "description", "alt"]);
            let width = pick_u32(out_val, input, meta, &["width", "w"]);
            let height = pick_u32(out_val, input, meta, &["height", "h"]);
            let bytes = pick_u64(out_val, input, meta, &["bytes", "size"]);
            let mime = pick_str(out_val, input, meta, &["mime", "mime_type", "content_type"])
                .or_else(|| Some("image/png".to_owned()));
            let artifact_id = pick_str(out_val, input, meta, &["artifact_id", "artifact", "id"])
                .or_else(|| Some(card_id.clone()));
            let agent_notice = pick_str(out_val, input, meta, &["agent_notice", "agentNotice"]);
            let initial_annotating = out_val
                .and_then(|o| o.get("annotating").and_then(Value::as_bool))
                .or_else(|| meta.get("annotating").and_then(Value::as_bool));
            let initial_notes = media_annotations::extract_initial_notes(&card_id, out_val, meta);

            // Check compare mode (`compare_to`, `before`/`after`, or `mode == "compare"`).
            let before_path = pick_str(
                out_val,
                input,
                meta,
                &["before", "compare_to", "compareTo", "before_path", "left"],
            );
            let after_path = pick_str(
                out_val,
                input,
                meta,
                &["after", "after_path", "right", "path", "src", "file"],
            );
            let explicit_mode = pick_str(out_val, input, meta, &["mode", "kind"]);
            let before_label = pick_str(out_val, input, meta, &["before_label", "beforeLabel", "label_a"])
                .unwrap_or_else(|| "Before".to_owned());
            let after_label = pick_str(out_val, input, meta, &["after_label", "afterLabel", "label_b"])
                .unwrap_or_else(|| "After".to_owned());

            // Check gallery list (`items`, `images`, `paths`).
            let mut gallery_items = extract_gallery_slides(out_val, input, meta, &card_id);

            let mode = if before_path.is_some()
                || explicit_mode.as_deref() == Some("compare")
                || name.contains("compare")
            {
                ImageMediaMode::Compare
            } else if gallery_items.len() > 1
                || explicit_mode.as_deref() == Some("gallery")
                || name.contains("gallery")
            {
                ImageMediaMode::Gallery
            } else {
                ImageMediaMode::Single
            };

            let primary_path = after_path
                .or_else(|| gallery_items.first().map(|s| s.path.clone()))
                .unwrap_or_else(|| format!("{card_id}.png"));

            let primary = ImageSlide {
                path: primary_path.clone(),
                title: title.clone(),
                caption: caption.clone(),
                mime: mime.clone(),
                width: width.or(Some(1440)),
                height: height.or(Some(900)),
                bytes,
                artifact_id: artifact_id.clone(),
                variant: if mode == ImageMediaMode::Compare {
                    VisualVariant::After
                } else {
                    VisualVariant::Standard
                },
            };

            let compare_before = if mode == ImageMediaMode::Compare {
                let bp = before_path.unwrap_or_else(|| format!("{card_id}-before.png"));
                Some(ImageSlide {
                    path: bp.clone(),
                    title: before_label.clone(),
                    caption: None,
                    mime: mime.clone(),
                    width: primary.width,
                    height: primary.height,
                    bytes: None,
                    artifact_id: artifact_id.clone(),
                    variant: VisualVariant::Before,
                })
            } else {
                None
            };

            if gallery_items.is_empty() {
                gallery_items.push(primary.clone());
            }

            ImageMediaSpec {
                card_id,
                mode,
                title,
                caption,
                primary,
                compare_before,
                before_label,
                after_label,
                gallery_items,
                initial_notes,
                initial_annotating,
                loading,
                error,
                agent_notice,
            }
        }
        _ => {
            let slide = ImageSlide {
                path: format!("{}.png", entry.id),
                title: "Image".to_owned(),
                caption: None,
                mime: Some("image/png".to_owned()),
                width: Some(1280),
                height: Some(800),
                bytes: None,
                artifact_id: Some(entry.id.clone()),
                variant: VisualVariant::Standard,
            };
            ImageMediaSpec {
                card_id: entry.id.clone(),
                mode: ImageMediaMode::Single,
                title: "Image".to_owned(),
                caption: None,
                primary: slide.clone(),
                compare_before: None,
                before_label: "Before".to_owned(),
                after_label: "After".to_owned(),
                gallery_items: vec![slide],
                initial_notes: Vec::new(),
                initial_annotating: None,
                loading: false,
                error: None,
                agent_notice: None,
            }
        }
    }
}

fn extract_gallery_slides(
    output: Option<&Value>,
    input: &Value,
    meta: &Value,
    card_id: &str,
) -> Vec<ImageSlide> {
    let raw = output
        .and_then(|o| {
            o.get("items")
                .or_else(|| o.get("images"))
                .or_else(|| o.get("paths"))
        })
        .or_else(|| {
            input
                .get("items")
                .or_else(|| input.get("images"))
                .or_else(|| input.get("paths"))
        })
        .or_else(|| meta.get("items").or_else(|| meta.get("paths")))
        .and_then(Value::as_array);
    let Some(arr) = raw else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .filter_map(|(idx, item)| match item {
            Value::String(s) => Some(ImageSlide {
                path: s.clone(),
                title: basename(s),
                caption: None,
                mime: Some("image/png".to_owned()),
                width: Some(1440),
                height: Some(960),
                bytes: None,
                artifact_id: Some(format!("{card_id}-{idx}")),
                variant: VisualVariant::Slide(idx),
            }),
            Value::Object(obj) => {
                let path = obj
                    .get("path")
                    .or_else(|| obj.get("src"))
                    .or_else(|| obj.get("url"))
                    .or_else(|| obj.get("file"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{card_id}-slide-{}.png", idx + 1));
                let title = obj
                    .get("title")
                    .or_else(|| obj.get("label"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| basename(&path));
                let caption = obj
                    .get("caption")
                    .or_else(|| obj.get("description"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let width = obj
                    .get("width")
                    .or_else(|| obj.get("w"))
                    .and_then(Value::as_u64)
                    .map(|v| v as u32)
                    .or(Some(1440));
                let height = obj
                    .get("height")
                    .or_else(|| obj.get("h"))
                    .and_then(Value::as_u64)
                    .map(|v| v as u32)
                    .or(Some(960));
                let bytes = obj
                    .get("bytes")
                    .or_else(|| obj.get("size"))
                    .and_then(Value::as_u64);
                let mime = obj
                    .get("mime")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some("image/png".to_owned()));
                let artifact_id = obj
                    .get("artifact_id")
                    .or_else(|| obj.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some(format!("{card_id}-{idx}")));
                Some(ImageSlide {
                    path,
                    title,
                    caption,
                    mime,
                    width,
                    height,
                    bytes,
                    artifact_id,
                    variant: VisualVariant::Slide(idx),
                })
            }
            _ => None,
        })
        .collect()
}

pub(crate) fn basename(path: &str) -> String {
    path.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_owned()
}

fn pick_str(output: Option<&Value>, input: &Value, meta: &Value, keys: &[&str]) -> Option<String> {
    for &k in keys {
        if let Some(s) = output.and_then(|o| o.get(k)).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
        if let Some(s) = output
            .and_then(|o| o.get("artifact").or_else(|| o.get("media")))
            .and_then(|o| o.get(k))
            .and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
        if let Some(s) = meta.get(k).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
        if let Some(s) = input.get(k).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_owned());
        }
    }
    None
}

fn pick_u32(output: Option<&Value>, input: &Value, meta: &Value, keys: &[&str]) -> Option<u32> {
    pick_u64(output, input, meta, keys).map(|v| v as u32)
}

fn pick_u64(output: Option<&Value>, input: &Value, meta: &Value, keys: &[&str]) -> Option<u64> {
    for &k in keys {
        if let Some(n) = output.and_then(|o| o.get(k)).and_then(Value::as_u64) {
            return Some(n);
        }
        if let Some(n) = output
            .and_then(|o| o.get("artifact").or_else(|| o.get("media")))
            .and_then(|o| o.get(k))
            .and_then(Value::as_u64)
        {
            return Some(n);
        }
        if let Some(n) = meta.get(k).and_then(Value::as_u64) {
            return Some(n);
        }
        if let Some(n) = input.get(k).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

pub(crate) fn fmt_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

// ---------------------------------------------------------------------------
// Live `ArtifactBytes` RPC fetch (skipped in headless scenes)
// ---------------------------------------------------------------------------

fn decode_and_rasterize_artifact(
    payload: crate::wire::types::ArtifactBytes,
) -> (String, Vec<u8>, Option<(u32, u32, Vec<u8>)>) {
    let decoded = decode_base64(&payload.bytes);
    let is_svg = payload.mime.contains("svg")
        || decoded
            .iter()
            .take(64)
            .position(|&b| b == b'<')
            .is_some_and(|i| decoded[i..].starts_with(b"<svg"));
    let rgba = if is_svg {
        rune::svg_rgba_with_options(&decoded, &rune::SvgRasterOptions::new(1600)).ok()
    } else {
        rune::raster_rgba_contain(&decoded, 2048, 2048, ImageLimits::new()).ok()
    };
    (payload.mime, decoded, rgba)
}

pub(crate) fn maybe_fetch_artifact_bytes(
    s: &State,
    key: &str,
    artifact_id: Option<&str>,
    session_id: &str,
) {
    if rune::is_headless() {
        return;
    }
    let Some(aid) = artifact_id.filter(|a| !a.is_empty()) else {
        return;
    };
    let should_dispatch = with_image_state_mut(key, |st| {
        if st.fetch_dispatched {
            false
        } else {
            st.fetch_dispatched = true;
            st.loading_bytes = true;
            true
        }
    });
    if !should_dispatch {
        return;
    }
    let key_owned = key.to_owned();
    let sid = if session_id.is_empty() {
        None
    } else {
        Some(session_id.to_owned())
    };
    s.rpc.call::<methods::ArtifactBytes>(
        (aid.to_owned(), sid),
        move |_s, res, tx| match res {
            Ok(payload) => {
                let k_apply = key_owned.clone();
                if crate::bg::handle().is_some() {
                    tx.live_only();
                    crate::bg::spawn_then(
                        "theuth-decode-image",
                        move || decode_and_rasterize_artifact(payload),
                        move |_s2, (mime, decoded, rgba), tx2| {
                            let pixels =
                                rgba.map(|(w, h, bytes)| Pixels::from_rgba(w, h, bytes));
                            with_image_state_mut(&k_apply, |st| {
                                st.loading_bytes = false;
                                st.fetched_mime = Some(mime);
                                st.fetched_byte_len = Some(decoded.len());
                                st.raw_bytes = Some(decoded);
                                st.pixels = pixels;
                                st.fetch_error = None;
                            });
                            tx2.instant();
                        },
                    );
                } else {
                    let (mime, decoded, rgba) = decode_and_rasterize_artifact(payload);
                    let pixels = rgba.map(|(w, h, bytes)| Pixels::from_rgba(w, h, bytes));
                    with_image_state_mut(&k_apply, |st| {
                        st.loading_bytes = false;
                        st.fetched_mime = Some(mime);
                        st.fetched_byte_len = Some(decoded.len());
                        st.raw_bytes = Some(decoded);
                        st.pixels = pixels;
                        st.fetch_error = None;
                    });
                    tx.instant();
                }
            }
            Err(err) => {
                with_image_state_mut(&key_owned, |st| {
                    st.loading_bytes = false;
                    st.fetch_error = Some(err.to_string());
                });
                tx.instant();
            }
        },
    );
}

/// Pure-Rust standard base64 decoder (zero external crate dependency).
pub(crate) fn decode_base64(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => continue,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Open in pane helper (`openMediaTile`)
// ---------------------------------------------------------------------------

pub(crate) fn open_media_in_pane(
    s: &mut State,
    ctx: &CardCtx<'_>,
    card_id: &str,
    title: &str,
    path: &str,
    media_kind: &str,
    tx: &mut Tx,
) {
    s.session.pending_pane_requests.push(PaneOpenRequest {
        kind: "media".to_owned(),
        host_session: ctx.session_id.to_owned(),
        key: Some(format!("media:{card_id}")),
        title: title.to_owned(),
        props: json!({
            "cardId": card_id,
            "path": path,
            "title": title,
            "mediaKind": media_kind,
        }),
    });
    tx.instant();
}

// ---------------------------------------------------------------------------
// Deterministic rich procedural visual renderer (zero disk/network I/O)
// ---------------------------------------------------------------------------

/// Renders a crisp, deterministic, theme-aware visual surface for an image slide.
/// Uses `Pixels` when decoded pixels exist, otherwise draws a distinct geometric studio artwork
/// respecting `camera` zoom & pan via `rune_kit::media_viewer::media_to_screen`.
pub(crate) fn render_visual_surface(
    t: &'static Tok,
    key: String,
    slide: &ImageSlide,
    camera: ViewerCamera,
    pixels: Option<&Pixels>,
    compact_thumb: bool,
) -> El {
    if let Some(px) = pixels {
        return el()
            .key(key)
            .w_full()
            .h_full()
            .pixels_fit(px, SurfaceFit::Fit);
    }

    let seed = fnv1a_hash(&slide.path) ^ fnv1a_hash(&slide.title);
    let variant = slide.variant;
    let c_bg = t.bg_layer_2;
    let c_surface = t.bg_layer_1;
    let c_deep = t.bg_page;
    let c_accent = t.fg_accent;
    let c_amber = t.share_amber;
    let c_info = t.status_info_fg;
    let c_success = t.status_success_fg;
    let c_border = t.border_strong;
    let c_subtle = t.border_subtle;
    let c_fg = t.fg_primary;
    let c_muted = t.fg_tertiary;
    let chart_palette = [
        t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.fg_accent,
    ];

    canvas_with(move |size: [f32; 2], _scale: f32| {
        let [w, h] = size;
        if w <= 1.0 || h <= 1.0 {
            return Shape::new();
        }
        let stage = MediaRect::new(0.0, 0.0, w, h);
        let pt = |nx: f32, ny: f32| media_to_screen([nx, ny], stage, camera);
        let rect_pts = |x: f32, y: f32, rw: f32, rh: f32| {
            vec![
                pt(x, y),
                pt(x + rw, y),
                pt(x + rw, y + rh),
                pt(x, y + rh),
            ]
        };

        let mut sh = Shape::new();

        // Base canvas matte
        sh = sh.rect([0.0, 0.0, w, h], c_bg);

        let motif = match variant {
            VisualVariant::Before => 100,
            VisualVariant::After => 101,
            VisualVariant::Slide(idx) => idx % 6,
            VisualVariant::Standard => (seed as usize) % 4,
        };

        // Backdrop horizon / tonal bands
        let top_tone = match motif {
            100 => c_surface.alpha(0.85),
            101 => c_deep.alpha(0.32),
            0 => chart_palette[0].alpha(0.18),
            1 => chart_palette[1].alpha(0.20),
            2 => chart_palette[2].alpha(0.20),
            3 => chart_palette[3].alpha(0.20),
            4 => chart_palette[4].alpha(0.18),
            _ => c_info.alpha(0.16),
        };
        sh = sh.fill(rect_pts(0.0, 0.0, 1.0, 0.62), top_tone);
        sh = sh.fill(rect_pts(0.0, 0.62, 1.0, 0.38), c_deep.alpha(0.18));

        // Subtle studio composition grid (rule of thirds)
        if !compact_thumb {
            for step in [1.0 / 3.0, 2.0 / 3.0] {
                sh = sh.line(pt(step, 0.0), pt(step, 1.0), 0.75, LineCap::Butt, c_subtle.alpha(0.45));
                sh = sh.line(pt(0.0, step), pt(1.0, step), 0.75, LineCap::Butt, c_subtle.alpha(0.45));
            }
        }

        // Distinct procedural artwork per variant / slide index
        match motif {
            100 => {
                // BEFORE (draft architectural wireframe + muted contrast)
                sh = sh.fill(rect_pts(0.14, 0.22, 0.72, 0.56), c_surface.alpha(0.9));
                sh = sh.stroke_with(
                    rect_pts(0.14, 0.22, 0.72, 0.56),
                    true,
                    1.5,
                    LineCap::Round,
                    c_border,
                );
                // Wireframe header + placeholder cards
                sh = sh.fill(rect_pts(0.18, 0.27, 0.34, 0.06), c_muted.alpha(0.35));
                sh = sh.stroke_with(
                    rect_pts(0.18, 0.38, 0.28, 0.32),
                    true,
                    1.25,
                    LineCap::Round,
                    c_muted.alpha(0.7),
                );
                sh = sh.line(pt(0.18, 0.38), pt(0.46, 0.70), 1.0, LineCap::Round, c_muted.alpha(0.45));
                sh = sh.line(pt(0.46, 0.38), pt(0.18, 0.70), 1.0, LineCap::Round, c_muted.alpha(0.45));
                for row_i in 0..4 {
                    let y = 0.40 + row_i as f32 * 0.075;
                    let rw = if row_i == 3 { 0.20 } else { 0.30 };
                    sh = sh.fill(rect_pts(0.51, y, rw, 0.038), c_muted.alpha(0.32));
                }
            }
            101 => {
                // AFTER (polished shaded UI + accent focal hero + crisp contrast)
                sh = sh.fill(rect_pts(0.14, 0.20, 0.72, 0.60), c_surface);
                sh = sh.stroke_with(
                    rect_pts(0.14, 0.20, 0.72, 0.60),
                    true,
                    1.75,
                    LineCap::Round,
                    c_accent.alpha(0.75),
                );
                // Accent hero banner
                sh = sh.fill(rect_pts(0.18, 0.25, 0.64, 0.14), c_accent.alpha(0.22));
                sh = sh.fill(rect_pts(0.20, 0.29, 0.28, 0.055), c_accent);
                // Rendered rich media card + sparkline bars
                sh = sh.fill(rect_pts(0.18, 0.43, 0.28, 0.31), c_amber.alpha(0.20));
                let sun_pts = poly_circle(pt(0.32, 0.56), (w.min(h) * 0.07 * camera.zoom).max(4.0), 20);
                sh = sh.fill(sun_pts, c_amber.alpha(0.85));
                // Polished metric bars
                for bar_i in 0..5 {
                    let bx = 0.51 + bar_i as f32 * 0.062;
                    let bh = 0.09 + ((bar_i * 7 + 3) % 5) as f32 * 0.04;
                    let col_c = chart_palette[bar_i % chart_palette.len()];
                    sh = sh.fill(rect_pts(bx, 0.74 - bh, 0.044, bh), col_c.alpha(0.88));
                }
                sh = sh.fill(rect_pts(0.51, 0.44, 0.29, 0.035), c_fg.alpha(0.75));
                sh = sh.fill(rect_pts(0.51, 0.50, 0.21, 0.025), c_muted.alpha(0.6));
            }
            0 => {
                // Architectural mountain + sun disk
                let sun = poly_circle(pt(0.72, 0.28), (w.min(h) * 0.095 * camera.zoom).max(4.0), 24);
                sh = sh.fill(sun, c_amber.alpha(0.75));
                sh = sh.fill(
                    vec![pt(0.0, 0.72), pt(0.26, 0.34), pt(0.52, 0.66), pt(0.78, 0.42), pt(1.0, 0.72), pt(1.0, 1.0), pt(0.0, 1.0)],
                    c_accent.alpha(0.35),
                );
                sh = sh.fill(
                    vec![pt(0.0, 0.80), pt(0.38, 0.48), pt(0.68, 0.74), pt(1.0, 0.58), pt(1.0, 1.0), pt(0.0, 1.0)],
                    c_fg.alpha(0.18),
                );
            }
            1 => {
                // Isometric geometric prism study
                sh = sh.fill(
                    vec![pt(0.50, 0.16), pt(0.76, 0.34), pt(0.50, 0.52), pt(0.24, 0.34)],
                    chart_palette[1].alpha(0.55),
                );
                sh = sh.fill(
                    vec![pt(0.24, 0.34), pt(0.50, 0.52), pt(0.50, 0.84), pt(0.24, 0.66)],
                    c_accent.alpha(0.52),
                );
                sh = sh.fill(
                    vec![pt(0.76, 0.34), pt(0.50, 0.52), pt(0.50, 0.84), pt(0.76, 0.66)],
                    c_amber.alpha(0.45),
                );
                sh = sh.stroke_with(
                    vec![pt(0.50, 0.16), pt(0.76, 0.34), pt(0.76, 0.66), pt(0.50, 0.84), pt(0.24, 0.66), pt(0.24, 0.34)],
                    true,
                    1.5,
                    LineCap::Round,
                    c_fg.alpha(0.45),
                );
            }
            2 => {
                // Topographic sine contour waves
                for wave_i in 0..5 {
                    let base_y = 0.24 + wave_i as f32 * 0.13;
                    let mut pts = Vec::with_capacity(25);
                    for s_i in 0..=24 {
                        let nx = s_i as f32 / 24.0;
                        let phase = nx * std::f32::consts::TAU * 1.4 + wave_i as f32 * 0.85;
                        let ny = base_y + phase.sin() * 0.065;
                        pts.push(pt(nx, ny));
                    }
                    let wc = chart_palette[wave_i % chart_palette.len()];
                    sh = sh.stroke_with(pts, false, if compact_thumb { 1.5 } else { 2.4 }, LineCap::Round, wc.alpha(0.82));
                }
            }
            3 => {
                // Editorial card / dashboard screenshot motif
                sh = sh.fill(rect_pts(0.10, 0.14, 0.80, 0.72), c_surface);
                sh = sh.stroke_with(rect_pts(0.10, 0.14, 0.80, 0.72), true, 1.25, LineCap::Round, c_border);
                sh = sh.fill(rect_pts(0.14, 0.20, 0.22, 0.60), c_bg.alpha(0.7));
                sh = sh.fill(rect_pts(0.40, 0.20, 0.46, 0.24), c_info.alpha(0.22));
                sh = sh.fill(rect_pts(0.40, 0.49, 0.21, 0.31), c_accent.alpha(0.22));
                sh = sh.fill(rect_pts(0.65, 0.49, 0.21, 0.31), c_success.alpha(0.22));
            }
            4 => {
                // Concentric studio lens rings
                for ring_i in 0..4 {
                    let r = ((0.34 - ring_i as f32 * 0.075) * w.min(h) * camera.zoom).max(3.0);
                    let ring = poly_circle(pt(0.50, 0.50), r, 28);
                    let rc = chart_palette[ring_i % chart_palette.len()];
                    sh = sh.fill(ring.clone(), rc.alpha(0.16));
                    sh = sh.stroke_with(ring, true, 1.5, LineCap::Round, rc.alpha(0.7));
                }
            }
            _ => {
                // Studio color calibration swatches
                for idx in 0..6 {
                    let x = 0.08 + idx as f32 * 0.142;
                    sh = sh.fill(rect_pts(x, 0.22, 0.12, 0.56), chart_palette[idx].alpha(0.78));
                }
            }
        }

        // Subtle outer framing line
        if !compact_thumb {
            sh = sh.stroke_with(
                rect_pts(0.015, 0.015, 0.97, 0.97),
                true,
                1.0,
                LineCap::Round,
                c_border.alpha(0.45),
            );
        }

        sh
    })
    .key(key)
    .w_full()
    .h_full()
}

fn poly_circle(center: [f32; 2], radius_px: f32, segments: usize) -> Vec<[f32; 2]> {
    let n = segments.max(8);
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let theta = (i as f32 / n as f32) * std::f32::consts::TAU;
        let (sin, cos) = theta.sin_cos();
        pts.push([center[0] + radius_px * cos, center[1] + radius_px * sin]);
    }
    pts
}

pub(crate) fn fnv1a_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

// ---------------------------------------------------------------------------
// Small reusable chrome icon button
// ---------------------------------------------------------------------------

pub(crate) fn chrome_icon_btn(
    t: &'static Tok,
    key: String,
    tip: &'static str,
    icon: El,
    active: bool,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let bg = if active {
        t.fg_accent.alpha(0.16)
    } else {
        Color::TRANSPARENT
    };
    let bdr = if active {
        t.fg_accent.alpha(0.4)
    } else {
        Color::TRANSPARENT
    };
    let mut btn = el()
        .key(key)
        .role("button")
        .label(tip)
        .help(tip)
        .size(26.0, 26.0)
        .center()
        .radius(6.0)
        .fill(bg)
        .border(1.0, bdr)
        .child(icon);
    if disabled {
        btn = btn.opacity(0.42);
    } else {
        btn = btn
            .hover_fill(if active {
                t.fg_accent.alpha(0.24)
            } else {
                t.bg_layer_2
            })
            .press_fill(t.bg_layer_3)
            .focusable(true)
            .press_on_return()
            .focus_ring(2.0, 1.0, t.ring)
            .cursor(Cursor::Pointer)
            .on_press(on_press);
    }
    btn
}

// ---------------------------------------------------------------------------
// Frozen seam: `media_image::view`
// ---------------------------------------------------------------------------

/// Renders `ImageMediaCard` (single zoom/pan via `rune_kit::media_viewer`, compare delegation,
/// gallery delegation, annotation toolbar/overlay, caption bar, and "Open in pane").
///
/// Frozen seam signature from `CONTRACT.md` / `src/session/media_image.rs`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let spec = extract_image_media_spec(entry);

    // Delegate compare-mode entries directly to `media_compare::view` so they get the full
    // wipe toolbar, orientation toggle, and A/B chrome.
    if spec.mode == ImageMediaMode::Compare {
        return media_compare::view(s, cx, ctx, entry);
    }
    // Delegate multi-item gallery entries directly to `media_gallery::view`.
    if spec.mode == ImageMediaMode::Gallery {
        return media_gallery::view(s, cx, ctx, entry);
    }

    let t = tok(cx);
    let key = format!("media-img:{}:{}", ctx.pane_leaf, spec.card_id);
    let lightbox_key = format!("lightbox:{}", spec.card_id);

    // Seed initial notes from fixture output and trigger live RPC fetches (no-op in headless).
    media_annotations::seed_notes_once(&key, spec.initial_notes.clone(), spec.initial_annotating);
    media_annotations::maybe_fetch_notes_rpc(s, &key, &spec.card_id, ctx.session_id);
    maybe_fetch_artifact_bytes(s, &key, spec.primary.artifact_id.as_deref(), ctx.session_id);

    let img_st = snapshot_image_state(&key);
    let annotating = media_annotations::is_annotating(&key);
    let (note_count, agent_notes) = media_annotations::note_counts(&key);
    let zoom_pct = (img_st.camera.zoom * 100.0).round() as u32;
    let is_agent_driven = spec.agent_notice.is_some() || agent_notes > 0;

    let stage_w = (ctx.pane_width - 48.0).clamp(260.0, 760.0);
    let aspect = match (spec.primary.width, spec.primary.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => AspectRatio::new(w as f32, h as f32),
        _ => AspectRatio::new(16.0, 10.0),
    };
    let stage_h = (stage_w / (aspect.width / aspect.height)).clamp(200.0, 420.0);
    let layout = compute_viewer_layout(
        [stage_w, stage_h],
        aspect,
        ViewerMode::Single,
        img_st.camera,
        0.5,
        rune_kit::media_viewer::WipeOrientation::Vertical,
        0.0,
    );

    // ---- Top action toolbar ----
    let mut left = row().items_center().gap(6.0).grow(1.0).min_w(0.0);
    left = left.child(
        row()
            .items_center()
            .gap(4.0)
            .px(6.0)
            .py(2.0)
            .radius(5.0)
            .fill(t.bg_layer_2)
            .child(icons::image(12.0, t.fg_secondary))
            .child(
                text("Image")
                    .font(text_px(10.5, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ),
    );
    left = left.child(
        text(spec.title.clone())
            .font(text_xs(weight::MEDIUM))
            .color(t.fg_primary)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );
    if let Some(notice) = &spec.agent_notice {
        left = left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.16))
                .border(1.0, t.share_amber.alpha(0.4))
                .child(icons::sparkles(11.0, t.share_amber))
                .child(
                    text(notice.clone())
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.share_amber)
                        .truncate(),
                ),
        );
    }

    // Zoom controls: [-], [100%], [1:1], [+]
    let k_zout = key.clone();
    let stage_rect = layout.primary.stage;
    let zoom_out_btn = chrome_icon_btn(
        t,
        format!("{key}/zoom-out"),
        "Zoom out (-)",
        icons::zoom_out(13.0, t.fg_secondary),
        false,
        img_st.camera.zoom <= MIN_ZOOM + 0.01,
        move |_s, tx| {
            with_image_state_mut(&k_zout, |st| {
                let next = (st.camera.zoom / 1.25).max(MIN_ZOOM);
                st.camera = zoom_camera_at(st.camera, next, stage_rect.center(), stage_rect, MIN_ZOOM, MAX_ZOOM);
                st.one_to_one = false;
            });
            tx.instant();
        },
    );

    let k_zreset = key.clone();
    let zoom_fit_btn = row()
        .key(format!("{key}/zoom-reset"))
        .role("button")
        .label("Fit to view (0)")
        .help("Reset zoom to fit")
        .items_center()
        .px(6.0)
        .h(24.0)
        .radius(5.0)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            with_image_state_mut(&k_zreset, |st| {
                st.camera = ViewerCamera::default();
                st.one_to_one = false;
            });
            tx.instant();
        })
        .child(
            text(format!("{zoom_pct}%"))
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_secondary),
        );

    let k_z11 = key.clone();
    let one_to_one_btn = row()
        .key(format!("{key}/zoom-1to1"))
        .role("button")
        .label("Actual size 1:1")
        .help("Toggle 1:1 pixel zoom")
        .items_center()
        .px(6.0)
        .h(24.0)
        .radius(5.0)
        .fill(if img_st.one_to_one {
            t.fg_accent.alpha(0.16)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            with_image_state_mut(&k_z11, |st| {
                if st.one_to_one {
                    st.camera = ViewerCamera::default();
                    st.one_to_one = false;
                } else {
                    st.camera = zoom_camera_at(st.camera, 2.0, stage_rect.center(), stage_rect, MIN_ZOOM, MAX_ZOOM);
                    st.one_to_one = true;
                }
            });
            tx.instant();
        })
        .child(
            text("1:1")
                .font(text_xs_mono(weight::MEDIUM))
                .color(if img_st.one_to_one {
                    t.fg_accent
                } else {
                    t.fg_secondary
                }),
        );

    let k_zin = key.clone();
    let zoom_in_btn = chrome_icon_btn(
        t,
        format!("{key}/zoom-in"),
        "Zoom in (+)",
        icons::zoom_in(13.0, t.fg_secondary),
        false,
        img_st.camera.zoom >= MAX_ZOOM - 0.01,
        move |_s, tx| {
            with_image_state_mut(&k_zin, |st| {
                let next = (st.camera.zoom * 1.25).min(MAX_ZOOM);
                st.camera = zoom_camera_at(st.camera, next, stage_rect.center(), stage_rect, MIN_ZOOM, MAX_ZOOM);
                st.one_to_one = false;
            });
            tx.instant();
        },
    );

    // Annotate toggle button (with note count badge)
    let k_ann = key.clone();
    let ann_fg = if annotating { t.fg_accent } else { t.fg_secondary };
    let mut ann_btn = row()
        .key(format!("{key}/annotate-toggle"))
        .role("button")
        .label("Toggle annotations")
        .help("Annotate image")
        .items_center()
        .gap(4.0)
        .px(7.0)
        .h(26.0)
        .radius(6.0)
        .fill(if annotating {
            t.fg_accent.alpha(0.16)
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if annotating {
                t.fg_accent.alpha(0.4)
            } else {
                Color::TRANSPARENT
            },
        )
        .hover_fill(if annotating {
            t.fg_accent.alpha(0.24)
        } else {
            t.bg_layer_2
        })
        .press_fill(t.bg_layer_3)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            media_annotations::toggle_annotating(&k_ann);
            tx.instant();
        })
        .child(icons::message_square_plus(13.0, ann_fg));
    if note_count > 0 {
        ann_btn = ann_btn.child(
            text(format!("{note_count}"))
                .font(text_px(10.5, 13.0, weight::SEMIBOLD))
                .color(ann_fg),
        );
    }

    // Expand to lightbox button
    let lb_key_open = lightbox_key.clone();
    let lb_path = spec.primary.path.clone();
    let expand_btn = chrome_icon_btn(
        t,
        format!("{key}/expand"),
        "Open fullscreen lightbox",
        icons::expand(13.0, t.fg_secondary),
        false,
        false,
        move |s, tx| {
            s.session.media_lightboxes.insert(
                lb_key_open.clone(),
                media_gallery::LightboxState {
                    open: true,
                    active_index: 0,
                    items: vec![lb_path.clone()],
                },
            );
            tx.instant();
        },
    );

    // Copy path/caption button
    let k_copy = key.clone();
    let copy_payload = spec.primary.path.clone();
    let copy_btn = chrome_icon_btn(
        t,
        format!("{key}/copy"),
        "Copy image path",
        if img_st.copied {
            icons::check(13.0, t.status_success_fg)
        } else {
            icons::copy(13.0, t.fg_secondary)
        },
        false,
        false,
        move |_s, tx| {
            tx.copy(copy_payload.clone());
            with_image_state_mut(&k_copy, |st| st.copied = true);
            tx.instant();
        },
    );

    // Open in pane button (`openMediaTile` -> `panes::open_tile`)
    let open_session = ctx.session_id.to_owned();
    let open_leaf = ctx.pane_leaf.to_owned();
    let open_cid = spec.card_id.clone();
    let open_title = spec.title.clone();
    let open_path = spec.primary.path.clone();
    let open_pane_btn = chrome_icon_btn(
        t,
        format!("{key}/open-pane"),
        "Open in pane",
        icons::app_window(13.0, t.fg_secondary),
        false,
        false,
        move |s, tx| {
            let local_ctx = CardCtx {
                session_id: &open_session,
                pane_leaf: &open_leaf,
                read_only: false,
                compact: false,
                wide: false,
                pane_width: 0.0,
            };
            open_media_in_pane(s, &local_ctx, &open_cid, &open_title, &open_path, "image", tx);
        },
    );

    // Save to disk button (`tx.save_file`)
    let k_save = key.clone();
    let save_title = spec.title.clone();
    let save_path = spec.primary.path.clone();
    let save_btn = chrome_icon_btn(
        t,
        format!("{key}/save"),
        "Save image to disk",
        if img_st.downloaded {
            icons::check(13.0, t.status_success_fg)
        } else {
            icons::download(13.0, t.fg_secondary)
        },
        false,
        false,
        move |_s, tx| {
            let k_cb = k_save.clone();
            let src_path = save_path.clone();
            let mut opts = FileDialogOptions::new();
            opts.title = "Save image".to_owned();
            opts.file_name = Some(save_title.clone());
            tx.save_file::<State>(opts, move |_st_app, res, tx2| {
                tx2.live_only();
                if let Ok(Some(dest)) = res {
                    let raw_bytes = snapshot_image_state(&k_cb).raw_bytes;
                    let src_path = PathBuf::from(&src_path);
                    let k_done = k_cb.clone();
                    crate::bg::spawn_then(
                        "theuth-save-image",
                        move || {
                            let data = raw_bytes
                                .or_else(|| std::fs::read(&src_path).ok())
                                .ok_or_else(|| "Image bytes not loaded yet".to_owned())?;
                            std::fs::write(&dest, data)
                                .map_err(|err| format!("Save image failed: {err}"))
                        },
                        move |st_app, write_res, tx3| {
                            match write_res {
                                Ok(()) => {
                                    with_image_state_mut(&k_done, |st| st.downloaded = true);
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

    let controls = row()
        .items_center()
        .gap(2.0)
        .child(zoom_out_btn)
        .child(zoom_fit_btn)
        .child(one_to_one_btn)
        .child(zoom_in_btn)
        .child(el().w(1.0).h(14.0).fill(t.border_subtle))
        .child(ann_btn)
        .child(expand_btn)
        .child(copy_btn)
        .child(save_btn)
        .child(open_pane_btn);

    let header = row()
        .key(format!("{key}/header"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .fill(t.bg_layer_2.alpha(0.45))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(left)
        .child(controls);

    // ---- Main visual stage ----
    let stage = if spec.loading || img_st.loading_bytes {
        el().key(format!("{key}/loading"))
            .w_full()
            .h(stage_h)
            .center()
            .fill(t.bg_layer_2)
            .child(
                col()
                    .items_center()
                    .gap(8.0)
                    .child(icons::image(24.0, t.fg_tertiary))
                    .child(
                        text("Loading image…")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_tertiary),
                    ),
            )
    } else if let Some(err) = spec.error.as_ref().or(img_st.fetch_error.as_ref()) {
        el().key(format!("{key}/error"))
            .w_full()
            .h(160.0)
            .center()
            .padding(16.0)
            .fill(t.status_danger_bg.alpha(0.35))
            .child(
                col()
                    .items_center()
                    .gap(6.0)
                    .child(icons::image(20.0, t.status_danger_fg))
                    .child(
                        text(err.clone())
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_danger_fg)
                            .wrap(),
                    ),
            )
    } else {
        let surface = render_visual_surface(
            t,
            format!("{key}/surface"),
            &spec.primary,
            img_st.camera,
            img_st.pixels.as_ref(),
            false,
        );

        let k_wheel = key.clone();
        let k_drag = key.clone();
        let k_dbl = key.clone();
        let k_key = key.clone();
        let stage_cursor = if annotating {
            Cursor::Crosshair
        } else if img_st.camera.zoom > 1.01 {
            Cursor::Grab
        } else {
            Cursor::Default
        };

        let mut viewport = el()
            .key(format!("{key}/stage"))
            .role("region")
            .label(format!("Image viewer: {}", spec.title))
            .w_full()
            .h(stage_h)
            .fill(t.bg_layer_2)
            .clip_soft(0.0)
            .cursor(stage_cursor)
            .focusable(true)
            .on_wheel(move |_s: &mut State, ev: WheelEvent, tx: &mut Tx| {
                if !(ev.mods.ctrl || ev.mods.cmd) {
                    tx.live_only();
                    return false;
                }
                let factor = if ev.dy < 0.0 { 1.15 } else { 1.0 / 1.15 };
                let changed = with_image_state_mut(&k_wheel, |st| {
                    let prev_zoom = st.camera.zoom;
                    let prev_pan = st.camera.pan;
                    let prev_one = st.one_to_one;
                    let next = (prev_zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                    if (next - prev_zoom).abs() < 1e-4 && !prev_one {
                        return false;
                    }
                    st.camera = zoom_camera_at(
                        st.camera,
                        next,
                        [ev.x, ev.y],
                        stage_rect,
                        MIN_ZOOM,
                        MAX_ZOOM,
                    );
                    st.one_to_one = false;
                    (st.camera.zoom - prev_zoom).abs() >= 1e-4
                        || (st.camera.pan[0] - prev_pan[0]).abs() >= 1e-4
                        || (st.camera.pan[1] - prev_pan[1]).abs() >= 1e-4
                        || st.one_to_one != prev_one
                });
                if changed {
                    tx.instant();
                } else {
                    tx.live_only();
                }
                true
            })
            .on_key(move |_s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                if media_annotations::handle_annotation_key(&k_key, ev, tx) {
                    return true;
                }
                match &ev.key {
                    Key::Text(ch) if ch == "+" || ch == "=" => {
                        with_image_state_mut(&k_key, |st| {
                            let next = (st.camera.zoom * 1.25).min(MAX_ZOOM);
                            st.camera = zoom_camera_at(st.camera, next, stage_rect.center(), stage_rect, MIN_ZOOM, MAX_ZOOM);
                        });
                        tx.instant();
                        true
                    }
                    Key::Text(ch) if ch == "-" => {
                        with_image_state_mut(&k_key, |st| {
                            let next = (st.camera.zoom / 1.25).max(MIN_ZOOM);
                            st.camera = zoom_camera_at(st.camera, next, stage_rect.center(), stage_rect, MIN_ZOOM, MAX_ZOOM);
                        });
                        tx.instant();
                        true
                    }
                    Key::Text(ch) if ch == "0" => {
                        with_image_state_mut(&k_key, |st| {
                            st.camera = ViewerCamera::default();
                            st.one_to_one = false;
                        });
                        tx.instant();
                        true
                    }
                    _ => false,
                }
            })
            .child(surface);

        // Pan drag & double-click zoom when NOT drawing annotations.
        if !annotating {
            viewport = viewport
                .on_double_press(move |_s: &mut State, tx: &mut Tx| {
                    with_image_state_mut(&k_dbl, |st| {
                        if st.camera.zoom > 1.05 {
                            st.camera = ViewerCamera::default();
                        } else {
                            st.camera = zoom_camera_at(
                                st.camera,
                                2.0,
                                stage_rect.center(),
                                stage_rect,
                                MIN_ZOOM,
                                MAX_ZOOM,
                            );
                        }
                        st.one_to_one = false;
                    });
                    tx.instant();
                })
                .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| {
                    if drag.phase != Phase::Move {
                        tx.live_only();
                        return;
                    }
                    let local_stage = MediaRect::new(0.0, 0.0, drag.w.max(1.0), drag.h.max(1.0));
                    let changed = with_image_state_mut(&k_drag, |st| {
                        if st.camera.zoom > 1.01 {
                            let prev_pan = st.camera.pan;
                            st.camera = pan_camera_by(
                                st.camera,
                                [drag.dx * 0.12, drag.dy * 0.12],
                                local_stage,
                                MIN_ZOOM,
                                MAX_ZOOM,
                            );
                            (st.camera.pan[0] - prev_pan[0]).abs() >= 1e-4
                                || (st.camera.pan[1] - prev_pan[1]).abs() >= 1e-4
                        } else {
                            false
                        }
                    });
                    if changed {
                        tx.instant();
                    } else {
                        tx.live_only();
                    }
                });
        }

        // Annotation stroke overlay (always shown when notes exist or annotation mode is active).
        if annotating || note_count > 0 {
            viewport = viewport.child(media_annotations::view_overlay(
                s,
                cx,
                &key,
                &spec.card_id,
                ctx.session_id,
                img_st.camera,
                ctx.read_only,
                None,
            ));
        }

        // Subtle zoom pill overlay in bottom-right when zoomed > 100%
        if zoom_pct > 100 {
            viewport = viewport.child(
                el().key(format!("{key}/zoom-pill"))
                    .pin(None, None, Some(10.0), Some(10.0))
                    .px(8.0)
                    .py(3.0)
                    .radius(radius::FULL)
                    .fill(t.bg_page.alpha(0.78))
                    .border(1.0, t.border_subtle)
                    .paint_order(60)
                    .child(
                        text(format!("{zoom_pct}%"))
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            );
        }

        viewport
    };

    // ---- Caption & metadata footer ----
    let mut meta_bits: Vec<String> = Vec::new();
    if let (Some(w), Some(h)) = (spec.primary.width, spec.primary.height) {
        meta_bits.push(format!("{w}×{h}"));
    }
    if let Some(m) = img_st.fetched_mime.as_deref().or(spec.primary.mime.as_deref()) {
        meta_bits.push(m.to_owned());
    }
    if let Some(b) = img_st
        .fetched_byte_len
        .map(|n| n as u64)
        .or(spec.primary.bytes)
    {
        meta_bits.push(fmt_bytes(b));
    }

    let footer = if spec.caption.is_some() || !meta_bits.is_empty() {
        let mut f = row()
            .key(format!("{key}/footer"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(12.0)
            .py(7.0)
            .fill(t.bg_layer_1)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        if let Some(cap) = &spec.caption {
            f = f.child(
                text(cap.clone())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            );
        } else {
            f = f.child(spacer());
        }
        if !meta_bits.is_empty() {
            f = f.child(
                text(meta_bits.join(" · "))
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        Some(f)
    } else {
        None
    };

    // ---- Assemble card ----
    let border_col = if is_agent_driven {
        t.share_amber.alpha(0.75)
    } else {
        t.border_subtle
    };
    let mut card = col()
        .key(key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, border_col)
        .clip_soft(0.0)
        .child(header);

    if annotating {
        card = card.child(media_annotations::view_toolbar(s, cx, &key));
    }

    card = card.child(stage);

    if let Some(f) = footer {
        card = card.child(f);
    }

    if let Some(notes_el) = media_annotations::view_notes_footer(
        s,
        cx,
        &key,
        &spec.card_id,
        ctx.session_id,
        &spec.title,
        "image",
        ctx.read_only,
        None,
    ) {
        card = card.child(notes_el);
    }

    // Lightbox modal portal (opens when user clicks Expand or external scene sets `media_lightboxes`).
    let lb_portal = media_gallery::view_lightbox_portal(
        s,
        cx,
        &lightbox_key,
        &spec.title,
        std::slice::from_ref(&spec.primary),
    );
    card.child(lb_portal)
}
