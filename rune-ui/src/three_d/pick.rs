//! CPU raycasting for 3D surface measurement picks and `.scene3d` hover/click picking.
//!
//! Mirrors `resolveScenePick` in `crates/desktop/ui/src/components/model3d/useScene.ts`
//! and surface raycasting for `Model3DStage.tsx` measurement points.

use crate::three_d::camera::{
    Bounds3, CameraSpec, Ray, cross3, dot3, project_world_to_pixel, screen_ray, sub3, view_proj_f32,
};
use crate::three_d::geometry::{LineVertex, PickPart, RenderScene, push_line_srgb};
use crate::three_d::theme::{format_hex_rgb, sample_ramp_rgb, scalar_for_point};

/// Resolved pick hit under the pointer.
#[derive(Clone, Debug, PartialEq)]
pub struct PickHit {
    /// Stable identifier emitted via `ViewerEvent::Picked(Some(id))`.
    pub id: String,
    pub title: String,
    pub detail: String,
    pub world: [f32; 3],
    pub color_hex: Option<String>,
    /// Optional highlight bounds (for bars/spheres/meshes).
    pub highlight_bounds: Option<Bounds3>,
    /// Optional point/sphere highlight center + radius.
    pub highlight_sphere: Option<([f32; 3], f32)>,
    pub t: f64,
}

