//! Scene interchange (`.scene3d`) and internal 3D model types (contract §2).
//!
//! Pure `.scene3d` types and validation live in the leaf crate [`theuth_3d_spec`] and are
//! re-exported here unchanged. No `sculta-core` or `sculta-lang` type appears anywhere in this module.

pub mod camera_math;
pub mod ramps;

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use theuth_3d_spec::scene::*;
pub use theuth_3d_spec::validate;

/// Visual theme palette for rendering a scene in dark or light appearance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// Canvas background RGBA (`0.0..=1.0`).
    pub background: [f32; 4],
    /// Grid line RGBA.
    pub grid: [f32; 4],
    /// Axis line RGBA.
    pub axis: [f32; 4],
    /// Primary text RGBA.
    pub text: [f32; 4],
    /// Accent colour RGBA.
    pub accent: [f32; 4],
}

impl Palette {
    /// Dark appearance palette.
    pub const DARK: Self = Self {
        background: [0.07, 0.08, 0.10, 1.0],
        grid: [0.22, 0.25, 0.30, 1.0],
        axis: [0.62, 0.67, 0.75, 1.0],
        text: [0.92, 0.94, 0.97, 1.0],
        accent: [0.50, 0.70, 1.00, 1.0],
    };

    /// Light appearance palette.
    pub const LIGHT: Self = Self {
        background: [0.97, 0.98, 0.99, 1.0],
        grid: [0.80, 0.83, 0.88, 1.0],
        axis: [0.30, 0.34, 0.42, 1.0],
        text: [0.10, 0.12, 0.16, 1.0],
        accent: [0.15, 0.44, 0.85, 1.0],
    };
}

/// Visual style bundle pairing a [`Palette`] with stroke/wireframe defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Colour palette.
    pub palette: Palette,
    /// Draw wireframe overlay when `true`.
    pub wireframe: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            palette: Palette::DARK,
            wireframe: false,
        }
    }
}

/// Axis-aligned 3D bounding box.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BBox {
    /// Minimum corner `[x, y, z]`.
    pub min: [f32; 3],
    /// Maximum corner `[x, y, z]`.
    pub max: [f32; 3],
}

impl Default for BBox {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl BBox {
    /// An empty bounding box with inverted extrema.
    pub const EMPTY: Self = Self {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    /// Returns `true` when no finite points have been accumulated.
    pub fn is_empty(&self) -> bool {
        self.min[0] > self.max[0] || self.min[1] > self.max[1] || self.min[2] > self.max[2]
    }

    /// Expand this box to include `p`.
    pub fn include(&mut self, p: [f32; 3]) {
        for (i, &v) in p.iter().enumerate() {
            if v.is_finite() {
                if v < self.min[i] {
                    self.min[i] = v;
                }
                if v > self.max[i] {
                    self.max[i] = v;
                }
            }
        }
    }

    /// Compute the bounding box of an iterator of points.
    pub fn from_points(pts: impl IntoIterator<Item = [f32; 3]>) -> Self {
        let mut bb = Self::EMPTY;
        for p in pts {
            bb.include(p);
        }
        if bb.is_empty() {
            Self {
                min: [0.0; 3],
                max: [0.0; 3],
            }
        } else {
            bb
        }
    }

    /// Extents `[dx, dy, dz]`.
    pub fn size(&self) -> [f32; 3] {
        if self.is_empty() {
            [0.0; 3]
        } else {
            [
                self.max[0] - self.min[0],
                self.max[1] - self.min[1],
                self.max[2] - self.min[2],
            ]
        }
    }

    /// Center point.
    pub fn center(&self) -> [f32; 3] {
        if self.is_empty() {
            [0.0; 3]
        } else {
            [
                0.5 * (self.min[0] + self.max[0]),
                0.5 * (self.min[1] + self.max[1]),
                0.5 * (self.min[2] + self.max[2]),
            ]
        }
    }
}

/// Length unit of a [`Model`]'s coordinates (contract §2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// Metres (`m`).
    #[default]
    Metre,
    /// Centimetres (`cm`).
    Centimetre,
    /// Millimetres (`mm`).
    Millimetre,
    /// Micrometres (`um`).
    Micrometre,
    /// Inches (`in`).
    Inch,
    /// Feet (`ft`).
    Foot,
}

impl Unit {
    /// Parse a unit name (`m`, `cm`, `mm`, `um`, `in`, `ft` and common long forms).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "m" | "meter" | "meters" | "metre" | "metres" => Ok(Self::Metre),
            "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => {
                Ok(Self::Centimetre)
            }
            "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => {
                Ok(Self::Millimetre)
            }
            "um" | "micron" | "microns" | "micrometer" | "micrometers" | "micrometre"
            | "micrometres" => Ok(Self::Micrometre),
            "in" | "inch" | "inches" => Ok(Self::Inch),
            "ft" | "foot" | "feet" => Ok(Self::Foot),
            other => Err(format!(
                "unknown unit '{other}' (valid: m, cm, mm, um, in, ft)"
            )),
        }
    }

    /// Short SI/imperial symbol.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Metre => "m",
            Self::Centimetre => "cm",
            Self::Millimetre => "mm",
            Self::Micrometre => "um",
            Self::Inch => "in",
            Self::Foot => "ft",
        }
    }

    /// Length of one model unit in metres.
    pub fn meters_per_unit(self) -> f64 {
        match self {
            Self::Metre => 1.0,
            Self::Centimetre => 1e-2,
            Self::Millimetre => 1e-3,
            Self::Micrometre => 1e-6,
            Self::Inch => 0.0254,
            Self::Foot => 0.3048,
        }
    }
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.symbol())
    }
}

