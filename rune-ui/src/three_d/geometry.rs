//! Shared GPU/CPU 3D geometry representation and procedural primitive builders.

use std::collections::HashSet;

use bytemuck::{Pod, Zeroable};

use crate::three_d::camera::{Bounds3, CameraSpec, cross3_f32, normalize3_f32, sub3_f32};
use crate::three_d::theme::{ColorRamp, srgb_to_linear};

/// Shaded triangle mesh vertex uploaded to wgpu.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct MeshVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    /// Linear-light RGBA color (`rgb` already converted from sRGB).
    pub color: [f32; 4],
    /// `[metallic, roughness]`.
    pub mr: [f32; 2],
}

/// Colored line-list vertex (pairs form segments).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LineVertex {
    pub pos: [f32; 3],
    /// Linear-light RGBA color.
    pub color: [f32; 4],
}

/// Instanced anti-aliased circular point sprite.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct PointInstance {
    pub pos: [f32; 3],
    /// Diameter in logical pixels.
    pub size_px: f32,
    /// Linear-light RGBA color.
    pub color: [f32; 4],
}

/// Legend entry for `.scene3d` overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct LegendItem {
    pub label: String,
    pub color_rgb: [f32; 3],
}

/// Continuous colorbar legend info for `.scene3d` overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorbarInfo {
    pub ramp: ColorRamp,
    pub by: String,
    pub min: f32,
    pub max: f32,
}

/// World-anchored text badge projected onto the 2D overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldLabel {
    pub pos: [f32; 3],
    pub text: String,
    pub color_rgb: Option<[f32; 3]>,
    pub kind: WorldLabelKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldLabelKind {
    Annotation,
    AxisTitle,
    AxisTick,
}

/// Metadata for a single bar in a `.scene3d` `bars` layer (for picking).
#[derive(Clone, Debug)]
pub struct PickBar {
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub height: f32,
    pub label: Option<String>,
    pub color_hex: Option<String>,
    pub bounds: Bounds3,
}

/// Metadata for a single node in a `.scene3d` `graph` layer (for picking).
#[derive(Clone, Debug)]
pub struct PickGraphNode {
    pub id: String,
    pub label: Option<String>,
    pub pos: [f32; 3],
    pub radius: f32,
    pub color_hex: Option<String>,
}

/// Pickable logical part/layer within a loaded 3D scene or model.
#[derive(Clone, Debug)]
pub enum PickPart {
    Mesh {
        name: String,
        tri_start: usize,
        tri_count: usize,
        bounds: Bounds3,
        color_hex: Option<String>,
        is_surface: bool,
    },
    Points {
        name: String,
        points: Vec<[f32; 3]>,
        color_by: Option<String>,
        ramp: Option<ColorRamp>,
        fixed_color: Option<String>,
        bounds: Bounds3,
    },
    Bars {
        name: String,
        bars: Vec<PickBar>,
        bounds: Bounds3,
    },
    GraphNodes {
        name: String,
        nodes: Vec<PickGraphNode>,
        bounds: Bounds3,
    },
    Lines {
        name: String,
        segments: Vec<([f32; 3], [f32; 3])>,
        bounds: Bounds3,
    },
}

/// Complete tessellated, render-ready 3D scene or model.
#[derive(Clone, Debug)]
pub struct RenderScene {
    pub revision: u64,
    pub vertices: Vec<MeshVertex>,
    pub indices: Vec<u32>,
    /// Precomputed deduplicated triangle edge lines for portable zero-feature wireframe rendering.
    pub wire_edges: Vec<LineVertex>,
    /// Always-visible line geometry (polylines, graph edges, axis box & ticks).
    pub lines: Vec<LineVertex>,
    /// Instanced circular points (`Points` layer).
    pub points: Vec<PointInstance>,
    pub bounds: Bounds3,
    pub triangles: u64,
    pub parts: Vec<PickPart>,
    /// Optional sRGB background override (from `.scene3d` `background`).
    pub bg_override: Option<[f32; 3]>,
    pub show_grid: bool,
    pub grid_y: f32,
    pub is_scene3d: bool,
    pub title: Option<String>,
    pub legend: Vec<LegendItem>,
    pub colorbar: Option<ColorbarInfo>,
    pub world_labels: Vec<WorldLabel>,
    pub axis_labels: Vec<WorldLabel>,
    pub initial_camera: Option<CameraSpec>,
    pub summary_text: String,
}

