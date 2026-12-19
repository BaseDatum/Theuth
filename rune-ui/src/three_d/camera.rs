//! Camera math, view presets, ray generation, projection, and damped orbit controls.
//!
//! Direct port of `crates/desktop/ui/src/components/model3d/camera.ts` and
//! `crates/theuth-3d/src/scene/camera_math.rs` so view presets (`iso`, `front`,
//! `back`, `left`, `right`, `top`, `bottom`, `hero`), fit-to-bounds framing,
//! projection matrices (wgpu NDC `z in [0, 1]`), and Three.js `OrbitControls`
//! damping match the React stage.

use std::f64::consts::{FRAC_PI_2, PI};

/// World-space axis-aligned bounding box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds3 {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Bounds3 {
    pub const EMPTY: Self = Self {
        min: [f64::INFINITY; 3],
        max: [f64::NEG_INFINITY; 3],
    };

    pub const UNIT: Self = Self {
        min: [-0.5, -0.5, -0.5],
        max: [0.5, 0.5, 0.5],
    };

    #[inline]
    pub fn from_array(b: [f32; 6]) -> Self {
        Self {
            min: [b[0] as f64, b[1] as f64, b[2] as f64],
            max: [b[3] as f64, b[4] as f64, b[5] as f64],
        }
    }

    #[inline]
    pub fn to_array_f32(&self) -> [f32; 6] {
        if !self.is_valid() {
            return [-0.5, -0.5, -0.5, 0.5, 0.5, 0.5];
        }
        [
            self.min[0] as f32,
            self.min[1] as f32,
            self.min[2] as f32,
            self.max[0] as f32,
            self.max[1] as f32,
            self.max[2] as f32,
        ]
    }

    #[inline]
    pub fn include_point(&mut self, p: [f64; 3]) {
        if !(p[0].is_finite() && p[1].is_finite() && p[2].is_finite()) {
            return;
        }
        for i in 0..3 {
            if p[i] < self.min[i] {
                self.min[i] = p[i];
            }
            if p[i] > self.max[i] {
                self.max[i] = p[i];
            }
        }
    }

    #[inline]
    pub fn include_point_f32(&mut self, p: [f32; 3]) {
        self.include_point([p[0] as f64, p[1] as f64, p[2] as f64]);
    }

    #[inline]
    pub fn include_bounds(&mut self, other: &Bounds3) {
        if other.is_valid() {
            self.include_point(other.min);
            self.include_point(other.max);
        }
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.min[0].is_finite()
            && self.min[1].is_finite()
            && self.min[2].is_finite()
            && self.max[0].is_finite()
            && self.max[1].is_finite()
            && self.max[2].is_finite()
            && self.min[0] <= self.max[0]
            && self.min[1] <= self.max[1]
            && self.min[2] <= self.max[2]
    }

    #[inline]
    pub fn center(&self) -> [f64; 3] {
        if !self.is_valid() {
            return [0.0, 0.0, 0.0];
        }
        [
            0.5 * (self.min[0] + self.max[0]),
            0.5 * (self.min[1] + self.max[1]),
            0.5 * (self.min[2] + self.max[2]),
        ]
    }

    #[inline]
    pub fn size(&self) -> [f64; 3] {
        if !self.is_valid() {
            return [1.0, 1.0, 1.0];
        }
        [
            (self.max[0] - self.min[0]).max(0.0),
            (self.max[1] - self.min[1]).max(0.0),
            (self.max[2] - self.min[2]).max(0.0),
        ]
    }

    #[inline]
    pub fn diagonal(&self) -> f64 {
        let s = self.size();
        (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt()
    }

    #[inline]
    pub fn radius(&self) -> f64 {
        (0.5 * self.diagonal()).max(1e-3)
    }

    /// Snap degenerate/empty bounds to a sensible fallback box.
    pub fn sanitized(&self) -> Self {
        if !self.is_valid() {
            return Self::UNIT;
        }
        let d = self.diagonal();
        if d < 1e-6 {
            let c = self.center();
            return Self {
                min: [c[0] - 0.5, c[1] - 0.5, c[2] - 0.5],
                max: [c[0] + 0.5, c[1] + 0.5, c[2] + 0.5],
            };
        }
        *self
    }
}

/// Projection mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraMode {
    Perspective,
    Orthographic,
}

