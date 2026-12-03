//! Shared camera projection, framing, and scene bounds math (design §4.2, §6.2, contract §2 & §11).
//!
//! Mirrors `crates/desktop/ui/src/components/model3d/camera.ts` and `useScene.ts` identically
//! so the Rust wgpu renderer, SVG label overlay, and Three.js interactive viewer agree on every
//! world-to-pixel projection to well under 1 px.

use crate::scene::{BBox, BarItem, Camera, CameraMode, Layer, Scene3d};

/// Default vertical field of view in degrees (matches `camera.ts::DEFAULT_FOV`).
pub const DEFAULT_FOV_DEG: f64 = 42.0;
/// Minimum camera distance (matches `camera.ts::MIN_DISTANCE`).
pub const MIN_DISTANCE: f64 = 0.01;
/// Maximum camera distance (matches `camera.ts::MAX_DISTANCE`).
pub const MAX_DISTANCE: f64 = 1e5;
/// Maximum absolute camera pitch in degrees (matches `camera.ts::MAX_PITCH`).
pub const MAX_PITCH_DEG: f64 = 89.0;

/// World-space eye position derived from a spherical [`Camera`] specification.
pub fn camera_position(cam: &Camera) -> [f64; 3] {
    let dist = cam.distance.clamp(MIN_DISTANCE, MAX_DISTANCE);
    let yaw = cam.yaw.to_radians();
    let pitch = cam.pitch.clamp(-MAX_PITCH_DEG, MAX_PITCH_DEG).to_radians();
    let cos_p = pitch.cos();
    [
        cam.target[0] + dist * cos_p * yaw.sin(),
        cam.target[1] + dist * pitch.sin(),
        cam.target[2] + dist * cos_p * yaw.cos(),
    ]
}

/// Orthonormal right-handed camera basis `(eye, right, up, forward)`.
pub fn camera_basis(cam: &Camera) -> ([f64; 3], [f64; 3], [f64; 3], [f64; 3]) {
    let eye = camera_position(cam);
    let f = normalize3(sub3(cam.target, eye));
    let world_up = [0.0, 1.0, 0.0];
    let mut r = cross3(f, world_up);
    if len3(r) < 1e-9 {
        r = [1.0, 0.0, 0.0];
    } else {
        r = normalize3(r);
    }
    let u = cross3(r, f);
    (eye, r, u, f)
}

/// Half-height at the target plane used for orthographic cameras (matches `useScene.ts`).
pub fn ortho_half_height(cam: &Camera) -> f64 {
    let dist = cam.distance.clamp(MIN_DISTANCE, MAX_DISTANCE);
    dist * (DEFAULT_FOV_DEG.to_radians() * 0.5).tan()
}

/// Compute near and far clip planes for `cam` and `bounds`.
pub fn clip_planes(cam: &Camera, bounds: &BBox) -> (f64, f64) {
    let dist = cam.distance.clamp(MIN_DISTANCE, MAX_DISTANCE);
    let sz = bounds.size();
    let radius = 0.5 * f64::from((sz[0] * sz[0] + sz[1] * sz[1] + sz[2] * sz[2]).sqrt());
    let near = (dist / 1000.0).max(1e-4);
    let far = (dist * 100.0).max(radius * 200.0).max(1000.0);
    (near, far)
}

/// Column-major 4×4 view-projection matrix in `f64` for wgpu clip space (`z in [0, 1]`).
pub fn view_proj_f64(cam: &Camera, aspect: f64, near: f64, far: f64) -> [[f64; 4]; 4] {
    let (eye, r, u, f) = camera_basis(cam);
    let safe_aspect = if aspect.is_finite() && aspect > 0.05 {
        aspect
    } else {
        1.0
    };

    // View matrix (column-major): transforms world -> right-handed view space (-Z forward).
    let view = [
        [r[0], u[0], -f[0], 0.0],
        [r[1], u[1], -f[1], 0.0],
        [r[2], u[2], -f[2], 0.0],
        [-dot3(r, eye), -dot3(u, eye), dot3(f, eye), 1.0],
    ];

    // Projection matrix (column-major) mapping view space to wgpu clip space (z in [0, 1]).
    let proj = match cam.mode {
        CameraMode::Perspective => {
            let fov = cam.fov.unwrap_or(DEFAULT_FOV_DEG).clamp(10.0, 100.0);
            let fy = 1.0 / (fov.to_radians() * 0.5).tan();
            let fx = fy / safe_aspect;
            let a = far / (near - far);
            let b = (far * near) / (near - far);
            [
                [fx, 0.0, 0.0, 0.0],
                [0.0, fy, 0.0, 0.0],
                [0.0, 0.0, a, -1.0],
                [0.0, 0.0, b, 0.0],
            ]
        }
        CameraMode::Ortho => {
            let half_h = ortho_half_height(cam).max(1e-6);
            let half_w = half_h * safe_aspect;
            let inv_depth = 1.0 / (far - near).max(1e-6);
            [
                [1.0 / half_w, 0.0, 0.0, 0.0],
                [0.0, 1.0 / half_h, 0.0, 0.0],
                [0.0, 0.0, -inv_depth, 0.0],
                [0.0, 0.0, -near * inv_depth, 1.0],
            ]
        }
    };

    mat4_mul(proj, view)
}