impl RenderScene {
    pub fn empty(revision: u64) -> Self {
        Self {
            revision,
            vertices: Vec::new(),
            indices: Vec::new(),
            wire_edges: Vec::new(),
            lines: Vec::new(),
            points: Vec::new(),
            bounds: Bounds3::UNIT,
            triangles: 0,
            parts: Vec::new(),
            bg_override: None,
            show_grid: true,
            grid_y: 0.0,
            is_scene3d: false,
            title: None,
            legend: Vec::new(),
            colorbar: None,
            world_labels: Vec::new(),
            axis_labels: Vec::new(),
            initial_camera: None,
            summary_text: String::new(),
        }
    }
}

/// Push a line segment `(a, b)` with sRGB color `[r, g, b]` and alpha.
#[inline]
pub fn push_line_srgb(out: &mut Vec<LineVertex>, a: [f32; 3], b: [f32; 3], srgb: [f32; 3], alpha: f32) {
    let lin = srgb_to_linear(srgb);
    let col = [lin[0], lin[1], lin[2], alpha];
    out.push(LineVertex { pos: a, color: col });
    out.push(LineVertex { pos: b, color: col });
}

/// Build deduplicated wireframe edges from triangle vertices + indices.
/// Caps edge count at 180,000 segments so gigantic meshes stay interactive.
pub fn build_wire_edges(
    vertices: &[MeshVertex],
    indices: &[u32],
    srgb: [f32; 3],
    alpha: f32,
) -> Vec<LineVertex> {
    let tri_count = indices.len() / 3;
    if tri_count == 0 || vertices.is_empty() {
        return Vec::new();
    }
    let lin = srgb_to_linear(srgb);
    let color = [lin[0], lin[1], lin[2], alpha];

    // If huge mesh, subsample triangles evenly so wireframe upload stays fast.
    const MAX_WIRE_EDGES: usize = 180_000;
    let step = ((tri_count * 3) / MAX_WIRE_EDGES).max(1);

    let mut seen: HashSet<(u32, u32)> = HashSet::with_capacity((tri_count / step).min(MAX_WIRE_EDGES));
    let mut out = Vec::with_capacity(((tri_count / step) * 4).min(MAX_WIRE_EDGES * 2));

    for t in (0..tri_count).step_by(step) {
        let i0 = indices[t * 3];
        let i1 = indices[t * 3 + 1];
        let i2 = indices[t * 3 + 2];
        for (a, b) in [(i0, i1), (i1, i2), (i2, i0)] {
            if a == b || (a as usize) >= vertices.len() || (b as usize) >= vertices.len() {
                continue;
            }
            let key = if a < b { (a, b) } else { (b, a) };
            if seen.insert(key) {
                out.push(LineVertex {
                    pos: vertices[a as usize].pos,
                    color,
                });
                out.push(LineVertex {
                    pos: vertices[b as usize].pos,
                    color,
                });
                if seen.len() >= MAX_WIRE_EDGES {
                    return out;
                }
            }
        }
    }
    out
}