/// Spherical orbit camera specification matching `CameraSpec` in `camera.ts`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraSpec {
    pub target: [f64; 3],
    pub distance: f64,
    /// Azimuth in degrees around +Y (`0` = +Z front, `90` = +X right).
    pub azimuth_deg: f64,
    /// Elevation in degrees above the XZ plane (`90` = +Y top, `-90` = -Y bottom).
    pub elevation_deg: f64,
    /// Vertical field of view in degrees (default 38 deg, matching React `camera.ts`).
    pub fov_deg: f64,
    pub mode: CameraMode,
}

impl Default for CameraSpec {
    fn default() -> Self {
        Self {
            target: [0.0, 0.0, 0.0],
            distance: 3.0,
            azimuth_deg: 45.0,
            elevation_deg: 30.0,
            fov_deg: 38.0,
            mode: CameraMode::Perspective,
        }
    }
}

/// Named camera view presets matching `ViewPreset` in `camera.ts`.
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

pub const TOOLBAR_VIEWS: &[(ViewPreset, &str)] = &[
    (ViewPreset::Iso, "Iso"),
    (ViewPreset::Front, "Front"),
    (ViewPreset::Back, "Back"),
    (ViewPreset::Left, "Left"),
    (ViewPreset::Right, "Right"),
    (ViewPreset::Top, "Top"),
    (ViewPreset::Bottom, "Bot"),
];

impl ViewPreset {
    pub fn id(self) -> &'static str {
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

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "iso" | "isometric" => Some(Self::Iso),
            "front" => Some(Self::Front),
            "back" | "rear" => Some(Self::Back),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "top" => Some(Self::Top),
            "bottom" | "bot" => Some(Self::Bottom),
            "hero" => Some(Self::Hero),
            _ => None,
        }
    }

    /// `(azimuth_deg, elevation_deg)` matching `PRESET_ANGLES` in `camera.ts`.
    pub fn angles(self) -> (f64, f64) {
        match self {
            Self::Iso => (45.0, 30.0),
            Self::Hero => (35.0, 22.0),
            Self::Front => (0.0, 0.0),
            Self::Back => (180.0, 0.0),
            Self::Right => (90.0, 0.0),
            Self::Left => (-90.0, 0.0),
            Self::Top => (0.0, 89.5),
            Self::Bottom => (0.0, -89.5),
        }
    }
}

/// Convert a spherical `CameraSpec` to a world-space eye position.
pub fn camera_position(spec: &CameraSpec) -> [f64; 3] {
    let az = spec.azimuth_deg.to_radians();
    let el = spec.elevation_deg.clamp(-89.9, 89.9).to_radians();
    let cos_el = el.cos();
    let d = spec.distance.max(1e-4);
    [
        spec.target[0] + d * cos_el * az.sin(),
        spec.target[1] + d * el.sin(),
        spec.target[2] + d * cos_el * az.cos(),
    ]
}

/// Orthonormal right-handed camera basis `(right, up, forward)` where `forward` points
/// from eye toward `target`.
pub fn camera_basis(spec: &CameraSpec) -> ([f64; 3], [f64; 3], [f64; 3]) {
    let eye = camera_position(spec);
    let forward = normalize3(sub3(spec.target, eye));
    let world_up = if forward[1].abs() > 0.999 {
        // Looking straight down/up: orient top using azimuth so Top/Bottom views stay stable.
        let az = spec.azimuth_deg.to_radians();
        if forward[1] < 0.0 {
            [-az.sin(), 0.0, -az.cos()]
        } else {
            [az.sin(), 0.0, az.cos()]
        }
    } else {
        [0.0, 1.0, 0.0]
    };
    let right = normalize3(cross3(forward, world_up));
    let up = normalize3(cross3(right, forward));
    (right, up, forward)
}

/// Fit camera distance and target to frame `bounds` cleanly at the given angles and aspect.
/// Mirrors `fitBounds` in `crates/desktop/ui/src/components/model3d/camera.ts`.
pub fn fit_bounds(
    bounds: &Bounds3,
    azimuth_deg: f64,
    elevation_deg: f64,
    fov_deg: f64,
    aspect: f64,
    padding: f64,
) -> CameraSpec {
    let b = bounds.sanitized();
    let center = b.center();
    let radius = b.radius();
    let aspect = if aspect.is_finite() && aspect > 0.05 {
        aspect
    } else {
        1.0
    };
    let v_fov = fov_deg.clamp(10.0, 120.0).to_radians();
    let h_fov = 2.0 * ((v_fov * 0.5).tan() * aspect).atan();
    let limiting_half = (v_fov.min(h_fov) * 0.5).max(0.05);
    let pad = if padding.is_finite() && padding > 0.1 {
        padding
    } else {
        1.25
    };
    let distance = ((radius * pad) / limiting_half.sin()).max(radius * 1.4).max(0.1);

    CameraSpec {
        target: center,
        distance,
        azimuth_deg,
        elevation_deg,
        fov_deg,
        mode: CameraMode::Perspective,
    }
}