/// Column-major 4×4 view-projection matrix in `f32` ready for WGSL uniform buffers.
pub fn view_proj_f32(cam: &Camera, aspect: f64, near: f64, far: f64) -> [[f32; 4]; 4] {
    let m = view_proj_f64(cam, aspect, near, far);
    let mut out = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = m[c][r] as f32;
        }
    }
    out
}

/// Project a world-space point into 2D viewport pixel coordinates `(px, py)` (top-left origin)
/// together with normalized depth `ndc_z` (`0.0` at near, `1.0` at far).
///
/// Returns `None` if the point lies behind the camera (`clip_w <= 1e-6`).
pub fn project_world_to_pixel(
    world: [f64; 3],
    cam: &Camera,
    width: f64,
    height: f64,
) -> Option<([f64; 2], f64)> {
    let aspect = if height > 0.0 { width / height } else { 1.0 };
    let near = (cam.distance.clamp(MIN_DISTANCE, MAX_DISTANCE) / 1000.0).max(1e-4);
    let far = (cam.distance.clamp(MIN_DISTANCE, MAX_DISTANCE) * 100.0).max(1000.0);
    let vp = view_proj_f64(cam, aspect, near, far);
    let clip = mat4_mul_vec4(vp, [world[0], world[1], world[2], 1.0]);
    if clip[3] <= 1e-6 {
        return None;
    }
    let ndc_x = clip[0] / clip[3];
    let ndc_y = clip[1] / clip[3];
    let ndc_z = clip[2] / clip[3];
    let px = (ndc_x * 0.5 + 0.5) * width;
    let py = (0.5 - ndc_y * 0.5) * height;
    Some(([px, py], ndc_z))
}

/// Map surface grid indices `(ix, iz)` on an `(nx, ny)` grid to world XZ coordinates in `[-1, 1]`.
pub fn surface_grid_xz(ix: usize, iz: usize, nx: usize, ny: usize) -> (f64, f64) {
    let x = if nx > 1 {
        (ix as f64 / (nx - 1) as f64) * 2.0 - 1.0
    } else {
        0.0
    };
    let z = if ny > 1 {
        (iz as f64 / (ny - 1) as f64) * 2.0 - 1.0
    } else {
        0.0
    };
    (x, z)
}

/// Deterministic footprint width for bars in a [`crate::scene::BarsLayer`], mirrored in `useScene.ts`.
pub fn bar_footprint_width(items: &[BarItem]) -> f64 {
    if items.len() <= 1 {
        return 0.4;
    }
    let mut min_dist = f64::INFINITY;
    // Cap pairwise scan to stay fast on 5,000 bars while remaining deterministic.
    let sample_n = items.len().min(256);
    for i in 0..sample_n {
        for j in (i + 1)..sample_n {
            let dx = items[i].x - items[j].x;
            let dz = items[i].z - items[j].z;
            let d = (dx * dx + dz * dz).sqrt();
            if d > 1e-5 && d < min_dist {
                min_dist = d;
            }
        }
    }
    if min_dist.is_finite() {
        (min_dist * 0.65).clamp(0.05, 1.5)
    } else {
        0.4
    }
}

/// World-space radius of a graph node from its optional `size` scalar (mirrored in `useScene.ts`).
pub fn graph_node_radius(size: Option<f64>) -> f64 {
    (0.09 * size.unwrap_or(1.0)).clamp(0.01, 2.0)
}