/// Raycast the scene from viewport pixel `(px, py)` (logical pixels, top-left origin).
pub fn pick_scene(
    scene: &RenderScene,
    cam: &CameraSpec,
    px: f32,
    py: f32,
    width: f32,
    height: f32,
) -> Option<PickHit> {
    if width < 2.0 || height < 2.0 {
        return None;
    }
    let ray = screen_ray(cam, px, py, width, height);
    let aspect = (width as f64 / height as f64).max(0.05);
    let vp = view_proj_f32(cam, &scene.bounds, aspect);

    let mut best: Option<PickHit> = None;

    for part in &scene.parts {
        match part {
            PickPart::Mesh {
                name,
                tri_start,
                tri_count,
                bounds,
                color_hex,
                is_surface,
            } => {
                if !ray_intersects_aabb(&ray, bounds) {
                    continue;
                }
                let best_t = best.as_ref().map_or(f64::INFINITY, |h| h.t);
                if let Some((t, world)) =
                    raycast_mesh_range(scene, *tri_start, *tri_count, &ray, best_t)
                {
                    let detail = format!("({:.2}, {:.2}, {:.2})", world[0], world[1], world[2]);
                    let id = if *is_surface {
                        format!("surface:{name}")
                    } else {
                        name.clone()
                    };
                    best = Some(PickHit {
                        id,
                        title: name.clone(),
                        detail,
                        world,
                        color_hex: color_hex.clone(),
                        highlight_bounds: None,
                        highlight_sphere: Some((world, (scene.bounds.diagonal() as f32 * 0.012).max(0.02))),
                        t,
                    });
                }
            }

            PickPart::Bars { bars, bounds, .. } => {
                if !ray_intersects_aabb(&ray, bounds) {
                    continue;
                }
                for (i, bar) in bars.iter().enumerate() {
                    if let Some(t) = ray_aabb_t(&ray, &bar.bounds) {
                        if best.as_ref().is_none_or(|b| t < b.t) {
                            let title = bar
                                .label
                                .clone()
                                .unwrap_or_else(|| format!("Bar #{i}"));
                            let detail = format!(
                                "h {} at ({}, {})",
                                fmt_num(bar.height),
                                fmt_num(bar.x),
                                fmt_num(bar.z)
                            );
                            best = Some(PickHit {
                                id: title.clone(),
                                title,
                                detail,
                                world: [bar.x, bar.height.max(0.0), bar.z],
                                color_hex: bar.color_hex.clone(),
                                highlight_bounds: Some(bar.bounds),
                                highlight_sphere: None,
                                t,
                            });
                        }
                    }
                }
            }

            PickPart::GraphNodes { nodes, bounds, .. } => {
                if !ray_intersects_aabb(&ray, bounds) {
                    continue;
                }
                for node in nodes {
                    if let Some(t) = ray_sphere_t(&ray, node.pos, node.radius * 1.15) {
                        if best.as_ref().is_none_or(|b| t < b.t) {
                            let title = node.label.clone().unwrap_or_else(|| node.id.clone());
                            let p = node.pos;
                            let detail = format!(
                                "id: {} · ({}, {}, {})",
                                node.id,
                                fmt_num(p[0]),
                                fmt_num(p[1]),
                                fmt_num(p[2])
                            );
                            best = Some(PickHit {
                                id: node.id.clone(),
                                title,
                                detail,
                                world: p,
                                color_hex: node.color_hex.clone(),
                                highlight_bounds: None,
                                highlight_sphere: Some((p, node.radius * 1.25)),
                                t,
                            });
                        }
                    }
                }
            }

            PickPart::Points {
                name,
                points,
                color_by,
                ramp,
                fixed_color,
                ..
            } => {
                // Screen-space radius hit test (10 px threshold) matching Three.js Points raycaster.
                let max_px_sq = 10.0_f32 * 10.0_f32;
                let mut best_pt: Option<(usize, f32, f64)> = None;
                // Subsample only if enormous cloud (>50k) so hover stays instantaneous.
                let step = (points.len() / 50_000).max(1);
                for i in (0..points.len()).step_by(step) {
                    let p = points[i];
                    if let Some([sx, sy, depth]) = project_world_to_pixel(&vp, p, width, height) {
                        let d2 = (sx - px) * (sx - px) + (sy - py) * (sy - py);
                        if d2 <= max_px_sq {
                            let t = dist_ray_point(&ray, p);
                            if best_pt.is_none_or(|(_, _, bt)| t < bt) && depth < 1.0 {
                                best_pt = Some((i, d2, t));
                            }
                        }
                    }
                }
                if let Some((idx, _, t)) = best_pt {
                    if best.as_ref().is_none_or(|b| t < b.t) {
                        let p = points[idx];
                        let mut detail =
                            format!("({}, {}, {})", fmt_num(p[0]), fmt_num(p[1]), fmt_num(p[2]));
                        let mut swatch = fixed_color.clone();
                        if let Some(by) = color_by.as_deref() {
                            let val = scalar_for_point(p, by);
                            detail = format!("{detail} · {by} {}", fmt_num(val));
                            if let Some(r) = ramp {
                                swatch = Some(format_hex_rgb(sample_ramp_rgb(*r, 0.7)));
                            }
                        }
                        let title = format!("{name} #{idx}");
                        best = Some(PickHit {
                            id: title.clone(),
                            title,
                            detail,
                            world: p,
                            color_hex: swatch,
                            highlight_bounds: None,
                            highlight_sphere: Some((p, (scene.bounds.diagonal() as f32 * 0.015).max(0.03))),
                            t,
                        });
                    }
                }
            }

            PickPart::Lines { name, segments, .. } => {
                // Screen-space distance to projected segments (8 px threshold).
                let max_px_sq = 8.0_f32 * 8.0_f32;
                let step = (segments.len() / 20_000).max(1);
                for &(a, b) in segments.iter().step_by(step) {
                    let (Some(sa), Some(sb)) = (
                        project_world_to_pixel(&vp, a, width, height),
                        project_world_to_pixel(&vp, b, width, height),
                    ) else {
                        continue;
                    };
                    let (d2, frac) = point_seg_dist2_2d(px, py, sa[0], sa[1], sb[0], sb[1]);
                    if d2 <= max_px_sq {
                        let world = [
                            a[0] + (b[0] - a[0]) * frac,
                            a[1] + (b[1] - a[1]) * frac,
                            a[2] + (b[2] - a[2]) * frac,
                        ];
                        let t = dist_ray_point(&ray, world);
                        if best.as_ref().is_none_or(|h| t < h.t) {
                            best = Some(PickHit {
                                id: name.clone(),
                                title: name.clone(),
                                detail: format!(
                                    "({}, {}, {})",
                                    fmt_num(world[0]),
                                    fmt_num(world[1]),
                                    fmt_num(world[2])
                                ),
                                world,
                                color_hex: None,
                                highlight_bounds: None,
                                highlight_sphere: Some((
                                    world,
                                    (scene.bounds.diagonal() as f32 * 0.012).max(0.02),
                                )),
                                t,
                            });
                        }
                    }
                }
            }
        }
    }

    best
}

