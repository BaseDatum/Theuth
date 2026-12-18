//! 3D artifact picture preparation shared by Slack, Telegram, Signal, and WhatsApp
//! (design doc 236 §7.3, §8, §13 P5; contract §12 row P5).
//!
//! Turns a `Kind::Model` or `Kind::Scene` artifact into an upload-ready PNG image
//! plus a single-line caption (`<name> · <parts or layers> · <size>`), bounded by
//! the channel's target width/scale and the 4 MiB PNG ceiling:
//! - uses the `<stem>.preview.png` sidecar when present and valid;
//! - otherwise renders on demand via `theuth-3d` (CPU path for models, `render_scene_png`
//!   with its built-in wgpu → forma CPU fallback for scenes);
//! - downscales oversized PNGs to fit the channel width/scale and byte ceiling.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder as _, ImageFormat};
#[cfg(feature = "3d")]
use theuth_3d::limits::{HARD_MAX_PREVIEW_SIZE, MIN_PREVIEW_SIZE};
#[cfg(feature = "3d")]
use theuth_3d::{Appearance, RenderOpts};
/// `theuth_3d::limits::MIN_PREVIEW_SIZE` for builds without the 3D renderer (the lite `t`).
#[cfg(not(feature = "3d"))]
const MIN_PREVIEW_SIZE: u32 = 128;
/// `theuth_3d::limits::HARD_MAX_PREVIEW_SIZE` (desktop kernel limits) for builds without the 3D renderer.
#[cfg(not(feature = "3d"))]
const HARD_MAX_PREVIEW_SIZE: u32 = 2048;

/// Maximum encoded PNG size for channel uploads (4 MiB; design §7.3, contract §6).
pub const MAX_PNG_BYTES: usize = artifact::MAX_PNG_BYTES as usize;
/// Logical frame width for Slack in CSS px (design §7.3, `artifact::snapshot::SLACK_WIDTH`).
pub const SLACK_WIDTH: u32 = artifact::snapshot::SLACK_WIDTH;
/// Logical frame width for phone channels (Telegram, Signal, WhatsApp) in CSS px (design §7.3).
pub const PHONE_WIDTH: u32 = artifact::snapshot::PHONE_WIDTH;
/// Device-pixel ratio channels target (design §7.3, `artifact::snapshot::SCALE`).
pub const SCALE: u32 = artifact::snapshot::SCALE;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Per-channel sizing and byte ceiling for 3D artifact preview PNGs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureTarget {
    /// Target logical width in CSS px (`720` Slack, `560` Telegram/Signal/WhatsApp).
    pub width_px: u32,
    /// Device-pixel ratio (`2` per design §7.3).
    pub scale: u32,
    /// Hard maximum PNG byte length (`4 MiB`).
    pub max_bytes: usize,
}

impl PictureTarget {
    /// Slack thread upload target: 720 px wide, scale 2, ≤ 4 MiB.
    pub const SLACK: Self = Self {
        width_px: SLACK_WIDTH,
        scale: SCALE,
        max_bytes: MAX_PNG_BYTES,
    };

    /// Telegram chat upload target: 560 px wide, scale 2, ≤ 4 MiB.
    pub const TELEGRAM: Self = Self {
        width_px: PHONE_WIDTH,
        scale: SCALE,
        max_bytes: MAX_PNG_BYTES,
    };

    /// Signal chat upload target: 560 px wide, scale 2, ≤ 4 MiB.
    pub const SIGNAL: Self = Self {
        width_px: PHONE_WIDTH,
        scale: SCALE,
        max_bytes: MAX_PNG_BYTES,
    };

    /// WhatsApp chat upload target: 560 px wide, scale 2, ≤ 4 MiB.
    pub const WHATSAPP: Self = Self {
        width_px: PHONE_WIDTH,
        scale: SCALE,
        max_bytes: MAX_PNG_BYTES,
    };

