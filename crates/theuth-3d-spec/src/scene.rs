//! Scene interchange (`.scene3d`) types (contract §2).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use crate::validate::{
    SpecError, ValidateOpts, validate, validate_for_png, validate_with_opts,
};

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

impl Scene3d {
    /// Total points / primary items across all layers for compact summaries.
    pub fn summary_point_count(&self) -> usize {
        self.layers.iter().map(Layer::item_count).sum()
    }

    /// Compact one-line summary for TUI, Slack, and alt text (contract §7).
    pub fn summary_line(&self) -> String {
        format!(
            "▦ scene · {} layers · {} points",
            self.layers.len(),
            self.summary_point_count()
        )
    }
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