/// Build dynamic 3D overlay line geometry for hover highlight, measure tool, and origin triad.
pub fn build_overlay_lines(
    hover: Option<&PickHit>,
    measure_points: &[[f32; 3]],
    bounds: &Bounds3,
    accent: [f32; 3],
) -> Vec<LineVertex> {
    let mut out = Vec::new();
    let diag = bounds.sanitized().diagonal() as f32;
    let marker_r = (diag * 0.018).max(0.02);

    // Hover highlight wireframe box or crosshair ring
    if let Some(hit) = hover {
        if let Some(bb) = hit.highlight_bounds {
            push_wire_aabb(&mut out, &bb, accent, 0.95);
        } else if let Some((c, r)) = hit.highlight_sphere {
            push_crosshair_octa(&mut out, c, r.max(marker_r * 0.8), accent, 0.95);
        }
    }

    // 2-point measurement markers & connecting line
    for &p in measure_points {
        push_crosshair_octa(&mut out, p, marker_r, accent, 1.0);
    }
    if measure_points.len() >= 2 {
        push_line_srgb(&mut out, measure_points[0], measure_points[1], accent, 1.0);
    }

    out
}

fn push_wire_aabb(out: &mut Vec<LineVertex>, b: &Bounds3, srgb: [f32; 3], alpha: f32) {
    let pad = (b.diagonal() * 0.015).max(0.004);
    let x0 = (b.min[0] - pad) as f32;
    let y0 = (b.min[1] - pad) as f32;
    let z0 = (b.min[2] - pad) as f32;
    let x1 = (b.max[0] + pad) as f32;
    let y1 = (b.max[1] + pad) as f32;
    let z1 = (b.max[2] + pad) as f32;
    let c = [
        [x0, y0, z0],
        [x1, y0, z0],
        [x1, y1, z0],
        [x0, y1, z0],
        [x0, y0, z1],
        [x1, y0, z1],
        [x1, y1, z1],
        [x0, y1, z1],
    ];
    let edges = [
        (0, 1), (1, 2), (2, 3), (3, 0),
        (4, 5), (5, 6), (6, 7), (7, 4),
        (0, 4), (1, 5), (2, 6), (3, 7),
    ];
    for (i, j) in edges {
        push_line_srgb(out, c[i], c[j], srgb, alpha);
    }
}

fn push_crosshair_octa(
    out: &mut Vec<LineVertex>,
    c: [f32; 3],
    r: f32,
    srgb: [f32; 3],
    alpha: f32,
) {
    let px = [c[0] + r, c[1], c[2]];
    let nx = [c[0] - r, c[1], c[2]];
    let py = [c[0], c[1] + r, c[2]];
    let ny = [c[0], c[1] - r, c[2]];
    let pz = [c[0], c[1], c[2] + r];
    let nz = [c[0], c[1], c[2] - r];

    push_line_srgb(out, nx, px, srgb, alpha);
    push_line_srgb(out, ny, py, srgb, alpha);
    push_line_srgb(out, nz, pz, srgb, alpha);
    // Diamond ring around point
    push_line_srgb(out, px, pz, srgb, alpha * 0.85);
    push_line_srgb(out, pz, nx, srgb, alpha * 0.85);
    push_line_srgb(out, nx, nz, srgb, alpha * 0.85);
    push_line_srgb(out, nz, px, srgb, alpha * 0.85);
}