/// A kernel-agnostic evaluated 3D model (contract §2).
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// Named parts with triangulated geometry and PBR material.
    pub parts: Vec<Part>,
    /// Coordinate unit.
    pub unit: Unit,
    /// Combined world-space bounding box of all parts.
    pub bbox: BBox,
    /// Original script text verbatim, when produced from a script.
    pub source: Option<String>,
}

impl Model {
    /// Total triangle count across all parts.
    pub fn total_faces(&self) -> usize {
        self.parts.iter().map(|p| p.indices.len() / 3).sum()
    }

    /// Part names in order.
    pub fn part_names(&self) -> Vec<&str> {
        self.parts.iter().map(|p| p.name.as_str()).collect()
    }

    /// Returns `true` when at least one part carries analytic B-Rep surface metadata.
    pub fn has_brep(&self) -> bool {
        self.parts.iter().any(Part::has_brep)
    }

    /// Return a cloned [`Model`] containing only the named part, if present.
    pub fn filter_part(&self, name: &str) -> Option<Self> {
        let part = self.parts.iter().find(|p| p.name == name)?.clone();
        let bbox = BBox::from_points(part.verts.iter().copied());
        Some(Self {
            parts: vec![part],
            unit: self.unit,
            bbox,
            source: self.source.clone(),
        })
    }
}

/// Kernel-agnostic analytic surface primitive aligned with ISO 10303-21 (STEP AP214).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnalyticSurface {
    /// Planar surface `dot(normal, p - origin) = 0`.
    Plane {
        /// Point on the plane `[x, y, z]`.
        origin: [f64; 3],
        /// Outward unit normal vector `[nx, ny, nz]`.
        normal: [f64; 3],
        /// Reference direction in the plane `[rx, ry, rz]`.
        ref_dir: [f64; 3],
    },
    /// Right circular cylinder around `(origin, axis)`.
    Cylinder {
        /// Point on the cylinder axis `[x, y, z]`.
        origin: [f64; 3],
        /// Unit cylinder axis direction `[ax, ay, az]`.
        axis: [f64; 3],
        /// Reference direction orthogonal to `axis` `[rx, ry, rz]`.
        ref_dir: [f64; 3],
        /// Cylinder radius in model units.
        radius: f64,
    },
    /// Right circular cone around `(origin, axis)`.
    Cone {
        /// Origin point on the cone axis at `base_radius` `[x, y, z]`.
        origin: [f64; 3],
        /// Unit cone axis direction `[ax, ay, az]`.
        axis: [f64; 3],
        /// Reference direction orthogonal to `axis` `[rx, ry, rz]`.
        ref_dir: [f64; 3],
        /// Radius at `origin` in model units.
        base_radius: f64,
        /// Half-apex angle in radians.
        semi_angle: f64,
    },
    /// Sphere centered at `center`.
    Sphere {
        /// Sphere center `[x, y, z]`.
        center: [f64; 3],
        /// Polar axis direction `[ax, ay, az]`.
        axis: [f64; 3],
        /// Equatorial reference direction `[rx, ry, rz]`.
        ref_dir: [f64; 3],
        /// Sphere radius in model units.
        radius: f64,
    },
    /// Torus centered at `center` with revolution `axis`.
    Torus {
        /// Torus center `[x, y, z]`.
        center: [f64; 3],
        /// Revolution axis direction `[ax, ay, az]`.
        axis: [f64; 3],
        /// Equatorial reference direction `[rx, ry, rz]`.
        ref_dir: [f64; 3],
        /// Distance from `center` to tube centerline in model units.
        major_radius: f64,
        /// Tube cross-section radius in model units.
        minor_radius: f64,
    },
}