/// Compute a camera framing `bounds` from a named preset.
pub fn preset_camera(bounds: &Bounds3, preset: ViewPreset, aspect: f64) -> CameraSpec {
    let (az, el) = preset.angles();
    fit_bounds(bounds, az, el, 38.0, aspect, 1.25)
}

/// Construct a camera from explicit world-space eye position and look-at target (e.g. `.scene3d` camera hint).
pub fn camera_from_pos_target(
    pos: [f64; 3],
    target: [f64; 3],
    fov_deg: f64,
    ortho: bool,
) -> CameraSpec {
    let d_vec = sub3(pos, target);
    let dist = len3(d_vec).max(1e-3);
    let el = (d_vec[1] / dist).clamp(-0.9999, 0.9999).asin().to_degrees();
    let az = d_vec[0].atan2(d_vec[2]).to_degrees();
    CameraSpec {
        target,
        distance: dist,
        azimuth_deg: az,
        elevation_deg: el,
        fov_deg: fov_deg.clamp(10.0, 120.0),
        mode: if ortho {
            CameraMode::Orthographic
        } else {
            CameraMode::Perspective
        },
    }
}

/// Compute near and far clip planes cleanly adapted to bounds and camera distance.
pub fn clip_planes(spec: &CameraSpec, bounds: &Bounds3) -> (f64, f64) {
    let r = bounds.sanitized().radius();
    let d = spec.distance.max(1e-3);
    let near = (d * 0.005).min(r * 0.01).max(1e-4);
    let far = (d + r * 20.0).max(r * 50.0).max(near * 1000.0);
    (near, far)
}

/// Column-major 4x4 View-Projection matrix for wgpu NDC (`x,y in [-1,1]`, `z in [0,1]`).
pub fn view_proj_f32(spec: &CameraSpec, bounds: &Bounds3, aspect: f64) -> [[f32; 4]; 4] {
    let aspect = if aspect.is_finite() && aspect > 0.05 {
        aspect
    } else {
        1.0
    };
    let eye = camera_position(spec);
    let (right, up, forward) = camera_basis(spec);
    let (near, far) = clip_planes(spec, bounds);

    // View matrix (column-major): transforms world -> camera space (-Z forward).
    let view = [
        [right[0], up[0], -forward[0], 0.0],
        [right[1], up[1], -forward[1], 0.0],
        [right[2], up[2], -forward[2], 0.0],
        [
            -dot3(right, eye),
            -dot3(up, eye),
            dot3(forward, eye),
            1.0,
        ],
    ];

    // Projection matrix (column-major) mapping camera space to wgpu clip space (z in [0, 1]).
    let proj = match spec.mode {
        CameraMode::Perspective => {
            let f = 1.0 / (spec.fov_deg.clamp(10.0, 120.0).to_radians() * 0.5).tan();
            let inv_range = 1.0 / (near - far);
            [
                [f / aspect, 0.0, 0.0, 0.0],
                [0.0, f, 0.0, 0.0],
                [0.0, 0.0, far * inv_range, -1.0],
                [0.0, 0.0, (near * far) * inv_range, 0.0],
            ]
        }
        CameraMode::Orthographic => {
            let half_h = (spec.distance * (spec.fov_deg.to_radians() * 0.5).tan()).max(1e-3);
            let half_w = half_h * aspect;
            let inv_range = 1.0 / (near - far);
            [
                [1.0 / half_w, 0.0, 0.0, 0.0],
                [0.0, 1.0 / half_h, 0.0, 0.0],
                [0.0, 0.0, inv_range, 0.0],
                [0.0, 0.0, near * inv_range, 1.0],
            ]
        }
    };

    let vp = mul_mat4(proj, view);
    [
        [vp[0][0] as f32, vp[0][1] as f32, vp[0][2] as f32, vp[0][3] as f32],
        [vp[1][0] as f32, vp[1][1] as f32, vp[1][2] as f32, vp[1][3] as f32],
        [vp[2][0] as f32, vp[2][1] as f32, vp[2][2] as f32, vp[2][3] as f32],
        [vp[3][0] as f32, vp[3][1] as f32, vp[3][2] as f32, vp[3][3] as f32],
    ]
}

