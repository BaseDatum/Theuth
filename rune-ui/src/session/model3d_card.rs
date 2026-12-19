//! Port of `crates/desktop/ui/src/components/chat/Model3dFence.tsx` and
//! `crates/desktop/ui/src/components/model3d/{Model3DStage,Model3DView,Scene3DView,camera,fallback}.tsx`.
//!
//! Renders `.scene3d` fences and 3D model artifacts (`.glb`, `.gltf`, `.stl`, `.3mf`)
//! with a 3D stage toolbar (camera presets: Iso/Front/Back/Left/Right/Top/Bot/Fit,
//! wireframe/shaded toggle, bounding dimensions readout, labels toggle, STL/GLB export,
//! engine re-render via `SessionCallTool`) over either an engine-rendered preview PNG
//! (`ArtifactBytes`) or an interactive geometric 3D canvas projection (`rune::canvas_with`).
//!
//! Owned by lane `session-artifacts`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, Drag, El, LineCap, Phase, Pixels, ScrollSpec, Shape, SurfaceFit, Tx,
    canvas_with, col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::session::diagram_frame::{b64_decode, hash_stem, save_bytes_dialog};
use crate::theme::{Tok, radius, sp, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry,
    DropdownMenuItemProps, badge, button_with, dropdown_menu, dropdown_menu_item, tooltip,
};
use crate::wire::methods;

const MAX_SCENE_ITEMS: usize = 200_000;

/// Camera presets matching `components/model3d/camera.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraPreset {
    Iso,
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

impl CameraPreset {
    const ALL: [Self; 7] = [
        Self::Iso,
        Self::Front,
        Self::Back,
        Self::Left,
        Self::Right,
        Self::Top,
        Self::Bottom,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Iso => "iso",
            Self::Front => "front",
            Self::Back => "back",
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bot",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Iso => "Iso",
            Self::Front => "Front",
            Self::Back => "Back",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Top => "Top",
            Self::Bottom => "Bot",
        }
    }

    /// `(yaw_rad, pitch_rad)` matching standard CAD orbit orientation.
    fn angles(self) -> (f32, f32) {
        use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};
        match self {
            Self::Iso => (FRAC_PI_4, 0.52),
            Self::Front => (0.0, 0.0),
            Self::Back => (PI, 0.0),
            Self::Left => (-FRAC_PI_2, 0.0),
            Self::Right => (FRAC_PI_2, 0.0),
            Self::Top => (0.0, FRAC_PI_2 - 0.02),
            Self::Bottom => (0.0, -FRAC_PI_2 + 0.02),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct OrbitState {
    preset: CameraPreset,
    yaw: f32,
    pitch: f32,
    zoom: f32,
    wireframe: bool,
    show_dims: bool,
    show_labels: bool,
    drag_yaw: f32,
    drag_pitch: f32,
    dragging: bool,
}

impl Default for OrbitState {
    fn default() -> Self {
        let (yaw, pitch) = CameraPreset::Iso.angles();
        Self {
            preset: CameraPreset::Iso,
            yaw,
            pitch,
            zoom: 1.0,
            wireframe: false,
            show_dims: true,
            show_labels: true,
            drag_yaw: yaw,
            drag_pitch: pitch,
            dragging: false,
        }
    }
}

fn orbit_store() -> &'static Mutex<HashMap<String, OrbitState>> {
    static MAP: OnceLock<Mutex<HashMap<String, OrbitState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_orbit(key: &str) -> OrbitState {
    orbit_store()
        .lock()
        .ok()
        .and_then(|m| m.get(key).copied())
        .unwrap_or_default()
}

fn update_orbit(key: &str, f: impl FnOnce(&mut OrbitState)) {
    if let Ok(mut m) = orbit_store().lock() {
        let st = m.entry(key.to_owned()).or_default();
        f(st);
    }
}

#[derive(Clone, Debug)]
enum PreviewCacheEntry {
    Loading,
    Image(Pixels),
    Unavailable,
}

fn preview_cache() -> &'static Mutex<HashMap<String, PreviewCacheEntry>> {
    static MAP: OnceLock<Mutex<HashMap<String, PreviewCacheEntry>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug)]
struct SceneSummary {
    title: Option<String>,
    layer_count: usize,
    layer_kinds: Vec<String>,
    points: Vec<[f32; 3]>,
    segments: Vec<([f32; 3], [f32; 3], usize)>,
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    summary_line: String,
    units: String,
}