/// Reference from a B-Rep witness face to an [`AnalyticSurface`] entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceRef {
    /// Index into [`PartBrep::surfaces`].
    pub id: u32,
    /// `true` when the outward solid normal agrees with the surface's canonical normal.
    pub same_sense: bool,
}

/// One polyhedral witness face carrying optional analytic surface provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrepFace {
    /// Ordered vertex indices into [`PartBrep::verts`].
    pub verts: Vec<usize>,
    /// Material index into the owning [`Part`]'s material palette.
    pub mat_id: u16,
    /// Optional analytic surface reference for exact B-Rep STEP lifting.
    pub surface: Option<SurfaceRef>,
}

/// Exact double-precision polyhedral witness and analytic surfaces for B-Rep STEP export.
#[derive(Clone, Debug, PartialEq)]
pub struct PartBrep {
    /// Double-precision vertex positions `[x, y, z]`.
    pub verts: Vec<[f64; 3]>,
    /// Polyhedral faces with analytic surface tags.
    pub faces: Vec<BrepFace>,
    /// Analytic surface table referenced by [`BrepFace::surface`].
    pub surfaces: Vec<AnalyticSurface>,
}

/// One named triangulated part of a [`Model`] (contract §2).
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// Part name.
    pub name: String,
    /// Vertex positions `[x, y, z]`.
    pub verts: Vec<[f32; 3]>,
    /// Triangle indices (`indices.len() % 3 == 0`).
    pub indices: Vec<u32>,
    /// Optional per-vertex UV coordinates (`len == verts.len()`), e.g. from `unwrap()`.
    pub uvs: Option<Vec<[f32; 2]>>,
    /// Optional per-vertex normals (`len == verts.len()`).
    pub normals: Option<Vec<[f32; 3]>>,
    /// Primary PBR material (used for every face when [`Self::materials`] is empty).
    pub material: Material,
    /// Per-part material palette when a part assigns multiple materials across faces.
    /// When empty, every triangle uses [`Self::material`].
    pub materials: Vec<Material>,
    /// Optional per-triangle material index into [`Self::materials`] (`len == indices.len() / 3`).
    pub face_materials: Option<Vec<u16>>,
    /// Optional exact analytic B-Rep witness preserved for B-Rep STEP export.
    pub brep: Option<PartBrep>,
}

impl Part {
    /// Returns `true` when this part carries analytic B-Rep surface metadata.
    pub fn has_brep(&self) -> bool {
        self.brep.is_some()
    }
    /// Effective material palette for this part (never empty).
    pub fn material_palette(&self) -> &[Material] {
        if self.materials.is_empty() {
            std::slice::from_ref(&self.material)
        } else {
            &self.materials
        }
    }

    /// Material index inside [`Self::material_palette`] for triangle `tri_idx`.
    pub fn triangle_material_index(&self, tri_idx: usize) -> usize {
        let palette_len = self.material_palette().len();
        if palette_len <= 1 {
            return 0;
        }
        self.face_materials
            .as_ref()
            .and_then(|fm| fm.get(tri_idx).copied())
            .map(|id| (id as usize).min(palette_len - 1))
            .unwrap_or(0)
    }

    /// PBR material for triangle `tri_idx`.
    pub fn triangle_material(&self, tri_idx: usize) -> &Material {
        &self.material_palette()[self.triangle_material_index(tri_idx)]
    }
}

/// Metallic-roughness PBR material (contract §2).
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    /// Material name.
    pub name: String,
    /// Display sRGB base colour `[r, g, b]` plus linear `alpha` (`0.0..=1.0`).
    pub base_color: [f32; 4],
    /// Metallic factor (`0.0..=1.0`).
    pub metallic: f32,
    /// Roughness factor (`0.0..=1.0`).
    pub roughness: f32,
    /// Display sRGB emissive colour `[r, g, b]` (`0.0..=1.0`; all zeros = non-emissive).
    pub emissive: [f32; 3],
    /// Emissive intensity multiplier (`>= 0.0`, default `1.0`).
    pub emissive_strength: f32,
    /// Optical transmission factor (`0.0..=1.0`, default `0.0`).
    pub transmission: f32,
    /// Index of refraction (`1.0..=3.0`, default `1.5`).
    pub ior: f32,
    /// Render both sides of faces (`doubleSided: true` in glTF).
    pub double_sided: bool,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            name: "default".to_owned(),
            base_color: [0.78, 0.80, 0.84, 1.0],
            metallic: 0.1,
            roughness: 0.55,
            emissive: [0.0, 0.0, 0.0],
            emissive_strength: 1.0,
            transmission: 0.0,
            ior: 1.5,
            double_sided: false,
        }
    }
}