/// Project a world point to viewport pixel coordinates `(x, y, depth_ndc)` where
/// `(0, 0)` is top-left of the viewport. Returns `None` if behind the camera.
pub fn project_world_to_pixel(
    vp: &[[f32; 4]; 4],
    world: [f32; 3],
    width: f32,
    height: f32,
) -> Option<[f32; 3]> {
    let x = vp[0][0] * world[0] + vp[1][0] * world[1] + vp[2][0] * world[2] + vp[3][0];
    let y = vp[0][1] * world[0] + vp[1][1] * world[1] + vp[2][1] * world[2] + vp[3][1];
    let z = vp[0][2] * world[0] + vp[1][2] * world[1] + vp[2][2] * world[2] + vp[3][2];
    let w = vp[0][3] * world[0] + vp[1][3] * world[1] + vp[2][3] * world[2] + vp[3][3];
    if w <= 1e-5 || !w.is_finite() {
        return None;
    }
    let ndc_x = x / w;
    let ndc_y = y / w;
    let ndc_z = z / w;
    if !(0.0..=1.0).contains(&ndc_z) {
        return None;
    }
    let px = (ndc_x * 0.5 + 0.5) * width;
    let py = (1.0 - (ndc_y * 0.5 + 0.5)) * height;
    Some([px, py, ndc_z])
}

/// World-space ray generated from a viewport pixel `(px, py)` (top-left origin).
#[derive(Clone, Copy, Debug)]
pub struct Ray {
    pub origin: [f64; 3],
    pub dir: [f64; 3],
}

pub fn screen_ray(
    spec: &CameraSpec,
    px: f32,
    py: f32,
    width: f32,
    height: f32,
) -> Ray {
    let w = width.max(1.0) as f64;
    let h = height.max(1.0) as f64;
    let aspect = w / h;
    let ndc_x = (px as f64 / w) * 2.0 - 1.0;
    let ndc_y = 1.0 - (py as f64 / h) * 2.0;

    let eye = camera_position(spec);
    let (right, up, forward) = camera_basis(spec);
    let tan_half = (spec.fov_deg.clamp(10.0, 120.0).to_radians() * 0.5).tan();

    match spec.mode {
        CameraMode::Perspective => {
            let dir = normalize3([
                forward[0] + right[0] * (ndc_x * aspect * tan_half) + up[0] * (ndc_y * tan_half),
                forward[1] + right[1] * (ndc_x * aspect * tan_half) + up[1] * (ndc_y * tan_half),
                forward[2] + right[2] * (ndc_x * aspect * tan_half) + up[2] * (ndc_y * tan_half),
            ]);
            Ray { origin: eye, dir }
        }
        CameraMode::Orthographic => {
            let half_h = (spec.distance * tan_half).max(1e-3);
            let half_w = half_h * aspect;
            let origin = [
                eye[0] + right[0] * (ndc_x * half_w) + up[0] * (ndc_y * half_h),
                eye[1] + right[1] * (ndc_x * half_w) + up[1] * (ndc_y * half_h),
                eye[2] + right[2] * (ndc_x * half_w) + up[2] * (ndc_y * half_h),
            ];
            Ray {
                origin,
                dir: forward,
            }
        }
    }
}

/// Interactive camera controller with smooth Three.js-style exponential damping.
///
/// Mirrors `OrbitControls` settings from `StageCanvas.tsx`:
/// `enableDamping`, `dampingFactor = 0.08`, `rotateSpeed = 0.85`,
/// `zoomSpeed = 0.95`, `panSpeed = 0.8`.
#[derive(Clone, Copy, Debug)]
pub struct OrbitController {
    pub current: CameraSpec,
    pub goal: CameraSpec,
    pub min_distance: f64,
    pub max_distance: f64,
    pub active_preset: Option<ViewPreset>,
}

impl Default for OrbitController {
    fn default() -> Self {
        let spec = CameraSpec::default();
        Self {
            current: spec,
            goal: spec,
            min_distance: 0.05,
            max_distance: 500.0,
            active_preset: Some(ViewPreset::Iso),
        }
    }
}