/// Compute the world-space axis-aligned bounding box covering all layers of `scene`.
pub fn scene_bounds(scene: &Scene3d) -> BBox {
    let mut bb = BBox::EMPTY;
    for layer in &scene.layers {
        match layer {
            Layer::Points(l) => {
                for &p in &l.points {
                    bb.include([p[0] as f32, p[1] as f32, p[2] as f32]);
                }
            }
            Layer::Lines(l) => {
                for seg in &l.segments {
                    bb.include([seg[0][0] as f32, seg[0][1] as f32, seg[0][2] as f32]);
                    bb.include([seg[1][0] as f32, seg[1][1] as f32, seg[1][2] as f32]);
                }
            }
            Layer::Mesh(l) => {
                for &v in &l.vertices {
                    bb.include([v[0] as f32, v[1] as f32, v[2] as f32]);
                }
            }
            Layer::Surface(l) => {
                let nx = l.grid.nx as usize;
                let ny = l.grid.ny as usize;
                for (ix, row) in l.heights.iter().enumerate() {
                    for (iz, &h) in row.iter().enumerate() {
                        let (x, z) = surface_grid_xz(ix, iz, nx, ny);
                        bb.include([x as f32, h as f32, z as f32]);
                    }
                }
            }
            Layer::Graph(l) => {
                for n in &l.nodes {
                    if let Some(p) = n.pos {
                        let r = graph_node_radius(n.size) as f32;
                        bb.include([p[0] as f32 - r, p[1] as f32 - r, p[2] as f32 - r]);
                        bb.include([p[0] as f32 + r, p[1] as f32 + r, p[2] as f32 + r]);
                    }
                }
            }
            Layer::Bars(l) => {
                let half = (bar_footprint_width(&l.items) * 0.5) as f32;
                for b in &l.items {
                    let x = b.x as f32;
                    let z = b.z as f32;
                    let h = b.height as f32;
                    bb.include([x - half, h.min(0.0), z - half]);
                    bb.include([x + half, h.max(0.0), z + half]);
                }
            }
            Layer::Labels(l) => {
                for item in &l.items {
                    bb.include([item.at[0] as f32, item.at[1] as f32, item.at[2] as f32]);
                }
            }
        }
    }
    if bb.is_empty() {
        BBox {
            min: [-1.0, -1.0, -1.0],
            max: [1.0, 1.0, 1.0],
        }
    } else {
        bb
    }
}

/// Build an auto-framed perspective [`Camera`] centered on `bounds` (matching `camera.ts::presetCamera('hero', ...)`).
pub fn default_camera_for_bounds(bounds: &BBox) -> Camera {
    let center = bounds.center();
    let sz = bounds.size();
    let raw_radius = 0.5 * f64::from((sz[0] * sz[0] + sz[1] * sz[1] + sz[2] * sz[2]).sqrt());
    let radius = if raw_radius.is_finite() && raw_radius > 1e-4 {
        raw_radius
    } else {
        0.5
    };
    let half_v = (DEFAULT_FOV_DEG.to_radians()) * 0.5;
    let distance = ((radius / half_v.sin().max(1e-4)) * 1.35).clamp(MIN_DISTANCE, MAX_DISTANCE);
    Camera {
        mode: CameraMode::Perspective,
        target: [
            f64::from(center[0]),
            f64::from(center[1]),
            f64::from(center[2]),
        ],
        distance,
        yaw: 35.0,
        pitch: 22.0,
        fov: Some(DEFAULT_FOV_DEG),
    }
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len3(v: [f64; 3]) -> f64 {
    dot3(v, v).sqrt()
}

fn normalize3(v: [f64; 3]) -> [f64; 3] {
    let l = len3(v);
    if l > 1e-12 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 0.0, -1.0]
    }
}

fn mat4_mul(a: [[f64; 4]; 4], b: [[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = a[0][r] * b[c][0]
                + a[1][r] * b[c][1]
                + a[2][r] * b[c][2]
                + a[3][r] * b[c][3];
        }
    }
    out
}

fn mat4_mul_vec4(m: [[f64; 4]; 4], v: [f64; 4]) -> [f64; 4] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2] + m[3][0] * v[3],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2] + m[3][1] * v[3],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2] + m[3][2] * v[3],
        m[0][3] * v[0] + m[1][3] * v[1] + m[2][3] * v[2] + m[3][3] * v[3],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_projects_to_viewport_center() {
        let cam = Camera {
            mode: CameraMode::Perspective,
            target: [1.0, 2.0, -3.0],
            distance: 5.0,
            yaw: 35.0,
            pitch: 18.0,
            fov: Some(42.0),
        };
        let (px, _z) = project_world_to_pixel(cam.target, &cam, 1024.0, 1024.0).expect("visible");
        assert!((px[0] - 512.0).abs() < 1e-6);
        assert!((px[1] - 512.0).abs() < 1e-6);
    }

    #[test]
    fn ortho_target_projects_to_viewport_center() {
        let cam = Camera {
            mode: CameraMode::Ortho,
            target: [0.0, 0.0, 0.0],
            distance: 4.0,
            yaw: 45.0,
            pitch: 30.0,
            fov: None,
        };
        let (px, _z) = project_world_to_pixel([0.0, 0.0, 0.0], &cam, 1024.0, 1024.0).expect("visible");
        assert!((px[0] - 512.0).abs() < 1e-6);
        assert!((px[1] - 512.0).abs() < 1e-6);
    }
}