    /// Maximum physical pixel width (`width_px * scale`), clamped to `[128, 2048]`.
    #[must_use]
    pub fn pixel_width(self) -> u32 {
        self.width_px
            .saturating_mul(self.scale.max(1))
            .clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE)
    }
}

/// Ready-to-send PNG image and one-line caption for a `Kind::Model` or `Kind::Scene` artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactPicture {
    /// Upload filename, always ending in `.png` (e.g. `flange.preview.png`).
    pub name: String,
    /// Always `"image/png"`.
    pub mime: String,
    /// Encoded PNG bytes, guaranteed `<= target.max_bytes` and width `<= target.pixel_width()`.
    pub bytes: Vec<u8>,
    /// Final PNG width in pixels.
    pub width: u32,
    /// Final PNG height in pixels.
    pub height: u32,
    /// One-line caption: `<name> · <parts or layers> · <size>`.
    pub caption: String,
    /// Accessible alt text (single line).
    pub alt: String,
}

/// Result of validating and (if needed) downscaling a PNG to fit [`PictureTarget`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FittedPng {
    /// Encoded PNG bytes.
    pub bytes: Vec<u8>,
    /// Final width in pixels.
    pub width: u32,
    /// Final height in pixels.
    pub height: u32,
}

/// `true` for the two 3D artifact kinds delivered as rendered preview PNGs in channels.
#[must_use]
pub const fn is_3d_artifact(kind: artifact::Kind) -> bool {
    matches!(kind, artifact::Kind::Model | artifact::Kind::Scene)
}