impl SceneSummary {
    fn default_box(label: &str) -> Self {
        let mut segments = Vec::new();
        let corners = [
            [-1.0, -0.7, -0.8],
            [1.0, -0.7, -0.8],
            [1.0, 0.7, -0.8],
            [-1.0, 0.7, -0.8],
            [-1.0, -0.7, 0.8],
            [1.0, -0.7, 0.8],
            [1.0, 0.7, 0.8],
            [-1.0, 0.7, 0.8],
        ];
        let edges = [
            (0, 1), (1, 2), (2, 3), (3, 0),
            (4, 5), (5, 6), (6, 7), (7, 4),
            (0, 4), (1, 5), (2, 6), (3, 7),
        ];
        for (a, b) in edges {
            segments.push((corners[a], corners[b], 0));
        }
        Self {
            title: Some(label.to_owned()),
            layer_count: 1,
            layer_kinds: vec!["mesh".into()],
            points: corners.to_vec(),
            segments,
            bounds_min: [-1.0, -0.7, -0.8],
            bounds_max: [1.0, 0.7, 0.8],
            summary_line: format!("{label} · 3D model"),
            units: "mm".into(),
        }
    }

    fn dims(&self) -> [f32; 3] {
        [
            (self.bounds_max[0] - self.bounds_min[0]).abs().max(0.001),
            (self.bounds_max[1] - self.bounds_min[1]).abs().max(0.001),
            (self.bounds_max[2] - self.bounds_min[2]).abs().max(0.001),
        ]
    }
}

/// Parse & validate a `.scene3d` JSON document mirroring `Model3dFence.tsx`.
fn parse_scene3d(raw: &str) -> Result<SceneSummary, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty model3d block".into());
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("Invalid JSON in model3d block: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "model3d spec must be a JSON object".to_owned())?;

    if let Some(ver) = obj.get("version").and_then(|v| v.as_u64()) {
        if ver != 1 {
            return Err(format!("Unsupported scene3d schema version: {ver}"));
        }
    }
    let layers = obj
        .get("layers")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "scene3d spec requires a `layers` array".to_owned())?;

    let mut points: Vec<[f32; 3]> = Vec::new();
    let mut segments: Vec<([f32; 3], [f32; 3], usize)> = Vec::new();
    let mut kinds: Vec<String> = Vec::new();
    let mut total_items = 0usize;

    let read_pt = |v: &serde_json::Value| -> Option<[f32; 3]> {
        if let Some(arr) = v.as_array() {
            if arr.len() >= 3 {
                return Some([
                    arr[0].as_f64()? as f32,
                    arr[1].as_f64()? as f32,
                    arr[2].as_f64()? as f32,
                ]);
            }
        }
        if let Some(o) = v.as_object() {
            let x = o.get("x").and_then(|n| n.as_f64()).unwrap_or(0.0) as f32;
            let y = o.get("y").and_then(|n| n.as_f64()).unwrap_or(0.0) as f32;
            let z = o.get("z").and_then(|n| n.as_f64()).unwrap_or(0.0) as f32;
            return Some([x, y, z]);
        }
        None
    };

    for (li, layer) in layers.iter().enumerate() {
        let Some(lo) = layer.as_object() else { continue };
        let kind = lo
            .get("kind")
            .or_else(|| lo.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("layer")
            .to_owned();
        if !kinds.contains(&kind) {
            kinds.push(kind.clone());
        }

        // Points / vertices / positions
        for field in ["points", "vertices", "nodes", "positions"] {
            if let Some(arr) = lo.get(field).and_then(|v| v.as_array()) {
                total_items += arr.len();
                if total_items > MAX_SCENE_ITEMS {
                    return Err(format!("scene3d exceeds maximum {MAX_SCENE_ITEMS} primitives"));
                }
                let mut prev: Option<[f32; 3]> = None;
                for item in arr.iter().take(4096) {
                    if let Some(p) = read_pt(item) {
                        points.push(p);
                        if matches!(kind.as_str(), "line" | "lines" | "polyline" | "path" | "curve") {
                            if let Some(a) = prev {
                                segments.push((a, p, li));
                            }
                        }
                        prev = Some(p);
                    }
                }
            }
        }

        // Explicit edges / segments / indices
        if let Some(edges) = lo.get("edges").and_then(|v| v.as_array()) {
            for e in edges.iter().take(4096) {
                if let Some(pair) = e.as_array() {
                    if pair.len() == 2 {
                        if let (Some(a), Some(b)) = (pair[0].as_u64(), pair[1].as_u64()) {
                            if let (Some(&pa), Some(&pb)) =
                                (points.get(a as usize), points.get(b as usize))
                            {
                                segments.push((pa, pb, li));
                            }
                        } else if let (Some(pa), Some(pb)) = (read_pt(&pair[0]), read_pt(&pair[1])) {
                            segments.push((pa, pb, li));
                        }
                    }
                }
            }
        }

        // 3D bars (`bars: [{x, y, z, height}]` or `values`)
        if let Some(bars) = lo.get("bars").and_then(|v| v.as_array()) {
            for b in bars.iter().take(512) {
                if let Some(bo) = b.as_object() {
                    let x = bo.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                    let z = bo.get("z").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                    let h = bo
                        .get("height")
                        .or_else(|| bo.get("y"))
                        .or_else(|| bo.get("value"))
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1.0) as f32;
                    let base = [x, 0.0, z];
                    let top = [x, h, z];
                    points.push(base);
                    points.push(top);
                    segments.push((base, top, li));
                }
            }
        }

        // Surface grid (`z: [[f32]]`)
        if let Some(grid) = lo.get("grid").or_else(|| lo.get("z")).and_then(|v| v.as_array()) {
            let rows = grid.len().min(32);
            let mut mesh_pts: Vec<Vec<[f32; 3]>> = Vec::with_capacity(rows);
            for (r, row_v) in grid.iter().take(rows).enumerate() {
                if let Some(cols) = row_v.as_array() {
                    let mut rp = Vec::with_capacity(cols.len().min(32));
                    for (c, cell) in cols.iter().take(32).enumerate() {
                        if let Some(y) = cell.as_f64() {
                            let p = [c as f32, y as f32, r as f32];
                            points.push(p);
                            rp.push(p);
                        }
                    }
                    mesh_pts.push(rp);
                }
            }
            for r in 0..mesh_pts.len() {
                for c in 0..mesh_pts[r].len() {
                    if c + 1 < mesh_pts[r].len() {
                        segments.push((mesh_pts[r][c], mesh_pts[r][c + 1], li));
                    }
                    if r + 1 < mesh_pts.len() && c < mesh_pts[r + 1].len() {
                        segments.push((mesh_pts[r][c], mesh_pts[r + 1][c], li));
                    }
                }
            }
        }
    }

    let (mut bmin, mut bmax) = if let Some(&first) = points.first() {
        (first, first)
    } else {
        ([-1.0, -1.0, -1.0], [1.0, 1.0, 1.0])
    };
    for p in &points {
        for axis in 0..3 {
            if p[axis] < bmin[axis] {
                bmin[axis] = p[axis];
            }
            if p[axis] > bmax[axis] {
                bmax[axis] = p[axis];
            }
        }
    }

    let title = obj
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let units = obj
        .get("units")
        .and_then(|v| v.as_str())
        .unwrap_or("u")
        .to_owned();
    let summary_line = format!(
        "{} layer{}{}",
        layers.len(),
        if layers.len() == 1 { "" } else { "s" },
        if kinds.is_empty() {
            String::new()
        } else {
            format!(" ({})", kinds.join(", "))
        }
    );

    Ok(SceneSummary {
        title,
        layer_count: layers.len(),
        layer_kinds: kinds,
        points,
        segments,
        bounds_min: bmin,
        bounds_max: bmax,
        summary_line,
        units,
    })
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

