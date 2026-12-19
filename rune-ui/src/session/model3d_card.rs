//! Port of the interactive 3D model and `.scene3d` viewer cards:
//! - `crates/desktop/ui/src/components/model3d/{Model3DStage,Model3DView,Scene3DView,fallback,camera,measure,rpc,useModel}.tsx/.ts`
//! - `crates/desktop/ui/src/components/chat/Model3dFence.tsx`
//! - `crates/desktop/ui/src/components/chat/surface/registry.tsx` (`Model3D`, `Scene3D`)
//!
//! Renders real interactive 3D geometry through SEAM D (`crate::three_d::viewer`,
//! `crate::three_d::viewer_command`, `crate::three_d::render_png`), with full toolbar
//! chrome (view presets, reset/fit, wireframe, 2-point measure + readout, labels toggle,
//! JSON source toggle, PNG screenshot capture, download/export menu, open-in-tile, and
//! fullscreen modal), Scene3D overlays (title pill, legend, continuous colorbar, hover/pick
//! readout), off-main-thread artifact resolution + bounded LRU byte cache + preview PNG
//! decoding, and React-parity loading/fallback/error states.
//!
//! Owned by lane `gaps-3d-cards`.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::f32::consts::FRAC_PI_2;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune::{
    Color, Cursor, Cx, El, Pixels, ScrollSpec, SurfaceFit, Tx, Waker, col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::rpc::METHOD_NOT_FOUND_CODE;
use crate::session::artifact_panel;
use crate::session::diagram_frame::{
    b64_decode, decode_raster_pixels, format_bytes, hash_stem, save_bytes_dialog,
};
use crate::theme::{Tok, radius, sp, text_px, text_xs, text_xs_mono, tok, weight};
use crate::three_d::{
    ModelFormat, ModelSource, ViewerCmd, ViewerEvent, ViewerSpec, render_png, viewer,
    viewer_command,
};
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogProps,
    DropdownEntry, DropdownMenuItemProps, badge, button_with, dialog_with, dropdown_menu,
    dropdown_menu_item, tooltip,
};
use crate::wire::methods;

// ---------------------------------------------------------------------------
// Constants (matching React `useModel.ts`, `Model3dFence.tsx`, `Model3DView.tsx`)
// ---------------------------------------------------------------------------

const MAX_SCENE_ITEMS: usize = 200_000;
const MODEL_CACHE_MAX_ITEMS: usize = 8;
const MODEL_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;
const PREVIEW_CACHE_MAX_ITEMS: usize = 48;
const PARSED_SCENE_CACHE_MAX_ITEMS: usize = 64;
const DEFAULT_CARD_HEIGHT: f32 = 420.0;
const MIN_CARD_HEIGHT: f32 = 160.0;
const MAX_CARD_HEIGHT: f32 = 1200.0;
const FULLSCREEN_STAGE_HEIGHT: f32 = 620.0;
const SCREENSHOT_DEFAULT_WIDTH: u32 = 1600;
const SCREENSHOT_DEFAULT_HEIGHT: u32 = 1000;

// ---------------------------------------------------------------------------
// Pure domain helpers (camera.ts, measure.ts, fallback.tsx, rpc.ts, useModel.ts)
// ---------------------------------------------------------------------------

/// Named camera view presets matching `components/model3d/camera.ts` and `catalog.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewPreset {
    Iso,
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
    Hero,
}

/// Backward-compatible alias for any caller referring to `CameraPreset`.
pub type CameraPreset = ViewPreset;

impl ViewPreset {
    /// The 7 toolbar preset buttons shown in `Model3DStage.tsx`.
    pub const TOOLBAR: [Self; 7] = [
        Self::Iso,
        Self::Front,
        Self::Back,
        Self::Left,
        Self::Right,
        Self::Top,
        Self::Bottom,
    ];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "iso" | "isometric" => Some(Self::Iso),
            "front" => Some(Self::Front),
            "back" => Some(Self::Back),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "top" => Some(Self::Top),
            "bottom" | "bot" => Some(Self::Bottom),
            "hero" => Some(Self::Hero),
            _ => None,
        }
    }

    /// Wire / `ViewerSpec.view` identifier passed to `crate::three_d`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Iso => "iso",
            Self::Front => "front",
            Self::Back => "back",
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Hero => "hero",
        }
    }

    /// Short toolbar button label matching `Model3DStage.tsx`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Iso => "Iso",
            Self::Front => "Front",
            Self::Back => "Back",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Top => "Top",
            Self::Bottom => "Bot",
            Self::Hero => "Hero",
        }
    }
}

/// Completed 2-point distance measurement matching `components/model3d/measure.ts`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measurement {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub distance: f32,
    pub dx: f32,
    pub dy: f32,
    pub dz: f32,
}

/// Stateful 2-point measure tool buffer (`0 -> 1 -> 2 -> reset to 1`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeasureState {
    pub points: Vec<[f32; 3]>,
    pub measurement: Option<Measurement>,
}

/// Compute Euclidean distance and signed axis deltas between two 3D points.
pub fn compute_measurement(a: [f32; 3], b: [f32; 3]) -> Measurement {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    let distance = (dx * dx + dy * dy + dz * dz).sqrt();
    Measurement {
        a,
        b,
        distance,
        dx,
        dy,
        dz,
    }
}

/// Push a picked 3D point into the measure state (`measure.ts::pushPoint`).
pub fn push_measure_point(state: &mut MeasureState, point: [f32; 3]) {
    if state.points.is_empty() || state.points.len() >= 2 {
        state.points.clear();
        state.points.push(point);
        state.measurement = None;
    } else {
        let a = state.points[0];
        state.points.push(point);
        state.measurement = Some(compute_measurement(a, point));
    }
}

/// Reset any active measurement points (`measure.ts::clearPoints`).
pub fn clear_measure_points(state: &mut MeasureState) {
    state.points.clear();
    state.measurement = None;
}

/// Format a distance value with adaptive precision matching `measure.ts::formatDistance`.
pub fn format_distance(d: f32, units: Option<&str>) -> String {
    let abs = d.abs();
    let num = if !d.is_finite() {
        "0".to_owned()
    } else if abs == 0.0 {
        "0".to_owned()
    } else if abs < 0.01 {
        format!("{d:.4}")
    } else if abs < 1.0 {
        format!("{d:.3}")
    } else if abs < 100.0 {
        format!("{d:.2}")
    } else {
        format!("{d:.1}")
    };
    match units.map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) => format!("{num} {u}"),
        None => num,
    }
}

/// Attempt to parse a 3D coordinate triple from `ViewerEvent::Picked(Some(payload))`.
/// Accepts JSON (`{"point":[x,y,z]}`, `{"x":..,"y":..,"z":..}`, `[x,y,z]`),
/// `point:x,y,z`, or `(x, y, z)`.
pub fn parse_picked_point(payload: &str) -> Option<[f32; 3]> {
    let s = payload.trim();
    if s.is_empty() {
        return None;
    }
    if (s.starts_with('{') || s.starts_with('['))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(s)
    {
        if let Some(arr) = val
            .as_array()
            .or_else(|| val.get("point").and_then(|v| v.as_array()))
            .or_else(|| val.get("pos").and_then(|v| v.as_array()))
            && arr.len() >= 3
        {
            let x = arr[0].as_f64()? as f32;
            let y = arr[1].as_f64()? as f32;
            let z = arr[2].as_f64()? as f32;
            if x.is_finite() && y.is_finite() && z.is_finite() {
                return Some([x, y, z]);
            }
        }
        if let Some(obj) = val.as_object() {
            let x = obj.get("x").and_then(|v| v.as_f64())? as f32;
            let y = obj.get("y").and_then(|v| v.as_f64())? as f32;
            let z = obj.get("z").and_then(|v| v.as_f64())? as f32;
            if x.is_finite() && y.is_finite() && z.is_finite() {
                return Some([x, y, z]);
            }
        }
    }

    let stripped = s
        .strip_prefix("point:")
        .or_else(|| s.strip_prefix("pt:"))
        .unwrap_or(s)
        .trim()
        .trim_start_matches(['(', '['])
        .trim_end_matches([')', ']']);
    let parts: Vec<&str> = stripped.split(',').map(str::trim).collect();
    if parts.len() == 3 {
        let x = parts[0].parse::<f32>().ok()?;
        let y = parts[1].parse::<f32>().ok()?;
        let z = parts[2].parse::<f32>().ok()?;
        if x.is_finite() && y.is_finite() && z.is_finite() {
            return Some([x, y, z]);
        }
    }
    None
}

/// Fallback classification matching `components/model3d/fallback.tsx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    WebglUnavailable,
    ContextLost,
    LoadFailed,
    ExternalAssets,
    Empty,
}

/// Decision emitted by [`decide_fallback`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackDecision {
    pub show_fallback: bool,
    pub reason: Option<FallbackReason>,
    pub message: Option<String>,
    pub can_retry: bool,
}

/// Pure decision function matching `components/model3d/fallback.tsx::decideFallback`.
pub fn decide_fallback(
    gpu_available: bool,
    context_lost: bool,
    error: Option<&str>,
    empty: bool,
) -> FallbackDecision {
    if !gpu_available {
        return FallbackDecision {
            show_fallback: true,
            reason: Some(FallbackReason::WebglUnavailable),
            message: Some("Interactive 3D rendering is unavailable on this device.".into()),
            can_retry: false,
        };
    }
    if context_lost {
        return FallbackDecision {
            show_fallback: true,
            reason: Some(FallbackReason::ContextLost),
            message: Some("The 3D graphics context was lost.".into()),
            can_retry: true,
        };
    }
    if let Some(err) = error.map(str::trim).filter(|e| !e.is_empty()) {
        let lower = err.to_ascii_lowercase();
        let is_external = lower.contains("external asset")
            || lower.contains("external buffer")
            || lower.contains("self-contained .glb");
        return FallbackDecision {
            show_fallback: true,
            reason: Some(if is_external {
                FallbackReason::ExternalAssets
            } else {
                FallbackReason::LoadFailed
            }),
            message: Some(err.to_owned()),
            can_retry: !is_external,
        };
    }
    if empty {
        return FallbackDecision {
            show_fallback: true,
            reason: Some(FallbackReason::Empty),
            message: Some("3D model contains no renderable geometry.".into()),
            can_retry: false,
        };
    }
    FallbackDecision {
        show_fallback: false,
        reason: None,
        message: None,
        can_retry: false,
    }
}

/// Derive the `.preview.png` sidecar path for a 3D model artifact (`rpc.ts::modelPreviewSidecar`).
pub fn model_preview_sidecar(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (stem, ext) = trimmed.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    match ext.to_ascii_lowercase().as_str() {
        "glb" | "gltf" | "stl" | "obj" | "ply" | "3mf" | "forma" => {
            Some(format!("{stem}.preview.png"))
        }
        _ => None,
    }
}

/// Infer [`ModelFormat`] from a file path / filename and optional MIME type.
pub fn model_format_from_path(path: &str, mime: Option<&str>) -> Option<ModelFormat> {
    if let Some((_, ext)) = path.trim().rsplit_once('.') {
        match ext.to_ascii_lowercase().as_str() {
            "glb" => return Some(ModelFormat::Glb),
            "gltf" => return Some(ModelFormat::Gltf),
            "stl" => return Some(ModelFormat::Stl),
            "obj" => return Some(ModelFormat::Obj),
            "ply" => return Some(ModelFormat::Ply),
            "forma" => return Some(ModelFormat::Forma),
            _ => {}
        }
    }
    if let Some(m) = mime.map(|s| s.trim().to_ascii_lowercase()) {
        if m.contains("gltf-binary") || m.contains("glb") {
            return Some(ModelFormat::Glb);
        }
        if m.contains("gltf+json") || m.contains("gltf") {
            return Some(ModelFormat::Gltf);
        }
        if m.contains("stl") {
            return Some(ModelFormat::Stl);
        }
        if m.contains("obj") {
            return Some(ModelFormat::Obj);
        }
        if m.contains("ply") {
            return Some(ModelFormat::Ply);
        }
        if m.contains("forma") {
            return Some(ModelFormat::Forma);
        }
    }
    None
}

fn format_badge_label(fmt: ModelFormat) -> &'static str {
    match fmt {
        ModelFormat::Glb => "GLB",
        ModelFormat::Gltf => "GLTF",
        ModelFormat::Stl => "STL",
        ModelFormat::Obj => "OBJ",
        ModelFormat::Ply => "PLY",
        ModelFormat::Forma => "FORMA",
    }
}

fn format_file_ext(fmt: ModelFormat) -> &'static str {
    match fmt {
        ModelFormat::Glb => "glb",
        ModelFormat::Gltf => "gltf",
        ModelFormat::Stl => "stl",
        ModelFormat::Obj => "obj",
        ModelFormat::Ply => "ply",
        ModelFormat::Forma => "forma",
    }
}