/// `(width, height)` parsed from a PNG's IHDR chunk, or `None` if not a valid PNG header.
#[must_use]
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let rest = bytes.strip_prefix(&PNG_MAGIC)?;
    if rest.get(4..8)? != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(rest.get(8..12)?.try_into().ok()?);
    let h = u32::from_be_bytes(rest.get(12..16)?.try_into().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// Derive a `.png` upload filename from an artifact's display filename (`flange.glb` → `flange.preview.png`).
#[must_use]
pub fn preview_filename(artifact_name: &str) -> String {
    let trimmed = artifact_name.trim();
    if trimmed.is_empty() {
        return "preview.png".to_owned();
    }
    if trimmed.to_ascii_lowercase().ends_with(".png") {
        return trimmed.to_owned();
    }
    let path = Path::new(trimmed);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("preview");
    format!("{stem}.preview.png")
}

/// Build the single-line channel caption (`<name> · <parts or layers> · <size>`).
///
/// Embedded newlines/control whitespace are collapsed so the caption is always one line.
#[must_use]
pub fn format_caption(
    kind: artifact::Kind,
    title: &str,
    name: &str,
    count: Option<usize>,
    bytes: u64,
) -> String {
    let raw_label = if !title.trim().is_empty() {
        title
    } else {
        name
    };
    let label = collapse_one_line(raw_label);
    let label = if label.is_empty() {
        match kind {
            artifact::Kind::Scene => "3D scene".to_owned(),
            _ => "3D model".to_owned(),
        }
    } else {
        label
    };
    let size = platform::fmt::bytes(bytes);
    match (kind, count) {
        (artifact::Kind::Model, Some(n)) if n > 0 => {
            let noun = if n == 1 { "part" } else { "parts" };
            format!("{label} · {n} {noun} · {size}")
        }
        (artifact::Kind::Scene, Some(n)) if n > 0 => {
            let noun = if n == 1 { "layer" } else { "layers" };
            format!("{label} · {n} {noun} · {size}")
        }
        _ => format!("{label} · {size}"),
    }
}

/// Collapse whitespace (including newlines) into single spaces for one-line captions.
fn collapse_one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extract the part count of a 3D model blob without running untrusted code.
///
/// - GLB (`glTF` binary): reads the JSON chunk and counts nodes with meshes (fallback `meshes.len()`).
/// - glTF JSON: parses JSON and counts nodes with meshes (fallback `meshes.len()`).
/// - STL (ASCII or binary): returns `Some(1)` for a single-solid mesh.
#[must_use]
pub fn model_part_count(bytes: &[u8], ext: &str) -> Option<usize> {
    let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if bytes.starts_with(b"glTF") && bytes.len() >= 20 {
        let chunk_len = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
        if &bytes[16..20] == b"JSON" {
            let json_bytes = bytes.get(20..20usize.checked_add(chunk_len)?)?;
            return gltf_json_part_count(json_bytes);
        }
    }
    if ext == "gltf" {
        return gltf_json_part_count(bytes);
    }
    if ext == "stl" && (bytes.starts_with(b"solid ") || bytes.len() >= 84) {
        return Some(1);
    }
    None
}

fn gltf_json_part_count(json_bytes: &[u8]) -> Option<usize> {
    let v: serde_json::Value = serde_json::from_slice(json_bytes).ok()?;
    if let Some(nodes) = v.get("nodes").and_then(serde_json::Value::as_array) {
        let mesh_nodes = nodes.iter().filter(|n| n.get("mesh").is_some()).count();
        if mesh_nodes > 0 {
            return Some(mesh_nodes);
        }
    }
    v.get("meshes")
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .filter(|&n| n > 0)
}

/// Extract the layer count of a `.scene3d` JSON blob.
#[must_use]
pub fn scene_layer_count(bytes: &[u8]) -> Option<usize> {
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    v.get("layers")
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .filter(|&n| n > 0)
}

/// Validate a PNG and downscale if it exceeds `target.pixel_width()` or `target.max_bytes`.
///
/// Images already within width and byte limits are returned untouched (zero re-encoding).
pub fn fit_png(png_bytes: &[u8], target: PictureTarget) -> Result<FittedPng, String> {
    let (orig_w, orig_h) =
        png_dimensions(png_bytes).ok_or_else(|| "preview is not a valid PNG".to_owned())?;
    let max_w = target.pixel_width();

    if orig_w <= max_w && png_bytes.len() <= target.max_bytes {
        return Ok(FittedPng {
            bytes: png_bytes.to_vec(),
            width: orig_w,
            height: orig_h,
        });
    }

    let img = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
        .map_err(|e| format!("decode preview PNG: {e}"))?;

    let mut cur_w = orig_w.min(max_w);
    let mut cur_h = scaled_height(orig_w, orig_h, cur_w);

    loop {
        let resized = if cur_w == img.width() && cur_h == img.height() {
            img.clone()
        } else {
            img.resize_exact(cur_w, cur_h, FilterType::Triangle)
        };
        let encoded = encode_png_best(&resized)?;
        if encoded.len() <= target.max_bytes {
            return Ok(FittedPng {
                bytes: encoded,
                width: cur_w,
                height: cur_h,
            });
        }
        if cur_w <= MIN_PREVIEW_SIZE {
            return Err(format!(
                "preview PNG ({} bytes) still exceeds {} byte channel cap at {}x{}",
                encoded.len(),
                target.max_bytes,
                cur_w,
                cur_h
            ));
        }
        cur_w = ((u64::from(cur_w) * 3) / 4).max(u64::from(MIN_PREVIEW_SIZE)) as u32;
        cur_h = scaled_height(orig_w, orig_h, cur_w);
    }
}

fn scaled_height(orig_w: u32, orig_h: u32, target_w: u32) -> u32 {
    if orig_w == 0 {
        return target_w.max(1);
    }
    ((u64::from(orig_h) * u64::from(target_w)) / u64::from(orig_w)).max(1) as u32
}

fn encode_png_best(img: &DynamicImage) -> Result<Vec<u8>, String> {
    let rgba = img.to_rgba8();
    let mut out = Cursor::new(Vec::new());
    let encoder =
        PngEncoder::new_with_quality(&mut out, CompressionType::Best, PngFilterType::Adaptive);
    encoder
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| format!("encode preview PNG: {e}"))?;
    Ok(out.into_inner())
}