fn raycast_mesh_range(
    scene: &RenderScene,
    tri_start: usize,
    tri_count: usize,
    ray: &Ray,
    mut best_t: f64,
) -> Option<(f64, [f32; 3])> {
    let mut hit_world: Option<[f32; 3]> = None;
    let end = (tri_start + tri_count).min(scene.indices.len() / 3);
    // Keep hover picking instantaneous on massive CAD meshes (>150k tris)
    let step = (tri_count / 150_000).max(1);
    for t_idx in (tri_start..end).step_by(step) {
        let i0 = scene.indices[t_idx * 3] as usize;
        let i1 = scene.indices[t_idx * 3 + 1] as usize;
        let i2 = scene.indices[t_idx * 3 + 2] as usize;
        if i0 >= scene.vertices.len() || i1 >= scene.vertices.len() || i2 >= scene.vertices.len() {
            continue;
        }
        let v0 = to_f64(scene.vertices[i0].pos);
        let v1 = to_f64(scene.vertices[i1].pos);
        let v2 = to_f64(scene.vertices[i2].pos);
        if let Some(t) = ray_triangle_mt(ray, v0, v1, v2) {
            if t < best_t {
                best_t = t;
                hit_world = Some([
                    (ray.origin[0] + ray.dir[0] * t) as f32,
                    (ray.origin[1] + ray.dir[1] * t) as f32,
                    (ray.origin[2] + ray.dir[2] * t) as f32,
                ]);
            }
        }
    }
    hit_world.map(|w| (best_t, w))
}

/// Möller–Trumbore double-sided ray-triangle intersection.
fn ray_triangle_mt(ray: &Ray, v0: [f64; 3], v1: [f64; 3], v2: [f64; 3]) -> Option<f64> {
    let e1 = sub3(v1, v0);
    let e2 = sub3(v2, v0);
    let h = cross3(ray.dir, e2);
    let a = dot3(e1, h);
    if a.abs() < 1e-10 {
        return None;
    }
    let f = 1.0 / a;
    let s = sub3(ray.origin, v0);
    let u = f * dot3(s, h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross3(s, e1);
    let v = f * dot3(ray.dir, q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * dot3(e2, q);
    if t > 1e-5 { Some(t) } else { None }
}

fn ray_aabb_t(ray: &Ray, b: &Bounds3) -> Option<f64> {
    if !b.is_valid() {
        return None;
    }
    let mut tmin = 0.0_f64;
    let mut tmax = f64::INFINITY;
    for i in 0..3 {
        let d = ray.dir[i];
        if d.abs() < 1e-12 {
            if ray.origin[i] < b.min[i] || ray.origin[i] > b.max[i] {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t1 = (b.min[i] - ray.origin[i]) * inv;
            let mut t2 = (b.max[i] - ray.origin[i]) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }
    if tmax >= 0.0 { Some(tmin) } else { None }
}

#[inline]
fn ray_intersects_aabb(ray: &Ray, b: &Bounds3) -> bool {
    ray_aabb_t(ray, b).is_some()
}

fn ray_sphere_t(ray: &Ray, center: [f32; 3], radius: f32) -> Option<f64> {
    let oc = sub3(ray.origin, to_f64(center));
    let r = radius as f64;
    let b = dot3(oc, ray.dir);
    let c = dot3(oc, oc) - r * r;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let sqrt_d = disc.sqrt();
    let t1 = -b - sqrt_d;
    if t1 > 1e-5 {
        return Some(t1);
    }
    let t2 = -b + sqrt_d;
    if t2 > 1e-5 { Some(t2) } else { None }
}

#[inline]
fn dist_ray_point(ray: &Ray, p: [f32; 3]) -> f64 {
    let v = sub3(to_f64(p), ray.origin);
    dot3(v, ray.dir).max(0.0)
}

fn point_seg_dist2_2d(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> (f32, f32) {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 < 1e-6 {
        0.0
    } else {
        (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0)
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    let dx = px - cx;
    let dy = py - cy;
    (dx * dx + dy * dy, t)
}

#[inline]
fn to_f64(p: [f32; 3]) -> [f64; 3] {
    [p[0] as f64, p[1] as f64, p[2] as f64]
}

fn fmt_num(v: f32) -> String {
    if !v.is_finite() || v.abs() < 1e-6 {
        "0".to_owned()
    } else if (v - v.round()).abs() < 1e-3 && v.abs() < 10_000.0 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
    }
}
