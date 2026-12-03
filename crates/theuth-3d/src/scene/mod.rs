//! Scene interchange (`.scene3d`) and internal 3D model types (contract §2).
//!
//! No `forma-core` or `forma-lang` type appears anywhere in this module.

pub mod camera_math;
pub mod ramps;
pub mod validate;

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use validate::{SpecError, ValidateOpts, validate, validate_for_png, validate_with_opts};

/// Current `.scene3d` schema version.
pub const SCENE_VERSION: u32 = 1;

/// A self-contained 3D data visualization scene (`.scene3d`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Scene3d {
    /// Schema version; must equal [`SCENE_VERSION`].
    pub v: u32,
    /// Optional title (at most 120 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Camera specification shared by the interactive viewer and offscreen renderers.
    pub camera: Camera,
    /// Optional 3-axis coordinate frame and grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub axes: Option<Axes>,
    /// Ordered data layers (`1..=8`).
    pub layers: Vec<Layer>,
    /// Optional legend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legend: Option<Legend>,
    /// Optional caption (at most 400 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

/// Orbit camera shared identically between the Rust and TypeScript renderers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Camera {
    /// Projection mode (`"perspective"` or `"ortho"`).
    pub mode: CameraMode,
    /// World-space orbit target; each coordinate finite with `|x| <= 1e6`.
    pub target: [f64; 3],
    /// Orbit distance from `target` (`0.01..=1e5`).
    pub distance: f64,
    /// Azimuth angle in degrees (`-360..=360`).
    pub yaw: f64,
    /// Elevation angle in degrees (`-89..=89`).
    pub pitch: f64,
    /// Vertical field of view in degrees (`10..=100`); perspective mode only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fov: Option<f64>,
}

/// Camera projection mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CameraMode {
    /// Perspective projection.
    Perspective,
    /// Orthographic projection.
    Ortho,
}

/// Optional 3-axis frame configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Axes {
    /// X-axis label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<AxisLabel>,
    /// Y-axis label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<AxisLabel>,
    /// Z-axis label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<AxisLabel>,
    /// Draw reference grid on the ground plane (default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<bool>,
    /// Approximate tick count per axis (default `5`, max `20`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticks: Option<u32>,
}

/// Axis title (at most 40 characters).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct AxisLabel {
    /// Display text for the axis.
    pub label: String,
}

/// Legend displayed alongside the scene.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Legend {
    /// Legend entries.
    pub items: Vec<LegendItem>,
}

/// One entry in a scene legend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct LegendItem {
    /// Human-readable label.
    pub label: String,
    /// Swatch colour (`#rrggbb`).
    pub color: String,
}

/// One layer in a [`Scene3d`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Layer {
    /// 3D point cloud / scatter plot.
    Points(PointsLayer),
    /// 3D line segments.
    Lines(LinesLayer),
    /// Indexed triangle mesh.
    Mesh(MeshLayer),
    /// Regular heightfield surface.
    Surface(SurfaceLayer),
    /// 3D node-link graph.
    Graph(GraphLayer),
    /// 3D vertical bars on the XZ plane.
    Bars(BarsLayer),
    /// Anchored text labels.
    Labels(LabelsLayer),
}

impl Layer {
    /// Wire kind string for summaries.
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Points(_) => "points",
            Self::Lines(_) => "lines",
            Self::Mesh(_) => "mesh",
            Self::Surface(_) => "surface",
            Self::Graph(_) => "graph",
            Self::Bars(_) => "bars",
            Self::Labels(_) => "labels",
        }
    }

    /// Primary primitive count for summaries.
    pub fn item_count(&self) -> usize {
        match self {
            Self::Points(l) => l.points.len(),
            Self::Lines(l) => l.segments.len(),
            Self::Mesh(l) => l.indices.len() / 3,
            Self::Surface(l) => (l.grid.nx as usize).saturating_mul(l.grid.ny as usize),
            Self::Graph(l) => l.nodes.len(),
            Self::Bars(l) => l.items.len(),
            Self::Labels(l) => l.items.len(),
        }
    }
}

/// 3D point cloud layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct PointsLayer {
    /// 3D coordinates (at most [`crate::limits::MAX_POINTS`]).
    pub points: Vec<[f64; 3]>,
    /// Solid hex colour or ramp mapped by a value field.
    pub color: Color,
    /// Point size in pixels (`1..=24`, default `3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    /// Optional layer label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional opacity (`0.05..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
}

/// 3D line-segments layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct LinesLayer {
    /// Pairs of endpoints `[[x0, y0, z0], [x1, y1, z1]]` (at most [`crate::limits::MAX_SEGMENTS`]).
    pub segments: Vec<[[f64; 3]; 2]>,
    /// Solid hex colour or value-mapped colour.
    pub color: Color,
    /// Line width in pixels (`1..=8`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    /// Optional layer label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional opacity (`0.05..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
}