/// Scan `.gltf` JSON for external `buffers[].uri` or `images[].uri` references
/// (exact port of `useModel.ts::findExternalGltfRefs`). Returns empty for binary GLB.
pub fn find_external_gltf_refs(bytes: &[u8]) -> Vec<String> {
    // Binary GLB starts with ASCII "glTF" (0x46546C67 little-endian).
    if bytes.len() >= 4 && &bytes[..4] == b"glTF" {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let trimmed = text.trim_start();
    if !trimmed.starts_with('{') {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for section in ["buffers", "images"] {
        if let Some(arr) = val.get(section).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(uri) = item.get("uri").and_then(|v| v.as_str()) {
                    let u = uri.trim();
                    if !u.is_empty() && !u.to_ascii_lowercase().starts_with("data:") {
                        out.push(u.to_owned());
                    }
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// `.scene3d` validation, summary, legend, and colorbar extraction (memoized)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Scene3dLegendItem {
    pub label: String,
    pub color: Option<Color>,
    pub palette_idx: usize,
}

#[derive(Clone, Debug)]
pub struct Scene3dColorbar {
    pub min: f32,
    pub max: f32,
    pub ramp: String,
    pub label: Option<String>,
    pub units: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Scene3dInfo {
    pub title: Option<String>,
    pub summary_line: String,
    pub units: String,
    pub layer_count: usize,
    pub legend_items: Vec<Scene3dLegendItem>,
    pub colorbar: Option<Scene3dColorbar>,
    pub has_labels: bool,
    pub default_view: Option<ViewPreset>,
}

/// Parse a `#rgb` or `#rrggbb` hex string from a `.scene3d` spec into a [`Color`].
fn parse_hex_color(raw: &str) -> Option<Color> {
    let hex = raw.trim().strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
            let rgb = (((r * 17) as u32) << 16) | (((g * 17) as u32) << 8) | ((b * 17) as u32);
            Some(Color::srgb(rgb))
        }
        6 => {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            Some(Color::srgb(rgb))
        }
        8 => {
            let rgb = u32::from_str_radix(&hex[0..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(Color::srgb(rgb).alpha(a as f32 / 255.0))
        }
        _ => None,
    }
}

/// Validate a parsed `.scene3d` JSON spec and extract UI overlay metadata
/// (mirrors `Model3dFence.tsx` + `Scene3DView.tsx`).
pub fn validate_scene3d_spec(val: &serde_json::Value) -> Result<Scene3dInfo, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "3D scene spec must be a JSON object.".to_owned())?;

    if let Some(ver) = obj.get("version") {
        let Some(v) = ver.as_u64() else {
            return Err("3D scene `version` must be an integer (expected 1).".into());
        };
        if v != 1 {
            return Err(format!("Unsupported 3D scene schema version: {v} (expected 1)."));
        }
    }

    let layers = obj
        .get("layers")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "3D scene requires a `layers` array.".to_owned())?;

    if layers.is_empty() {
        return Err("3D scene `layers` array must not be empty.".into());
    }

    let title = obj
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let units = obj
        .get("units")
        .and_then(|v| v.as_str())
        .or_else(|| {
            obj.get("axes")
                .and_then(|a| a.get("units"))
                .and_then(|v| v.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned();

    let default_view = obj
        .get("view")
        .and_then(|v| v.as_str())
        .or_else(|| {
            obj.get("camera")
                .and_then(|c| c.get("preset"))
                .and_then(|v| v.as_str())
        })
        .and_then(ViewPreset::parse);

    let mut total_items: usize = 0;
    let mut point_count: usize = 0;
    let mut line_count: usize = 0;
    let mut tri_count: usize = 0;
    let mut vector_count: usize = 0;
    let mut voxel_count: usize = 0;
    let mut has_labels = false;
    let mut derived_legend: Vec<Scene3dLegendItem> = Vec::new();
    let mut derived_colorbar: Option<Scene3dColorbar> = None;

    for (idx, layer) in layers.iter().enumerate() {
        let Some(lo) = layer.as_object() else {
            return Err(format!("Layer #{idx} must be a JSON object."));
        };
        let kind = lo
            .get("kind")
            .or_else(|| lo.get("type"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if kind.is_empty() {
            return Err(format!("Layer #{idx} is missing a `kind` field."));
        }

        let count_in_layer = match kind.as_str() {
            "points" | "scatter" | "spheres" => {
                let n = lo
                    .get("positions")
                    .or_else(|| lo.get("points"))
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                point_count = point_count.saturating_add(n);
                n
            }
            "lines" | "polyline" | "curve" | "segments" => {
                let n = lo
                    .get("points")
                    .or_else(|| lo.get("positions"))
                    .or_else(|| lo.get("segments"))
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                line_count = line_count.saturating_add(n);
                n
            }
            "mesh" | "isosurface" => {
                let faces = lo
                    .get("indices")
                    .or_else(|| lo.get("faces"))
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        if a.first().is_some_and(|v| v.is_array()) {
                            a.len()
                        } else {
                            a.len() / 3
                        }
                    })
                    .unwrap_or(0);
                let verts = lo
                    .get("vertices")
                    .or_else(|| lo.get("positions"))
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                let n = faces.max(verts);
                tri_count = tri_count.saturating_add(faces);
                n
            }
            "surface" | "grid_surface" => {
                let rows = lo
                    .get("z")
                    .or_else(|| lo.get("values"))
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                let cols = lo
                    .get("z")
                    .or_else(|| lo.get("values"))
                    .and_then(|v| v.as_array())
                    .and_then(|r| r.first())
                    .and_then(|c| c.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                let quads = rows.saturating_sub(1).saturating_mul(cols.saturating_sub(1));
                tri_count = tri_count.saturating_add(quads.saturating_mul(2));
                rows.saturating_mul(cols.max(1))
            }
            "vectors" | "arrows" | "quiver" => {
                let n = lo
                    .get("origins")
                    .or_else(|| lo.get("vectors"))
                    .or_else(|| lo.get("positions"))
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                vector_count = vector_count.saturating_add(n);
                n
            }
            "voxels" | "boxes" => {
                let n = lo
                    .get("cells")
                    .or_else(|| lo.get("voxels"))
                    .or_else(|| lo.get("boxes"))
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                voxel_count = voxel_count.saturating_add(n);
                n
            }
            "labels" | "annotations" => {
                has_labels = true;
                lo.get("items")
                    .or_else(|| lo.get("labels"))
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0)
            }
            _ => 1,
        };

        if lo.get("labels").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty()) {
            has_labels = true;
        }

        total_items = total_items.saturating_add(count_in_layer);
        if total_items > MAX_SCENE_ITEMS {
            return Err(format!(
                "3D scene exceeds item limit ({total_items} > {MAX_SCENE_ITEMS})."
            ));
        }

        if let Some(lbl) = lo
            .get("label")
            .or_else(|| lo.get("name"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let explicit_color = lo
                .get("color")
                .and_then(|v| v.as_str())
                .and_then(parse_hex_color);
            derived_legend.push(Scene3dLegendItem {
                label: lbl.to_owned(),
                color: explicit_color,
                palette_idx: idx,
            });
        }

        if derived_colorbar.is_none()
            && let Some(ramp) = lo
                .get("colorMap")
                .or_else(|| lo.get("colormap"))
                .or_else(|| lo.get("ramp"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let (min, max) = extract_domain(lo);
            let label = lo
                .get("colorLabel")
                .or_else(|| lo.get("label"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            derived_colorbar = Some(Scene3dColorbar {
                min,
                max,
                ramp: ramp.to_ascii_lowercase(),
                label,
                units: (!units.is_empty()).then(|| units.clone()),
            });
        }
    }

    if obj
        .get("annotations")
        .or_else(|| obj.get("labels"))
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
    {
        has_labels = true;
    }

    // Explicit top-level legend overrides derived legend.
    let legend_items = if let Some(leg_items) = obj
        .get("legend")
        .and_then(|l| l.get("items").or(Some(l)))
        .and_then(|v| v.as_array())
    {
        leg_items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let io = item.as_object()?;
                let label = io.get("label").and_then(|v| v.as_str())?.trim();
                if label.is_empty() {
                    return None;
                }
                let color = io
                    .get("color")
                    .and_then(|v| v.as_str())
                    .and_then(parse_hex_color);
                Some(Scene3dLegendItem {
                    label: label.to_owned(),
                    color,
                    palette_idx: i,
                })
            })
            .collect()
    } else if obj
        .get("legend")
        .and_then(|v| v.as_bool())
        .is_some_and(|show| !show)
    {
        Vec::new()
    } else {
        derived_legend
    };

    // Explicit top-level colorbar overrides derived colorbar.
    let colorbar = if let Some(cb) = obj.get("colorbar").and_then(|v| v.as_object()) {
        let min = cb.get("min").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
        let max = cb.get("max").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
        let ramp = cb
            .get("ramp")
            .or_else(|| cb.get("colorMap"))
            .or_else(|| cb.get("colormap"))
            .and_then(|v| v.as_str())
            .unwrap_or("viridis")
            .trim()
            .to_ascii_lowercase();
        let label = cb
            .get("label")
            .or_else(|| cb.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let cb_units = cb
            .get("units")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| (!units.is_empty()).then(|| units.clone()));
        Some(Scene3dColorbar {
            min,
            max,
            ramp,
            label,
            units: cb_units,
        })
    } else {
        derived_colorbar
    };

    let summary_line = scene_summary_line(
        layers.len(),
        point_count,
        line_count,
        tri_count,
        vector_count,
        voxel_count,
    );

    Ok(Scene3dInfo {
        title,
        summary_line,
        units,
        layer_count: layers.len(),
        legend_items,
        colorbar,
        has_labels,
        default_view,
    })
}

fn extract_domain(lo: &serde_json::Map<String, serde_json::Value>) -> (f32, f32) {
    if let Some(arr) = lo
        .get("domain")
        .or_else(|| lo.get("range"))
        .and_then(|v| v.as_array())
        && arr.len() >= 2
        && let (Some(lo_v), Some(hi_v)) = (arr[0].as_f64(), arr[1].as_f64())
    {
        return (lo_v as f32, hi_v as f32);
    }
    if let (Some(lo_v), Some(hi_v)) = (
        lo.get("min").and_then(|v| v.as_f64()),
        lo.get("max").and_then(|v| v.as_f64()),
    ) {
        return (lo_v as f32, hi_v as f32);
    }
    if let Some(vals) = lo.get("values").and_then(|v| v.as_array()) {
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for v in vals {
            if let Some(n) = v.as_f64() {
                let f = n as f32;
                if f.is_finite() {
                    min = min.min(f);
                    max = max.max(f);
                }
            }
        }
        if min.is_finite() && max.is_finite() {
            return (min, max);
        }
    }
    (0.0, 1.0)
}

/// Build the concise scene summary string matching `Model3dFence.tsx`.
pub fn scene_summary_line(
    layer_count: usize,
    points: usize,
    lines: usize,
    triangles: usize,
    vectors: usize,
    voxels: usize,
) -> String {
    let mut parts = vec![if layer_count == 1 {
        "1 layer".to_owned()
    } else {
        format!("{layer_count} layers")
    }];
    if points > 0 {
        parts.push(format!("{} pts", format_count(points as u64)));
    }
    if triangles > 0 {
        parts.push(format!("{} tris", format_count(triangles as u64)));
    }
    if lines > 0 {
        parts.push(format!("{} verts", format_count(lines as u64)));
    }
    if vectors > 0 {
        parts.push(format!("{} vecs", format_count(vectors as u64)));
    }
    if voxels > 0 {
        parts.push(format!("{} voxels", format_count(voxels as u64)));
    }
    parts.join(" · ")
}

/// Parse and validate a raw `.scene3d` JSON string.
pub fn parse_scene3d_json(raw: &str) -> Result<(serde_json::Value, Scene3dInfo), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty 3D scene block.".into());
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("Invalid JSON: {e}"))?;
    let info = validate_scene3d_spec(&val)?;
    Ok((val, info))
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

type CachedSceneParse = Result<(Arc<serde_json::Value>, Scene3dInfo), String>;

fn parsed_scene_cache() -> &'static Mutex<HashMap<u64, CachedSceneParse>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, CachedSceneParse>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Memoized `.scene3d` parser so `view()` never re-parses large JSON every frame.
fn parse_scene3d_cached(raw: &str) -> CachedSceneParse {
    let key = hash_str(raw);
    if let Ok(map) = parsed_scene_cache().lock()
        && let Some(hit) = map.get(&key)
    {
        return hit.clone();
    }
    let parsed = parse_scene3d_json(raw).map(|(v, info)| (Arc::new(v), info));
    if let Ok(mut map) = parsed_scene_cache().lock() {
        if map.len() >= PARSED_SCENE_CACHE_MAX_ITEMS {
            map.clear();
        }
        map.insert(key, parsed.clone());
    }
    parsed
}

// ---------------------------------------------------------------------------
// Off-main-thread waker, job queue, bounded LRU byte cache & preview cache
// ---------------------------------------------------------------------------

static DIRTY: AtomicBool = AtomicBool::new(false);
static CARD_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static IN_FLIGHT_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Monotonic revision counter bumped when 3D card state or background model/preview loads change.
pub fn revision() -> u64 {
    CARD_REVISION.load(Ordering::Relaxed)
}

fn waker_slot() -> &'static Mutex<Option<Waker>> {
    static SLOT: OnceLock<Mutex<Option<Waker>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Register the Rune event-loop waker from `app::setup` so off-thread decodes
/// and offscreen PNG renders wake the UI immediately with zero idle polling.
pub fn set_waker(waker: Waker) {
    if let Ok(mut slot) = waker_slot().lock() {
        *slot = Some(waker);
    }
}

fn notify_ui() {
    DIRTY.store(true, Ordering::Release);
    if let Ok(slot) = waker_slot().lock()
        && let Some(waker) = slot.as_ref()
    {
        waker();
    }
}

fn has_waker() -> bool {
    waker_slot()
        .lock()
        .ok()
        .is_some_and(|slot| slot.is_some())
}

enum BackgroundJob {
    ModelDecoded {
        cache_key: String,
        resolved_path: String,
        resolved_name: String,
        preview_path: Option<String>,
        format: ModelFormat,
        result: Result<Arc<[u8]>, (String, bool)>,
    },
    PreviewDecoded {
        path: String,
        pixels: Option<Pixels>,
    },
    ScreenshotReady {
        card_key: String,
        filename: String,
        png: Vec<u8>,
    },
    ScreenshotFailed {
        card_key: String,
        message: String,
    },
}

fn pending_jobs() -> &'static Mutex<Vec<BackgroundJob>> {
    static JOBS: OnceLock<Mutex<Vec<BackgroundJob>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(Vec::new()))
}

fn push_job(job: BackgroundJob) {
    if let Ok(mut q) = pending_jobs().lock() {
        q.push(job);
    }
    notify_ui();
}

#[derive(Clone, Debug)]
struct CachedModelBytes {
    data: Arc<[u8]>,
    format: ModelFormat,
    resolved_path: String,
    resolved_name: String,
    preview_path: Option<String>,
}

/// Bounded LRU model cache matching `useModel.ts` (8 items, 128 MiB cap).
struct ModelLruCache {
    order: VecDeque<String>,
    entries: HashMap<String, CachedModelBytes>,
    total_bytes: usize,
}

impl ModelLruCache {
    fn new() -> Self {
        Self {
            order: VecDeque::new(),
            entries: HashMap::new(),
            total_bytes: 0,
        }
    }

    fn get(&mut self, key: &str) -> Option<CachedModelBytes> {
        let hit = self.entries.get(key).cloned()?;
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.to_owned());
        Some(hit)
    }

    fn insert(&mut self, key: String, entry: CachedModelBytes) {
        let new_len = entry.data.len();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while !self.order.is_empty()
            && (self.entries.len() >= MODEL_CACHE_MAX_ITEMS
                || self.total_bytes.saturating_add(new_len) > MODEL_CACHE_MAX_BYTES)
        {
            if let Some(oldest) = self.order.pop_front()
                && let Some(evicted) = self.entries.remove(&oldest)
            {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.data.len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(new_len);
        self.order.push_back(key.clone());
        self.entries.insert(key, entry);
    }

    fn remove(&mut self, key: &str) {
        if let Some(old) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
        }
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
    }
}

fn model_lru() -> &'static Mutex<ModelLruCache> {
    static CACHE: OnceLock<Mutex<ModelLruCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ModelLruCache::new()))
}