/// Candidate preview sidecar paths for `a`, in preference order.
fn sidecar_candidates(a: &artifact::Artifact) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(3);
    if let Some(p) = &a.preview {
        paths.push(p.clone());
    }
    let stem_sidecar = a.path.with_extension("preview.png");
    if !paths.contains(&stem_sidecar) {
        paths.push(stem_sidecar);
    }
    let mut appended = a.path.as_os_str().to_os_string();
    appended.push(".preview.png");
    let appended = PathBuf::from(appended);
    if !paths.contains(&appended) {
        paths.push(appended);
    }
    paths
}

fn artifact_ext(a: &artifact::Artifact) -> String {
    a.path
        .extension()
        .or_else(|| Path::new(&a.name).extension())
        .and_then(|e| e.to_str())
        .unwrap_or("glb")
        .to_ascii_lowercase()
}

/// Prepare an upload-ready preview PNG + one-line caption for a `Kind::Model` or `Kind::Scene`
/// artifact, targeted to `target` (Slack 720 px, Telegram/Signal 560 px, scale 2, ≤ 4 MiB).
pub async fn prepare_artifact_picture(
    a: &artifact::Artifact,
    target: PictureTarget,
) -> Result<ArtifactPicture, String> {
    if !is_3d_artifact(a.kind) {
        return Err(format!("artifact kind {:?} is not 3D", a.kind));
    }

    // 1. Read the artifact blob if available (for part/layer metadata and on-demand render).
    let blob = tokio::fs::read(&a.path).await.ok();
    let ext = artifact_ext(a);
    let count = blob.as_deref().and_then(|b| match a.kind {
        artifact::Kind::Model => model_part_count(b, &ext),
        artifact::Kind::Scene => scene_layer_count(b),
        _ => None,
    });

    // 2. Try existing preview.png sidecar first.
    let mut raw_png: Option<Vec<u8>> = None;
    for candidate in sidecar_candidates(a) {
        if let Ok(bytes) = tokio::fs::read(&candidate).await
            && png_dimensions(&bytes).is_some()
        {
            raw_png = Some(bytes);
            break;
        }
    }

    // 3. Render on demand via theuth-3d if no valid preview sidecar exists.
    let raw_png = match raw_png {
        Some(bytes) => bytes,
        None => {
            let blob = blob.ok_or_else(|| {
                format!(
                    "artifact {} has no preview sidecar and blob is unreadable",
                    a.path.display()
                )
            })?;
            let kind = a.kind;
            let render_size = target.pixel_width();
            tokio::task::spawn_blocking(move || {
                render_missing_preview(kind, &blob, &ext, render_size)
            })
            .await
            .map_err(|e| format!("preview render task failed: {e}"))??
        }
    };

    // 4. Enforce target pixel width and ≤ 4 MiB byte ceiling.
    let fitted = tokio::task::spawn_blocking(move || fit_png(&raw_png, target))
        .await
        .map_err(|e| format!("preview fit task failed: {e}"))??;

    let size_bytes = if a.bytes > 0 {
        a.bytes
    } else {
        fitted.bytes.len() as u64
    };
    let caption = format_caption(a.kind, &a.title, &a.name, count, size_bytes);
    let name = preview_filename(&a.name);

    Ok(ArtifactPicture {
        name,
        mime: "image/png".to_owned(),
        bytes: fitted.bytes,
        width: fitted.width,
        height: fitted.height,
        alt: caption.clone(),
        caption,
    })
}

#[cfg(not(feature = "3d"))]
fn render_missing_preview(
    _kind: artifact::Kind,
    _blob: &[u8],
    _ext: &str,
    _size: u32,
) -> Result<Vec<u8>, String> {
    Err("this build has no 3D renderer and the artifact has no preview sidecar".to_owned())
}