/// Indexed triangle mesh layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct MeshLayer {
    /// Vertex positions.
    pub vertices: Vec<[f64; 3]>,
    /// Triangle indices (length multiple of 3, at most `MAX_TRIANGLES * 3`).
    pub indices: Vec<u32>,
    /// Surface colour.
    pub color: Color,
    /// Optional opacity (`0.05..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    /// Render as wireframe when `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wireframe: Option<bool>,
}

/// Regular grid dimensions for [`SurfaceLayer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Grid {
    /// Samples along X (`1..=256`).
    pub nx: u32,
    /// Samples along Y (`1..=256`).
    pub ny: u32,
}

/// Heightfield surface layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct SurfaceLayer {
    /// Grid dimensions (`nx` × `ny`).
    pub grid: Grid,
    /// Height matrix (`nx` rows of length `ny`).
    pub heights: Vec<Vec<f64>>,
    /// Base or mapped surface colour.
    pub color: Color,
    /// Optional opacity (`0.05..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    /// Optional height colour ramp override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp: Option<Ramp>,
}

/// 3D node-link graph layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct GraphLayer {
    /// Graph nodes (at most [`crate::limits::MAX_NODES`]).
    pub nodes: Vec<GraphNode>,
    /// Graph edges (at most [`crate::limits::MAX_EDGES`]).
    pub edges: Vec<GraphEdge>,
}

/// One node in a [`GraphLayer`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct GraphNode {
    /// Unique node identifier referenced by edges.
    pub id: String,
    /// Optional display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional explicit 3D position; required for server-side PNG rendering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<[f64; 3]>,
    /// Optional radius/size scalar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    /// Optional hex colour (`#rrggbb`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// One edge in a [`GraphLayer`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct GraphEdge {
    /// Source node id.
    pub from: String,
    /// Target node id.
    pub to: String,
    /// Optional hex colour (`#rrggbb`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Optional edge width in pixels (`1..=8`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    /// Draw a directional arrow towards `to` when `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrow: Option<bool>,
}

/// 3D vertical bar chart layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct BarsLayer {
    /// Bar entries (at most [`crate::limits::MAX_BARS`]).
    pub items: Vec<BarItem>,
}

/// One bar in a [`BarsLayer`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct BarItem {
    /// X coordinate of the bar base.
    pub x: f64,
    /// Z coordinate of the bar base.
    pub z: f64,
    /// Bar height along Y.
    pub height: f64,
    /// Optional hex colour (`#rrggbb`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Optional bar label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Anchored text labels layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct LabelsLayer {
    /// Label items (at most [`crate::limits::MAX_LABELS`]).
    pub items: Vec<LabelItem>,
}

/// One text label anchored at a world-space point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct LabelItem {
    /// Text to render.
    pub text: String,
    /// World-space anchor point.
    pub at: [f64; 3],
}

/// Solid hex colour or a continuous ramp driven by a scalar field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(untagged)]
pub enum Color {
    /// Six-digit sRGB hex string (`#rrggbb`).
    Hex(String),
    /// Colour mapped by a scalar field through a named [`Ramp`].
    ByValue {
        /// Field used to index the ramp.
        by: ValueField,
        /// Named colour ramp.
        ramp: Ramp,
    },
}

/// Scalar field used to colour data points or surfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ValueField {
    /// X coordinate.
    X,
    /// Y coordinate.
    Y,
    /// Z coordinate.
    Z,
    /// Surface or bar height.
    Height,
    /// Residual value.
    Residual,
}

/// Named colour ramp shared identically between Rust and TypeScript.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Ramp {
    /// Perceptually uniform Viridis ramp.
    Viridis,
    /// Perceptually uniform Magma ramp.
    Magma,
    /// Diverging blue-white-red Coolwarm ramp.
    Coolwarm,
    /// Sequential Blues ramp.
    Blues,
    /// Sequential Greys ramp.
    Greys,
}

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

/// One named triangulated part of a [`Model`] (contract §2).
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// Part name.
    pub name: String,
    /// Vertex positions `[x, y, z]`.
    pub verts: Vec<[f32; 3]>,
    /// Triangle indices (`indices.len() % 3 == 0`).
    pub indices: Vec<u32>,
    /// PBR material.
    pub material: Material,
}

/// Metallic-roughness PBR material (contract §2).
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    /// Material name.
    pub name: String,
    /// Linear RGBA base colour.
    pub base_color: [f32; 4],
    /// Metallic factor (`0.0..=1.0`).
    pub metallic: f32,
    /// Roughness factor (`0.0..=1.0`).
    pub roughness: f32,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            name: "default".to_owned(),
            base_color: [0.78, 0.80, 0.84, 1.0],
            metallic: 0.1,
            roughness: 0.55,
        }
    }
}
