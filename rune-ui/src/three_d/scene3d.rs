//! `.scene3d` v1 JSON parser, validator, deterministic 3D force-directed graph layout,
//! and scene geometry builder.
//!
//! Exact parity with `crates/theuth-3d-spec/src/{scene,layout}.rs` and
//! `crates/desktop/ui/src/components/model3d/useScene.ts`, supporting all 7
//! layer kinds (`points`, `lines`, `mesh`, `surface`, `graph`, `bars`, `labels`),
//! exact `Camera` (`mode`, `target`, `distance`, `yaw`, `pitch`, `fov`), `axes`
//! (`x`, `y`, `z`, `grid`, `ticks`), `legend`, `caption`, color ramps, and pickables.

use std::collections::HashMap;

use serde::Deserialize;

use crate::three_d::camera::{
    Bounds3, CameraMode, CameraSpec, camera_from_pos_target, normalize3_f32, sub3_f32,
};
use crate::three_d::geometry::{
    ColorbarInfo, LegendItem, MeshVertex, PickBar, PickGraphNode, PickPart, PointInstance,
    RenderScene, WorldLabel, WorldLabelKind, build_wire_edges, compute_vertex_normals, push_box,
    push_cone, push_cylinder, push_line_srgb, push_uv_sphere,
};
use crate::three_d::theme::{
    AXIS_COLOR_X, AXIS_COLOR_Y, AXIS_COLOR_Z, ColorRamp, ModelTheme, default_series_rgb,
    format_hex_rgb, parse_color_rgb, sample_ramp_rgb, scalar_for_point, srgb_to_linear,
};

// Validation limits matching `crates/theuth-3d-spec/src/limits.rs`.
pub const MAX_LAYERS: usize = 64;
pub const MAX_POINTS: usize = 200_000;
pub const MAX_SEGMENTS: usize = 200_000;
pub const MAX_MESH_VERTS: usize = 500_000;
pub const MAX_MESH_TRIS: usize = 500_000;
pub const MAX_SURFACE_DIM: usize = 512;
pub const MAX_GRAPH_NODES: usize = 5_000;
pub const MAX_GRAPH_EDGES: usize = 20_000;
pub const MAX_BARS: usize = 50_000;
pub const MAX_LABELS: usize = 500;
pub const MAX_STRING_LEN: usize = 512;