#[cfg(feature = "3d")]
fn render_missing_preview(
    kind: artifact::Kind,
    blob: &[u8],
    ext: &str,
    size: u32,
) -> Result<Vec<u8>, String> {
    match kind {
        artifact::Kind::Model => theuth_3d::render::cpu::render_model_bytes_png(blob, ext, size)
            .map_err(|e| format!("CPU model preview render failed: {e}")),
        artifact::Kind::Scene => {
            let scene = theuth_3d::spec::parse_artifact(blob)
                .map_err(|e| format!("invalid .scene3d spec: {e}"))?;
            let png = theuth_3d::render_scene_png(
                &scene,
                RenderOpts {
                    size,
                    appearance: Appearance::Light,
                    labels: true,
                    ..RenderOpts::default()
                },
            )
            .map_err(|e| format!("scene preview render failed: {e}"))?;
            Ok(png.bytes)
        }
        other => Err(format!("unsupported 3D kind: {other:?}")),
    }
}

/// Encode a solid RGBA PNG of dimensions `w × h` (used by channel adapter tests
/// to exercise real PNG decoding and width/byte-cap downscaling without extra deps).
#[doc(hidden)]
#[must_use]
pub fn solid_png(w: u32, h: u32) -> Vec<u8> {
    let img = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        w,
        h,
        image::Rgba([40, 120, 210, 255]),
    ));
    encode_png_best(&img).expect("encode solid test PNG")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use runtime::SessionId;

    fn noisy_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = RgbaImage::new(w, h);
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        for px in img.pixels_mut() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let r = (state >> 56) as u8;
            let g = (state >> 48) as u8;
            let b = (state >> 40) as u8;
            *px = Rgba([r, g, b, 255]);
        }
        encode_png_best(&DynamicImage::ImageRgba8(img)).unwrap()
    }

    fn sample_glb(mesh_count: usize) -> Vec<u8> {
        let nodes: Vec<serde_json::Value> = (0..mesh_count)
            .map(|i| serde_json::json!({ "name": format!("part_{i}"), "mesh": i }))
            .collect();
        let meshes: Vec<serde_json::Value> = (0..mesh_count)
            .map(|i| serde_json::json!({ "name": format!("mesh_{i}") }))
            .collect();
        let mut json = serde_json::to_vec(&serde_json::json!({
            "asset": { "version": "2.0" },
            "nodes": nodes,
            "meshes": meshes,
        }))
        .unwrap();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let total_len = (12 + 8 + json.len()) as u32;
        let mut glb = Vec::with_capacity(total_len as usize);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&total_len.to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb
    }

    fn sample_scene_json(layer_count: usize) -> Vec<u8> {
        let layers: Vec<serde_json::Value> = (0..layer_count)
            .map(|i| {
                serde_json::json!({
                    "kind": "points",
                    "points": [[i as f64, 0.5, 0.0], [i as f64 + 1.0, 1.0, 0.5]],
                    "color": "#7fb2ff",
                    "size": 4
                })
            })
            .collect();
        serde_json::to_vec(&serde_json::json!({
            "v": 1,
            "title": "Residuals",
            "camera": {
                "mode": "perspective",
                "target": [0.0, 0.0, 0.0],
                "distance": 4.0,
                "yaw": 35.0,
                "pitch": 20.0,
                "fov": 45.0
            },
            "layers": layers
        }))
        .unwrap()
    }

    fn make_artifact(
        kind: artifact::Kind,
        name: &str,
        title: &str,
        path: PathBuf,
        preview: Option<PathBuf>,
        bytes: u64,
    ) -> artifact::Artifact {
        artifact::Artifact {
            id: "deadbeef01234567".into(),
            session: SessionId::new(),
            call_id: "call_3d".into(),
            name: name.into(),
            title: title.into(),
            kind,
            mime: artifact::kind::mime(kind, name),
            bytes,
            version: 1,
            path,
            source: None,
            preview,
            pages: None,
            origin: None,
            media: None,
            created_at: 0,
            rowid: None,
            project: None,
        }
    }

    #[test]
    fn channel_targets_match_design_width_scale_and_cap() {
        assert_eq!(PictureTarget::SLACK.width_px, 720);
        assert_eq!(PictureTarget::SLACK.scale, 2);
        assert_eq!(PictureTarget::SLACK.pixel_width(), 1440);
        assert_eq!(PictureTarget::SLACK.max_bytes, 4 * 1024 * 1024);

        assert_eq!(PictureTarget::TELEGRAM.width_px, 560);
        assert_eq!(PictureTarget::TELEGRAM.scale, 2);
        assert_eq!(PictureTarget::TELEGRAM.pixel_width(), 1120);
        assert_eq!(PictureTarget::TELEGRAM.max_bytes, 4 * 1024 * 1024);

        assert_eq!(PictureTarget::SIGNAL, PictureTarget::TELEGRAM);
        assert_eq!(PictureTarget::WHATSAPP, PictureTarget::TELEGRAM);
    }

    #[test]
    fn captions_are_single_line_with_parts_or_layers_and_size() {
        let model_multi = format_caption(
            artifact::Kind::Model,
            "Flange\nplate",
            "flange.glb",
            Some(4),
            36_700,
        );
        assert!(!model_multi.contains('\n'));
        assert_eq!(model_multi, "Flange plate · 4 parts · 36.7 kB");

        let model_one = format_caption(artifact::Kind::Model, "", "cube.stl", Some(1), 1_000);
        assert_eq!(model_one, "cube.stl · 1 part · 1.0 kB");

        let scene_three = format_caption(
            artifact::Kind::Scene,
            "Residuals",
            "plot.scene3d",
            Some(3),
            12_300,
        );
        assert_eq!(scene_three, "Residuals · 3 layers · 12.3 kB");

        let scene_one = format_caption(artifact::Kind::Scene, "", "plot.scene3d", Some(1), 512);
        assert_eq!(scene_one, "plot.scene3d · 1 layer · 512 B");

        let no_count = format_caption(artifact::Kind::Model, "Part", "part.3mf", None, 2_000);
        assert_eq!(no_count, "Part · 2.0 kB");
    }

    #[test]
    fn preview_filename_normalizes_extension_to_png() {
        assert_eq!(preview_filename("flange.glb"), "flange.preview.png");
        assert_eq!(preview_filename("plot.scene3d"), "plot.preview.png");
        assert_eq!(preview_filename("already.png"), "already.png");
        assert_eq!(preview_filename(""), "preview.png");
    }

    #[test]
    fn fit_png_preserves_small_and_downscales_oversized_width_and_bytes() {
        let small = solid_png(512, 512);
        let kept = fit_png(&small, PictureTarget::TELEGRAM).unwrap();
        assert_eq!(kept.bytes, small);
        assert_eq!((kept.width, kept.height), (512, 512));

        // 2048x1024 exceeds both Slack (1440) and Phone (1120).
        let wide = solid_png(2048, 1024);
        let slack_fit = fit_png(&wide, PictureTarget::SLACK).unwrap();
        assert_eq!((slack_fit.width, slack_fit.height), (1440, 720));
        assert!(slack_fit.bytes.len() <= PictureTarget::SLACK.max_bytes);

        let phone_fit = fit_png(&wide, PictureTarget::TELEGRAM).unwrap();
        assert_eq!((phone_fit.width, phone_fit.height), (1120, 560));
        assert!(phone_fit.bytes.len() <= PictureTarget::TELEGRAM.max_bytes);

        // Enforce a tight byte ceiling by iterative downscaling on incompressible noise.
        let loud = noisy_png(600, 600);
        let tight = PictureTarget {
            width_px: 560,
            scale: 2,
            max_bytes: 120_000,
        };
        assert!(loud.len() > tight.max_bytes);
        let shrunk = fit_png(&loud, tight).unwrap();
        assert!(shrunk.bytes.len() <= tight.max_bytes);
        assert!(shrunk.width < 600);
    }

    #[tokio::test]
    async fn prepare_model_uses_sidecar_and_counts_glb_parts() {
        let dir = tempfile::tempdir().unwrap();
        let glb_path = dir.path().join("flange.glb");
        let preview_path = dir.path().join("flange.preview.png");
        let glb = sample_glb(4);
        let preview = solid_png(2048, 2048);
        std::fs::write(&glb_path, &glb).unwrap();
        std::fs::write(&preview_path, &preview).unwrap();

        let art = make_artifact(
            artifact::Kind::Model,
            "flange.glb",
            "Flange",
            glb_path,
            Some(preview_path),
            36_700,
        );

        let pic = prepare_artifact_picture(&art, PictureTarget::SLACK)
            .await
            .unwrap();
        assert_eq!(pic.name, "flange.preview.png");
        assert_eq!(pic.mime, "image/png");
        assert_eq!((pic.width, pic.height), (1440, 1440));
        assert!(pic.bytes.len() <= MAX_PNG_BYTES);
        assert_eq!(pic.caption, "Flange · 4 parts · 36.7 kB");
    }

    #[tokio::test]
    async fn prepare_scene_renders_when_preview_sidecar_missing() {
        let dir = tempfile::tempdir().unwrap();
        let scene_path = dir.path().join("plot.scene3d");
        let bytes = sample_scene_json(2);
        std::fs::write(&scene_path, &bytes).unwrap();

        let art = make_artifact(
            artifact::Kind::Scene,
            "plot.scene3d",
            "Residuals",
            scene_path,
            None,
            bytes.len() as u64,
        );

        let pic = prepare_artifact_picture(&art, PictureTarget::SIGNAL)
            .await
            .unwrap();
        assert_eq!(pic.name, "plot.preview.png");
        assert_eq!(pic.mime, "image/png");
        assert!(png_dimensions(&pic.bytes).is_some());
        assert!(pic.width <= PictureTarget::SIGNAL.pixel_width());
        assert!(pic.bytes.len() <= MAX_PNG_BYTES);
        assert!(
            pic.caption.starts_with("Residuals · 2 layers · "),
            "{}",
            pic.caption
        );
    }

    #[tokio::test]
    async fn prepare_model_renders_via_cpu_when_preview_sidecar_missing() {
        let dir = tempfile::tempdir().unwrap();
        let stl_path = dir.path().join("tetra.stl");
        // Closed 4-face tetrahedron with non-zero X/Y/Z extent.
        let ascii_stl = concat!(
            "solid tetra\n",
            "facet normal 0 0 -1\nouter loop\nvertex 0 0 0\nvertex 0 1 0\nvertex 1 0 0\nendloop\nendfacet\n",
            "facet normal 0 -1 0\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 0 1\nendloop\nendfacet\n",
            "facet normal -1 0 0\nouter loop\nvertex 0 0 0\nvertex 0 0 1\nvertex 0 1 0\nendloop\nendfacet\n",
            "facet normal 1 1 1\nouter loop\nvertex 1 0 0\nvertex 0 1 0\nvertex 0 0 1\nendloop\nendfacet\n",
            "endsolid tetra\n",
        )
        .as_bytes();
        std::fs::write(&stl_path, ascii_stl).unwrap();

        let art = make_artifact(
            artifact::Kind::Model,
            "tetra.stl",
            "Tetra",
            stl_path,
            None,
            ascii_stl.len() as u64,
        );

        let pic = prepare_artifact_picture(&art, PictureTarget::TELEGRAM)
            .await
            .unwrap();
        assert_eq!(pic.name, "tetra.preview.png");
        assert_eq!(pic.mime, "image/png");
        assert!(png_dimensions(&pic.bytes).is_some());
        assert!(pic.width <= PictureTarget::TELEGRAM.pixel_width());
        assert!(pic.bytes.len() <= MAX_PNG_BYTES);
        assert!(
            pic.caption.starts_with("Tetra · 1 part · "),
            "{}",
            pic.caption
        );
    }
}