thread_local! {
    static SCENE3D_CACHE: RefCell<HashMap<(u64, usize), Result<Arc<SceneSummary>, String>>> =
        RefCell::new(HashMap::new());
}

fn parse_scene3d_cached(raw: &str) -> Result<Arc<SceneSummary>, String> {
    let key = (hash_str(raw), raw.len());
    if let Some(hit) = SCENE3D_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let parsed = parse_scene3d(raw).map(Arc::new);
    SCENE3D_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() > 32 {
            map.clear();
        }
        map.insert(key, parsed.clone());
    });
    parsed
}

fn ensure_preview_image(s: &State, cache_key: &str, rev_key: &str, artifact_id: &str, session_id: &str) -> Option<Pixels> {
    if let Ok(map) = preview_cache().lock() {
        match map.get(cache_key) {
            Some(PreviewCacheEntry::Image(px)) => return Some(px.clone()),
            Some(PreviewCacheEntry::Loading | PreviewCacheEntry::Unavailable) => return None,
            None => {}
        }
    }
    if let Ok(mut map) = preview_cache().lock() {
        map.insert(cache_key.to_owned(), PreviewCacheEntry::Loading);
    }

    let ck = cache_key.to_owned();
    let rk = rev_key.to_owned();
    let sid = if session_id.is_empty() {
        None
    } else {
        Some(session_id.to_owned())
    };
    s.rpc.call_map::<methods::ArtifactBytes, Option<(u32, u32, Vec<u8>)>>(
        (artifact_id.to_owned(), sid),
        |payload| {
            if !payload.mime.starts_with("image/") {
                return None;
            }
            let bytes = b64_decode(&payload.bytes)?;
            rune::raster_rgba_contain(&bytes, 1280, 960, rune::ImageLimits::default()).ok()
        },
        move |st, res, _tx| {
            let entry = match res {
                Ok(Some((w, h, rgba))) => PreviewCacheEntry::Image(Pixels::from_rgba(w, h, rgba)),
                _ => PreviewCacheEntry::Unavailable,
            };
            if let Ok(mut map) = preview_cache().lock() {
                map.insert(ck, entry);
            }
            let rev = st.ui.highlighted_index(&rk);
            st.ui.set_highlighted_index(&rk, rev.wrapping_add(1));
        },
    );
    None
}