#[derive(Clone, Debug)]
enum ModelLoadState {
    Resolving,
    Fetching {
        resolved_path: String,
        resolved_name: String,
        preview_path: Option<String>,
    },
    Decoding {
        resolved_path: String,
        resolved_name: String,
        preview_path: Option<String>,
    },
    Ready(CachedModelBytes),
    Error {
        message: String,
        external_assets: bool,
        preview_path: Option<String>,
    },
}

fn model_loads() -> &'static Mutex<HashMap<String, ModelLoadState>> {
    static MAP: OnceLock<Mutex<HashMap<String, ModelLoadState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug)]
enum PreviewEntry {
    Loading,
    Ready(Pixels),
    Unavailable,
}

fn preview_cache() -> &'static Mutex<HashMap<String, PreviewEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, PreviewEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Per-card interactive UI state (view preset, wireframe, measure, overlays, stage events).
#[derive(Clone, Debug)]
struct CardState {
    initialized: bool,
    preset: Option<ViewPreset>,
    wireframe: bool,
    measure: bool,
    measure_state: MeasureState,
    show_labels: bool,
    show_source: bool,
    expanded_inline: bool,
    show_error_json: bool,
    loaded_triangles: Option<u64>,
    loaded_bounds: Option<[f32; 6]>,
    stage_error: Option<String>,
    picked_label: Option<String>,
    capturing_png: bool,
    status_notice: Option<String>,
}

impl Default for CardState {
    fn default() -> Self {
        Self {
            initialized: false,
            preset: Some(ViewPreset::Iso),
            wireframe: false,
            measure: false,
            measure_state: MeasureState::default(),
            show_labels: true,
            show_source: false,
            expanded_inline: false,
            show_error_json: false,
            loaded_triangles: None,
            loaded_bounds: None,
            stage_error: None,
            picked_label: None,
            capturing_png: false,
            status_notice: None,
        }
    }
}

fn card_store() -> &'static Mutex<HashMap<String, CardState>> {
    static MAP: OnceLock<Mutex<HashMap<String, CardState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ensure_card_state(
    key: &str,
    init_preset: Option<ViewPreset>,
    init_wireframe: bool,
    init_measure: bool,
) -> CardState {
    if let Ok(mut map) = card_store().lock() {
        let entry = map.entry(key.to_owned()).or_default();
        if !entry.initialized {
            entry.initialized = true;
            entry.preset = Some(init_preset.unwrap_or(ViewPreset::Iso));
            entry.wireframe = init_wireframe;
            entry.measure = init_measure;
        }
        return entry.clone();
    }
    CardState::default()
}