#[derive(Clone, Debug, Deserialize)]
pub struct Scene3d {
    #[serde(default)]
    pub v: Option<u32>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub camera: Option<CameraHint>,
    #[serde(default)]
    pub axes: Option<AxesSpec>,
    #[serde(default)]
    pub layers: Vec<Layer>,
    #[serde(default)]
    pub legend: Option<LegendSpec>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LegendSpec {
    #[serde(default)]
    pub items: Vec<LegendItemSpec>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LegendItemSpec {
    pub label: String,
    pub color: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AxesSpec {
    #[serde(default)]
    pub x: Option<AxisSpec>,
    #[serde(default)]
    pub y: Option<AxisSpec>,
    #[serde(default)]
    pub z: Option<AxisSpec>,
    #[serde(default)]
    pub grid: Option<bool>,
    #[serde(default)]
    pub ticks: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AxisSpec {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub range: Option<[f32; 2]>,
    #[serde(default)]
    pub unit: Option<String>,
}

/// Supports the canonical `theuth-3d-spec` `Camera` (`mode`, `target`, `distance`,
/// `yaw`, `pitch`, `fov`) as well as explicit `position`/`target` camera hints.
#[derive(Clone, Debug, Deserialize)]
pub struct CameraHint {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub target: Option<[f64; 3]>,
    #[serde(default)]
    pub distance: Option<f64>,
    #[serde(default)]
    pub yaw: Option<f64>,
    #[serde(default)]
    pub pitch: Option<f64>,
    #[serde(default)]
    pub position: Option<[f64; 3]>,
    #[serde(default)]
    pub fov: Option<f64>,
    #[serde(default)]
    pub ortho: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum ColorSpec {
    Hex(String),
    ByValue {
        by: String,
        #[serde(default)]
        ramp: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct GridSpec {
    pub nx: u32,
    pub ny: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Layer {
    Points {
        #[serde(default)]
        label: Option<String>,
        points: Vec<[f32; 3]>,
        #[serde(default)]
        size: Option<f32>,
        #[serde(default)]
        color: Option<ColorSpec>,
        #[serde(default)]
        opacity: Option<f32>,
    },
    Lines {
        #[serde(default)]
        label: Option<String>,
        /// Canonical `theuth-3d-spec` field: pairs of segment endpoints.
        #[serde(default)]
        segments: Vec<[[f32; 3]; 2]>,
        /// Optional polyline convenience field.
        #[serde(default)]
        polylines: Vec<Vec<[f32; 3]>>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        color: Option<ColorSpec>,
        #[serde(default)]
        opacity: Option<f32>,
    },
    Mesh {
        #[serde(default)]
        label: Option<String>,
        vertices: Vec<[f32; 3]>,
        /// Canonical `theuth-3d-spec` flat index buffer (multiple of 3).
        #[serde(default)]
        indices: Vec<u32>,
        /// Optional `[i0, i1, i2]` triangle list alias.
        #[serde(default)]
        triangles: Vec<[u32; 3]>,
        #[serde(default)]
        normals: Option<Vec<[f32; 3]>>,
        #[serde(default)]
        color: Option<ColorSpec>,
        #[serde(default)]
        wireframe: Option<bool>,
        #[serde(default)]
        opacity: Option<f32>,
    },
    Surface {
        #[serde(default)]
        label: Option<String>,
        /// Canonical `theuth-3d-spec` regular grid dimensions (`nx` x `ny`).
        #[serde(default)]
        grid: Option<GridSpec>,
        /// Canonical `theuth-3d-spec` height matrix (`nx` rows of length `ny`).
        #[serde(default)]
        heights: Option<Vec<Vec<f32>>>,
        /// Optional ramp override (`theuth-3d-spec` `SurfaceLayer::ramp`).
        #[serde(default)]
        ramp: Option<String>,
        /// Optional explicit coordinate grid (`xs`, `zs`, `ys`).
        #[serde(default)]
        xs: Option<Vec<f32>>,
        #[serde(default)]
        zs: Option<Vec<f32>>,
        #[serde(default)]
        ys: Option<Vec<Vec<f32>>>,
        #[serde(default)]
        color: Option<ColorSpec>,
        #[serde(default)]
        wireframe: Option<bool>,
        #[serde(default)]
        opacity: Option<f32>,
    },
    Graph {
        #[serde(default)]
        label: Option<String>,
        nodes: Vec<GraphNode>,
        #[serde(default)]
        edges: Vec<GraphEdge>,
        #[serde(default)]
        layout: Option<String>,
        #[serde(default)]
        seed: Option<u32>,
        #[serde(default)]
        directed: Option<bool>,
    },
    Bars {
        #[serde(default)]
        label: Option<String>,
        items: Vec<BarItem>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        color: Option<ColorSpec>,
    },
    Labels {
        #[serde(default)]
        label: Option<String>,
        items: Vec<LabelItem>,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct GraphNode {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub pos: Option<[f32; 3]>,
    #[serde(default)]
    pub size: Option<f32>,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub weight: Option<f32>,
    #[serde(default)]
    pub arrow: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BarItem {
    pub x: f32,
    pub z: f32,
    pub height: f32,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LabelItem {
    /// Canonical `theuth-3d-spec` world anchor point (`at`), also accepting `pos`.
    #[serde(alias = "pos")]
    pub at: [f32; 3],
    pub text: String,
    #[serde(default)]
    pub color: Option<String>,
}

/// Parse and validate a `serde_json::Value` into a `Scene3d`.
pub fn parse_and_validate(val: &serde_json::Value) -> Result<Scene3d, String> {
    let scene: Scene3d =
        serde_json::from_value(val.clone()).map_err(|e| format!("Invalid .scene3d JSON: {e}"))?;
    validate_scene(&scene)?;
    Ok(scene)
}

/// Validate `.scene3d` bounds, lengths, and finiteness matching `theuth-3d-spec`.
pub fn validate_scene(scene: &Scene3d) -> Result<(), String> {
    if let Some(v) = scene.v {
        if v != 1 {
            return Err(format!("Unsupported .scene3d schema version v={v} (expected 1)"));
        }
    }
    if let Some(ref title) = scene.title {
        if title.len() > MAX_STRING_LEN {
            return Err("Scene title exceeds maximum length".to_owned());
        }
    }
    if scene.layers.is_empty() {
        return Err("Scene has no layers".to_owned());
    }
    if scene.layers.len() > MAX_LAYERS {
        return Err(format!("Scene has too many layers (max {MAX_LAYERS})"));
    }

    for (idx, layer) in scene.layers.iter().enumerate() {
        match layer {
            Layer::Points { points, .. } => {
                if points.len() > MAX_POINTS {
                    return Err(format!("Layer {idx} points exceed max {MAX_POINTS}"));
                }
                for p in points {
                    check_vec3(*p, idx)?;
                }
            }
            Layer::Lines {
                segments,
                polylines,
                ..
            } => {
                let mut total = segments.len();
                for seg in segments {
                    check_vec3(seg[0], idx)?;
                    check_vec3(seg[1], idx)?;
                }
                for pl in polylines {
                    total += pl.len().saturating_sub(1);
                    for p in pl {
                        check_vec3(*p, idx)?;
                    }
                }
                if total > MAX_SEGMENTS {
                    return Err(format!("Layer {idx} line segments exceed max {MAX_SEGMENTS}"));
                }
            }
            Layer::Mesh {
                vertices,
                indices,
                triangles,
                normals,
                ..
            } => {
                if vertices.len() > MAX_MESH_VERTS {
                    return Err(format!("Layer {idx} mesh vertices exceed max {MAX_MESH_VERTS}"));
                }
                let tri_count = if !indices.is_empty() {
                    if indices.len() % 3 != 0 {
                        return Err(format!("Layer {idx} mesh indices length must be a multiple of 3"));
                    }
                    indices.len() / 3
                } else {
                    triangles.len()
                };
                if tri_count > MAX_MESH_TRIS {
                    return Err(format!("Layer {idx} mesh triangles exceed max {MAX_MESH_TRIS}"));
                }
                for v in vertices {
                    check_vec3(*v, idx)?;
                }
                if let Some(ns) = normals {
                    if ns.len() != vertices.len() {
                        return Err(format!("Layer {idx} mesh normals length mismatch"));
                    }
                }
                let n = vertices.len() as u32;
                for &i in indices {
                    if i >= n {
                        return Err(format!("Layer {idx} mesh index {i} out of bounds ({n})"));
                    }
                }
                for tri in triangles {
                    if tri[0] >= n || tri[1] >= n || tri[2] >= n {
                        return Err(format!("Layer {idx} mesh triangle index out of bounds"));
                    }
                }
            }
            Layer::Surface {
                grid,
                heights,
                xs,
                zs,
                ys,
                ..
            } => {
                if let (Some(g), Some(h)) = (grid, heights) {
                    let nx = g.nx as usize;
                    let ny = g.ny as usize;
                    if nx < 2 || ny < 2 {
                        return Err(format!("Layer {idx} surface grid must be at least 2x2"));
                    }
                    if nx > MAX_SURFACE_DIM || ny > MAX_SURFACE_DIM {
                        return Err(format!(
                            "Layer {idx} surface dimensions exceed max {MAX_SURFACE_DIM}"
                        ));
                    }
                    if h.len() != nx || h.iter().any(|row| row.len() != ny) {
                        return Err(format!(
                            "Layer {idx} surface heights must be [nx][ny] ({nx}x{ny})"
                        ));
                    }
                } else if let (Some(xv), Some(zv), Some(yv)) = (xs, zs, ys) {
                    if xv.len() < 2 || zv.len() < 2 {
                        return Err(format!("Layer {idx} surface requires at least 2x2 grid"));
                    }
                    if xv.len() > MAX_SURFACE_DIM || zv.len() > MAX_SURFACE_DIM {
                        return Err(format!(
                            "Layer {idx} surface dimensions exceed max {MAX_SURFACE_DIM}"
                        ));
                    }
                    if yv.len() != zv.len() || yv.iter().any(|row| row.len() != xv.len()) {
                        return Err(format!("Layer {idx} surface ys dimensions mismatch"));
                    }
                } else {
                    return Err(format!("Layer {idx} surface missing grid/heights"));
                }
            }
            Layer::Graph { nodes, edges, .. } => {
                if nodes.len() > MAX_GRAPH_NODES {
                    return Err(format!("Layer {idx} graph nodes exceed max {MAX_GRAPH_NODES}"));
                }
                if edges.len() > MAX_GRAPH_EDGES {
                    return Err(format!("Layer {idx} graph edges exceed max {MAX_GRAPH_EDGES}"));
                }
            }
            Layer::Bars { items, .. } => {
                if items.len() > MAX_BARS {
                    return Err(format!("Layer {idx} bars exceed max {MAX_BARS}"));
                }
            }
            Layer::Labels { items, .. } => {
                if items.len() > MAX_LABELS {
                    return Err(format!("Layer {idx} labels exceed max {MAX_LABELS}"));
                }
            }
        }
    }
    Ok(())
}

#[inline]
fn check_vec3(p: [f32; 3], layer_idx: usize) -> Result<(), String> {
    if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
        Ok(())
    } else {
        Err(format!("Layer {layer_idx} contains non-finite coordinate"))
    }
}

/// Map surface grid indices `(ix, iz)` into `[-1, 1] x [-1, 1]` matching `camera_math.rs`.
#[inline]
fn surface_grid_xz(ix: usize, iz: usize, nx: usize, ny: usize) -> (f32, f32) {
    let x = if nx > 1 {
        (ix as f32 / (nx - 1) as f32) * 2.0 - 1.0
    } else {
        0.0
    };
    let z = if ny > 1 {
        (iz as f32 / (ny - 1) as f32) * 2.0 - 1.0
    } else {
        0.0
    };
    (x, z)
}

#[inline]
fn eval_scalar(p: [f32; 3], by: &str) -> f32 {
    match by {
        "x" => p[0],
        "y" | "height" => p[1],
        "z" => p[2],
        "residual" => p[1].abs(),
        other => scalar_for_point(p, other),
    }
}

/// Deterministic Mulberry32 PRNG matching `crates/theuth-3d-spec/src/layout.rs` and `useScene.ts`.
struct Mulberry32(u32);

impl Mulberry32 {
    fn new(seed: u32) -> Self {
        Self(seed)
    }

    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x6D2B_79F5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        ((t ^ (t >> 14)) as f32) / 4_294_967_296.0
    }
}

/// Seeded deterministic 3D Fruchterman–Reingold force-directed layout matching `layout.rs`.
pub fn layout_graph(
    nodes: &[GraphNode],
    edges: &[GraphEdge],
    layout_mode: Option<&str>,
    seed: u32,
) -> Vec<[f32; 3]> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let force_mode = layout_mode.unwrap_or("force");
    let all_explicit = nodes.iter().all(|nd| nd.pos.is_some());
    if force_mode == "none" || all_explicit {
        return nodes
            .iter()
            .enumerate()
            .map(|(i, nd)| {
                nd.pos.unwrap_or_else(|| {
                    let ang = (i as f32 / n.max(1) as f32) * std::f32::consts::TAU;
                    [ang.cos() * 2.0, 0.0, ang.sin() * 2.0]
                })
            })
            .collect();
    }

    let mut rng = Mulberry32::new(seed);
    let mut pos: Vec<[f32; 3]> = Vec::with_capacity(n);
    let mut pinned: Vec<bool> = Vec::with_capacity(n);
    let radius = (n as f32).cbrt().max(1.0) * 1.6;

    for nd in nodes {
        if let Some(p) = nd.pos {
            pos.push(p);
            pinned.push(true);
        } else {
            let u = rng.next_f32() * 2.0 - 1.0;
            let theta = rng.next_f32() * std::f32::consts::TAU;
            let r = radius * rng.next_f32().cbrt().max(0.15);
            let s = (1.0 - u * u).max(0.0).sqrt();
            pos.push([r * s * theta.cos(), r * u, r * s * theta.sin()]);
            pinned.push(false);
        }
    }

    let id_to_idx: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, nd)| (nd.id.as_str(), i))
        .collect();
    let edge_pairs: Vec<(usize, usize, f32)> = edges
        .iter()
        .filter_map(|e| {
            let a = *id_to_idx.get(e.from.as_str())?;
            let b = *id_to_idx.get(e.to.as_str())?;
            if a == b {
                None
            } else {
                Some((a, b, e.weight.or(e.width).unwrap_or(1.0).clamp(0.2, 8.0)))
            }
        })
        .collect();

    let k = (radius * 2.0) / (n as f32).cbrt().max(1.0);
    let k2 = k * k;
    let iters = if n > 600 { 60 } else { 120 };
    let mut disp = vec![[0.0_f32; 3]; n];

    for iter in 0..iters {
        for d in &mut disp {
            *d = [0.0, 0.0, 0.0];
        }
        let temp = (radius * 0.45) * (1.0 - iter as f32 / iters as f32).max(0.02);

        let stride = if n > 400 { (n / 250).max(1) } else { 1 };
        for i in 0..n {
            let mut j = i + 1;
            while j < n {
                let dx = pos[i][0] - pos[j][0];
                let dy = pos[i][1] - pos[j][1];
                let dz = pos[i][2] - pos[j][2];
                let dist_sq = (dx * dx + dy * dy + dz * dz).max(1e-4);
                let dist = dist_sq.sqrt();
                let force = (k2 / dist) * (stride as f32);
                let fx = (dx / dist) * force;
                let fy = (dy / dist) * force;
                let fz = (dz / dist) * force;
                disp[i][0] += fx;
                disp[i][1] += fy;
                disp[i][2] += fz;
                disp[j][0] -= fx;
                disp[j][1] -= fy;
                disp[j][2] -= fz;
                j += stride;
            }
        }

        for &(a, b, w) in &edge_pairs {
            let dx = pos[a][0] - pos[b][0];
            let dy = pos[a][1] - pos[b][1];
            let dz = pos[a][2] - pos[b][2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-4);
            let force = (dist * dist / k) * w.sqrt();
            let fx = (dx / dist) * force;
            let fy = (dy / dist) * force;
            let fz = (dz / dist) * force;
            disp[a][0] -= fx;
            disp[a][1] -= fy;
            disp[a][2] -= fz;
            disp[b][0] += fx;
            disp[b][1] += fy;
            disp[b][2] += fz;
        }

        for i in 0..n {
            disp[i][0] -= pos[i][0] * 0.08;
            disp[i][1] -= pos[i][1] * 0.08;
            disp[i][2] -= pos[i][2] * 0.08;
        }

        for i in 0..n {
            if pinned[i] {
                continue;
            }
            let d = disp[i];
            let mag = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
            let step = mag.min(temp);
            pos[i][0] += (d[0] / mag) * step;
            pos[i][1] += (d[1] / mag) * step;
            pos[i][2] += (d[2] / mag) * step;
        }
    }

    if !pinned.iter().any(|&p| p) {
        let mut mean = [0.0_f32; 3];
        for p in &pos {
            mean[0] += p[0];
            mean[1] += p[1];
            mean[2] += p[2];
        }
        let inv = 1.0 / n as f32;
        mean[0] *= inv;
        mean[1] *= inv;
        mean[2] *= inv;
        for p in &mut pos {
            p[0] -= mean[0];
            p[1] -= mean[1];
            p[2] -= mean[2];
        }
    }

    pos
}

/// Format an axis tick value cleanly matching `formatTickValue` in `useScene.ts`.
pub fn format_tick_value(v: f32) -> String {
    if !v.is_finite() || v.abs() < 1e-6 {
        return "0".to_owned();
    }
    let abs = v.abs();
    if abs >= 10_000.0 || abs < 0.01 {
        format!("{v:.1e}")
    } else if (v - v.round()).abs() < 1e-3 {
        format!("{}", v.round() as i64)
    } else if abs >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// Resolve per-point sRGB colors from a `ColorSpec`, also registering a colorbar if ramp-mapped.
fn resolve_colors(
    points: &[[f32; 3]],
    spec: Option<&ColorSpec>,
    fallback_rgb: [f32; 3],
    colorbar: &mut Option<ColorbarInfo>,
) -> (Vec<[f32; 3]>, Option<String>, Option<ColorRamp>, Option<String>) {
    match spec {
        Some(ColorSpec::ByValue { by, ramp: r_name }) => {
            let r = ColorRamp::from_name(r_name.as_deref().unwrap_or("viridis"));
            let mut lo = f32::INFINITY;
            let mut hi = f32::NEG_INFINITY;
            for &p in points {
                let s = eval_scalar(p, by);
                if s < lo {
                    lo = s;
                }
                if s > hi {
                    hi = s;
                }
            }
            if !lo.is_finite() || !hi.is_finite() {
                lo = 0.0;
                hi = 1.0;
            }
            if colorbar.is_none() {
                *colorbar = Some(ColorbarInfo {
                    ramp: r,
                    by: by.clone(),
                    min: lo,
                    max: hi,
                });
            }
            let span = (hi - lo).abs().max(1e-6);
            let cols = points
                .iter()
                .map(|&p| sample_ramp_rgb(r, (eval_scalar(p, by) - lo) / span))
                .collect();
            (cols, Some(by.clone()), Some(r), None)
        }
        Some(ColorSpec::Hex(hex)) => {
            let rgb = parse_color_rgb(hex).unwrap_or(fallback_rgb);
            (
                vec![rgb; points.len()],
                None,
                None,
                Some(format_hex_rgb(rgb)),
            )
        }
        None => (
            vec![fallback_rgb; points.len()],
            None,
            None,
            Some(format_hex_rgb(fallback_rgb)),
        ),
    }
}

/// Build a full `RenderScene` from a validated `Scene3d` and `ModelTheme`.
pub fn build_render_scene(scene: &Scene3d, theme: &ModelTheme, revision: u64) -> RenderScene {
    let mut vertices = Vec::<MeshVertex>::new();
    let mut indices = Vec::<u32>::new();
    let mut lines = Vec::<crate::three_d::geometry::LineVertex>::new();
    let mut points = Vec::<PointInstance>::new();
    let mut parts = Vec::<PickPart>::new();
    let mut legend = Vec::<LegendItem>::new();
    let mut colorbar: Option<ColorbarInfo> = None;
    let mut world_labels = Vec::<WorldLabel>::new();
    let mut axis_labels = Vec::<WorldLabel>::new();
    let mut bounds = Bounds3::EMPTY;
    let mut summary_bits = Vec::<String>::new();

    // Explicit legend entries from `scene.legend` take priority over auto-derived ones.
    let has_explicit_legend = if let Some(ref leg) = scene.legend {
        for item in &leg.items {
            legend.push(LegendItem {
                label: item.label.clone(),
                color_rgb: parse_color_rgb(&item.color).unwrap_or(theme.accent),
            });
        }
        !leg.items.is_empty()
    } else {
        false
    };

    let bg_override = scene.background.as_deref().and_then(parse_color_rgb);

    for (layer_idx, layer) in scene.layers.iter().enumerate() {
        let fallback_rgb = default_series_rgb(layer_idx);
        match layer {
            Layer::Points {
                label,
                points: pts,
                size,
                color,
                opacity,
            } => {
                let name = label
                    .clone()
                    .unwrap_or_else(|| format!("Points {}", layer_idx + 1));
                let sz = (size.unwrap_or(3.0).clamp(1.0, 24.0) * 1.5).clamp(2.5, 36.0);
                let alpha = opacity.unwrap_or(1.0).clamp(0.05, 1.0);
                let (cols, color_by, ramp, fixed_color) =
                    resolve_colors(pts, color.as_ref(), fallback_rgb, &mut colorbar);

                if !has_explicit_legend {
                    if let Some(ref hex) = fixed_color {
                        if let Some(rgb) = parse_color_rgb(hex) {
                            legend.push(LegendItem {
                                label: name.clone(),
                                color_rgb: rgb,
                            });
                        }
                    }
                }

                let mut layer_bounds = Bounds3::EMPTY;
                for (&p, rgb) in pts.iter().zip(cols.into_iter()) {
                    layer_bounds.include_point_f32(p);
                    bounds.include_point_f32(p);
                    let lin = srgb_to_linear(rgb);
                    points.push(PointInstance {
                        pos: p,
                        size_px: sz,
                        color: [lin[0], lin[1], lin[2], alpha],
                    });
                }

                if !pts.is_empty() {
                    summary_bits.push(format!("{} pts", pts.len()));
                    parts.push(PickPart::Points {
                        name,
                        points: pts.clone(),
                        color_by,
                        ramp,
                        fixed_color,
                        bounds: layer_bounds,
                    });
                }
            }

            Layer::Lines {
                label,
                segments: raw_segs,
                polylines,
                color,
                opacity,
                ..
            } => {
                let name = label
                    .clone()
                    .unwrap_or_else(|| format!("Lines {}", layer_idx + 1));
                let alpha = opacity.unwrap_or(1.0).clamp(0.05, 1.0);

                let mut segs: Vec<([f32; 3], [f32; 3])> = Vec::with_capacity(raw_segs.len());
                for s in raw_segs {
                    segs.push((s[0], s[1]));
                }
                for pl in polylines {
                    for w in pl.windows(2) {
                        segs.push((w[0], w[1]));
                    }
                }

                let mids: Vec<[f32; 3]> = segs
                    .iter()
                    .map(|&(a, b)| {
                        [
                            0.5 * (a[0] + b[0]),
                            0.5 * (a[1] + b[1]),
                            0.5 * (a[2] + b[2]),
                        ]
                    })
                    .collect();
                let (cols, _, _, fixed_color) =
                    resolve_colors(&mids, color.as_ref(), fallback_rgb, &mut colorbar);

                if !has_explicit_legend {
                    if let Some(ref hex) = fixed_color {
                        if let Some(rgb) = parse_color_rgb(hex) {
                            legend.push(LegendItem {
                                label: name.clone(),
                                color_rgb: rgb,
                            });
                        }
                    }
                }

                let mut layer_bounds = Bounds3::EMPTY;
                for (&(a, b), rgb) in segs.iter().zip(cols.into_iter()) {
                    layer_bounds.include_point_f32(a);
                    layer_bounds.include_point_f32(b);
                    bounds.include_point_f32(a);
                    bounds.include_point_f32(b);
                    push_line_srgb(&mut lines, a, b, rgb, alpha);
                }

                if !segs.is_empty() {
                    summary_bits.push(format!("{} lines", segs.len()));
                    parts.push(PickPart::Lines {
                        name,
                        segments: segs,
                        bounds: layer_bounds,
                    });
                }
            }

            Layer::Mesh {
                label,
                vertices: verts,
                indices: raw_indices,
                triangles,
                normals,
                color,
                wireframe,
                opacity,
            } => {
                let name = label
                    .clone()
                    .unwrap_or_else(|| format!("Mesh {}", layer_idx + 1));
                let alpha = opacity.unwrap_or(1.0).clamp(0.05, 1.0);
                let flat_indices: Vec<u32> = if !raw_indices.is_empty() {
                    raw_indices.clone()
                } else {
                    triangles.iter().flat_map(|t| [t[0], t[1], t[2]]).collect()
                };

                let (vcols, _, _, fixed_color) =
                    resolve_colors(verts, color.as_ref(), theme.default_mesh, &mut colorbar);
                if !has_explicit_legend {
                    if let Some(ref hex) = fixed_color {
                        if let Some(rgb) = parse_color_rgb(hex) {
                            legend.push(LegendItem {
                                label: name.clone(),
                                color_rgb: rgb,
                            });
                        }
                    }
                }

                let mut layer_bounds = Bounds3::EMPTY;
                for &v in verts {
                    layer_bounds.include_point_f32(v);
                    bounds.include_point_f32(v);
                }
                let computed_normals = match normals {
                    Some(ns) if ns.len() == verts.len() => ns.clone(),
                    _ => compute_vertex_normals(verts, &flat_indices),
                };

                let base = vertices.len() as u32;
                let tri_start = indices.len() / 3;
                let tri_count = flat_indices.len() / 3;

                if wireframe.unwrap_or(false) {
                    for tri in flat_indices.chunks_exact(3) {
                        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                        let c = vcols[i0];
                        push_line_srgb(&mut lines, verts[i0], verts[i1], c, alpha);
                        push_line_srgb(&mut lines, verts[i1], verts[i2], c, alpha);
                        push_line_srgb(&mut lines, verts[i2], verts[i0], c, alpha);
                    }
                } else {
                    for (i, &pos) in verts.iter().enumerate() {
                        let lin = srgb_to_linear(vcols[i]);
                        vertices.push(MeshVertex {
                            pos,
                            normal: normalize3_f32(computed_normals[i]),
                            color: [lin[0], lin[1], lin[2], alpha],
                            mr: [0.12, 0.55],
                        });
                    }
                    for &idx in &flat_indices {
                        indices.push(base + idx);
                    }
                }

                if tri_count > 0 {
                    summary_bits.push(format!("{tri_count} tris"));
                    parts.push(PickPart::Mesh {
                        name,
                        tri_start,
                        tri_count: if wireframe.unwrap_or(false) { 0 } else { tri_count },
                        bounds: layer_bounds,
                        color_hex: fixed_color,
                        is_surface: false,
                    });
                }
            }

            Layer::Surface {
                label,
                grid,
                heights,
                ramp: ramp_override,
                xs,
                zs,
                ys,
                color,
                wireframe,
                opacity,
            } => {
                let name = label
                    .clone()
                    .unwrap_or_else(|| format!("Surface {}", layer_idx + 1));
                let alpha = opacity.unwrap_or(1.0).clamp(0.05, 1.0);

                // Support both canonical `grid`+`heights` (`nx` x `ny`) and explicit `xs`/`zs`/`ys`.
                let (nx, nz, grid_pos): (usize, usize, Vec<[f32; 3]>) =
                    if let (Some(g), Some(h)) = (grid, heights) {
                        let nx = g.nx as usize;
                        let ny = g.ny as usize;
                        let mut pts = Vec::with_capacity(nx * ny);
                        for (ix, row) in h.iter().enumerate() {
                            for (iz, &yv) in row.iter().enumerate() {
                                let (x, z) = surface_grid_xz(ix, iz, nx, ny);
                                pts.push([x, if yv.is_finite() { yv } else { 0.0 }, z]);
                            }
                        }
                        // Stored row-major as `[ix * ny + iz]`
                        (ny, nx, pts)
                    } else if let (Some(xv), Some(zv), Some(yv)) = (xs, zs, ys) {
                        let nx = xv.len();
                        let nz = zv.len();
                        let mut pts = Vec::with_capacity(nx * nz);
                        for (iz, &z) in zv.iter().enumerate() {
                            for (ix, &x) in xv.iter().enumerate() {
                                let h = yv[iz][ix];
                                pts.push([x, if h.is_finite() { h } else { 0.0 }, z]);
                            }
                        }
                        (nx, nz, pts)
                    } else {
                        continue;
                    };

                let mut layer_bounds = Bounds3::EMPTY;
                for &p in &grid_pos {
                    layer_bounds.include_point_f32(p);
                    bounds.include_point_f32(p);
                }

                let effective_spec = if let Some(ref r_name) = ramp_override {
                    Some(ColorSpec::ByValue {
                        by: "height".to_owned(),
                        ramp: Some(r_name.clone()),
                    })
                } else {
                    color.clone().or_else(|| {
                        Some(ColorSpec::ByValue {
                            by: "height".to_owned(),
                            ramp: Some("viridis".to_owned()),
                        })
                    })
                };
                let (vcols, _, _, fixed_color) =
                    resolve_colors(&grid_pos, effective_spec.as_ref(), fallback_rgb, &mut colorbar);

                let mut local_indices = Vec::with_capacity((nx - 1) * (nz - 1) * 6);
                for iz in 0..(nz - 1) {
                    for ix in 0..(nx - 1) {
                        let i00 = (iz * nx + ix) as u32;
                        let i10 = (iz * nx + ix + 1) as u32;
                        let i01 = ((iz + 1) * nx + ix) as u32;
                        let i11 = ((iz + 1) * nx + ix + 1) as u32;
                        local_indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
                    }
                }
                let grid_normals = compute_vertex_normals(&grid_pos, &local_indices);

                let base = vertices.len() as u32;
                let tri_start = indices.len() / 3;
                for (i, &p) in grid_pos.iter().enumerate() {
                    let lin = srgb_to_linear(vcols[i]);
                    vertices.push(MeshVertex {
                        pos: p,
                        normal: grid_normals[i],
                        color: [lin[0], lin[1], lin[2], alpha],
                        mr: [0.08, 0.58],
                    });
                }
                for &idx in &local_indices {
                    indices.push(base + idx);
                }

                if wireframe.unwrap_or(false) {
                    let wire_col = if theme.dark {
                        [0.92, 0.88, 0.82]
                    } else {
                        [0.22, 0.19, 0.16]
                    };
                    for iz in 0..nz {
                        for ix in 0..(nx - 1) {
                            push_line_srgb(
                                &mut lines,
                                grid_pos[iz * nx + ix],
                                grid_pos[iz * nx + ix + 1],
                                wire_col,
                                0.35,
                            );
                        }
                    }
                    for ix in 0..nx {
                        for iz in 0..(nz - 1) {
                            push_line_srgb(
                                &mut lines,
                                grid_pos[iz * nx + ix],
                                grid_pos[(iz + 1) * nx + ix],
                                wire_col,
                                0.35,
                            );
                        }
                    }
                }

                let tri_count = local_indices.len() / 3;
                if tri_count > 0 {
                    summary_bits.push(format!("{nx}×{nz} surface"));
                    parts.push(PickPart::Mesh {
                        name,
                        tri_start,
                        tri_count,
                        bounds: layer_bounds,
                        color_hex: fixed_color,
                        is_surface: true,
                    });
                }
            }

            Layer::Graph {
                label,
                nodes,
                edges,
                layout,
                seed,
                directed,
            } => {
                let name = label
                    .clone()
                    .unwrap_or_else(|| format!("Graph {}", layer_idx + 1));
                let positions = layout_graph(nodes, edges, layout.as_deref(), seed.unwrap_or(42));
                let id_to_idx: HashMap<&str, usize> = nodes
                    .iter()
                    .enumerate()
                    .map(|(i, nd)| (nd.id.as_str(), i))
                    .collect();

                let mut layer_bounds = Bounds3::EMPTY;
                let mut pick_nodes = Vec::with_capacity(nodes.len());
                let (stacks, slices) = if nodes.len() > 400 { (6, 8) } else { (10, 14) };

                for (i, nd) in nodes.iter().enumerate() {
                    let p = positions[i];
                    let r = nd.size.unwrap_or(0.18).clamp(0.04, 1.5);
                    let rgb = nd
                        .color
                        .as_deref()
                        .and_then(parse_color_rgb)
                        .unwrap_or(fallback_rgb);
                    push_uv_sphere(
                        &mut vertices,
                        &mut indices,
                        p,
                        r,
                        rgb,
                        1.0,
                        0.15,
                        0.42,
                        stacks,
                        slices,
                    );
                    layer_bounds.include_point_f32([p[0] - r, p[1] - r, p[2] - r]);
                    layer_bounds.include_point_f32([p[0] + r, p[1] + r, p[2] + r]);
                    bounds.include_point_f32([p[0] - r, p[1] - r, p[2] - r]);
                    bounds.include_point_f32([p[0] + r, p[1] + r, p[2] + r]);
                    if let Some(ref lbl) = nd.label {
                        if nodes.len() <= 80 {
                            world_labels.push(WorldLabel {
                                pos: [p[0], p[1] + r * 1.4, p[2]],
                                text: lbl.clone(),
                                color_rgb: Some(rgb),
                                kind: WorldLabelKind::Annotation,
                            });
                        }
                    }
                    pick_nodes.push(PickGraphNode {
                        id: nd.id.clone(),
                        label: nd.label.clone(),
                        pos: p,
                        radius: r,
                        color_hex: Some(format_hex_rgb(rgb)),
                    });
                }

                let edge_default_rgb = if theme.dark {
                    [0.62, 0.58, 0.52]
                } else {
                    [0.42, 0.38, 0.33]
                };
                let default_directed = directed.unwrap_or(false);
                let use_cylinders = edges.len() <= 500;
                for e in edges {
                    let (Some(&ia), Some(&ib)) =
                        (id_to_idx.get(e.from.as_str()), id_to_idx.get(e.to.as_str()))
                    else {
                        continue;
                    };
                    let a = positions[ia];
                    let b = positions[ib];
                    let rgb = e
                        .color
                        .as_deref()
                        .and_then(parse_color_rgb)
                        .unwrap_or(edge_default_rgb);
                    let w = e.width.or(e.weight).unwrap_or(1.0).clamp(0.3, 6.0);
                    let has_arrow = e.arrow.unwrap_or(default_directed);

                    if use_cylinders {
                        let rb = nodes[ib].size.unwrap_or(0.18).clamp(0.04, 1.5);
                        let dir = sub3_f32(b, a);
                        let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
                        if len > rb * 1.1 {
                            let d = [dir[0] / len, dir[1] / len, dir[2] / len];
                            let cyl_r = 0.022 * w.sqrt();
                            if has_arrow {
                                let cone_h = (rb * 1.25).min(len * 0.35);
                                let tip = [b[0] - d[0] * rb, b[1] - d[1] * rb, b[2] - d[2] * rb];
                                let base_c = [
                                    tip[0] - d[0] * cone_h,
                                    tip[1] - d[1] * cone_h,
                                    tip[2] - d[2] * cone_h,
                                ];
                                push_cylinder(
                                    &mut vertices,
                                    &mut indices,
                                    a,
                                    base_c,
                                    cyl_r,
                                    rgb,
                                    0.85,
                                    6,
                                );
                                push_cone(
                                    &mut vertices,
                                    &mut indices,
                                    base_c,
                                    tip,
                                    cyl_r * 3.0,
                                    rgb,
                                    0.95,
                                    8,
                                );
                            } else {
                                push_cylinder(&mut vertices, &mut indices, a, b, cyl_r, rgb, 0.8, 6);
                            }
                        }
                    } else {
                        push_line_srgb(&mut lines, a, b, rgb, 0.72);
                    }
                }

                if !has_explicit_legend {
                    legend.push(LegendItem {
                        label: name.clone(),
                        color_rgb: fallback_rgb,
                    });
                }
                if !nodes.is_empty() {
                    summary_bits.push(format!("{} nodes · {} edges", nodes.len(), edges.len()));
                    parts.push(PickPart::GraphNodes {
                        name,
                        nodes: pick_nodes,
                        bounds: layer_bounds,
                    });
                }
            }

            Layer::Bars {
                label,
                items,
                width,
                color,
            } => {
                let name = label
                    .clone()
                    .unwrap_or_else(|| format!("Bars {}", layer_idx + 1));
                let w = width.unwrap_or(0.6).clamp(0.05, 10.0);
                let half = 0.5 * w;

                let bar_pts: Vec<[f32; 3]> = items.iter().map(|b| [b.x, b.height, b.z]).collect();
                let (default_cols, _, _, fixed_color) =
                    resolve_colors(&bar_pts, color.as_ref(), fallback_rgb, &mut colorbar);
                if !has_explicit_legend {
                    if let Some(ref hex) = fixed_color {
                        if let Some(rgb) = parse_color_rgb(hex) {
                            legend.push(LegendItem {
                                label: name.clone(),
                                color_rgb: rgb,
                            });
                        }
                    }
                }

                let mut layer_bounds = Bounds3::EMPTY;
                let mut pick_bars = Vec::with_capacity(items.len());
                for (i, bar) in items.iter().enumerate() {
                    if !(bar.x.is_finite() && bar.z.is_finite() && bar.height.is_finite()) {
                        continue;
                    }
                    let y0 = bar.height.min(0.0);
                    let y1 = bar.height.max(0.0);
                    let y1 = if (y1 - y0).abs() < 1e-4 { y0 + 0.01 } else { y1 };
                    let bmin = [bar.x - half, y0, bar.z - half];
                    let bmax = [bar.x + half, y1, bar.z + half];

                    let rgb = bar
                        .color
                        .as_deref()
                        .and_then(parse_color_rgb)
                        .unwrap_or_else(|| default_cols.get(i).copied().unwrap_or(fallback_rgb));

                    push_box(&mut vertices, &mut indices, bmin, bmax, rgb, 1.0, 0.1, 0.5);
                    let mut bb = Bounds3::EMPTY;
                    bb.include_point_f32(bmin);
                    bb.include_point_f32(bmax);
                    layer_bounds.include_bounds(&bb);
                    bounds.include_bounds(&bb);

                    pick_bars.push(PickBar {
                        x: bar.x,
                        z: bar.z,
                        width: w,
                        height: bar.height,
                        label: bar.label.clone(),
                        color_hex: Some(format_hex_rgb(rgb)),
                        bounds: bb,
                    });
                }

                if !pick_bars.is_empty() {
                    summary_bits.push(format!("{} bars", pick_bars.len()));
                    parts.push(PickPart::Bars {
                        name,
                        bars: pick_bars,
                        bounds: layer_bounds,
                    });
                }
            }

            Layer::Labels { items, .. } => {
                for item in items {
                    bounds.include_point_f32(item.at);
                    world_labels.push(WorldLabel {
                        pos: item.at,
                        text: item.text.clone(),
                        color_rgb: item.color.as_deref().and_then(parse_color_rgb),
                        kind: WorldLabelKind::Annotation,
                    });
                }
            }
        }
    }

    let bounds = bounds.sanitized();

    let mut show_grid = true;
    if let Some(ref axes) = scene.axes {
        show_grid = axes.grid.unwrap_or(true);
        build_axes_geometry(axes, &bounds, theme, &mut lines, &mut axis_labels);
    }

    let wire_col = if theme.dark {
        [0.85, 0.80, 0.72]
    } else {
        [0.25, 0.22, 0.18]
    };
    let wire_edges = build_wire_edges(&vertices, &indices, wire_col, 0.75);
    let triangles = (indices.len() / 3) as u64;

    let initial_camera = scene.camera.as_ref().and_then(|c| {
        // Canonical `theuth-3d-spec` Camera: `{ mode, target, distance, yaw, pitch, fov? }`
        if let (Some(target), Some(distance), Some(yaw), Some(pitch)) =
            (c.target, c.distance, c.yaw, c.pitch)
        {
            let mode = match c.mode.as_deref() {
                Some("ortho") | Some("orthographic") => CameraMode::Orthographic,
                _ if c.ortho.unwrap_or(false) => CameraMode::Orthographic,
                _ => CameraMode::Perspective,
            };
            return Some(CameraSpec {
                target,
                distance: distance.max(0.01),
                azimuth_deg: yaw,
                elevation_deg: pitch.clamp(-89.5, 89.5),
                fov_deg: c.fov.unwrap_or(38.0).clamp(10.0, 120.0),
                mode,
            });
        }
        // Fallback explicit `position` + `target`
        let pos = c.position?;
        let target = c.target.unwrap_or_else(|| bounds.center());
        Some(camera_from_pos_target(
            pos,
            target,
            c.fov.unwrap_or(38.0),
            c.ortho.unwrap_or(false)
                || matches!(c.mode.as_deref(), Some("ortho") | Some("orthographic")),
        ))
    });

    let grid_y = bounds.min[1] as f32;
    let summary_text = if let Some(ref cap) = scene.caption {
        cap.clone()
    } else if summary_bits.is_empty() {
        format!("{} layers", scene.layers.len())
    } else {
        summary_bits.join(" · ")
    };

    RenderScene {
        revision,
        vertices,
        indices,
        wire_edges,
        lines,
        points,
        bounds,
        triangles,
        parts,
        bg_override,
        show_grid,
        grid_y,
        is_scene3d: true,
        title: scene.title.clone(),
        legend,
        colorbar,
        world_labels,
        axis_labels,
        initial_camera,
        summary_text,
    }
}

/// Build the 3-axis coordinate frame, tick marks, tick labels, and axis title badges
/// matching `buildAxesGroup` in `crates/desktop/ui/src/components/model3d/useScene.ts`.
fn build_axes_geometry(
    axes: &AxesSpec,
    bounds: &Bounds3,
    theme: &ModelTheme,
    lines: &mut Vec<crate::three_d::geometry::LineVertex>,
    axis_labels: &mut Vec<WorldLabel>,
) {
    let x_range = axes
        .x
        .as_ref()
        .and_then(|a| a.range)
        .unwrap_or([bounds.min[0] as f32, bounds.max[0] as f32]);
    let y_range = axes
        .y
        .as_ref()
        .and_then(|a| a.range)
        .unwrap_or([bounds.min[1] as f32, bounds.max[1] as f32]);
    let z_range = axes
        .z
        .as_ref()
        .and_then(|a| a.range)
        .unwrap_or([bounds.min[2] as f32, bounds.max[2] as f32]);

    let x0 = x_range[0];
    let x1 = if (x_range[1] - x_range[0]).abs() < 1e-4 {
        x_range[0] + 1.0
    } else {
        x_range[1]
    };
    let y0 = y_range[0];
    let y1 = if (y_range[1] - y_range[0]).abs() < 1e-4 {
        y_range[0] + 1.0
    } else {
        y_range[1]
    };
    let z0 = z_range[0];
    let z1 = if (z_range[1] - z_range[0]).abs() < 1e-4 {
        z_range[0] + 1.0
    } else {
        z_range[1]
    };

    let origin = [x0, y0, z0];
    let diag = bounds.diagonal() as f32;
    let tick_len = (diag * 0.022).max(0.04);
    let label_off = tick_len * 2.4;

    push_line_srgb(lines, origin, [x1, y0, z0], AXIS_COLOR_X, 0.95);
    push_line_srgb(lines, origin, [x0, y1, z0], AXIS_COLOR_Y, 0.95);
    push_line_srgb(lines, origin, [x0, y0, z1], AXIS_COLOR_Z, 0.95);

    let ticks = axes.ticks.unwrap_or(5).clamp(2, 12) as usize;
    let intervals = ticks.saturating_sub(1).max(1);

    if axes.grid.unwrap_or(true) {
        let grid_col = if theme.dark {
            [0.34, 0.30, 0.25]
        } else {
            [0.72, 0.65, 0.56]
        };
        for i in 1..=intervals {
            let t = i as f32 / intervals as f32;
            let xi = x0 + (x1 - x0) * t;
            let yi = y0 + (y1 - y0) * t;
            let zi = z0 + (z1 - z0) * t;
            push_line_srgb(lines, [xi, y0, z0], [xi, y0, z1], grid_col, 0.45);
            push_line_srgb(lines, [x0, y0, zi], [x1, y0, zi], grid_col, 0.45);
            push_line_srgb(lines, [xi, y0, z0], [xi, y1, z0], grid_col, 0.25);
            push_line_srgb(lines, [x0, yi, z0], [x1, yi, z0], grid_col, 0.25);
            push_line_srgb(lines, [x0, yi, z0], [x0, yi, z1], grid_col, 0.25);
            push_line_srgb(lines, [x0, y0, zi], [x0, y1, zi], grid_col, 0.25);
        }
    }

    for i in 0..=intervals {
        let t = i as f32 / intervals as f32;
        let show_label = i == 0 || i == intervals || i == intervals / 2;

        let xv = x0 + (x1 - x0) * t;
        push_line_srgb(lines, [xv, y0, z0], [xv, y0, z0 - tick_len], AXIS_COLOR_X, 0.85);
        if show_label {
            axis_labels.push(WorldLabel {
                pos: [xv, y0, z0 - label_off],
                text: format_tick_value(xv),
                color_rgb: Some(AXIS_COLOR_X),
                kind: WorldLabelKind::AxisTick,
            });
        }

        let yv = y0 + (y1 - y0) * t;
        push_line_srgb(lines, [x0, yv, z0], [x0 - tick_len, yv, z0], AXIS_COLOR_Y, 0.85);
        if show_label && i > 0 {
            axis_labels.push(WorldLabel {
                pos: [x0 - label_off, yv, z0],
                text: format_tick_value(yv),
                color_rgb: Some(AXIS_COLOR_Y),
                kind: WorldLabelKind::AxisTick,
            });
        }

        let zv = z0 + (z1 - z0) * t;
        push_line_srgb(lines, [x0, y0, zv], [x0 - tick_len, y0, zv], AXIS_COLOR_Z, 0.85);
        if show_label && i > 0 {
            axis_labels.push(WorldLabel {
                pos: [x0 - label_off, y0, zv],
                text: format_tick_value(zv),
                color_rgb: Some(AXIS_COLOR_Z),
                kind: WorldLabelKind::AxisTick,
            });
        }
    }

    let format_axis_title = |spec: Option<&AxisSpec>, default_name: &str| -> String {
        match spec {
            Some(s) => {
                let base = s.label.as_deref().unwrap_or(default_name);
                match s.unit.as_deref() {
                    Some(u) if !u.is_empty() => format!("{base} ({u})"),
                    _ => base.to_owned(),
                }
            }
            None => default_name.to_owned(),
        }
    };

    let xm = 0.5 * (x0 + x1);
    let ym = 0.5 * (y0 + y1);
    let zm = 0.5 * (z0 + z1);
    axis_labels.push(WorldLabel {
        pos: [xm, y0, z0 - label_off * 2.0],
        text: format_axis_title(axes.x.as_ref(), "X"),
        color_rgb: Some(AXIS_COLOR_X),
        kind: WorldLabelKind::AxisTitle,
    });
    axis_labels.push(WorldLabel {
        pos: [x0 - label_off * 2.0, ym, z0],
        text: format_axis_title(axes.y.as_ref(), "Y"),
        color_rgb: Some(AXIS_COLOR_Y),
        kind: WorldLabelKind::AxisTitle,
    });
    axis_labels.push(WorldLabel {
        pos: [x0 - label_off * 2.0, y0, zm],
        text: format_axis_title(axes.z.as_ref(), "Z"),
        color_rgb: Some(AXIS_COLOR_Z),
        kind: WorldLabelKind::AxisTitle,
    });
}