/// Frozen seam (`CONTRACT.md`): inline `model3d` / `scene3d` chat fence card.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    session_id: &str,
) -> El {
    let t = tok(cx);
    match parse_scene3d_cached(source) {
        Ok(summary) => render_stage_card(
            s,
            cx,
            t,
            key,
            summary.title.as_deref().unwrap_or("3D Scene"),
            &summary,
            Some(source),
            None,
            None,
            session_id,
            false,
        ),
        Err(err_msg) => render_error_card(s, cx, t, key, source, &err_msg, false),
    }
}

/// Full-pane viewer for `.glb` / `.gltf` / `.stl` / `.3mf` model artifacts (`Model3DView.tsx`).
pub fn view_model(
    s: &State,
    cx: &mut Cx<State>,
    artifact_id: &str,
    name: &str,
    preview_id: Option<&str>,
    session_id: &str,
) -> El {
    let t = tok(cx);
    let key = format!("m3d:art:{artifact_id}");
    let rev_key = format!("m3d:rev:{key}");
    let _rev = s.ui.highlighted_index(&rev_key);
    let preview_px = preview_id
        .and_then(|pid| ensure_preview_image(s, &format!("prev:{pid}"), &rev_key, pid, session_id));
    let summary = SceneSummary::default_box(name);

    render_stage_card(
        s,
        cx,
        t,
        &key,
        name,
        &summary,
        None,
        Some(artifact_id),
        preview_px,
        session_id,
        true,
    )
}