impl OrbitController {
    pub fn fit_to(&mut self, bounds: &Bounds3, preset: ViewPreset, aspect: f64, instant: bool) {
        let b = bounds.sanitized();
        let r = b.radius();
        self.min_distance = (r * 0.15).max(1e-3);
        self.max_distance = (r * 40.0).max(50.0);
        let cam = preset_camera(&b, preset, aspect);
        self.goal = cam;
        if instant {
            self.current = cam;
        }
        self.active_preset = Some(preset);
    }

    pub fn set_explicit(&mut self, bounds: &Bounds3, cam: CameraSpec, instant: bool) {
        let b = bounds.sanitized();
        let r = b.radius();
        self.min_distance = (r * 0.15).max(1e-3);
        self.max_distance = (r * 40.0).max(cam.distance * 10.0).max(50.0);
        self.goal = cam;
        if instant {
            self.current = cam;
        }
        self.active_preset = None;
    }

    /// Orbit by pointer delta in logical pixels (left drag).
    pub fn orbit_drag(&mut self, dx: f32, dy: f32, viewport_h: f32) {
        let h = viewport_h.max(120.0) as f64;
        let rotate_speed = 0.85;
        let deg_per_px = (360.0 / h) * rotate_speed;
        self.goal.azimuth_deg -= dx as f64 * deg_per_px;
        self.goal.elevation_deg =
            (self.goal.elevation_deg + dy as f64 * deg_per_px).clamp(-89.5, 89.5);
        self.active_preset = None;
    }

    /// Pan target along camera right/up plane by pointer delta in logical pixels.
    pub fn pan_drag(&mut self, dx: f32, dy: f32, viewport_h: f32) {
        let h = viewport_h.max(120.0) as f64;
        let pan_speed = 0.8;
        let visible_h =
            2.0 * self.goal.distance * (self.goal.fov_deg.to_radians() * 0.5).tan();
        let world_per_px = (visible_h / h) * pan_speed;
        let (right, up, _) = camera_basis(&self.goal);
        let move_x = -(dx as f64) * world_per_px;
        let move_y = (dy as f64) * world_per_px;
        for i in 0..3 {
            self.goal.target[i] += right[i] * move_x + up[i] * move_y;
        }
        self.active_preset = None;
    }

    /// Zoom camera distance from scroll wheel delta (`dy > 0` zooms out, matching OrbitControls).
    pub fn zoom_wheel(&mut self, dy: f32) {
        if !dy.is_finite() || dy == 0.0 {
            return;
        }
        let zoom_speed = 0.95;
        // Clamp extreme wheel spikes while preserving smooth trackpad feel.
        let clamped = (dy as f64).clamp(-240.0, 240.0);
        let factor = (1.0 + (clamped * 0.0022 * zoom_speed)).clamp(0.75, 1.35);
        self.goal.distance = (self.goal.distance * factor).clamp(self.min_distance, self.max_distance);
    }

    /// Zoom camera distance from pinch magnification delta (`delta > 0` zooms in).
    pub fn zoom_magnify(&mut self, delta: f32) {
        if !delta.is_finite() || delta == 0.0 {
            return;
        }
        let factor = (1.0 / (1.0 + delta as f64)).clamp(0.6, 1.6);
        self.goal.distance = (self.goal.distance * factor).clamp(self.min_distance, self.max_distance);
    }

    /// Advance exponential damping by `dt_sec`. Returns `true` if still moving (more frames needed).
    pub fn step(&mut self, dt_sec: f64) -> bool {
        // Equivalent to Three.js dampingFactor = 0.08 at 60Hz, normalized for frame rate.
        let frames = (dt_sec * 60.0).clamp(0.1, 4.0);
        let alpha = 1.0 - (1.0 - 0.14_f64).powf(frames);

        // Shortest-arc azimuth interpolation
        let mut daz = (self.goal.azimuth_deg - self.current.azimuth_deg) % 360.0;
        if daz > 180.0 {
            daz -= 360.0;
        } else if daz < -180.0 {
            daz += 360.0;
        }
        let del = self.goal.elevation_deg - self.current.elevation_deg;
        let ddist = self.goal.distance - self.current.distance;
        let dtgt = sub3(self.goal.target, self.current.target);

        let scale = self.current.distance.max(1.0);
        let settled = daz.abs() < 0.015
            && del.abs() < 0.015
            && (ddist.abs() / scale) < 1e-4
            && (len3(dtgt) / scale) < 1e-4
            && self.current.mode == self.goal.mode
            && (self.current.fov_deg - self.goal.fov_deg).abs() < 0.01;

        if settled {
            self.current = self.goal;
            return false;
        }

        self.current.azimuth_deg += daz * alpha;
        self.current.elevation_deg += del * alpha;
        self.current.distance += ddist * alpha;
        for i in 0..3 {
            self.current.target[i] += dtgt[i] * alpha;
        }
        self.current.fov_deg += (self.goal.fov_deg - self.current.fov_deg) * alpha;
        self.current.mode = self.goal.mode;
        true
    }
}