fn update_card(key: &str, f: impl FnOnce(&mut CardState)) {
    if let Ok(mut map) = card_store().lock() {
        let entry = map.entry(key.to_owned()).or_default();
        entry.initialized = true;
        f(entry);
        CARD_REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Called from `session::poll` each frame/wake.
/// Returns `true` ONLY when visible state actually changed (fast-path atomic check when idle).
pub fn poll(_s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let had_dirty = DIRTY.swap(false, Ordering::AcqRel);
    let mut changed = false;

    if had_dirty {
        let jobs: Vec<BackgroundJob> = pending_jobs()
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();

        for job in jobs {
            changed = true;
            match job {
                BackgroundJob::ModelDecoded {
                    cache_key,
                    resolved_path,
                    resolved_name,
                    preview_path,
                    format,
                    result,
                } => match result {
                    Ok(data) => {
                        let cached = CachedModelBytes {
                            data,
                            format,
                            resolved_path,
                            resolved_name,
                            preview_path,
                        };
                        if let Ok(mut lru) = model_lru().lock() {
                            lru.insert(cache_key.clone(), cached.clone());
                        }
                        if let Ok(mut loads) = model_loads().lock() {
                            loads.insert(cache_key, ModelLoadState::Ready(cached));
                        }
                    }
                    Err((message, external_assets)) => {
                        if let Ok(mut loads) = model_loads().lock() {
                            loads.insert(
                                cache_key,
                                ModelLoadState::Error {
                                    message,
                                    external_assets,
                                    preview_path,
                                },
                            );
                        }
                    }
                },
                BackgroundJob::PreviewDecoded { path, pixels } => {
                    if let Ok(mut map) = preview_cache().lock() {
                        if map.len() >= PREVIEW_CACHE_MAX_ITEMS {
                            map.clear();
                        }
                        map.insert(
                            path,
                            match pixels {
                                Some(px) => PreviewEntry::Ready(px),
                                None => PreviewEntry::Unavailable,
                            },
                        );
                    }
                }
                BackgroundJob::ScreenshotReady {
                    card_key,
                    filename,
                    png,
                } => {
                    update_card(&card_key, |c| {
                        c.capturing_png = false;
                        c.status_notice = None;
                    });
                    save_bytes_dialog(tx, &filename, "PNG image", "png", png);
                }
                BackgroundJob::ScreenshotFailed { card_key, message } => {
                    update_card(&card_key, |c| {
                        c.capturing_png = false;
                        c.status_notice = Some(format!("Screenshot failed: {message}"));
                    });
                }
            }
        }
    }

    // Fallback wake only while a worker is actively running AND no Waker was wired via `set_waker`.
    if IN_FLIGHT_WORKERS.load(Ordering::Relaxed) > 0 && !has_waker() {
        tx.wake_after(Duration::from_millis(60));
    }

    if changed {
        CARD_REVISION.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

// ---------------------------------------------------------------------------
// Artifact resolution & off-main-thread fetch/decode pipeline (`rpc.ts`, `useModel.ts`)
// ---------------------------------------------------------------------------

fn model_cache_key(session_id: &str, artifact_ref: &str) -> String {
    format!("{session_id}::{artifact_ref}")
}

/// Pre-populate the in-memory 3D model byte cache for headless/fixture scenes (zero network I/O).
pub fn seed_fixture_bytes(
    session_id: &str,
    artifact_ref: &str,
    format: ModelFormat,
    resolved_name: &str,
    bytes: Vec<u8>,
) {
    let key = model_cache_key(session_id, artifact_ref);
    let cached = CachedModelBytes {
        data: Arc::from(bytes.into_boxed_slice()),
        format,
        resolved_path: artifact_ref.to_owned(),
        resolved_name: resolved_name.to_owned(),
        preview_path: None,
    };
    if let Ok(mut lru) = model_lru().lock() {
        lru.insert(key.clone(), cached.clone());
    }
    if let Ok(mut map) = model_loads().lock() {
        map.insert(key, ModelLoadState::Ready(cached));
    }
}

fn looks_like_direct_path(r: &str) -> bool {
    let t = r.trim();
    t.contains('/') || t.contains('\\') || model_format_from_path(t, None).is_some()
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Fast-path lookup in already-loaded session entries before hitting `GetArtifact` RPC.
fn lookup_in_session(
    s: &State,
    session_id: &str,
    artifact_ref: &str,
) -> Option<(String, String, Option<String>, Option<String>)> {
    let slice = s.session.slices.get(session_id)?;
    let mut best: Option<(u32, String, String, Option<String>, Option<String>)> = None;
    for entry in &slice.entries {
        if entry.removed {
            continue;
        }
        let Some(meta) = artifact_panel::extract_artifact_meta(entry) else {
            continue;
        };
        let path_match = meta.path.as_deref() == Some(artifact_ref);
        let id_match = meta.id == artifact_ref || meta.call_id == artifact_ref;
        let name_match = meta.name == artifact_ref;
        if path_match || id_match || name_match {
            let resolved_path = meta
                .path
                .clone()
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| meta.id.clone());
            let preview = meta
                .preview
                .clone()
                .or_else(|| model_preview_sidecar(&resolved_path));
            let replace = best
                .as_ref()
                .is_none_or(|(ver, _, _, _, _)| meta.version >= *ver);
            if replace {
                best = Some((
                    meta.version,
                    resolved_path,
                    meta.name,
                    preview,
                    Some(meta.mime),
                ));
            }
        }
    }
    best.map(|(_, path, name, preview, mime)| (path, name, preview, mime))
}

/// Begin resolving and fetching a 3D model artifact if not already cached or in flight.
fn ensure_model_loaded(
    s: &State,
    session_id: &str,
    artifact_ref: &str,
    explicit_name: Option<&str>,
    explicit_preview: Option<&str>,
) -> ModelLoadState {
    let ref_trimmed = artifact_ref.trim();
    if ref_trimmed.is_empty() {
        return ModelLoadState::Error {
            message: "Missing 3D model artifact reference.".into(),
            external_assets: false,
            preview_path: explicit_preview.map(str::to_owned),
        };
    }

    let ckey = model_cache_key(session_id, ref_trimmed);

    // 1. Check bounded LRU first (fast hit).
    if let Ok(mut lru) = model_lru().lock()
        && let Some(hit) = lru.get(&ckey)
    {
        return ModelLoadState::Ready(hit);
    }

    // 2. Check active load state map.
    if let Ok(mut loads) = model_loads().lock() {
        if let Some(existing) = loads.get(&ckey) {
            return existing.clone();
        }
        loads.insert(ckey.clone(), ModelLoadState::Resolving);
    }

    let sid_opt = (!session_id.is_empty()).then(|| session_id.to_owned());

    // 3. Fast path: resolve from already-loaded session slice or direct path.
    if let Some((path, name, preview, mime)) = lookup_in_session(s, session_id, ref_trimmed) {
        let preview = explicit_preview.map(str::to_owned).or(preview);
        let display_name = explicit_name
            .filter(|n| !n.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or(name);
        start_fetch_model_bytes(
            &s.rpc,
            ckey,
            path.clone(),
            display_name.clone(),
            preview.clone(),
            mime,
            sid_opt,
        );
        return ModelLoadState::Fetching {
            resolved_path: path,
            resolved_name: display_name,
            preview_path: preview,
        };
    }

    if looks_like_direct_path(ref_trimmed) {
        let path = ref_trimmed.to_owned();
        let display_name = explicit_name
            .filter(|n| !n.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| basename(&path).to_owned());
        let preview = explicit_preview
            .map(str::to_owned)
            .or_else(|| model_preview_sidecar(&path));
        start_fetch_model_bytes(
            &s.rpc,
            ckey,
            path.clone(),
            display_name.clone(),
            preview.clone(),
            None,
            sid_opt,
        );
        return ModelLoadState::Fetching {
            resolved_path: path,
            resolved_name: display_name,
            preview_path: preview,
        };
    }

    // 4. Slow path: resolve via `GetArtifact`, falling back to `ListArtifacts` (`rpc.ts::resolveModelRef`).
    let ref_owned = ref_trimmed.to_owned();
    let explicit_name_owned = explicit_name
        .filter(|n| !n.trim().is_empty())
        .map(str::to_owned);
    let explicit_preview_owned = explicit_preview.map(str::to_owned);
    let ckey_cb = ckey.clone();
    let sid_cb = sid_opt.clone();

    s.rpc.call::<methods::GetArtifact>(
        (ref_owned.clone(), sid_opt),
        move |st, res, _tx| match res {
            Ok(art) => {
                let path = if art.path.is_empty() {
                    art.id.clone()
                } else {
                    art.path.clone()
                };
                let name = explicit_name_owned
                    .clone()
                    .unwrap_or_else(|| art.name.clone());
                let preview = explicit_preview_owned
                    .clone()
                    .or(art.preview.clone())
                    .or_else(|| model_preview_sidecar(&path));
                start_fetch_model_bytes(
                    &st.rpc,
                    ckey_cb,
                    path,
                    name,
                    preview,
                    Some(art.mime),
                    sid_cb,
                );
            }
            Err(_) => {
                let ref_list = ref_owned.clone();
                let name_list = explicit_name_owned.clone();
                let prev_list = explicit_preview_owned.clone();
                let ckey_list = ckey_cb.clone();
                let sid_list = sid_cb.clone();
                st.rpc.call::<methods::ListArtifacts>(
                    (sid_cb, None, Some(200), None, None),
                    move |st2, list_res, _tx2| match list_res {
                        Ok(list) => {
                            let matched = list.into_iter().find(|a| {
                                a.id == ref_list
                                    || a.call_id == ref_list
                                    || a.path == ref_list
                                    || a.name == ref_list
                            });
                            if let Some(art) = matched {
                                let path = if art.path.is_empty() {
                                    art.id.clone()
                                } else {
                                    art.path.clone()
                                };
                                let name = name_list.unwrap_or(art.name);
                                let preview = prev_list
                                    .or(art.preview)
                                    .or_else(|| model_preview_sidecar(&path));
                                start_fetch_model_bytes(
                                    &st2.rpc,
                                    ckey_list,
                                    path,
                                    name,
                                    preview,
                                    Some(art.mime),
                                    sid_list,
                                );
                            } else if let Ok(mut loads) = model_loads().lock() {
                                loads.insert(
                                    ckey_list,
                                    ModelLoadState::Error {
                                        message: format!("3D artifact not found: {ref_list}"),
                                        external_assets: false,
                                        preview_path: prev_list,
                                    },
                                );
                            }
                        }
                        Err(err) => {
                            if let Ok(mut loads) = model_loads().lock() {
                                loads.insert(
                                    ckey_list,
                                    ModelLoadState::Error {
                                        message: format!("Failed to resolve 3D artifact: {err}"),
                                        external_assets: false,
                                        preview_path: prev_list,
                                    },
                                );
                            }
                        }
                    },
                );
            }
        },
    );

    ModelLoadState::Resolving
}

fn start_fetch_model_bytes(
    rpc: &crate::rpc::Rpc,
    cache_key: String,
    resolved_path: String,
    resolved_name: String,
    preview_path: Option<String>,
    hint_mime: Option<String>,
    sid_opt: Option<String>,
) {
    if let Ok(mut loads) = model_loads().lock() {
        loads.insert(
            cache_key.clone(),
            ModelLoadState::Fetching {
                resolved_path: resolved_path.clone(),
                resolved_name: resolved_name.clone(),
                preview_path: preview_path.clone(),
            },
        );
    }

    let ckey_cb = cache_key.clone();
    let path_cb = resolved_path.clone();
    let name_cb = resolved_name.clone();
    let prev_cb = preview_path.clone();
    let mime_cb = hint_mime.clone();
    let sid_fb = sid_opt.clone();

    rpc.call::<methods::ArtifactBytes>((resolved_path, sid_opt), move |st, res, _tx| match res {
        Ok(payload) => {
            let mime = if payload.mime.is_empty() {
                mime_cb
            } else {
                Some(payload.mime)
            };
            spawn_decode_model_bytes(ckey_cb, path_cb, name_cb, prev_cb, mime, payload.bytes);
        }
        Err(err) if err.code == METHOD_NOT_FOUND_CODE => {
            let ckey_fb = ckey_cb.clone();
            let path_fb = path_cb.clone();
            let name_fb = name_cb.clone();
            let prev_fb = prev_cb.clone();
            let mime_fb = mime_cb.clone();
            st.rpc.call::<methods::GetAttachment>(
                (path_cb, sid_fb),
                move |_st2, att_res, _tx2| match att_res {
                    Ok(b64) => {
                        spawn_decode_model_bytes(ckey_fb, path_fb, name_fb, prev_fb, mime_fb, b64);
                    }
                    Err(err2) => {
                        if let Ok(mut loads) = model_loads().lock() {
                            loads.insert(
                                ckey_fb,
                                ModelLoadState::Error {
                                    message: format!("Failed to fetch 3D artifact: {err2}"),
                                    external_assets: false,
                                    preview_path: prev_fb,
                                },
                            );
                        }
                    }
                },
            );
        }
        Err(err) => {
            if let Ok(mut loads) = model_loads().lock() {
                loads.insert(
                    ckey_cb,
                    ModelLoadState::Error {
                        message: format!("Failed to fetch 3D artifact: {err}"),
                        external_assets: false,
                        preview_path: prev_cb,
                    },
                );
            }
        }
    });
}

fn spawn_decode_model_bytes(
    cache_key: String,
    resolved_path: String,
    resolved_name: String,
    preview_path: Option<String>,
    mime: Option<String>,
    b64_payload: String,
) {
    if let Ok(mut loads) = model_loads().lock() {
        loads.insert(
            cache_key.clone(),
            ModelLoadState::Decoding {
                resolved_path: resolved_path.clone(),
                resolved_name: resolved_name.clone(),
                preview_path: preview_path.clone(),
            },
        );
    }

    IN_FLIGHT_WORKERS.fetch_add(1, Ordering::AcqRel);
    std::thread::spawn(move || {
        let format = model_format_from_path(&resolved_path, mime.as_deref())
            .or_else(|| model_format_from_path(&resolved_name, mime.as_deref()))
            .unwrap_or(ModelFormat::Glb);

        let result = match b64_decode(&b64_payload) {
            Some(raw) if !raw.is_empty() => {
                if format == ModelFormat::Gltf {
                    let ext_refs = find_external_gltf_refs(&raw);
                    if !ext_refs.is_empty() {
                        Err((
                            format!(
                                "External assets ({}) are not supported inline; export as a self-contained .glb file.",
                                ext_refs.join(", ")
                            ),
                            true,
                        ))
                    } else {
                        Ok(Arc::from(raw))
                    }
                } else {
                    Ok(Arc::from(raw))
                }
            }
            Some(_) => Err(("3D model file is empty.".into(), false)),
            None => Err(("Failed to decode base64 3D model payload.".into(), false)),
        };

        IN_FLIGHT_WORKERS.fetch_sub(1, Ordering::AcqRel);
        push_job(BackgroundJob::ModelDecoded {
            cache_key,
            resolved_path,
            resolved_name,
            preview_path,
            format,
            result,
        });
    });
}

/// Retry loading a model artifact (clears cached error + LRU entry).
fn retry_model_load(session_id: &str, artifact_ref: &str, card_key: &str) {
    let ckey = model_cache_key(session_id, artifact_ref.trim());
    if let Ok(mut lru) = model_lru().lock() {
        lru.remove(&ckey);
    }
    if let Ok(mut loads) = model_loads().lock() {
        loads.remove(&ckey);
    }
    update_card(card_key, |c| {
        c.stage_error = None;
        c.status_notice = None;
    });
}

/// Fetch and decode a `.preview.png` sidecar off the UI thread (used only in fallback cards).
fn ensure_preview_loaded(s: &State, preview_path: &str, session_id: &str) -> PreviewEntry {
    let path = preview_path.trim();
    if path.is_empty() {
        return PreviewEntry::Unavailable;
    }
    if let Ok(mut map) = preview_cache().lock() {
        if let Some(hit) = map.get(path) {
            return hit.clone();
        }
        map.insert(path.to_owned(), PreviewEntry::Loading);
    }

    let path_owned = path.to_owned();
    let sid_opt = (!session_id.is_empty()).then(|| session_id.to_owned());
    s.rpc.call::<methods::ArtifactBytes>(
        (path_owned.clone(), sid_opt),
        move |_st, res, _tx| match res {
            Ok(payload) => {
                let p = path_owned.clone();
                let b64 = payload.bytes;
                IN_FLIGHT_WORKERS.fetch_add(1, Ordering::AcqRel);
                std::thread::spawn(move || {
                    let pixels = b64_decode(&b64)
                        .and_then(|raw| decode_raster_pixels(&raw, 960, 640));
                    IN_FLIGHT_WORKERS.fetch_sub(1, Ordering::AcqRel);
                    push_job(BackgroundJob::PreviewDecoded { path: p, pixels });
                });
            }
            Err(_) => {
                if let Ok(mut map) = preview_cache().lock() {
                    map.insert(path_owned, PreviewEntry::Unavailable);
                }
            }
        },
    );

    PreviewEntry::Loading
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// General 3D card entry point (preserves existing signature for `message_assistant.rs`,
/// `artifact_card.rs`, and `surface/registry.rs`).
///
/// Automatically detects:
/// - `Model3D` surface prop JSON (`{"artifact": ...}` or `{"path": ...}` without `"layers"`)
/// - `Scene3D` surface prop JSON (`{"spec": {...}}`)
/// - Raw `.scene3d` JSON (`{"layers": [...]}`)
/// - Plain 3D model artifact reference/path (`"parts/bracket.glb"`, artifact id, etc.)
pub fn view(s: &State, cx: &mut Cx<State>, key: &str, source: &str, session_id: &str) -> El {
    let trimmed = source.trim();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(obj) = val.as_object()
    {
        if obj.contains_key("artifact")
            || ((obj.contains_key("code") || obj.contains_key("path"))
                && !obj.contains_key("layers")
                && !obj.contains_key("spec"))
        {
            return view_surface_model(s, cx, key, &val, session_id);
        }
        if obj.contains_key("spec") || obj.contains_key("scene") {
            return view_surface_scene(s, cx, key, &val, session_id);
        }
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return view_fence(s, cx, key, trimmed, false, false, None, session_id);
    }

    let name = basename(trimmed);
    let preview = model_preview_sidecar(trimmed);
    view_model(s, cx, trimmed, name, preview.as_deref(), session_id)
}

/// Artifact viewer entry point for 3D model files (`.glb`, `.gltf`, `.stl`, `.obj`, `.ply`,
/// `.forma`) — preserves exact signature called by `artifact_panel.rs`.
pub fn view_model(
    s: &State,
    cx: &mut Cx<State>,
    artifact_id: &str,
    name: &str,
    preview_id: Option<&str>,
    session_id: &str,
) -> El {
    let key = format!("m3d:art:{}", hash_stem("model", artifact_id));
    render_model_card(
        s,
        cx,
        ModelCardConfig {
            key: &key,
            artifact_ref: artifact_id,
            display_name: (!name.trim().is_empty()).then_some(name),
            explicit_preview: preview_id,
            caption: None,
            initial_view: Some(ViewPreset::Iso),
            initial_wireframe: false,
            initial_measure: false,
            height: DEFAULT_CARD_HEIGHT,
            bare: false,
            session_id,
        },
    )
}

/// Artifact viewer entry point for `.scene3d` JSON artifacts — preserves exact signature
/// called by `artifact_panel.rs`.
pub fn view_scene(
    s: &State,
    cx: &mut Cx<State>,
    artifact_id: &str,
    name: &str,
    json_source: &str,
    session_id: &str,
) -> El {
    let key = format!("m3d:scene:{}", hash_stem("scene", artifact_id));
    let title_override = (!name.trim().is_empty()).then_some(name);
    render_scene_from_raw(
        s,
        cx,
        &key,
        json_source,
        title_override,
        None,
        DEFAULT_CARD_HEIGHT,
        false,
        false,
        false,
        session_id,
    )
}

/// `json-render` `Model3D` component entry point (exact parity with `registry.tsx::Model3D`).
///
/// Supported props:
/// - `artifact` (preferred) or legacy `path` / `code`: artifact path, id, or call_id
/// - `view`: `"iso" | "front" | "back" | "left" | "right" | "top" | "bottom" | "hero"`
/// - `height`: number in `160..=1200` (default `420`)
/// - `caption`: optional caption text below card
/// - `wireframe`: bool (default `false`)
/// - `measure`: bool (default `false`)
/// - `bare`: bool (default `false`, omits outer card frame margin/chrome)
/// - `preview`: optional explicit preview PNG path
/// - `name`: optional display name
pub fn view_surface_model(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    props: &serde_json::Value,
    session_id: &str,
) -> El {
    let artifact_ref = props
        .get("artifact")
        .or_else(|| props.get("path"))
        .or_else(|| props.get("code"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");

    let height = props
        .get("height")
        .and_then(|v| v.as_f64())
        .map(|h| (h as f32).clamp(MIN_CARD_HEIGHT, MAX_CARD_HEIGHT))
        .unwrap_or(DEFAULT_CARD_HEIGHT);

    let initial_view = props
        .get("view")
        .and_then(|v| v.as_str())
        .and_then(ViewPreset::parse)
        .or(Some(ViewPreset::Iso));

    let initial_wireframe = props
        .get("wireframe")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let initial_measure = props
        .get("measure")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let bare = props.get("bare").and_then(|v| v.as_bool()).unwrap_or(false);
    let caption = props
        .get("caption")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let explicit_preview = props
        .get("preview")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let display_name = props
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|n| !n.is_empty());

    render_model_card(
        s,
        cx,
        ModelCardConfig {
            key,
            artifact_ref,
            display_name,
            explicit_preview,
            caption,
            initial_view,
            initial_wireframe,
            initial_measure,
            height,
            bare,
            session_id,
        },
    )
}

/// `json-render` `Scene3D` component entry point (exact parity with `registry.tsx::Scene3D`).
///
/// Supported props:
/// - `spec` (preferred, JSON object or JSON string) or legacy `scene` / `path`
/// - `height`: number in `160..=1200` (default `420`)
/// - `caption`: optional caption below card
/// - `bare`: bool (default `false`)
pub fn view_surface_scene(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    props: &serde_json::Value,
    session_id: &str,
) -> El {
    let height = props
        .get("height")
        .and_then(|v| v.as_f64())
        .map(|h| (h as f32).clamp(MIN_CARD_HEIGHT, MAX_CARD_HEIGHT))
        .unwrap_or(DEFAULT_CARD_HEIGHT);

    let bare = props.get("bare").and_then(|v| v.as_bool()).unwrap_or(false);
    let caption = props
        .get("caption")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|c| !c.is_empty());

    if let Some(spec_val) = props.get("spec").or_else(|| props.get("scene")) {
        if let Some(raw_str) = spec_val.as_str() {
            return render_scene_from_raw(
                s, cx, key, raw_str, None, caption, height, bare, false, false, session_id,
            );
        }
        return render_scene_from_value(
            s, cx, key, spec_val, None, None, caption, height, bare, false, session_id,
        );
    }

    if let Some(path) = props.get("path").and_then(|v| v.as_str()) {
        return render_model_card(
            s,
            cx,
            ModelCardConfig {
                key,
                artifact_ref: path,
                display_name: None,
                explicit_preview: None,
                caption,
                initial_view: Some(ViewPreset::Iso),
                initial_wireframe: false,
                initial_measure: false,
                height,
                bare,
                session_id,
            },
        );
    }

    // Check if the caller passed a raw Scene3D spec object directly (`{"layers": [...]}`).
    if props.get("layers").is_some() {
        return render_scene_from_value(
            s, cx, key, props, None, None, caption, height, bare, false, session_id,
        );
    }

    let t = tok(cx);
    render_invalid_scene_card(
        t,
        key,
        "Scene3D requires a `spec` object.",
        None,
        caption,
        bare,
    )
}

/// Markdown `model3d` / `scene3d` fenced code block entry point
/// (exact parity with `components/chat/Model3dFence.tsx`).
pub fn view_fence(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    streaming: bool,
    click_to_open: bool,
    height: Option<f32>,
    session_id: &str,
) -> El {
    let h = height
        .map(|v| v.clamp(MIN_CARD_HEIGHT, MAX_CARD_HEIGHT))
        .unwrap_or(DEFAULT_CARD_HEIGHT);
    render_scene_from_raw(
        s,
        cx,
        key,
        source,
        None,
        None,
        h,
        false,
        streaming,
        click_to_open,
        session_id,
    )
}

// ---------------------------------------------------------------------------
// Model3D Card renderer (`Model3DView.tsx` + `Model3DStage.tsx` + `fallback.tsx`)
// ---------------------------------------------------------------------------

struct ModelCardConfig<'a> {
    key: &'a str,
    artifact_ref: &'a str,
    display_name: Option<&'a str>,
    explicit_preview: Option<&'a str>,
    caption: Option<&'a str>,
    initial_view: Option<ViewPreset>,
    initial_wireframe: bool,
    initial_measure: bool,
    height: f32,
    bare: bool,
    session_id: &'a str,
}

fn render_model_card(s: &State, cx: &mut Cx<State>, cfg: ModelCardConfig<'_>) -> El {
    let t = tok(cx);
    let card = ensure_card_state(
        cfg.key,
        cfg.initial_view,
        cfg.initial_wireframe,
        cfg.initial_measure,
    );

    let load_state = ensure_model_loaded(
        s,
        cfg.session_id,
        cfg.artifact_ref,
        cfg.display_name,
        cfg.explicit_preview,
    );

    match load_state {
        ModelLoadState::Resolving => render_loading_card(
            t,
            cfg.key,
            "Resolving 3D model…",
            0.25,
            cfg.height,
            cfg.caption,
            cfg.bare,
        ),
        ModelLoadState::Fetching { .. } => render_loading_card(
            t,
            cfg.key,
            "Fetching 3D model…",
            0.60,
            cfg.height,
            cfg.caption,
            cfg.bare,
        ),
        ModelLoadState::Decoding { .. } => render_loading_card(
            t,
            cfg.key,
            "Decoding 3D model…",
            0.85,
            cfg.height,
            cfg.caption,
            cfg.bare,
        ),
        ModelLoadState::Error {
            message,
            external_assets,
            preview_path,
        } => {
            let decision = decide_fallback(true, false, Some(&message), false);
            let effective_retry = decision.can_retry && !external_assets;
            render_model_fallback_card(
                s,
                cx,
                t,
                cfg.key,
                preview_path.as_deref(),
                decision.message.as_deref().unwrap_or(&message),
                effective_retry,
                cfg.height,
                cfg.caption,
                cfg.bare,
                cfg.session_id,
                cfg.artifact_ref,
            )
        }
        ModelLoadState::Ready(cached) => {
            let empty = card.loaded_triangles == Some(0);
            let decision = decide_fallback(true, false, card.stage_error.as_deref(), empty);
            if decision.show_fallback {
                return render_model_fallback_card(
                    s,
                    cx,
                    t,
                    cfg.key,
                    cached.preview_path.as_deref(),
                    decision
                        .message
                        .as_deref()
                        .unwrap_or("Unable to display 3D model."),
                    decision.can_retry,
                    cfg.height,
                    cfg.caption,
                    cfg.bare,
                    cfg.session_id,
                    cfg.artifact_ref,
                );
            }

            let viewer_key = format!("three-d:model:{}", cfg.key);
            let spec = ViewerSpec {
                key: viewer_key.clone(),
                model: Some(ModelSource::Bytes {
                    data: cached.data.clone(),
                    format: cached.format,
                }),
                scene: None,
                view: card.preset.map(|p| p.as_str().to_owned()),
                wireframe: card.wireframe,
                measure: card.measure,
                height: cfg.height,
                dark: cx.system_dark(),
            };

            let stage_ctx = StageCardContext {
                card_key: cfg.key.to_owned(),
                viewer_key,
                spec,
                title: cfg
                    .display_name
                    .map(str::to_owned)
                    .unwrap_or_else(|| cached.resolved_name.clone()),
                badge_label: format_badge_label(cached.format).to_owned(),
                units: "mm".to_owned(),
                summary_text: format_bytes(cached.data.len() as u64),
                caption: cfg.caption.map(str::to_owned),
                bare: cfg.bare,
                is_scene: false,
                scene_info: None,
                raw_json: None,
                model_bytes: Some((cached.data, cached.format, cached.resolved_path.clone())),
                artifact_ref: Some(cfg.artifact_ref.to_owned()),
                session_id: cfg.session_id.to_owned(),
            };

            render_interactive_stage_card(s, cx, t, &card, stage_ctx)
        }
    }
}

// ---------------------------------------------------------------------------
// Scene3D Card renderer (`Scene3DView.tsx` + `Model3dFence.tsx`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_scene_from_raw(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    raw: &str,
    title_override: Option<&str>,
    caption: Option<&str>,
    height: f32,
    bare: bool,
    streaming: bool,
    click_to_open: bool,
    session_id: &str,
) -> El {
    let t = tok(cx);

    if streaming {
        return render_streaming_scene_card(t, key, bare);
    }

    match parse_scene3d_cached(raw) {
        Ok((val, mut info)) => {
            if info.title.is_none()
                && let Some(title) = title_override
            {
                info.title = Some(title.to_owned());
            }
            render_validated_scene_card(
                s,
                cx,
                t,
                key,
                val.as_ref().clone(),
                info,
                Some(raw.to_owned()),
                caption,
                height,
                bare,
                click_to_open,
                session_id,
            )
        }
        Err(err) => render_invalid_scene_card(t, key, &err, Some(raw), caption, bare),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_scene_from_value(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    val: &serde_json::Value,
    title_override: Option<&str>,
    raw_json: Option<String>,
    caption: Option<&str>,
    height: f32,
    bare: bool,
    click_to_open: bool,
    session_id: &str,
) -> El {
    let t = tok(cx);
    match validate_scene3d_spec(val) {
        Ok(mut info) => {
            if info.title.is_none()
                && let Some(title) = title_override
            {
                info.title = Some(title.to_owned());
            }
            render_validated_scene_card(
                s,
                cx,
                t,
                key,
                val.clone(),
                info,
                raw_json,
                caption,
                height,
                bare,
                click_to_open,
                session_id,
            )
        }
        Err(err) => render_invalid_scene_card(
            t,
            key,
            &err,
            raw_json.as_deref(),
            caption,
            bare,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_validated_scene_card(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    key: &str,
    spec_value: serde_json::Value,
    info: Scene3dInfo,
    raw_json: Option<String>,
    caption: Option<&str>,
    height: f32,
    bare: bool,
    click_to_open: bool,
    session_id: &str,
) -> El {
    let card = ensure_card_state(key, info.default_view, false, false);

    // Click-to-open collapsed card (`Model3dFence.tsx` `clickToOpen`).
    if click_to_open && !card.expanded_inline {
        let key_open = key.to_owned();
        let title_str = info
            .title
            .clone()
            .unwrap_or_else(|| "3D scene".to_owned());
        let mut collapsed = row()
            .key(format!("{key}:collapsed"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(sp(2.5))
            .px(sp(3.0))
            .py(sp(2.5))
            .radius(radius::MD)
            .border(1.0, t.border_default)
            .fill(t.bg_layer_1)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .role("button")
            .label(format!("Open 3D scene: {title_str}"))
            .press_on_return()
            .on_press(move |_s: &mut State, _tx: &mut Tx| {
                update_card(&key_open, |c| c.expanded_inline = true);
            })
            .child(icons::boxes(16.0, t.fg_accent))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(&title_str)
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary)
                            .truncate(),
                    )
                    .child(
                        text(&info.summary_line)
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate(),
                    ),
            )
            .child(
                row()
                    .items_center()
                    .gap(sp(1.0))
                    .px(sp(2.0))
                    .py(sp(1.0))
                    .radius(radius::SM)
                    .fill(t.bg_layer_2)
                    .child(
                        text("Open 3D")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            );
        if !bare {
            collapsed = collapsed.my(sp(2.0));
        }
        return collapsed;
    }

    // Scene3D stage error -> "3D scene unavailable" card with Retry + collapsible JSON.
    if let Some(ref err_msg) = card.stage_error {
        return render_scene_error_card(
            cx,
            t,
            key,
            err_msg,
            &card,
            raw_json.as_deref(),
            &spec_value,
            caption,
            bare,
        );
    }

    let viewer_key = format!("three-d:scene:{key}");
    // Pass label visibility hint into the JSON spec if user toggled labels off.
    let effective_scene = if card.show_labels {
        spec_value.clone()
    } else {
        let mut cloned = spec_value.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.insert("showLabels".into(), serde_json::Value::Bool(false));
        }
        cloned
    };

    let spec = ViewerSpec {
        key: viewer_key.clone(),
        model: None,
        scene: Some(effective_scene),
        view: card.preset.map(|p| p.as_str().to_owned()),
        wireframe: card.wireframe,
        measure: card.measure,
        height,
        dark: cx.system_dark(),
    };

    let title = info
        .title
        .clone()
        .unwrap_or_else(|| "3D Scene".to_owned());
    let summary_text = info.summary_line.clone();
    let units = info.units.clone();

    let stage_ctx = StageCardContext {
        card_key: key.to_owned(),
        viewer_key,
        spec,
        title,
        badge_label: "SCENE3D".to_owned(),
        units,
        summary_text,
        caption: caption.map(str::to_owned),
        bare,
        is_scene: true,
        scene_info: Some(info),
        raw_json: Some(
            raw_json.unwrap_or_else(|| {
                serde_json::to_string_pretty(&spec_value).unwrap_or_else(|_| "{}".into())
            }),
        ),
        model_bytes: None,
        artifact_ref: None,
        session_id: session_id.to_owned(),
    };

    render_interactive_stage_card(s, cx, t, &card, stage_ctx)
}

// ---------------------------------------------------------------------------
// Shared interactive 3D stage card (toolbar + three_d::viewer + overlays + modal)
// ---------------------------------------------------------------------------

struct StageCardContext {
    card_key: String,
    viewer_key: String,
    spec: ViewerSpec,
    title: String,
    badge_label: String,
    units: String,
    summary_text: String,
    caption: Option<String>,
    bare: bool,
    is_scene: bool,
    scene_info: Option<Scene3dInfo>,
    raw_json: Option<String>,
    model_bytes: Option<(Arc<[u8]>, ModelFormat, String)>,
    artifact_ref: Option<String>,
    session_id: String,
}

fn render_interactive_stage_card(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    card: &CardState,
    ctx: StageCardContext,
) -> El {
    let fs_key = format!("m3d:fs:{}", ctx.card_key);
    let fs_open = s.ui.is_open(&fs_key);

    let toolbar = build_toolbar(s, cx, t, card, &ctx, &fs_key, false);

    let stage_body = if card.show_source
        && let Some(ref raw) = ctx.raw_json
    {
        build_source_view(t, &ctx.card_key, raw, ctx.spec.height)
    } else {
        build_stage_with_overlays(cx, t, card, &ctx, ctx.spec.clone())
    };

    let footer = build_footer_bar(cx, t, card, &ctx);

    let mut frame = col()
        .key(format!("m3d:card:{}", ctx.card_key))
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.bg_layer_1)
        .child(toolbar)
        .child(stage_body)
        .child(footer);

    if !ctx.bare {
        frame = frame.my(sp(2.0));
    }

    let outer = if let Some(ref cap) = ctx.caption {
        col()
            .key(format!("m3d:wrap:{}", ctx.card_key))
            .w_full()
            .min_w(0.0)
            .gap(sp(1.0))
            .child(frame)
            .child(
                text(cap)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            )
    } else {
        frame
    };

    if fs_open {
        let mut fs_spec = ctx.spec.clone();
        fs_spec.key = format!("{}:fs", ctx.viewer_key);
        fs_spec.height = FULLSCREEN_STAGE_HEIGHT;
        let fs_ctx = StageCardContext {
            card_key: ctx.card_key.clone(),
            viewer_key: fs_spec.key.clone(),
            spec: fs_spec.clone(),
            title: ctx.title.clone(),
            badge_label: ctx.badge_label.clone(),
            units: ctx.units.clone(),
            summary_text: ctx.summary_text.clone(),
            caption: ctx.caption.clone(),
            bare: true,
            is_scene: ctx.is_scene,
            scene_info: ctx.scene_info.clone(),
            raw_json: ctx.raw_json.clone(),
            model_bytes: ctx.model_bytes.clone(),
            artifact_ref: ctx.artifact_ref.clone(),
            session_id: ctx.session_id.clone(),
        };
        let fs_toolbar = build_toolbar(s, cx, t, card, &fs_ctx, &fs_key, true);
        let fs_stage = if card.show_source
            && let Some(ref raw) = fs_ctx.raw_json
        {
            build_source_view(t, &format!("{}:fs", ctx.card_key), raw, FULLSCREEN_STAGE_HEIGHT)
        } else {
            build_stage_with_overlays(cx, t, card, &fs_ctx, fs_spec)
        };
        let fs_footer = build_footer_bar(cx, t, card, &fs_ctx);

        let modal_body = col()
            .w_full()
            .min_w(0.0)
            .radius(radius::MD)
            .clip_rounded(radius::MD)
            .border(1.0, t.border_default)
            .fill(t.bg_layer_1)
            .child(fs_toolbar)
            .child(fs_stage)
            .child(fs_footer);

        let modal = dialog_with(
            cx,
            fs_key.clone(),
            true,
            modal_body,
            DialogProps::default()
                .max_width(1140.0)
                .padding(12.0)
                .gap(8.0)
                .show_close_button(false)
                .close_on_outside_click(true)
                .a11y_label(format!("Fullscreen 3D viewer: {}", ctx.title)),
        );

        return col()
            .key(format!("m3d:root-fs:{}", ctx.card_key))
            .w_full()
            .min_w(0.0)
            .child(outer)
            .child(modal);
    }

    outer
}

/// Interactive `three_d::viewer` wrapped with React-parity floating overlays:
/// title pill, legend box, continuous colorbar, 2-point measure readout, and hover/pick pill.
fn build_stage_with_overlays(
    cx: &mut Cx<State>,
    t: &Tok,
    card: &CardState,
    ctx: &StageCardContext,
    spec: ViewerSpec,
) -> El {
    let card_key_ev = ctx.card_key.clone();
    let stage_h = spec.height;
    let viewer_el = viewer(&spec, cx, move |_st: &mut State, ev: ViewerEvent, _tx: &mut Tx| {
        match ev {
            ViewerEvent::Loaded { triangles, bounds } => {
                update_card(&card_key_ev, |c| {
                    c.loaded_triangles = Some(triangles);
                    c.loaded_bounds = Some(bounds);
                    c.stage_error = None;
                });
            }
            ViewerEvent::Error(msg) => {
                update_card(&card_key_ev, |c| {
                    c.stage_error = Some(msg);
                });
            }
            ViewerEvent::Picked(opt) => {
                update_card(&card_key_ev, |c| match opt {
                    Some(raw) => {
                        if c.measure
                            && let Some(pt) = parse_picked_point(&raw)
                        {
                            push_measure_point(&mut c.measure_state, pt);
                        } else {
                            c.picked_label = Some(raw);
                        }
                    }
                    None => {
                        c.picked_label = None;
                    }
                });
            }
            ViewerEvent::CameraChanged => {
                update_card(&card_key_ev, |c| {
                    c.preset = None;
                });
            }
        }
    });

    let mut stage = el()
        .key(format!("m3d:stage:{}", spec.key))
        .w_full()
        .h(stage_h)
        .min_w(0.0)
        .fill(t.bg_page)
        .clip_soft(0.0)
        .child(viewer_el);

    if card.measure {
        stage = stage.cursor(Cursor::Crosshair);
    }

    // Top-left overlay: Scene3D title pill (matching `Scene3DView.tsx`).
    if ctx.is_scene
        && let Some(ref info) = ctx.scene_info
        && let Some(ref scene_title) = info.title
    {
        let pill = row()
            .key(format!("m3d:title-pill:{}", spec.key))
            .pin(Some(10.0), Some(10.0), None, None)
            .items_center()
            .gap(sp(1.5))
            .px(sp(2.5))
            .py(sp(1.0))
            .radius(radius::SM)
            .fill(t.bg_layer_1.alpha(0.86))
            .backdrop_blur(8.0)
            .border(1.0, t.border_subtle)
            .child(icons::boxes(12.0, t.fg_accent))
            .child(
                text(scene_title)
                    .font(text_px(11.5, 15.0, weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate(),
            );
        stage = stage.child(pill);
    }

    // Top-right overlay: Scene3D legend box (matching `Scene3DView.tsx`).
    if ctx.is_scene
        && let Some(ref info) = ctx.scene_info
        && !info.legend_items.is_empty()
    {
        let mut legend = col()
            .key(format!("m3d:legend:{}", spec.key))
            .pin(None, Some(10.0), Some(10.0), None)
            .max_w(196.0)
            .gap(sp(1.0))
            .px(sp(2.5))
            .py(sp(2.0))
            .radius(radius::SM)
            .fill(t.bg_layer_1.alpha(0.86))
            .backdrop_blur(8.0)
            .border(1.0, t.border_subtle);

        for (i, item) in info.legend_items.iter().take(10).enumerate() {
            let swatch = item
                .color
                .unwrap_or_else(|| chart_swatch_color(t, item.palette_idx));
            legend = legend.child(
                row()
                    .key(format!("m3d:leg:{}:{i}", spec.key))
                    .items_center()
                    .gap(sp(1.5))
                    .child(el().w(8.0).h(8.0).radius(radius::FULL).fill(swatch))
                    .child(
                        text(&item.label)
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .max_w(164.0)
                            .truncate(),
                    ),
            );
        }
        stage = stage.child(legend);
    }

    // Bottom-right overlay: Scene3D continuous colorbar (`Scene3DView.tsx`).
    if ctx.is_scene
        && let Some(ref info) = ctx.scene_info
        && let Some(ref cb) = info.colorbar
    {
        stage = stage.child(build_colorbar_overlay(t, &spec.key, cb));
    }

    // Bottom-left overlay: 2-point measure readout / instructions (`Model3DStage.tsx`).
    if card.measure {
        stage = stage.child(build_measure_overlay(
            t,
            &ctx.card_key,
            &card.measure_state,
            &ctx.units,
        ));
    } else if let Some(ref picked) = card.picked_label {
        // Bottom-left hover/pick tooltip pill when not measuring.
        let pill = row()
            .key(format!("m3d:pick-pill:{}", spec.key))
            .pin(Some(10.0), None, None, Some(10.0))
            .max_w(320.0)
            .items_center()
            .gap(sp(1.5))
            .px(sp(2.5))
            .py(sp(1.0))
            .radius(radius::SM)
            .fill(t.bg_layer_1.alpha(0.90))
            .backdrop_blur(8.0)
            .border(1.0, t.border_subtle)
            .child(
                text(picked)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_primary)
                    .truncate(),
            );
        stage = stage.child(pill);
    }

    stage
}

fn chart_swatch_color(t: &Tok, idx: usize) -> Color {
    match idx % 8 {
        0 => t.chart_1,
        1 => t.chart_2,
        2 => t.chart_3,
        3 => t.chart_4,
        4 => t.chart_5,
        5 => t.chart_6,
        6 => t.chart_7,
        _ => t.chart_8,
    }
}

/// Standard scientific colormap gradient stops for `.scene3d` colorbars.
fn colorbar_stops(ramp: &str) -> Vec<(f32, Color)> {
    match ramp {
        "magma" => vec![
            (0.0, Color::srgb(0x000004)),
            (0.25, Color::srgb(0x51127C)),
            (0.5, Color::srgb(0xB63679)),
            (0.75, Color::srgb(0xFB8861)),
            (1.0, Color::srgb(0xFCFDBF)),
        ],
        "plasma" => vec![
            (0.0, Color::srgb(0x0D0887)),
            (0.25, Color::srgb(0x7E03A8)),
            (0.5, Color::srgb(0xCC4778)),
            (0.75, Color::srgb(0xF89540)),
            (1.0, Color::srgb(0xF0F921)),
        ],
        "inferno" => vec![
            (0.0, Color::srgb(0x000004)),
            (0.25, Color::srgb(0x57106E)),
            (0.5, Color::srgb(0xBC3754)),
            (0.75, Color::srgb(0xF98E09)),
            (1.0, Color::srgb(0xFCFFA4)),
        ],
        "coolwarm" | "diverging" => vec![
            (0.0, Color::srgb(0x3B4CC0)),
            (0.25, Color::srgb(0x8DB0FE)),
            (0.5, Color::srgb(0xDDDDDD)),
            (0.75, Color::srgb(0xF4987A)),
            (1.0, Color::srgb(0xB40426)),
        ],
        "blues" => vec![
            (0.0, Color::srgb(0xF7FBFF)),
            (0.35, Color::srgb(0x9ECAE1)),
            (0.7, Color::srgb(0x3182BD)),
            (1.0, Color::srgb(0x08306B)),
        ],
        "greys" | "grays" | "gray" => vec![
            (0.0, Color::srgb(0x111111)),
            (0.5, Color::srgb(0x888888)),
            (1.0, Color::srgb(0xF5F5F5)),
        ],
        // Default: viridis
        _ => vec![
            (0.0, Color::srgb(0x440154)),
            (0.25, Color::srgb(0x3B528B)),
            (0.5, Color::srgb(0x21918C)),
            (0.75, Color::srgb(0x5EC962)),
            (1.0, Color::srgb(0xFDE725)),
        ],
    }
}

fn build_colorbar_overlay(t: &Tok, viewer_key: &str, cb: &Scene3dColorbar) -> El {
    let stops = colorbar_stops(&cb.ramp);
    let min_str = format_distance(cb.min, None);
    let max_str = format_distance(cb.max, cb.units.as_deref());

    let mut box_el = col()
        .key(format!("m3d:cbar:{viewer_key}"))
        .pin(None, None, Some(10.0), Some(10.0))
        .w(156.0)
        .gap(sp(1.0))
        .px(sp(2.5))
        .py(sp(1.5))
        .radius(radius::SM)
        .fill(t.bg_layer_1.alpha(0.88))
        .backdrop_blur(8.0)
        .border(1.0, t.border_subtle);

    if let Some(ref lbl) = cb.label {
        box_el = box_el.child(
            text(lbl)
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        );
    }

    box_el = box_el
        .child(
            el().w_full()
                .h(8.0)
                .radius(radius::FULL)
                .linear_gradient(FRAC_PI_2, stops),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .child(
                    text(min_str)
                        .font(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(spacer())
                .child(
                    text(max_str)
                        .font(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );

    box_el
}

fn build_measure_overlay(
    t: &Tok,
    card_key: &str,
    ms: &MeasureState,
    units: &str,
) -> El {
    let unit_opt = (!units.trim().is_empty()).then_some(units);
    let mut pill = row()
        .key(format!("m3d:measure-hud:{card_key}"))
        .pin(Some(10.0), None, None, Some(10.0))
        .items_center()
        .gap(sp(2.0))
        .px(sp(2.5))
        .py(sp(1.5))
        .radius(radius::SM)
        .fill(t.bg_layer_1.alpha(0.92))
        .backdrop_blur(8.0)
        .border(1.0, t.fg_accent.alpha(0.45))
        .child(icons::ruler(13.0, t.fg_accent));

    if let Some(m) = ms.measurement {
        let dist = format_distance(m.distance, unit_opt);
        let deltas = format!(
            "Δx {}  Δy {}  Δz {}",
            format_distance(m.dx, None),
            format_distance(m.dy, None),
            format_distance(m.dz, None),
        );
        let clear_key = card_key.to_owned();
        pill = pill
            .child(
                col()
                    .gap(1.0)
                    .child(
                        text(dist)
                            .font(text_xs_mono(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(
                        text(deltas)
                            .font(text_px(10.5, 13.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            )
            .child(
                el().key(format!("m3d:measure-hud-clear:{card_key}"))
                    .px(sp(1.5))
                    .py(sp(1.0))
                    .radius(radius::SM)
                    .hover_fill(t.bg_layer_2)
                    .press_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .label("Clear measurement")
                    .press_on_return()
                    .on_press(move |_s: &mut State, _tx: &mut Tx| {
                        update_card(&clear_key, |c| clear_measure_points(&mut c.measure_state));
                    })
                    .child(icons::trash_2(12.0, t.fg_secondary)),
            );
    } else if ms.points.len() == 1 {
        let p = ms.points[0];
        let hint = format!(
            "Point A ({}, {}, {}) — click second point to measure",
            format_distance(p[0], None),
            format_distance(p[1], None),
            format_distance(p[2], None),
        );
        pill = pill.child(
            text(hint)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_secondary),
        );
    } else {
        pill = pill.child(
            text("Click a point on the model to start measuring")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_secondary),
        );
    }

    pill
}

// ---------------------------------------------------------------------------
// Toolbar (`Model3DStage.tsx` + `Scene3DView.tsx` parity)
// ---------------------------------------------------------------------------

fn build_toolbar(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    card: &CardState,
    ctx: &StageCardContext,
    fs_key: &str,
    in_fullscreen: bool,
) -> El {
    let scope = if in_fullscreen { "fs" } else { "in" };

    // Left cluster: camera presets + Reset/Fit
    let mut presets_row = row()
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(radius::SM)
        .fill(t.bg_page.alpha(0.7))
        .border(1.0, t.border_subtle);

    for preset in ViewPreset::TOOLBAR {
        let active = card.preset == Some(preset);
        let ckey = ctx.card_key.clone();
        let vkey = ctx.viewer_key.clone();
        let btn = el()
            .key(format!("m3d:p:{scope}:{}:{}", ctx.card_key, preset.as_str()))
            .px(sp(1.5))
            .py(3.0)
            .radius(6.0)
            .fill(if active {
                t.bg_layer_2
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .role("button")
            .label(format!("{} view", preset.label()))
            .press_on_return()
            .on_press(move |_s: &mut State, _tx: &mut Tx| {
                update_card(&ckey, |c| {
                    c.preset = Some(preset);
                    c.show_source = false;
                });
                viewer_command(&vkey, ViewerCmd::SetView(preset.as_str().to_owned()));
            })
            .child(
                text(preset.label())
                    .font(text_px(
                        11.0,
                        14.0,
                        if active {
                            weight::SEMIBOLD
                        } else {
                            weight::NORMAL
                        },
                    ))
                    .color(if active {
                        t.fg_primary
                    } else {
                        t.fg_secondary
                    }),
            );
        presets_row = presets_row.child(btn);
    }

    // Reset / Fit button
    let reset_ckey = ctx.card_key.clone();
    let reset_vkey = ctx.viewer_key.clone();
    let reset_label = if ctx.is_scene { "Scene" } else { "Fit" };
    let reset_btn = tooltip(
        toolbar_icon_btn(
            &format!("m3d:reset:{scope}:{}", ctx.card_key),
            t,
            false,
            if ctx.is_scene {
                "Reset to scene default view"
            } else {
                "Reset & fit camera"
            },
            row()
                .items_center()
                .gap(4.0)
                .child(icons::rotate_ccw(12.0, t.fg_secondary))
                .child(
                    text(reset_label)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
            move |_s, _tx| {
                update_card(&reset_ckey, |c| {
                    c.preset = Some(ViewPreset::Iso);
                    c.show_source = false;
                });
                viewer_command(&reset_vkey, ViewerCmd::ResetView);
            },
        ),
        if ctx.is_scene {
            "Reset to scene camera"
        } else {
            "Reset & fit model"
        },
    );

    // Right cluster: Wireframe, Measure (+ Clear), Labels, JSON/3D, Screenshot, Export menu, Tile, Fullscreen
    let mut right = row().items_center().gap(sp(1.0));

    // Wireframe toggle
    let wf_ckey = ctx.card_key.clone();
    let wf_vkey = ctx.viewer_key.clone();
    let wf_active = card.wireframe;
    right = right.child(tooltip(
        toolbar_icon_btn(
            &format!("m3d:wf:{scope}:{}", ctx.card_key),
            t,
            wf_active,
            "Toggle wireframe",
            icons::grid_3x_3(
                13.0,
                if wf_active {
                    t.fg_accent
                } else {
                    t.fg_secondary
                },
            ),
            move |_s, _tx| {
                let next = !wf_active;
                update_card(&wf_ckey, |c| c.wireframe = next);
                viewer_command(&wf_vkey, ViewerCmd::Wireframe(next));
            },
        ),
        if wf_active {
            "Shaded mode"
        } else {
            "Wireframe mode"
        },
    ));

    // Measure toggle
    let ms_ckey = ctx.card_key.clone();
    let ms_vkey = ctx.viewer_key.clone();
    let ms_active = card.measure;
    right = right.child(tooltip(
        toolbar_icon_btn(
            &format!("m3d:ms:{scope}:{}", ctx.card_key),
            t,
            ms_active,
            "Measure distance",
            icons::ruler(
                13.0,
                if ms_active {
                    t.fg_accent
                } else {
                    t.fg_secondary
                },
            ),
            move |_s, _tx| {
                let next = !ms_active;
                update_card(&ms_ckey, |c| {
                    c.measure = next;
                    if !next {
                        clear_measure_points(&mut c.measure_state);
                    }
                });
                viewer_command(&ms_vkey, ViewerCmd::Measure(next));
            },
        ),
        if ms_active {
            "Exit measure tool"
        } else {
            "Measure 2-point distance"
        },
    ));

    // Clear measurement button (shown when measurement points exist)
    if !card.measure_state.points.is_empty() {
        let clr_ckey = ctx.card_key.clone();
        right = right.child(tooltip(
            toolbar_icon_btn(
                &format!("m3d:ms-clr:{scope}:{}", ctx.card_key),
                t,
                false,
                "Clear measurement",
                icons::trash_2(13.0, t.fg_secondary),
                move |_s, _tx| {
                    update_card(&clr_ckey, |c| clear_measure_points(&mut c.measure_state));
                },
            ),
            "Clear measurement",
        ));
    }

    // Scene3D Labels toggle
    if ctx.is_scene
        && ctx
            .scene_info
            .as_ref()
            .is_some_and(|info| info.has_labels)
    {
        let lbl_ckey = ctx.card_key.clone();
        let lbl_active = card.show_labels;
        right = right.child(tooltip(
            toolbar_icon_btn(
                &format!("m3d:lbl:{scope}:{}", ctx.card_key),
                t,
                lbl_active,
                "Toggle labels",
                icons::tag(
                    13.0,
                    if lbl_active {
                        t.fg_accent
                    } else {
                        t.fg_secondary
                    },
                ),
                move |_s, _tx| {
                    update_card(&lbl_ckey, |c| c.show_labels = !c.show_labels);
                },
            ),
            if lbl_active {
                "Hide labels"
            } else {
                "Show labels"
            },
        ));
    }

    // Scene3D JSON / 3D toggle
    if ctx.raw_json.is_some() {
        let src_ckey = ctx.card_key.clone();
        let showing = card.show_source;
        right = right.child(tooltip(
            toolbar_icon_btn(
                &format!("m3d:src:{scope}:{}", ctx.card_key),
                t,
                showing,
                if showing { "Show 3D view" } else { "Show JSON spec" },
                if showing {
                    icons::eye(13.0, t.fg_accent)
                } else {
                    icons::code(13.0, t.fg_secondary)
                },
                move |_s, _tx| {
                    update_card(&src_ckey, |c| c.show_source = !c.show_source);
                },
            ),
            if showing { "Show 3D view" } else { "Inspect JSON" },
        ));
    }

    // Screenshot PNG capture button
    let shot_ckey = ctx.card_key.clone();
    let shot_vkey = ctx.viewer_key.clone();
    let shot_spec = ctx.spec.clone();
    let shot_stem = hash_stem(if ctx.is_scene { "scene3d" } else { "model3d" }, &ctx.title);
    let capturing = card.capturing_png;
    right = right.child(tooltip(
        toolbar_icon_btn(
            &format!("m3d:shot:{scope}:{}", ctx.card_key),
            t,
            capturing,
            "Save PNG screenshot",
            if capturing {
                icons::loader_circle(13.0, t.fg_accent)
            } else {
                icons::camera(13.0, t.fg_secondary)
            },
            move |_s, _tx| {
                trigger_screenshot(&shot_ckey, &shot_vkey, shot_spec.clone(), &shot_stem);
            },
        ),
        "Capture PNG screenshot",
    ));

    // Export / Download dropdown
    right = right.child(build_export_dropdown(s, cx, t, ctx, scope));

    // Open in dedicated tile (when not in fullscreen modal)
    if !in_fullscreen && !ctx.bare {
        if let Some(ref art_ref) = ctx.artifact_ref {
            let sid = ctx.session_id.clone();
            let target = art_ref.clone();
            let title = ctx.title.clone();
            right = right.child(tooltip(
                toolbar_icon_btn(
                    &format!("m3d:tile:{scope}:{}", ctx.card_key),
                    t,
                    false,
                    "Open in artifact panel",
                    icons::panel_right(13.0, t.fg_secondary),
                    move |st, tx| {
                        artifact_panel::show_artifact(st, &sid, &target, &title, tx);
                    },
                ),
                "Open in artifact panel",
            ));
        } else if ctx.is_scene
            && let Some(ref scene_val) = ctx.spec.scene
        {
            let sid = ctx.session_id.clone();
            let title = ctx.title.clone();
            let tile_key = format!("scene3d:{}", hash_stem("tile", &ctx.card_key));
            let props = serde_json::json!({
                "diagramKind": "Scene3D",
                "title": title,
                "spec": scene_val,
                "source": ctx.raw_json,
            });
            right = right.child(tooltip(
                toolbar_icon_btn(
                    &format!("m3d:tile:{scope}:{}", ctx.card_key),
                    t,
                    false,
                    "Open in pane",
                    icons::panel_right(13.0, t.fg_secondary),
                    move |st, tx| {
                        crate::panes::open_tile(
                            st,
                            TileKind::Diagram,
                            sid.clone(),
                            Some(tile_key.clone()),
                            title.clone(),
                            props.clone(),
                            Some(DropEdge::Right),
                            tx,
                        );
                    },
                ),
                "Open in side pane",
            ));
        }
    }

    // Fullscreen toggle / close button
    let fs_toggle_key = fs_key.to_owned();
    right = right.child(tooltip(
        toolbar_icon_btn(
            &format!("m3d:fs-btn:{scope}:{}", ctx.card_key),
            t,
            in_fullscreen,
            if in_fullscreen {
                "Exit fullscreen"
            } else {
                "Fullscreen"
            },
            if in_fullscreen {
                icons::minimize_2(13.0, t.fg_primary)
            } else {
                icons::maximize_2(13.0, t.fg_secondary)
            },
            move |st, _tx| {
                st.ui.toggle(&fs_toggle_key);
            },
        ),
        if in_fullscreen {
            "Close fullscreen (Esc)"
        } else {
            "Expand fullscreen"
        },
    ));

    row()
        .key(format!("m3d:tb:{scope}:{}", ctx.card_key))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(1.5))
        .px(sp(2.0))
        .py(sp(1.5))
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(presets_row)
        .child(reset_btn)
        .child(spacer())
        .child(right)
}

fn toolbar_icon_btn(
    key: &str,
    t: &Tok,
    active: bool,
    aria_label: &str,
    content: El,
    on_click: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .px(sp(1.5))
        .py(4.0)
        .radius(6.0)
        .fill(if active {
            t.bg_layer_2
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .role("button")
        .label(aria_label)
        .press_on_return()
        .on_press(on_click)
        .child(content)
}

fn trigger_screenshot(card_key: &str, viewer_key: &str, spec: ViewerSpec, stem: &str) {
    update_card(card_key, |c| {
        c.capturing_png = true;
        c.status_notice = Some("Capturing PNG…".into());
    });
    viewer_command(viewer_key, ViewerCmd::Screenshot);

    let ckey = card_key.to_owned();
    let filename = format!("{stem}.png");
    IN_FLIGHT_WORKERS.fetch_add(1, Ordering::AcqRel);
    render_png(
        &spec,
        SCREENSHOT_DEFAULT_WIDTH,
        SCREENSHOT_DEFAULT_HEIGHT,
        move |res| {
            IN_FLIGHT_WORKERS.fetch_sub(1, Ordering::AcqRel);
            match res {
                Ok(png) => push_job(BackgroundJob::ScreenshotReady {
                    card_key: ckey,
                    filename,
                    png,
                }),
                Err(message) => push_job(BackgroundJob::ScreenshotFailed {
                    card_key: ckey,
                    message,
                }),
            }
        },
    );
}

fn build_export_dropdown(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    ctx: &StageCardContext,
    scope: &str,
) -> El {
    let menu_key = format!("m3d:exp:{scope}:{}", ctx.card_key);
    let copied_key = format!("m3d:copied:{}", ctx.card_key);
    let is_copied = s.ui.is_open(&copied_key);

    let trigger = tooltip(
        button_with(
            cx,
            ButtonContent::El(icons::download(13.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{menu_key}:trigger"))
                .a11y_label("Download or export 3D"),
        ),
        "Download / Export",
    );

    let mut entries: Vec<DropdownEntry> = Vec::new();

    // 1. Save PNG screenshot (both Model3D and Scene3D)
    {
        let ckey = ctx.card_key.clone();
        let vkey = ctx.viewer_key.clone();
        let spec = ctx.spec.clone();
        let stem = hash_stem(if ctx.is_scene { "scene3d" } else { "model3d" }, &ctx.title);
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}:png"),
            "Save screenshot (.png)",
            DropdownMenuItemProps::default(),
            move |_st, _tx| {
                trigger_screenshot(&ckey, &vkey, spec.clone(), &stem);
            },
        )));
    }

    // 2. Save raw model file (Model3D)
    if let Some((ref data, fmt, ref resolved_path)) = ctx.model_bytes {
        let bytes = data.clone();
        let ext = format_file_ext(fmt).to_owned();
        let label = format!("Download .{} ({})", ext, format_bytes(bytes.len() as u64));
        let fname = {
            let b = basename(resolved_path);
            if b.contains('.') {
                b.to_owned()
            } else {
                format!("{}.{ext}", hash_stem("model", &ctx.title))
            }
        };
        let filter_label = format!("{} 3D Model", format_badge_label(fmt));
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}:raw"),
            label,
            DropdownMenuItemProps::default(),
            move |_st, tx| {
                save_bytes_dialog(tx, &fname, &filter_label, &ext, bytes.to_vec());
            },
        )));
    }

    // 3. Copy & Save `.scene3d` JSON (Scene3D)
    if let Some(ref raw) = ctx.raw_json {
        let raw_copy = raw.clone();
        let ck = copied_key.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}:copy-json"),
            if is_copied {
                "Copied .scene3d JSON"
            } else {
                "Copy .scene3d JSON"
            },
            DropdownMenuItemProps::default(),
            move |st, tx| {
                tx.copy(raw_copy.clone());
                st.ui.open(ck.clone());
                crate::session::schedule_copy_reset(st, ck.clone());
            },
        )));

        let raw_save = raw.clone();
        let fname = format!("{}.scene3d", hash_stem("scene", &ctx.title));
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}:save-json"),
            "Save .scene3d file",
            DropdownMenuItemProps::default(),
            move |_st, tx| {
                save_bytes_dialog(
                    tx,
                    &fname,
                    "Scene3D JSON",
                    "scene3d",
                    raw_save.as_bytes().to_vec(),
                );
            },
        )));
    }

    // 4. Engine export actions (Forma / Model3D artifacts in a live session)
    if !ctx.session_id.is_empty() && !ctx.is_scene {
        entries.push(DropdownEntry::Separator);
        for (fmt_id, fmt_label) in [("glb", "Export GLB via engine"), ("stl", "Export STL via engine")]
        {
            let sid = ctx.session_id.clone();
            let ckey = ctx.card_key.clone();
            let art_ref = ctx.artifact_ref.clone().unwrap_or_default();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}:eng-{fmt_id}"),
                fmt_label,
                DropdownMenuItemProps::default(),
                move |st, _tx| {
                    update_card(&ckey, |c| {
                        c.status_notice = Some(format!("Exporting {fmt_id}…"));
                    });
                    let ckey_done = ckey.clone();
                    let args = serde_json::json!({
                        "format": fmt_id,
                        "artifact": art_ref,
                    });
                    st.rpc.call::<methods::SessionCallTool>(
                        (sid.clone(), "model_export".into(), args),
                        move |_st2, res, _tx2| {
                            update_card(&ckey_done, |c| {
                                c.status_notice = Some(match res {
                                    Ok(_) => format!("Exported {fmt_id}"),
                                    Err(e) => format!("Export failed: {e}"),
                                });
                            });
                        },
                    );
                },
            )));
        }
    }

    dropdown_menu(s, cx, menu_key, trigger, entries)
}

// ---------------------------------------------------------------------------
// Footer bar, Source inspector, Loading, Fallback, and Error states
// ---------------------------------------------------------------------------

fn build_footer_bar(cx: &Cx<State>, t: &Tok, card: &CardState, ctx: &StageCardContext) -> El {
    let mut left = row()
        .items_center()
        .gap(sp(2.0))
        .min_w(0.0)
        .grow(1.0)
        .child(badge(
            cx,
            ctx.badge_label.as_str(),
            BadgeVariant::Secondary,
        ));

    if let Some(tris) = card.loaded_triangles {
        left = left.child(
            text(format!("{} tris", format_count(tris)))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_secondary),
        );
    }

    if let Some(b) = card.loaded_bounds {
        let dx = (b[3] - b[0]).abs();
        let dy = (b[4] - b[1]).abs();
        let dz = (b[5] - b[2]).abs();
        let unit_opt = (!ctx.units.trim().is_empty()).then_some(ctx.units.as_str());
        let dims = format!(
            "{} × {} × {}",
            format_distance(dx, None),
            format_distance(dy, None),
            format_distance(dz, unit_opt),
        );
        left = left.child(
            text(dims)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );
    } else if !ctx.summary_text.is_empty() {
        left = left.child(
            text(&ctx.summary_text)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }

    let right_text = card
        .status_notice
        .as_deref()
        .unwrap_or("Drag to orbit · Scroll to zoom");

    row()
        .key(format!("m3d:foot:{}", ctx.card_key))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.0))
        .px(sp(2.5))
        .py(sp(1.5))
        .fill(t.bg_layer_1)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(left)
        .child(
            text(right_text)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(if card.status_notice.is_some() {
                    t.fg_accent
                } else {
                    t.fg_tertiary
                }),
        )
}