/// Full-pane viewer for `.scene3d` artifact files (`Scene3DView.tsx`).
pub fn view_scene(
    s: &State,
    cx: &mut Cx<State>,
    artifact_id: &str,
    name: &str,
    json_source: &str,
    session_id: &str,
) -> El {
    let t = tok(cx);
    let key = format!("m3d:scene:{artifact_id}");
    match parse_scene3d_cached(json_source) {
        Ok(summary) => render_stage_card(
            s,
            cx,
            t,
            &key,
            summary.title.as_deref().unwrap_or(name),
            &summary,
            Some(json_source),
            Some(artifact_id),
            None,
            session_id,
            true,
        ),
        Err(err_msg) => render_error_card(s, cx, t, &key, json_source, &err_msg, true),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_stage_card(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    key: &str,
    title: &str,
    summary: &SceneSummary,
    source_json: Option<&str>,
    artifact_id: Option<&str>,
    preview_px: Option<Pixels>,
    session_id: &str,
    fill: bool,
) -> El {
    let orbit_key = format!("m3d:orb:{key}");
    let src_key = format!("m3d:src:{key}");
    let export_key = format!("m3d:exp:{key}");
    let _rev = s.ui.highlighted_index(&orbit_key);
    let orbit = get_orbit(&orbit_key);
    let show_source = s.ui.is_open(&src_key);

    // Header + camera preset bar
    let header = build_header(
        s,
        cx,
        t,
        key,
        title,
        summary,
        &orbit_key,
        &src_key,
        &export_key,
        orbit,
        show_source,
        source_json,
        artifact_id,
        session_id,
    );

    let preset_bar = build_camera_bar(cx, t, key, &orbit_key, orbit, summary);

    // Stage body: Source JSON, engine-rendered preview PNG, or interactive 3D wireframe/shaded canvas
    let dark = cx.system_dark();
    let src_sig = source_json.map(|src| (hash_str(src), src.len()));
    let preview_sig = preview_px.as_ref().map(Pixels::size);
    let preview_rev = s.ui.highlighted_index(&format!("m3d:rev:{key}"));
    let stage_version = (
        (
            src_sig,
            artifact_id,
            dark,
            fill,
            show_source,
            preview_sig,
            preview_rev,
        ),
        (
            orbit.yaw.to_bits(),
            orbit.pitch.to_bits(),
            orbit.zoom.to_bits(),
            orbit.wireframe,
            orbit.show_labels,
            orbit.dragging,
        ),
    );
    let stage_body = rune::memo(format!("m3d:stage:{key}"), stage_version, || {
        if show_source {
            let src = source_json.unwrap_or("// Binary 3D model artifact");
            col()
                .w_full()
                .min_w(0.0)
                .padding(sp(3.0))
                .fill(t.bg_page)
                .scroll(ScrollSpec::default())
                .max_h(if fill { 800.0 } else { 320.0 })
                .child(
                    text(src)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                )
        } else if let Some(px) = preview_px {
            col()
                .w_full()
                .min_w(0.0)
                .min_h(if fill { 360.0 } else { 260.0 })
                .center()
                .fill(t.bg_page)
                .child(
                    el().key(format!("m3d:px:{key}"))
                        .w(if fill { 640.0 } else { 480.0 })
                        .h(if fill { 420.0 } else { 280.0 })
                        .pixels_fit(&px, SurfaceFit::Fit),
                )
        } else {
            build_geometric_canvas(t, key, &orbit_key, orbit, summary, fill)
        }
    });

    // Bounding dimensions footer strip
    let dims = summary.dims();
    let footer = row()
        .key(format!("m3d:foot:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            text(&summary.summary_line)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .truncate(),
        )
        .child(spacer())
        .child(if orbit.show_dims {
            text(format!(
                "{:.2} × {:.2} × {:.2} {}",
                dims[0], dims[1], dims[2], summary.units
            ))
            .font(text_xs_mono(weight::MEDIUM))
            .color(t.fg_tertiary)
        } else {
            text("Drag to orbit")
                .font(text_px(10.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
        });

    let mut card = col()
        .key(format!("m3d:card:{key}"))
        .w_full()
        .min_w(0.0)
        .clip_soft(0.0)
        .child(header)
        .child(preset_bar)
        .child(stage_body)
        .child(footer);

    if fill {
        card = card.h_full().grow(1.0).fill(t.bg_page);
    } else {
        card = card
            .my(sp(2.0))
            .radius(radius::MD)
            .clip_rounded(radius::MD)
            .border(1.0, t.border_default)
            .fill(t.bg_layer_1);
    }
    card
}

#[allow(clippy::too_many_arguments)]
fn build_header(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    title: &str,
    _summary: &SceneSummary,
    orbit_key: &str,
    src_key: &str,
    export_key: &str,
    orbit: OrbitState,
    show_source: bool,
    source_json: Option<&str>,
    artifact_id: Option<&str>,
    session_id: &str,
) -> El {
    let mut hdr = row()
        .key(format!("m3d:hdr:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(1.5))
        .px(sp(2.5))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::box_icon(13.0, t.fg_accent))
        .child(
            text(title)
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(badge(
            cx,
            if orbit.wireframe { "Wireframe" } else { "Shaded" },
            BadgeVariant::Secondary,
        ))
        .child(spacer());

    // Wireframe / Shaded toggle
    let ok_wf = orbit_key.to_owned();
    hdr = hdr.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::layers(12.0, t.fg_secondary)),
            ButtonProps::new(
                if orbit.wireframe {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::IconXs,
            )
            .key(format!("m3d:wf:{key}"))
            .a11y_label("Toggle wireframe / shaded"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            update_orbit(&ok_wf, |o| o.wireframe = !o.wireframe);
            let rev = s.ui.highlighted_index(&ok_wf);
            s.ui.set_highlighted_index(&ok_wf, rev.wrapping_add(1));
        }),
        if orbit.wireframe {
            "Switch to shaded"
        } else {
            "Switch to wireframe"
        },
    ));

    // Bounding dimensions toggle
    let ok_dm = orbit_key.to_owned();
    hdr = hdr.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::ruler(12.0, t.fg_secondary)),
            ButtonProps::new(
                if orbit.show_dims {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::IconXs,
            )
            .key(format!("m3d:dim:{key}"))
            .a11y_label("Toggle bounding dimensions"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            update_orbit(&ok_dm, |o| o.show_dims = !o.show_dims);
            let rev = s.ui.highlighted_index(&ok_dm);
            s.ui.set_highlighted_index(&ok_dm, rev.wrapping_add(1));
        }),
        "Toggle dimensions",
    ));

    // Source toggle (when JSON spec is present)
    if source_json.is_some() {
        let sk = src_key.to_owned();
        hdr = hdr.child(
            button_with(
                cx,
                ButtonContent::Text(if show_source {
                    "3D".into()
                } else {
                    "JSON".into()
                }),
                ButtonProps::new(
                    if show_source {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::Xs,
                )
                .key(format!("m3d:srcbtn:{key}")),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&sk);
            }),
        );
    }

    // Re-render via engine (`SessionCallTool` -> `model_render` / `scene3d_build`)
    if !session_id.is_empty() {
        let sid = session_id.to_owned();
        let art = artifact_id.map(str::to_owned);
        let src_opt = source_json.map(str::to_owned);
        let preset_name = orbit.preset.id().to_owned();
        hdr = hdr.child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::refresh_cw(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("m3d:rerender:{key}"))
                    .a11y_label("Re-render via engine"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let (tool_name, args) = if let Some(ref aid) = art {
                    (
                        "model_render".to_owned(),
                        serde_json::json!({
                            "artifact_id": aid,
                            "view": preset_name,
                        }),
                    )
                } else if let Some(ref spec) = src_opt {
                    (
                        "scene3d_build".to_owned(),
                        serde_json::json!({ "spec": spec }),
                    )
                } else {
                    return;
                };
                s.rpc.fire::<methods::SessionCallTool>((sid.clone(), tool_name, args));
            }),
            "Re-render via engine",
        ));
    }

    // Export dropdown: STL, GLB (via engine `model_export` tool), or `.scene3d` JSON
    let stem = hash_stem("model3d", title);
    let sid_stl = session_id.to_owned();
    let sid_glb = session_id.to_owned();
    let aid_stl = artifact_id.map(str::to_owned);
    let aid_glb = artifact_id.map(str::to_owned);
    let json_dl = source_json.map(str::to_owned);

    let export_trigger = tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::download(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{export_key}:trig"))
                .a11y_label("Export 3D model"),
        )
        .press_on_return(),
        "Export STL / GLB / JSON",
    );
    let mut items = Vec::new();
    if let Some(j) = json_dl {
        let st = stem.clone();
        items.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            export_key,
            "json",
            "Save .scene3d JSON…",
            DropdownMenuItemProps::default().icon(icons::file_code(13.0, t.fg_secondary)),
            move |_s, tx| {
                save_bytes_dialog(
                    tx,
                    &format!("{st}.scene3d"),
                    "Scene3D JSON",
                    "scene3d",
                    j.as_bytes().to_vec(),
                );
            },
        )));
    }
    if !sid_stl.is_empty() {
        items.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            export_key,
            "stl",
            "Export STL via engine",
            DropdownMenuItemProps::default().icon(icons::box_icon(13.0, t.fg_secondary)),
            move |s, _tx| {
                s.rpc.fire::<methods::SessionCallTool>((
                    sid_stl.clone(),
                    "model_export".into(),
                    serde_json::json!({
                        "format": "stl",
                        "artifact_id": aid_stl,
                    }),
                ));
            },
        )));
        items.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            export_key,
            "glb",
            "Export GLB via engine",
            DropdownMenuItemProps::default().icon(icons::boxes(13.0, t.fg_secondary)),
            move |s, _tx| {
                s.rpc.fire::<methods::SessionCallTool>((
                    sid_glb.clone(),
                    "model_export".into(),
                    serde_json::json!({
                        "format": "glb",
                        "artifact_id": aid_glb,
                    }),
                ));
            },
        )));
    }
    if !items.is_empty() {
        hdr = hdr.child(dropdown_menu(s, cx, export_key, export_trigger, items));
    }

    hdr
}