/// Append an axis-aligned box spanning `[min, max]` with crisp flat face normals.
pub fn push_box(
    vertices: &mut Vec<MeshVertex>,
    indices: &mut Vec<u32>,
    min: [f32; 3],
    max: [f32; 3],
    srgb: [f32; 3],
    alpha: f32,
    metallic: f32,
    roughness: f32,
) {
    let lin = srgb_to_linear(srgb);
    let color = [lin[0], lin[1], lin[2], alpha];
    let mr = [metallic, roughness];

    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;

    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        // +Y top
        ([0.0, 1.0, 0.0], [[x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]]),
        // -Y bottom
        ([0.0, -1.0, 0.0], [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]]),
        // +Z front
        ([0.0, 0.0, 1.0], [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]]),
        // -Z back
        ([0.0, 0.0, -1.0], [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]]),
        // +X right
        ([1.0, 0.0, 0.0], [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]]),
        // -X left
        ([-1.0, 0.0, 0.0], [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]]),
    ];

    for (n, corners) in faces {
        let base = vertices.len() as u32;
        for pos in corners {
            vertices.push(MeshVertex {
                pos,
                normal: n,
                color,
                mr,
            });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

/// Append a UV sphere centered at `center` with `radius`.
pub fn push_uv_sphere(
    vertices: &mut Vec<MeshVertex>,
    indices: &mut Vec<u32>,
    center: [f32; 3],
    radius: f32,
    srgb: [f32; 3],
    alpha: f32,
    metallic: f32,
    roughness: f32,
    stacks: u32,
    slices: u32,
) {
    let lin = srgb_to_linear(srgb);
    let color = [lin[0], lin[1], lin[2], alpha];
    let mr = [metallic, roughness];
    let base = vertices.len() as u32;

    for i in 0..=stacks {
        let v = i as f32 / stacks as f32;
        let phi = v * std::f32::consts::PI;
        let sin_phi = phi.sin();
        let cos_phi = phi.cos();
        for j in 0..=slices {
            let u = j as f32 / slices as f32;
            let theta = u * std::f32::consts::TAU;
            let nx = sin_phi * theta.cos();
            let ny = cos_phi;
            let nz = sin_phi * theta.sin();
            vertices.push(MeshVertex {
                pos: [
                    center[0] + radius * nx,
                    center[1] + radius * ny,
                    center[2] + radius * nz,
                ],
                normal: [nx, ny, nz],
                color,
                mr,
            });
        }
    }

    let stride = slices + 1;
    for i in 0..stacks {
        for j in 0..slices {
            let a = base + i * stride + j;
            let b = a + stride;
            let c = b + 1;
            let d = a + 1;
            if i != 0 {
                indices.extend_from_slice(&[a, b, d]);
            }
            if i + 1 != stacks {
                indices.extend_from_slice(&[b, c, d]);
            }
        }
    }
}

/// Append a cylinder from `a` to `b` with radius `r` (used for directed graph edges).
pub fn push_cylinder(
    vertices: &mut Vec<MeshVertex>,
    indices: &mut Vec<u32>,
    a: [f32; 3],
    b: [f32; 3],
    radius: f32,
    srgb: [f32; 3],
    alpha: f32,
    segments: u32,
) {
    let axis = sub3_f32(b, a);
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if len < 1e-6 || radius <= 0.0 {
        return;
    }
    let dir = [axis[0] / len, axis[1] / len, axis[2] / len];
    let helper = if dir[1].abs() < 0.9 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let u = normalize3_f32(cross3_f32(dir, helper));
    let v = normalize3_f32(cross3_f32(dir, u));

    let lin = srgb_to_linear(srgb);
    let color = [lin[0], lin[1], lin[2], alpha];
    let mr = [0.05, 0.65];
    let base = vertices.len() as u32;

    for i in 0..=segments {
        let ang = (i as f32 / segments as f32) * std::f32::consts::TAU;
        let ca = ang.cos();
        let sa = ang.sin();
        let n = [
            u[0] * ca + v[0] * sa,
            u[1] * ca + v[1] * sa,
            u[2] * ca + v[2] * sa,
        ];
        vertices.push(MeshVertex {
            pos: [a[0] + n[0] * radius, a[1] + n[1] * radius, a[2] + n[2] * radius],
            normal: n,
            color,
            mr,
        });
        vertices.push(MeshVertex {
            pos: [b[0] + n[0] * radius, b[1] + n[1] * radius, b[2] + n[2] * radius],
            normal: n,
            color,
            mr,
        });
    }

    for i in 0..segments {
        let i0 = base + i * 2;
        let i1 = i0 + 1;
        let i2 = i0 + 2;
        let i3 = i0 + 3;
        indices.extend_from_slice(&[i0, i2, i1, i1, i2, i3]);
    }
}

/// Append a cone pointing from `base_center` to `tip` (used for directed graph arrowheads).
pub fn push_cone(
    vertices: &mut Vec<MeshVertex>,
    indices: &mut Vec<u32>,
    base_center: [f32; 3],
    tip: [f32; 3],
    radius: f32,
    srgb: [f32; 3],
    alpha: f32,
    segments: u32,
) {
    let axis = sub3_f32(tip, base_center);
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if len < 1e-6 || radius <= 0.0 {
        return;
    }
    let dir = [axis[0] / len, axis[1] / len, axis[2] / len];
    let helper = if dir[1].abs() < 0.9 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let u = normalize3_f32(cross3_f32(dir, helper));
    let v = normalize3_f32(cross3_f32(dir, u));

    let lin = srgb_to_linear(srgb);
    let color = [lin[0], lin[1], lin[2], alpha];
    let mr = [0.05, 0.55];
    let slope = radius / len;

    let base = vertices.len() as u32;
    for i in 0..segments {
        let a0 = (i as f32 / segments as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / segments as f32) * std::f32::consts::TAU;
        let am = 0.5 * (a0 + a1);

        let r0 = [
            u[0] * a0.cos() + v[0] * a0.sin(),
            u[1] * a0.cos() + v[1] * a0.sin(),
            u[2] * a0.cos() + v[2] * a0.sin(),
        ];
        let r1 = [
            u[0] * a1.cos() + v[0] * a1.sin(),
            u[1] * a1.cos() + v[1] * a1.sin(),
            u[2] * a1.cos() + v[2] * a1.sin(),
        ];
        let rm = [
            u[0] * am.cos() + v[0] * am.sin(),
            u[1] * am.cos() + v[1] * am.sin(),
            u[2] * am.cos() + v[2] * am.sin(),
        ];
        let n = normalize3_f32([
            rm[0] + dir[0] * slope,
            rm[1] + dir[1] * slope,
            rm[2] + dir[2] * slope,
        ]);

        let idx = base + i * 3;
        vertices.push(MeshVertex {
            pos: [
                base_center[0] + r0[0] * radius,
                base_center[1] + r0[1] * radius,
                base_center[2] + r0[2] * radius,
            ],
            normal: n,
            color,
            mr,
        });
        vertices.push(MeshVertex {
            pos: [
                base_center[0] + r1[0] * radius,
                base_center[1] + r1[1] * radius,
                base_center[2] + r1[2] * radius,
            ],
            normal: n,
            color,
            mr,
        });
        vertices.push(MeshVertex {
            pos: tip,
            normal: n,
            color,
            mr,
        });
        indices.extend_from_slice(&[idx, idx + 1, idx + 2]);
    }
}

/// Compute area-weighted smooth vertex normals for an indexed triangle slice.
pub fn compute_vertex_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut accum = vec![[0.0_f32; 3]; positions.len()];
    for tri in indices.chunks_exact(3) {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let e1 = sub3_f32(positions[i1], positions[i0]);
        let e2 = sub3_f32(positions[i2], positions[i0]);
        let n = cross3_f32(e1, e2);
        for idx in [i0, i1, i2] {
            accum[idx][0] += n[0];
            accum[idx][1] += n[1];
            accum[idx][2] += n[2];
        }
    }
    accum.into_iter().map(normalize3_f32).collect()
}