fn build_source_view(t: &Tok, key: &str, raw_json: &str, height: f32) -> El {
    col()
        .key(format!("m3d:srcview:{key}"))
        .w_full()
        .h(height)
        .min_w(0.0)
        .padding(sp(3.0))
        .fill(t.bg_page)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text(raw_json)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        )
}

fn render_loading_card(
    t: &Tok,
    key: &str,
    label: &str,
    progress: f32,
    height: f32,
    caption: Option<&str>,
    bare: bool,
) -> El {
    let pct = progress.clamp(0.05, 1.0);
    let mut box_el = col()
        .key(format!("m3d:load:{key}"))
        .w_full()
        .h(height)
        .min_w(0.0)
        .center()
        .gap(sp(2.5))
        .radius(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.bg_layer_1)
        .child(icons::loader_circle(22.0, t.fg_accent))
        .child(
            text(label)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(
            el().w(168.0)
                .h(4.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .clip_rounded(radius::FULL)
                .child(
                    el().w(168.0 * pct)
                        .h(4.0)
                        .radius(radius::FULL)
                        .fill(t.fg_accent),
                ),
        );

    if !bare {
        box_el = box_el.my(sp(2.0));
    }

    if let Some(cap) = caption {
        col()
            .key(format!("m3d:load-wrap:{key}"))
            .w_full()
            .min_w(0.0)
            .gap(sp(1.0))
            .child(box_el)
            .child(
                text(cap)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            )
    } else {
        box_el
    }
}

#[allow(clippy::too_many_arguments)]
fn render_model_fallback_card(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    key: &str,
    preview_path: Option<&str>,
    reason: &str,
    can_retry: bool,
    height: f32,
    caption: Option<&str>,
    bare: bool,
    session_id: &str,
    artifact_ref: &str,
) -> El {
    let preview_el = if let Some(pp) = preview_path {
        match ensure_preview_loaded(s, pp, session_id) {
            PreviewEntry::Ready(px) => el()
                .key(format!("m3d:fb-img:{key}"))
                .w_full()
                .h((height - 92.0).max(120.0))
                .pixels_fit(&px, SurfaceFit::Fit),
            PreviewEntry::Loading => col()
                .center()
                .py(sp(4.0))
                .gap(sp(1.5))
                .child(icons::loader_circle(18.0, t.fg_tertiary))
                .child(
                    text("Loading preview…")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
            PreviewEntry::Unavailable => icons::box_icon(28.0, t.fg_tertiary),
        }
    } else {
        icons::box_icon(28.0, t.fg_tertiary)
    };

    let mut content = col()
        .key(format!("m3d:fb:{key}"))
        .w_full()
        .min_h(height.min(240.0))
        .min_w(0.0)
        .center()
        .gap(sp(2.0))
        .padding(sp(4.0))
        .radius(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.bg_layer_1)
        .child(preview_el)
        .child(
            text(reason)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );

    if can_retry {
        let sid = session_id.to_owned();
        let art = artifact_ref.to_owned();
        let ckey = key.to_owned();
        let retry_btn = button_with(
            cx,
            ButtonContent::Children(vec![
                icons::refresh_cw(12.0, t.fg_primary),
                text("Retry 3D")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary),
            ]),
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("m3d:fb-retry:{key}"))
                .a11y_label("Retry 3D viewer"),
        )
        .on_press(move |_st: &mut State, _tx: &mut Tx| {
            retry_model_load(&sid, &art, &ckey);
        });
        content = content.child(retry_btn);
    }

    if !bare {
        content = content.my(sp(2.0));
    }

    if let Some(cap) = caption {
        col()
            .key(format!("m3d:fb-wrap:{key}"))
            .w_full()
            .min_w(0.0)
            .gap(sp(1.0))
            .child(content)
            .child(
                text(cap)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            )
    } else {
        content
    }
}

fn render_streaming_scene_card(t: &Tok, key: &str, bare: bool) -> El {
    let mut card = row()
        .key(format!("m3d:stream:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.5))
        .radius(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.bg_layer_1)
        .child(icons::boxes(15.0, t.fg_accent))
        .child(
            text("Building 3D scene…")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if !bare {
        card = card.my(sp(2.0));
    }
    card
}

fn render_invalid_scene_card(
    t: &Tok,
    key: &str,
    message: &str,
    raw_json: Option<&str>,
    caption: Option<&str>,
    bare: bool,
) -> El {
    let card = ensure_card_state(key, None, false, false);
    let mut box_el = col()
        .key(format!("m3d:invalid:{key}"))
        .w_full()
        .min_w(0.0)
        .gap(sp(1.5))
        .padding(sp(3.0))
        .radius(radius::MD)
        .border(1.0, t.status_danger_border.alpha(0.55))
        .fill(t.status_danger_bg)
        .child(
            row()
                .items_center()
                .gap(sp(1.5))
                .child(icons::alert_triangle(14.0, t.status_danger_fg))
                .child(
                    text("Invalid 3D scene")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.status_danger_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        )
        .child(
            text(message)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );

    if let Some(raw) = raw_json
        && !raw.trim().is_empty()
    {
        let toggle_key = key.to_owned();
        let open = card.show_error_json;
        box_el = box_el.child(
            row()
                .key(format!("m3d:inv-toggle:{key}"))
                .items_center()
                .gap(sp(1.0))
                .cursor(Cursor::Pointer)
                .role("button")
                .label(if open { "Hide JSON" } else { "Show JSON" })
                .press_on_return()
                .on_press(move |_s: &mut State, _tx: &mut Tx| {
                    update_card(&toggle_key, |c| c.show_error_json = !c.show_error_json);
                })
                .child(if open {
                    icons::chevron_down(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_right(12.0, t.fg_tertiary)
                })
                .child(
                    text(if open { "Hide JSON" } else { "Show JSON" })
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        );
        if open {
            box_el = box_el.child(
                col()
                    .w_full()
                    .max_h(220.0)
                    .padding(sp(2.0))
                    .radius(radius::SM)
                    .fill(t.bg_page)
                    .border(1.0, t.border_subtle)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        text(raw)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_secondary)
                            .w_full()
                            .wrap(),
                    ),
            );
        }
    }

    if !bare {
        box_el = box_el.my(sp(2.0));
    }

    if let Some(cap) = caption {
        col()
            .w_full()
            .min_w(0.0)
            .gap(sp(1.0))
            .child(box_el)
            .child(
                text(cap)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            )
    } else {
        box_el
    }
}

#[allow(clippy::too_many_arguments)]
fn render_scene_error_card(
    cx: &mut Cx<State>,
    t: &Tok,
    key: &str,
    err_msg: &str,
    card: &CardState,
    raw_json: Option<&str>,
    spec_value: &serde_json::Value,
    caption: Option<&str>,
    bare: bool,
) -> El {
    let retry_key = key.to_owned();
    let toggle_key = key.to_owned();
    let open = card.show_error_json;

    let mut box_el = col()
        .key(format!("m3d:scene-err:{key}"))
        .w_full()
        .min_w(0.0)
        .gap(sp(2.0))
        .padding(sp(3.0))
        .radius(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.bg_layer_1)
        .child(
            row()
                .items_center()
                .gap(sp(1.5))
                .child(icons::alert_triangle(14.0, t.status_danger_fg))
                .child(
                    text("3D scene unavailable")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Children(vec![
                            icons::refresh_cw(12.0, t.fg_primary),
                            text("Retry 3D")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary),
                        ]),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("m3d:scene-retry:{key}"))
                            .a11y_label("Retry 3D scene"),
                    )
                    .on_press(move |_st: &mut State, _tx: &mut Tx| {
                        update_card(&retry_key, |c| c.stage_error = None);
                    }),
                ),
        )
        .child(
            text(err_msg)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        )
        .child(
            row()
                .key(format!("m3d:serr-toggle:{key}"))
                .items_center()
                .gap(sp(1.0))
                .cursor(Cursor::Pointer)
                .role("button")
                .label(if open { "Hide JSON" } else { "Show JSON" })
                .press_on_return()
                .on_press(move |_s: &mut State, _tx: &mut Tx| {
                    update_card(&toggle_key, |c| c.show_error_json = !c.show_error_json);
                })
                .child(if open {
                    icons::chevron_down(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_right(12.0, t.fg_tertiary)
                })
                .child(
                    text(if open { "Hide JSON" } else { "Show JSON" })
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        );

    if open {
        let json_str = raw_json.map(str::to_owned).unwrap_or_else(|| {
            serde_json::to_string_pretty(spec_value).unwrap_or_else(|_| "{}".into())
        });
        box_el = box_el.child(
            col()
                .w_full()
                .max_h(220.0)
                .padding(sp(2.0))
                .radius(radius::SM)
                .fill(t.bg_page)
                .border(1.0, t.border_subtle)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(json_str)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    if !bare {
        box_el = box_el.my(sp(2.0));
    }

    if let Some(cap) = caption {
        col()
            .w_full()
            .min_w(0.0)
            .gap(sp(1.0))
            .child(box_el)
            .child(
                text(cap)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            )
    } else {
        box_el
    }
}

/// Comma-separated integer formatter (`12480` -> `"12,480"`).
fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        let rem = s.len() - i;
        if i > 0 && rem % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Unused helper retained to avoid unused import warning for `PathBuf` when local path
/// sources are constructed by future callers.
#[allow(dead_code)]
fn _local_model_source(path: PathBuf) -> ModelSource {
    ModelSource::Path(path)
}

// ---------------------------------------------------------------------------
// Unit tests (mirroring React card.test.ts, fallback.test.ts, scene.test.ts)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn view_preset_parses_all_names() {
        assert_eq!(ViewPreset::parse("iso"), Some(ViewPreset::Iso));
        assert_eq!(ViewPreset::parse("FRONT"), Some(ViewPreset::Front));
        assert_eq!(ViewPreset::parse("bot"), Some(ViewPreset::Bottom));
        assert_eq!(ViewPreset::parse("bottom"), Some(ViewPreset::Bottom));
        assert_eq!(ViewPreset::parse("hero"), Some(ViewPreset::Hero));
        assert_eq!(ViewPreset::parse("unknown"), None);
    }

    #[test]
    fn measure_push_cycle_and_format() {
        let mut st = MeasureState::default();
        push_measure_point(&mut st, [0.0, 0.0, 0.0]);
        assert_eq!(st.points.len(), 1);
        assert!(st.measurement.is_none());

        push_measure_point(&mut st, [3.0, 4.0, 0.0]);
        assert_eq!(st.points.len(), 2);
        let m = st.measurement.expect("measurement");
        assert!((m.distance - 5.0).abs() < 1e-5);
        assert!((m.dx - 3.0).abs() < 1e-5);
        assert!((m.dy - 4.0).abs() < 1e-5);
        assert_eq!(format_distance(m.distance, Some("mm")), "5.00 mm");

        // Third point resets cycle to [pt]
        push_measure_point(&mut st, [1.0, 2.0, 3.0]);
        assert_eq!(st.points.len(), 1);
        assert!(st.measurement.is_none());

        clear_measure_points(&mut st);
        assert!(st.points.is_empty());
    }

    #[test]
    fn parse_picked_point_formats() {
        assert_eq!(
            parse_picked_point(r#"{"point":[1.5,-2.0,3.25]}"#),
            Some([1.5, -2.0, 3.25])
        );
        assert_eq!(
            parse_picked_point(r#"{"x":1,"y":2,"z":3}"#),
            Some([1.0, 2.0, 3.0])
        );
        assert_eq!(
            parse_picked_point("point:1.0, 2.5, -0.5"),
            Some([1.0, 2.5, -0.5])
        );
        assert_eq!(parse_picked_point("Layer A: 42.3 K"), None);
    }

    #[test]
    fn fallback_decision_matrix() {
        let no_gpu = decide_fallback(false, false, None, false);
        assert!(no_gpu.show_fallback);
        assert_eq!(no_gpu.reason, Some(FallbackReason::WebglUnavailable));
        assert!(!no_gpu.can_retry);

        let lost = decide_fallback(true, true, None, false);
        assert!(lost.show_fallback);
        assert_eq!(lost.reason, Some(FallbackReason::ContextLost));
        assert!(lost.can_retry);

        let ext = decide_fallback(true, false, Some("External assets not supported"), false);
        assert!(ext.show_fallback);
        assert_eq!(ext.reason, Some(FallbackReason::ExternalAssets));
        assert!(!ext.can_retry);

        let ok = decide_fallback(true, false, None, false);
        assert!(!ok.show_fallback);
    }

    #[test]
    fn sidecar_and_external_gltf_detection() {
        assert_eq!(
            model_preview_sidecar("/tmp/artifacts/abc123.glb"),
            Some("/tmp/artifacts/abc123.preview.png".into())
        );
        assert_eq!(
            model_preview_sidecar("bracket.STL"),
            Some("bracket.preview.png".into())
        );
        assert_eq!(model_preview_sidecar("notes.txt"), None);

        let gltf = br#"{"buffers":[{"uri":"mesh.bin"},{"uri":"data:application/octet-stream;base64,AA=="}],"images":[{"uri":"tex.png"}]}"#;
        assert_eq!(
            find_external_gltf_refs(gltf),
            vec!["mesh.bin".to_owned(), "tex.png".to_owned()]
        );

        let glb = b"glTF\x02\x00\x00\x00";
        assert!(find_external_gltf_refs(glb).is_empty());
    }

    #[test]
    fn validate_scene3d_and_summary() {
        let spec = json!({
            "version": 1,
            "title": "Thermal Field",
            "units": "mm",
            "layers": [
                {
                    "kind": "points",
                    "label": "Sensors",
                    "color": "#52a2cc",
                    "positions": [[0, 0, 0], [1, 1, 1], [2, 2, 2]]
                },
                {
                    "kind": "surface",
                    "label": "Temp",
                    "colorMap": "viridis",
                    "domain": [20.0, 95.0],
                    "z": [[1, 2], [3, 4]]
                }
            ]
        });
        let info = validate_scene3d_spec(&spec).expect("valid scene");
        assert_eq!(info.title.as_deref(), Some("Thermal Field"));
        assert_eq!(info.layer_count, 2);
        assert_eq!(info.legend_items.len(), 2);
        let cb = info.colorbar.expect("colorbar");
        assert_eq!(cb.ramp, "viridis");
        assert!((cb.min - 20.0).abs() < 1e-5);
        assert!((cb.max - 95.0).abs() < 1e-5);
        assert!(info.summary_line.contains("2 layers"));
        assert!(info.summary_line.contains("3 pts"));

        let bad_ver = json!({"version": 2, "layers": [{"kind": "points"}]});
        assert!(validate_scene3d_spec(&bad_ver).is_err());

        let empty_layers = json!({"version": 1, "layers": []});
        assert!(validate_scene3d_spec(&empty_layers).is_err());
    }
}