fn build_camera_bar(
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    orbit_key: &str,
    orbit: OrbitState,
    _summary: &SceneSummary,
) -> El {
    let mut bar = row()
        .key(format!("m3d:cams:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(2.0)
        .px(sp(2.5))
        .py(sp(1.0))
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    for preset in CameraPreset::ALL {
        let active = orbit.preset == preset;
        let ok = orbit_key.to_owned();
        bar = bar.child(
            button_with(
                cx,
                ButtonContent::Text(preset.label().into()),
                ButtonProps::new(
                    if active {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::Xs,
                )
                .key(format!("m3d:cam:{key}:{}", preset.id())),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                update_orbit(&ok, |o| {
                    let (y, p) = preset.angles();
                    o.preset = preset;
                    o.yaw = y;
                    o.pitch = p;
                });
                let rev = s.ui.highlighted_index(&ok);
                s.ui.set_highlighted_index(&ok, rev.wrapping_add(1));
            }),
        );
    }

    bar = bar.child(spacer());

    // Zoom controls + Fit
    let ok_out = orbit_key.to_owned();
    let ok_in = orbit_key.to_owned();
    let ok_fit = orbit_key.to_owned();
    bar = bar
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::zoom_out(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("m3d:zout:{key}"))
                    .a11y_label("Zoom out"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                update_orbit(&ok_out, |o| o.zoom = (o.zoom / 1.2).clamp(0.4, 4.0));
                let rev = s.ui.highlighted_index(&ok_out);
                s.ui.set_highlighted_index(&ok_out, rev.wrapping_add(1));
            }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::Text("Fit".into()),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("m3d:fit:{key}")),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                update_orbit(&ok_fit, |o| {
                    let (y, p) = CameraPreset::Iso.angles();
                    o.preset = CameraPreset::Iso;
                    o.yaw = y;
                    o.pitch = p;
                    o.zoom = 1.0;
                });
                let rev = s.ui.highlighted_index(&ok_fit);
                s.ui.set_highlighted_index(&ok_fit, rev.wrapping_add(1));
            }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::zoom_in(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("m3d:zin:{key}"))
                    .a11y_label("Zoom in"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                update_orbit(&ok_in, |o| o.zoom = (o.zoom * 1.2).clamp(0.4, 4.0));
                let rev = s.ui.highlighted_index(&ok_in);
                s.ui.set_highlighted_index(&ok_in, rev.wrapping_add(1));
            }),
        );

    bar
}