/// Power-of-10 grid spacing matching `gridSizing` in `StageCanvas.tsx`.
pub fn grid_sizing(bounds: &Bounds3) -> (f32, f32, f32) {
    let b = bounds.sanitized();
    let max_dim = b.size()[0].max(b.size()[1]).max(b.size()[2]).max(1.0);
    let raw = max_dim / 10.0;
    let exp = raw.log10().floor();
    let cell = 10.0_f64.powf(exp).max(1e-4) as f32;
    let section = cell * 5.0;
    let fade_distance = (max_dim * 6.0).max(12.0) as f32;
    (cell, section, fade_distance)
}

// ── Small 3D vector/matrix math helpers ────────────────────────────────────

#[inline]
pub fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn len3(a: [f64; 3]) -> f64 {
    dot3(a, a).sqrt()
}

#[inline]
pub fn normalize3(a: [f64; 3]) -> [f64; 3] {
    let l = len3(a);
    if l > 1e-12 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
pub fn normalize3_f32(a: [f32; 3]) -> [f32; 3] {
    let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    if l > 1e-8 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
pub fn cross3_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn sub3_f32(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn mul_mat4(a: [[f64; 4]; 4], b: [[f64; 4]; 4]) -> [[f64; 4]; 4] {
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

/// Column-major 4x4 matrix multiply for f32 (used by glTF node hierarchy).
#[inline]
pub fn mul_mat4_f32(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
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

#[inline]
pub fn transform_point_f32(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    let x = m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0];
    let y = m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1];
    let z = m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2];
    let w = m[0][3] * p[0] + m[1][3] * p[1] + m[2][3] * p[2] + m[3][3];
    if w.abs() > 1e-6 && (w - 1.0).abs() > 1e-6 {
        [x / w, y / w, z / w]
    } else {
        [x, y, z]
    }
}

/// Transform a normal vector by the inverse-transpose of the upper-left 3x3 of `m`.
pub fn transform_normal_f32(m: &[[f32; 4]; 4], n: [f32; 3]) -> [f32; 3] {
    // Cofactor matrix of upper-left 3x3 (equals det * inverse-transpose).
    let a00 = m[0][0];
    let a10 = m[0][1];
    let a20 = m[0][2];
    let a01 = m[1][0];
    let a11 = m[1][1];
    let a21 = m[1][2];
    let a02 = m[2][0];
    let a12 = m[2][1];
    let a22 = m[2][2];

    let c00 = a11 * a22 - a12 * a21;
    let c01 = -(a10 * a22 - a12 * a20);
    let c02 = a10 * a21 - a11 * a20;

    let c10 = -(a01 * a22 - a02 * a21);
    let c11 = a00 * a22 - a02 * a20;
    let c12 = -(a00 * a21 - a01 * a20);

    let c20 = a01 * a12 - a02 * a11;
    let c21 = -(a00 * a12 - a02 * a10);
    let c22 = a00 * a11 - a01 * a10;

    let det = a00 * c00 + a01 * c01 + a02 * c02;
    let sign = if det < 0.0 { -1.0 } else { 1.0 };
    let nx = sign * (c00 * n[0] + c01 * n[1] + c02 * n[2]);
    let ny = sign * (c10 * n[0] + c11 * n[1] + c12 * n[2]);
    let nz = sign * (c20 * n[0] + c21 * n[1] + c22 * n[2]);
    normalize3_f32([nx, ny, nz])
}

#[allow(dead_code)]
pub const IDENTITY_MAT4: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

#[allow(dead_code)]
const _PI_CHECK: f64 = PI + FRAC_PI_2;