/// Interactive orthographic/perspective geometric 3D canvas projection using `rune::canvas_with`.
fn build_geometric_canvas(
    t: &Tok,
    _key: &str,
    orbit_key: &str,
    orbit: OrbitState,
    summary: &SceneSummary,
    fill: bool,
) -> El {
    let center = [
        (summary.bounds_min[0] + summary.bounds_max[0]) * 0.5,
        (summary.bounds_min[1] + summary.bounds_max[1]) * 0.5,
        (summary.bounds_min[2] + summary.bounds_max[2]) * 0.5,
    ];
    let dims = summary.dims();
    let max_dim = dims[0].max(dims[1]).max(dims[2]).max(0.001);
    let points = summary.points.clone();
    let segments = summary.segments.clone();
    let bmin = summary.bounds_min;
    let bmax = summary.bounds_max;

    let grid_col = t.border_subtle;
    let bbox_col = t.border_strong.alpha(0.6);
    let axis_x = t.status_danger_fg;
    let axis_y = t.status_success_fg;
    let axis_z = t.status_info_fg;
    let palette = [t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.fg_accent];
    let shaded_fill = t.fg_accent.alpha(0.12);
    let yaw = orbit.yaw;
    let pitch = orbit.pitch;
    let zoom = orbit.zoom;
    let wireframe = orbit.wireframe;
    let show_dims = orbit.show_dims;

    let cv = canvas_with(move |size, _scale| {
        let w = size[0].max(160.0);
        let h = size[1].max(140.0);
        let cx_pt = w * 0.5;
        let cy_pt = h * 0.52;
        let scale = (w.min(h) * 0.36 / max_dim) * zoom;
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();

        let project = |p: [f32; 3]| -> [f32; 2] {
            let x = p[0] - center[0];
            let y = p[1] - center[1];
            let z = p[2] - center[2];
            // Rotate around Y (yaw) then X (pitch)
            let x1 = x * cy - z * sy;
            let z1 = x * sy + z * cy;
            let y2 = y * cp - z1 * sp;
            [cx_pt + x1 * scale, cy_pt - y2 * scale]
        };

        let mut sh = Shape::new();

        // Ground reference grid (y = bmin[1])
        let gy = bmin[1];
        let half = max_dim * 0.75;
        let steps = 4i32;
        for i in -steps..=steps {
            let off = (i as f32 / steps as f32) * half;
            let a = project([center[0] + off, gy, center[2] - half]);
            let b = project([center[0] + off, gy, center[2] + half]);
            sh = sh.line(a, b, 1.0, LineCap::Butt, grid_col);
            let c = project([center[0] - half, gy, center[2] + off]);
            let d = project([center[0] + half, gy, center[2] + off]);
            sh = sh.line(c, d, 1.0, LineCap::Butt, grid_col);
        }

        // RGB origin triad (X/Y/Z axes)
        let origin = project([bmin[0], bmin[1], bmin[2]]);
        let ax_len = max_dim * 0.45;
        sh = sh
            .line(origin, project([bmin[0] + ax_len, bmin[1], bmin[2]]), 1.75, LineCap::Round, axis_x)
            .line(origin, project([bmin[0], bmin[1] + ax_len, bmin[2]]), 1.75, LineCap::Round, axis_y)
            .line(origin, project([bmin[0], bmin[1], bmin[2] + ax_len]), 1.75, LineCap::Round, axis_z);

        // Bounding box silhouette (shaded faces when !wireframe, edges when show_dims or empty)
        let bb = [
            [bmin[0], bmin[1], bmin[2]],
            [bmax[0], bmin[1], bmin[2]],
            [bmax[0], bmax[1], bmin[2]],
            [bmin[0], bmax[1], bmin[2]],
            [bmin[0], bmin[1], bmax[2]],
            [bmax[0], bmin[1], bmax[2]],
            [bmax[0], bmax[1], bmax[2]],
            [bmin[0], bmax[1], bmax[2]],
        ];
        if !wireframe && segments.len() <= 24 {
            let faces = [
                [0, 1, 2, 3],
                [4, 5, 6, 7],
                [0, 1, 5, 4],
                [2, 3, 7, 6],
            ];
            for f in faces {
                let poly = vec![
                    project(bb[f[0]]),
                    project(bb[f[1]]),
                    project(bb[f[2]]),
                    project(bb[f[3]]),
                ];
                sh = sh.fill(poly, shaded_fill);
            }
        }
        if show_dims {
            let bb_edges = [
                (0, 1), (1, 2), (2, 3), (3, 0),
                (4, 5), (5, 6), (6, 7), (7, 4),
                (0, 4), (1, 5), (2, 6), (3, 7),
            ];
            for (i, j) in bb_edges {
                sh = sh.line(project(bb[i]), project(bb[j]), 1.0, LineCap::Butt, bbox_col);
            }
        }

        // Scene geometry segments
        for &(a, b, li) in segments.iter().take(2048) {
            let col: Color = palette[li % palette.len()];
            let stroke_w = if wireframe { 1.35 } else { 1.75 };
            sh = sh.line(project(a), project(b), stroke_w, LineCap::Round, col);
        }

        // Scene scatter points
        let dot_r = if wireframe { 2.0 } else { 2.75 };
        for (i, &pt) in points.iter().take(1024).enumerate() {
            let p2 = project(pt);
            let col = palette[i % palette.len()];
            sh = sh.rounded_rect(
                [p2[0] - dot_r, p2[1] - dot_r, dot_r * 2.0, dot_r * 2.0],
                dot_r,
                col,
            );
        }

        sh
    });

    let ok_drag = orbit_key.to_owned();
    let ok_dbl = orbit_key.to_owned();
    let cursor = if orbit.dragging {
        Cursor::Grabbing
    } else {
        Cursor::Grab
    };

    let mut stage = el()
        .w_full()
        .min_w(0.0)
        .fill(t.bg_page)
        .cursor(cursor)
        .clip_soft(0.0)
        .child(cv.w_full().h_full())
        .on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| {
            update_orbit(&ok_drag, |o| match d.phase {
                Phase::Down => {
                    o.drag_yaw = o.yaw;
                    o.drag_pitch = o.pitch;
                    o.dragging = true;
                }
                Phase::Move => {
                    o.yaw = o.drag_yaw + d.dx * 0.01;
                    o.pitch = (o.drag_pitch + d.dy * 0.01).clamp(-1.5, 1.5);
                }
                Phase::Up => {
                    o.dragging = false;
                }
            });
            let rev = s.ui.highlighted_index(&ok_drag);
            s.ui.set_highlighted_index(&ok_drag, rev.wrapping_add(1));
        })
        .on_double_press(move |s: &mut State, _tx: &mut Tx| {
            update_orbit(&ok_dbl, |o| {
                let (y, p) = CameraPreset::Iso.angles();
                o.preset = CameraPreset::Iso;
                o.yaw = y;
                o.pitch = p;
                o.zoom = 1.0;
            });
            let rev = s.ui.highlighted_index(&ok_dbl);
            s.ui.set_highlighted_index(&ok_dbl, rev.wrapping_add(1));
        });

    if fill {
        stage = stage.grow(1.0).h_full().min_h(320.0);
    } else {
        stage = stage.h(280.0);
    }
    stage
}

fn render_error_card(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    source: &str,
    err_msg: &str,
    fill: bool,
) -> El {
    let reveal_key = format!("m3d:errsrc:{key}");
    let show_src = s.ui.is_open(&reveal_key);
    let rk = reveal_key.clone();

    let header = row()
        .key(format!("m3d:errhdr:{key}"))
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.0))
        .fill(t.status_danger_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border)
        .child(icons::alert_triangle(14.0, t.status_danger_fg))
        .child(
            text("3D scene unavailable")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.status_danger_fg)
                .truncate(),
        )
        .child(spacer())
        .child(
            button_with(
                cx,
                ButtonContent::Text(if show_src {
                    "Hide JSON".into()
                } else {
                    "Show JSON".into()
                }),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("m3d:errtoggle:{key}")),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&rk);
            }),
        );

    let mut body = col()
        .key(format!("m3d:errbody:{key}"))
        .w_full()
        .min_w(0.0)
        .padding(sp(3.0))
        .gap(sp(2.0))
        .child(
            text(err_msg)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    if show_src {
        body = body.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(sp(2.5))
                .radius(radius::SM)
                .border(1.0, t.border_subtle)
                .fill(t.bg_page)
                .scroll(ScrollSpec::default())
                .max_h(240.0)
                .child(
                    text(source)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                ),
        );
    }

    let card = col()
        .key(format!("m3d:errcard:{key}"))
        .w_full()
        .min_w(0.0)
        .items_start()
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.status_danger_border)
        .fill(t.bg_layer_1)
        .child(header)
        .child(body);

    if fill {
        card.h_full().grow(1.0)
    } else {
        card.my(sp(2.0))
    }
}
