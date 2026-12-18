//! Structured SVG builder (`svg_build`): builds clean, valid SVGs from a JSON spec using
//! `kurbo` geometry, `linesweeper` boolean operations, `kurbo::stroke` stroke-to-outline,
//! `usvg` text-to-outlines, and `palette` OKLCH colors + WCAG contrast checks.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::{Context as _, anyhow};
use kurbo::{
    Affine, Arc as KurboArc, BezPath, Cap, Circle, Ellipse, Join, PathEl, Point, Rect, RoundedRect,
    Shape, Stroke, StrokeOpts, Vec2,
};
use linesweeper::{BinaryOp, FillRule as LsFillRule};
use resvg::usvg::{self, WriteOptions};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::io::{
    MAX_PREVIEW_EDGE, parse_svg_tree, pick_stem, rasterize_preview_png, session_out_dir,
    unique_stem, write_atomic,
};
use crate::palette_util::{
    ColorSpec, ContrastCheckReport, ContrastCheckSpec, ResolvedPaletteColor,
    evaluate_contrast_checks, resolve_color, resolve_palette,
};

/// Sentinel hex color substituted for `currentColor` during `usvg` round-trip optimization
/// so `currentColor` survives flattening intact.
const CURRENT_COLOR_SENTINEL: &str = "#fe01fd";

/// Arguments for the `svg_build` runtime tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgBuildArgs {
    /// Structured SVG specification.
    pub spec: SvgBuildSpec,
    /// Optional output file stem (sanitized; default short SHA of the SVG).
    #[serde(default)]
    pub name: Option<String>,
    /// Optimize output via a `usvg` round-trip (default `true`). Set `false` to keep exact
    /// high-level element tags (`<rect>`, `<circle>`, `<g>`, etc.) verbatim.
    #[serde(default)]
    pub optimize: Option<bool>,
}

/// Complete structured specification for building an SVG.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgBuildSpec {
    /// ViewBox `[min_x, min_y, width, height]` (default `[0, 0, 24, 24]`).
    #[serde(default = "default_view_box")]
    pub view_box: [f64; 4],
    /// Optional explicit SVG `width` attribute (defaults to `view_box[2]`).
    #[serde(default)]
    pub width: Option<f64>,
    /// Optional explicit SVG `height` attribute (defaults to `view_box[3]`).
    #[serde(default)]
    pub height: Option<f64>,
    /// Optional solid background fill covering the entire `view_box` (hex, CSS, or `$token`).
    #[serde(default)]
    pub background: Option<String>,
    /// Named OKLCH or CSS palette tokens, usable anywhere as `$token`.
    #[serde(default)]
    pub palette: BTreeMap<String, ColorSpec>,
    /// Optional WCAG 2.1 contrast checks evaluated against `palette` and returned in the receipt.
    #[serde(default)]
    pub contrast_checks: Vec<ContrastCheckSpec>,
    /// Gradient definitions placed inside `<defs>` and referenced via `url(#id)`.
    #[serde(default)]
    pub gradients: Vec<GradientSpec>,
    /// Clip path definitions placed inside `<defs>` and referenced via `clip_path: "id"` or `url(#id)`.
    #[serde(default)]
    pub clip_paths: Vec<ClipPathSpec>,
    /// Ordered drawable elements (shapes, booleans, outlined strokes, text, groups).
    #[serde(default, alias = "nodes")]
    pub elements: Vec<NodeSpec>,
}

fn default_view_box() -> [f64; 4] {
    [0.0, 0.0, 24.0, 24.0]
}

/// Gradient stop specification.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct GradientStop {
    /// Offset in `0.0..=1.0` (or percentage string like `"50%"`).
    pub offset: GradientOffset,
    /// Stop color (hex, CSS, `oklch(...)`, or `$palette_key`).
    pub color: String,
    /// Optional stop opacity (`0.0..=1.0`).
    #[serde(default)]
    pub opacity: Option<f64>,
}

/// Offset value for a gradient stop.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GradientOffset {
    /// Numeric fraction `0.0..=1.0`.
    Fraction(f64),
    /// Percentage string like `"50%"`.
    Percent(String),
}

impl GradientOffset {
    fn to_svg_attr(&self) -> String {
        match self {
            Self::Fraction(v) => fmt_num(v.clamp(0.0, 1.0)),
            Self::Percent(s) => s.trim().to_owned(),
        }
    }
}

/// Linear or radial gradient definition.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GradientSpec {
    /// Linear gradient (`<linearGradient>`).
    Linear {
        /// Unique gradient id (referenced as `url(#id)`).
        id: String,
        /// Start X (`0..1` in objectBoundingBox or viewBox coords in userSpaceOnUse).
        #[serde(default)]
        x1: f64,
        /// Start Y.
        #[serde(default)]
        y1: f64,
        /// End X (default `1.0`).
        #[serde(default = "default_one")]
        x2: f64,
        /// End Y.
        #[serde(default)]
        y2: f64,
        /// Coordinate space (`"objectBoundingBox"` default, or `"userSpaceOnUse"`).
        #[serde(default)]
        units: Option<String>,
        /// Color stops.
        stops: Vec<GradientStop>,
    },
    /// Radial gradient (`<radialGradient>`).
    Radial {
        /// Unique gradient id (referenced as `url(#id)`).
        id: String,
        /// Center X (default `0.5`).
        #[serde(default = "default_half")]
        cx: f64,
        /// Center Y (default `0.5`).
        #[serde(default = "default_half")]
        cy: f64,
        /// Radius (default `0.5`).
        #[serde(default = "default_half")]
        r: f64,
        /// Optional focal X.
        #[serde(default)]
        fx: Option<f64>,
        /// Optional focal Y.
        #[serde(default)]
        fy: Option<f64>,
        /// Coordinate space (`"objectBoundingBox"` default, or `"userSpaceOnUse"`).
        #[serde(default)]
        units: Option<String>,
        /// Color stops.
        stops: Vec<GradientStop>,
    },
}

fn default_one() -> f64 {
    1.0
}

fn default_half() -> f64 {
    0.5
}

/// Clip path definition (`<clipPath>`).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ClipPathSpec {
    /// Unique clipPath id.
    pub id: String,
    /// Shapes forming the clip region.
    pub shapes: Vec<NodeSpec>,
}

/// Structured or raw SVG transform.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TransformSpec {
    /// Raw SVG transform string (e.g. `"translate(12 12) rotate(45)"`).
    Raw(String),
    /// Structured transform operations applied in standard order: translate → rotate → scale → skew.
    Structured(StructuredTransform),
}

/// Structured 2D affine transform.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct StructuredTransform {
    /// Translation `[tx, ty]`.
    #[serde(default)]
    pub translate: Option<[f64; 2]>,
    /// Rotation angle in degrees.
    #[serde(default)]
    pub rotate: Option<f64>,
    /// Optional pivot `[cx, cy]` for `rotate`.
    #[serde(default)]
    pub rotate_origin: Option<[f64; 2]>,
    /// Scale `[sx, sy]` (or pass equal values for uniform scale).
    #[serde(default)]
    pub scale: Option<[f64; 2]>,
    /// Skew X in degrees.
    #[serde(default)]
    pub skew_x: Option<f64>,
    /// Skew Y in degrees.
    #[serde(default)]
    pub skew_y: Option<f64>,
    /// Explicit 6-element SVG matrix `[a, b, c, d, e, f]`.
    #[serde(default)]
    pub matrix: Option<[f64; 6]>,
}

impl TransformSpec {
    /// Convert to a `kurbo::Affine` matrix.
    pub fn to_affine(&self) -> Result<Affine, String> {
        match self {
            Self::Raw(s) => parse_svg_transform_to_affine(s),
            Self::Structured(st) => {
                let mut aff = Affine::IDENTITY;
                if let Some(m) = st.matrix {
                    aff *= Affine::new(m);
                }
                if let Some([tx, ty]) = st.translate {
                    aff *= Affine::translate(Vec2::new(tx, ty));
                }
                if let Some(deg) = st.rotate {
                    let rad = deg.to_radians();
                    if let Some([cx, cy]) = st.rotate_origin {
                        aff *= Affine::rotate_about(rad, Point::new(cx, cy));
                    } else {
                        aff *= Affine::rotate(rad);
                    }
                }
                if let Some([sx, sy]) = st.scale {
                    aff *= Affine::scale_non_uniform(sx, sy);
                }
                if let Some(ax) = st.skew_x {
                    aff *= Affine::skew(ax.to_radians().tan(), 0.0);
                }
                if let Some(ay) = st.skew_y {
                    aff *= Affine::skew(0.0, ay.to_radians().tan());
                }
                Ok(aff)
            }
        }
    }

    /// Format as an SVG `transform="..."` attribute string.
    pub fn to_svg_attr(&self) -> String {
        match self {
            Self::Raw(s) => s.trim().to_owned(),
            Self::Structured(st) => {
                let mut parts = Vec::new();
                if let Some([a, b, c, d, e, f]) = st.matrix {
                    parts.push(format!(
                        "matrix({} {} {} {} {} {})",
                        fmt_num(a),
                        fmt_num(b),
                        fmt_num(c),
                        fmt_num(d),
                        fmt_num(e),
                        fmt_num(f)
                    ));
                }
                if let Some([tx, ty]) = st.translate {
                    parts.push(format!("translate({} {})", fmt_num(tx), fmt_num(ty)));
                }
                if let Some(deg) = st.rotate {
                    if let Some([cx, cy]) = st.rotate_origin {
                        parts.push(format!(
                            "rotate({} {} {})",
                            fmt_num(deg),
                            fmt_num(cx),
                            fmt_num(cy)
                        ));
                    } else {
                        parts.push(format!("rotate({})", fmt_num(deg)));
                    }
                }
                if let Some([sx, sy]) = st.scale {
                    if (sx - sy).abs() < 1e-9 {
                        parts.push(format!("scale({})", fmt_num(sx)));
                    } else {
                        parts.push(format!("scale({} {})", fmt_num(sx), fmt_num(sy)));
                    }
                }
                if let Some(ax) = st.skew_x {
                    parts.push(format!("skewX({})", fmt_num(ax)));
                }
                if let Some(ay) = st.skew_y {
                    parts.push(format!("skewY({})", fmt_num(ay)));
                }
                parts.join(" ")
            }
        }
    }
}

/// Stroke line cap style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LineCap {
    /// Flat butt cap.
    Butt,
    /// Semicircular round cap.
    Round,
    /// Projecting square cap.
    Square,
}

impl LineCap {
    fn as_svg(self) -> &'static str {
        match self {
            Self::Butt => "butt",
            Self::Round => "round",
            Self::Square => "square",
        }
    }

    fn to_kurbo(self) -> Cap {
        match self {
            Self::Butt => Cap::Butt,
            Self::Round => Cap::Round,
            Self::Square => Cap::Square,
        }
    }
}

/// Stroke line join style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LineJoin {
    /// Sharp miter join.
    Miter,
    /// Rounded join.
    Round,
    /// Beveled join.
    Bevel,
}

impl LineJoin {
    fn as_svg(self) -> &'static str {
        match self {
            Self::Miter => "miter",
            Self::Round => "round",
            Self::Bevel => "bevel",
        }
    }

    fn to_kurbo(self) -> Join {
        match self {
            Self::Miter => Join::Miter,
            Self::Round => Join::Round,
            Self::Bevel => Join::Bevel,
        }
    }
}

/// Fill rule for paths and boolean ops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FillRuleSpec {
    /// Non-zero winding rule.
    #[default]
    Nonzero,
    /// Even-odd rule.
    Evenodd,
}

impl FillRuleSpec {
    fn as_svg(self) -> &'static str {
        match self {
            Self::Nonzero => "nonzero",
            Self::Evenodd => "evenodd",
        }
    }

    fn to_linesweeper(self) -> LsFillRule {
        match self {
            Self::Nonzero => LsFillRule::NonZero,
            Self::Evenodd => LsFillRule::EvenOdd,
        }
    }
}

/// Boolean operation kind between two or more closed shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum BoolOpKind {
    /// Union of all operand shapes.
    Union,
    /// Subtract subsequent shapes from the first shape.
    Difference,
    /// Intersection of all operand shapes.
    Intersection,
    /// Symmetric difference (XOR).
    Xor,
}

impl BoolOpKind {
    fn to_linesweeper(self) -> BinaryOp {
        match self {
            Self::Union => BinaryOp::Union,
            Self::Difference => BinaryOp::Difference,
            Self::Intersection => BinaryOp::Intersection,
            Self::Xor => BinaryOp::Xor,
        }
    }
}

/// Shared styling and presentation attributes for any SVG element.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct StyleSpec {
    /// Optional element `id`.
    #[serde(default)]
    pub id: Option<String>,
    /// Fill paint (`"none"`, `"currentColor"`, hex, `oklch(...)`, `"$token"`, `"url(#grad)"`).
    #[serde(default)]
    pub fill: Option<String>,
    /// Fill opacity (`0.0..=1.0`).
    #[serde(default)]
    pub fill_opacity: Option<f64>,
    /// Fill rule (`"nonzero"` or `"evenodd"`).
    #[serde(default)]
    pub fill_rule: Option<FillRuleSpec>,
    /// Stroke paint.
    #[serde(default)]
    pub stroke: Option<String>,
    /// Stroke width in user units.
    #[serde(default)]
    pub stroke_width: Option<f64>,
    /// Stroke opacity (`0.0..=1.0`).
    #[serde(default)]
    pub stroke_opacity: Option<f64>,
    /// Stroke line cap (`"butt"`, `"round"`, `"square"`).
    #[serde(default)]
    pub stroke_linecap: Option<LineCap>,
    /// Stroke line join (`"miter"`, `"round"`, `"bevel"`).
    #[serde(default)]
    pub stroke_linejoin: Option<LineJoin>,
    /// Stroke miter limit (default `4.0`).
    #[serde(default)]
    pub stroke_miterlimit: Option<f64>,
    /// Stroke dash pattern (e.g. `[4.0, 2.0]`).
    #[serde(default)]
    pub stroke_dasharray: Option<Vec<f64>>,
    /// Stroke dash offset.
    #[serde(default)]
    pub stroke_dashoffset: Option<f64>,
    /// Overall element opacity (`0.0..=1.0`).
    #[serde(default)]
    pub opacity: Option<f64>,
    /// Optional `clip-path` id (either `"clip1"` or `"url(#clip1)"`).
    #[serde(default)]
    pub clip_path: Option<String>,
    /// Optional 2D affine transform.
    #[serde(default)]
    pub transform: Option<TransformSpec>,
    /// When `true`, expand the element's stroke into a filled vector outline using `kurbo::stroke`.
    #[serde(default)]
    pub stroke_to_outline: bool,
}

/// A single drawable element in an [`SvgBuildSpec`].
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeSpec {
    /// Axis-aligned rectangle with optional rounded corners (`rx`, `ry`).
    Rect {
        /// Left X.
        x: f64,
        /// Top Y.
        y: f64,
        /// Width.
        width: f64,
        /// Height.
        height: f64,
        /// Optional horizontal corner radius.
        #[serde(default)]
        rx: Option<f64>,
        /// Optional vertical corner radius.
        #[serde(default)]
        ry: Option<f64>,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Circle.
    Circle {
        /// Center X.
        cx: f64,
        /// Center Y.
        cy: f64,
        /// Radius.
        r: f64,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Ellipse.
    Ellipse {
        /// Center X.
        cx: f64,
        /// Center Y.
        cy: f64,
        /// Horizontal radius.
        rx: f64,
        /// Vertical radius.
        ry: f64,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Straight line segment.
    Line {
        /// Start X.
        x1: f64,
        /// Start Y.
        y1: f64,
        /// End X.
        x2: f64,
        /// End Y.
        y2: f64,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Open polyline through ordered `[x, y]` vertices.
    Polyline {
        /// Ordered `[x, y]` vertices.
        points: Vec<[f64; 2]>,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Closed polygon through ordered `[x, y]` vertices.
    Polygon {
        /// Ordered `[x, y]` vertices.
        points: Vec<[f64; 2]>,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Raw SVG path data (`d`).
    Path {
        /// SVG path `d` string.
        d: String,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Elliptical or circular arc (optionally closed as a pie wedge).
    Arc {
        /// Center X.
        cx: f64,
        /// Center Y.
        cy: f64,
        /// Horizontal radius (and vertical radius when `ry` is omitted).
        rx: f64,
        /// Optional vertical radius (defaults to `rx`).
        #[serde(default)]
        ry: Option<f64>,
        /// Start angle in degrees (0 = +X right, 90 = +Y down in SVG coords).
        start_angle_deg: f64,
        /// Sweep angle in degrees (positive = clockwise in SVG coords).
        sweep_angle_deg: f64,
        /// Close the arc back to `(cx, cy)` as a filled pie sector (default `false`).
        #[serde(default)]
        close_pie: bool,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Regular N-pointed star.
    Star {
        /// Center X.
        cx: f64,
        /// Center Y.
        cy: f64,
        /// Outer tip radius.
        outer_r: f64,
        /// Inner valley radius.
        inner_r: f64,
        /// Number of points (≥ 3).
        points: u32,
        /// Rotation offset in degrees (default `-90`, pointing straight up).
        #[serde(default = "default_up_angle")]
        rotation_deg: f64,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Regular N-sided polygon.
    RegularPolygon {
        /// Center X.
        cx: f64,
        /// Center Y.
        cy: f64,
        /// Circumradius.
        r: f64,
        /// Number of sides (≥ 3).
        sides: u32,
        /// Rotation offset in degrees (default `-90`, flat bottom / point up).
        #[serde(default = "default_up_angle")]
        rotation_deg: f64,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Boolean operation (`union`, `difference`, `intersection`, `xor`) over 2+ closed shapes
    /// computed accurately on Bézier paths via `linesweeper`.
    Boolean {
        /// Boolean operator.
        op: BoolOpKind,
        /// Winding fill rule for operands (default `"nonzero"`).
        #[serde(default)]
        fill_rule: FillRuleSpec,
        /// Two or more closed shapes to combine left-to-right.
        shapes: Vec<NodeSpec>,
        /// Style applied to the resulting compound `<path>`.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Explicit stroke-to-outline expansion of a child shape via `kurbo::stroke`.
    StrokeOutline {
        /// Inner shape whose stroke is converted to a filled vector outline.
        shape: Box<NodeSpec>,
        /// Style applied to the stroke expansion (uses `stroke_width`, caps, joins, dashes;
        /// final fill uses `fill`, falling back to `stroke` or `"currentColor"`).
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Text element, converted to vector `<path>` outlines via `usvg` + system fonts by default.
    Text {
        /// Text string.
        content: String,
        /// Baseline X coordinate.
        x: f64,
        /// Baseline Y coordinate.
        y: f64,
        /// Font size in user units.
        font_size: f64,
        /// Font family name (e.g. `"Helvetica"`, `"Inter"`, `"sans-serif"`, `"monospace"`).
        #[serde(default)]
        font_family: Option<String>,
        /// Font weight (e.g. `"400"`, `"600"`, `"700"`, `"bold"`).
        #[serde(default)]
        font_weight: Option<String>,
        /// Font style (`"normal"`, `"italic"`).
        #[serde(default)]
        font_style: Option<String>,
        /// Horizontal alignment (`"start"`, `"middle"`, `"end"`).
        #[serde(default)]
        text_anchor: Option<String>,
        /// Optional letter spacing in user units.
        #[serde(default)]
        letter_spacing: Option<f64>,
        /// Convert text glyphs to vector `<path>` outlines using `usvg` (default `true`).
        #[serde(default = "default_true")]
        to_outlines: bool,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
    /// Group (`<g>`) of child elements sharing transform, opacity, clip-path, or inherited styles.
    Group {
        /// Child elements.
        children: Vec<NodeSpec>,
        /// Presentation style.
        #[serde(flatten)]
        style: StyleSpec,
    },
}

fn default_up_angle() -> f64 {
    -90.0
}

fn default_true() -> bool {
    true
}

/// Output of [`build_svg`].
#[derive(Clone, Debug)]
pub struct BuiltSvg {
    /// Final clean SVG markup.
    pub svg: String,
    /// Resolved palette tokens.
    pub palette: BTreeMap<String, ResolvedPaletteColor>,
    /// WCAG contrast check results (if requested).
    pub contrast_checks: Vec<ContrastCheckReport>,
    /// Notes/warnings emitted during construction.
    pub notes: Vec<String>,
}

/// Build clean SVG markup from a structured [`SvgBuildSpec`].
pub fn build_svg(spec: &SvgBuildSpec, optimize: bool) -> anyhow::Result<BuiltSvg> {
    let [vx, vy, vw, vh] = spec.view_box;
    if vw <= 0.0 || vh <= 0.0 || !vw.is_finite() || !vh.is_finite() {
        return Err(anyhow!(
            "view_box width and height must be positive finite numbers (got [{vx}, {vy}, {vw}, {vh}])"
        ));
    }

    let palette = resolve_palette(&spec.palette);
    let contrast_checks =
        evaluate_contrast_checks(&spec.contrast_checks, &palette).map_err(|e| anyhow!(e))?;
    let mut notes = Vec::new();

    let width = spec.width.unwrap_or(vw);
    let height = spec.height.unwrap_or(vh);

    let mut out = String::with_capacity(2048);
    writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{} {} {} {}" width="{}" height="{}">"#,
        fmt_num(vx),
        fmt_num(vy),
        fmt_num(vw),
        fmt_num(vh),
        fmt_num(width),
        fmt_num(height)
    )?;

    if !spec.gradients.is_empty() || !spec.clip_paths.is_empty() {
        writeln!(out, "  <defs>")?;
        for grad in &spec.gradients {
            emit_gradient(&mut out, grad, &palette)?;
        }
        for cp in &spec.clip_paths {
            writeln!(out, r#"    <clipPath id="{}">"#, escape_xml(&cp.id))?;
            for shape in &cp.shapes {
                emit_node(&mut out, shape, &palette, spec.view_box, 3, &mut notes)?;
            }
            writeln!(out, "    </clipPath>")?;
        }
        writeln!(out, "  </defs>")?;
    }

    if let Some(bg) = &spec.background {
        let color = resolve_color(bg, &palette);
        writeln!(
            out,
            r#"  <rect x="{}" y="{}" width="{}" height="{}" fill="{}"/>"#,
            fmt_num(vx),
            fmt_num(vy),
            fmt_num(vw),
            fmt_num(vh),
            escape_xml(&color)
        )?;
    }

    for node in &spec.elements {
        emit_node(&mut out, node, &palette, spec.view_box, 1, &mut notes)?;
    }

    writeln!(out, "</svg>")?;

    let final_svg = if optimize {
        optimize_via_usvg(&out, &mut notes)
    } else {
        out
    };

    Ok(BuiltSvg {
        svg: final_svg,
        palette,
        contrast_checks,
        notes,
    })
}

/// Optimize SVG through a `usvg` round-trip while preserving `currentColor` tokens via a sentinel.
fn optimize_via_usvg(raw_svg: &str, notes: &mut Vec<String>) -> String {
    let has_current = raw_svg.contains("currentColor");
    let prepared = if has_current {
        raw_svg.replace("currentColor", CURRENT_COLOR_SENTINEL)
    } else {
        raw_svg.to_owned()
    };
    match parse_svg_tree(prepared.as_bytes()) {
        Ok(tree) => {
            let opt = WriteOptions {
                indent: usvg::Indent::Spaces(2),
                attributes_indent: usvg::Indent::None,
                coordinates_precision: 3,
                transforms_precision: 4,
                ..WriteOptions::default()
            };
            let mut written = tree.to_string(&opt);
            if has_current {
                written = written
                    .replace(CURRENT_COLOR_SENTINEL, "currentColor")
                    .replace(&CURRENT_COLOR_SENTINEL.to_uppercase(), "currentColor")
                    .replace("rgb(254,1,253)", "currentColor")
                    .replace("rgb(254, 1, 253)", "currentColor");
            }
            written
        }
        Err(e) => {
            notes.push(format!("usvg optimization skipped: {e}"));
            raw_svg.to_owned()
        }
    }
}

fn emit_gradient(
    out: &mut String,
    grad: &GradientSpec,
    palette: &BTreeMap<String, ResolvedPaletteColor>,
) -> anyhow::Result<()> {
    match grad {
        GradientSpec::Linear {
            id,
            x1,
            y1,
            x2,
            y2,
            units,
            stops,
        } => {
            write!(
                out,
                r#"    <linearGradient id="{}" x1="{}" y1="{}" x2="{}" y2="{}""#,
                escape_xml(id),
                fmt_num(*x1),
                fmt_num(*y1),
                fmt_num(*x2),
                fmt_num(*y2)
            )?;
            if let Some(u) = units {
                write!(out, r#" gradientUnits="{}""#, escape_xml(u))?;
            }
            writeln!(out, ">")?;
            emit_stops(out, stops, palette)?;
            writeln!(out, "    </linearGradient>")?;
        }
        GradientSpec::Radial {
            id,
            cx,
            cy,
            r,
            fx,
            fy,
            units,
            stops,
        } => {
            write!(
                out,
                r#"    <radialGradient id="{}" cx="{}" cy="{}" r="{}""#,
                escape_xml(id),
                fmt_num(*cx),
                fmt_num(*cy),
                fmt_num(*r)
            )?;
            if let Some(fx) = fx {
                write!(out, r#" fx="{}""#, fmt_num(*fx))?;
            }
            if let Some(fy) = fy {
                write!(out, r#" fy="{}""#, fmt_num(*fy))?;
            }
            if let Some(u) = units {
                write!(out, r#" gradientUnits="{}""#, escape_xml(u))?;
            }
            writeln!(out, ">")?;
            emit_stops(out, stops, palette)?;
            writeln!(out, "    </radialGradient>")?;
        }
    }
    Ok(())
}

fn emit_stops(
    out: &mut String,
    stops: &[GradientStop],
    palette: &BTreeMap<String, ResolvedPaletteColor>,
) -> anyhow::Result<()> {
    for s in stops {
        let color = resolve_color(&s.color, palette);
        write!(
            out,
            r#"      <stop offset="{}" stop-color="{}""#,
            escape_xml(&s.offset.to_svg_attr()),
            escape_xml(&color)
        )?;
        if let Some(op) = s.opacity {
            write!(out, r#" stop-opacity="{}""#, fmt_num(op.clamp(0.0, 1.0)))?;
        }
        writeln!(out, "/>")?;
    }
    Ok(())
}

fn emit_node(
    out: &mut String,
    node: &NodeSpec,
    palette: &BTreeMap<String, ResolvedPaletteColor>,
    view_box: [f64; 4],
    indent: usize,
    notes: &mut Vec<String>,
) -> anyhow::Result<()> {
    let pad = "  ".repeat(indent);

    // Handle `stroke_to_outline: true` shortcut on any geometric node.
    if node_style(node).stroke_to_outline
        && !matches!(
            node,
            NodeSpec::Group { .. } | NodeSpec::StrokeOutline { .. }
        )
    {
        let mut inner = node.clone();
        node_style_mut(&mut inner).stroke_to_outline = false;
        let style = node_style(node).clone();
        let outlined = expand_node_stroke(&inner, &style)?;
        let mut fill_style = style.clone();
        fill_style.stroke_to_outline = false;
        fill_style.fill = style
            .stroke
            .clone()
            .or_else(|| style.fill.clone())
            .or_else(|| Some("currentColor".to_owned()));
        fill_style.stroke = None;
        fill_style.stroke_width = None;
        fill_style.stroke_dasharray = None;
        fill_style.stroke_dashoffset = None;
        fill_style.transform = None; // already baked into path
        write!(out, r#"{pad}<path d="{}""#, escape_xml(&outlined.to_svg()))?;
        write_style_attrs(out, &fill_style, palette)?;
        writeln!(out, "/>")?;
        return Ok(());
    }

    match node {
        NodeSpec::Rect {
            x,
            y,
            width,
            height,
            rx,
            ry,
            style,
        } => {
            write!(
                out,
                r#"{pad}<rect x="{}" y="{}" width="{}" height="{}""#,
                fmt_num(*x),
                fmt_num(*y),
                fmt_num(*width),
                fmt_num(*height)
            )?;
            if let Some(rx) = rx {
                write!(out, r#" rx="{}""#, fmt_num(*rx))?;
            }
            if let Some(ry) = ry {
                write!(out, r#" ry="{}""#, fmt_num(*ry))?;
            }
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Circle { cx, cy, r, style } => {
            write!(
                out,
                r#"{pad}<circle cx="{}" cy="{}" r="{}""#,
                fmt_num(*cx),
                fmt_num(*cy),
                fmt_num(*r)
            )?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Ellipse {
            cx,
            cy,
            rx,
            ry,
            style,
        } => {
            write!(
                out,
                r#"{pad}<ellipse cx="{}" cy="{}" rx="{}" ry="{}""#,
                fmt_num(*cx),
                fmt_num(*cy),
                fmt_num(*rx),
                fmt_num(*ry)
            )?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Line {
            x1,
            y1,
            x2,
            y2,
            style,
        } => {
            write!(
                out,
                r#"{pad}<line x1="{}" y1="{}" x2="{}" y2="{}""#,
                fmt_num(*x1),
                fmt_num(*y1),
                fmt_num(*x2),
                fmt_num(*y2)
            )?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Polyline { points, style } => {
            write!(out, r#"{pad}<polyline points="{}""#, fmt_points(points))?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Polygon { points, style } => {
            write!(out, r#"{pad}<polygon points="{}""#, fmt_points(points))?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Path { d, style } => {
            write!(out, r#"{pad}<path d="{}""#, escape_xml(d))?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Arc {
            cx,
            cy,
            rx,
            ry,
            start_angle_deg,
            sweep_angle_deg,
            close_pie,
            style,
        } => {
            let bp = arc_to_bezpath(
                *cx,
                *cy,
                *rx,
                ry.unwrap_or(*rx),
                *start_angle_deg,
                *sweep_angle_deg,
                *close_pie,
            );
            write!(out, r#"{pad}<path d="{}""#, escape_xml(&bp.to_svg()))?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Star {
            cx,
            cy,
            outer_r,
            inner_r,
            points,
            rotation_deg,
            style,
        } => {
            let pts = star_points(
                *cx,
                *cy,
                *outer_r,
                *inner_r,
                (*points).max(3),
                *rotation_deg,
            );
            write!(out, r#"{pad}<polygon points="{}""#, fmt_points(&pts))?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::RegularPolygon {
            cx,
            cy,
            r,
            sides,
            rotation_deg,
            style,
        } => {
            let pts = regular_polygon_points(*cx, *cy, *r, (*sides).max(3), *rotation_deg);
            write!(out, r#"{pad}<polygon points="{}""#, fmt_points(&pts))?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Boolean {
            op,
            fill_rule,
            shapes,
            style,
        } => {
            let combined = evaluate_boolean(*op, *fill_rule, shapes)?;
            write!(out, r#"{pad}<path d="{}""#, escape_xml(&combined.to_svg()))?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::StrokeOutline { shape, style } => {
            let expanded = expand_node_stroke(shape, style)?;
            let mut fill_style = style.clone();
            fill_style.fill = style
                .fill
                .clone()
                .or_else(|| style.stroke.clone())
                .or_else(|| Some("currentColor".to_owned()));
            fill_style.stroke = None;
            fill_style.stroke_width = None;
            fill_style.stroke_dasharray = None;
            fill_style.stroke_dashoffset = None;
            fill_style.transform = None;
            write!(out, r#"{pad}<path d="{}""#, escape_xml(&expanded.to_svg()))?;
            write_style_attrs(out, &fill_style, palette)?;
            writeln!(out, "/>")?;
        }
        NodeSpec::Text {
            content,
            x,
            y,
            font_size,
            font_family,
            font_weight,
            font_style,
            text_anchor,
            letter_spacing,
            to_outlines,
            style,
        } => {
            if *to_outlines {
                match flatten_text_to_paths(
                    content,
                    *x,
                    *y,
                    *font_size,
                    font_family.as_deref(),
                    font_weight.as_deref(),
                    font_style.as_deref(),
                    text_anchor.as_deref(),
                    *letter_spacing,
                    style,
                    palette,
                    view_box,
                ) {
                    Ok(paths_markup) if !paths_markup.trim().is_empty() => {
                        writeln!(out, "{pad}{paths_markup}")?;
                    }
                    Ok(_) => {
                        notes.push(format!(
                            "text '{content}' produced empty outline (font may be missing); emitted raw <text>"
                        ));
                        emit_raw_text(
                            out,
                            &pad,
                            content,
                            *x,
                            *y,
                            *font_size,
                            font_family.as_deref(),
                            font_weight.as_deref(),
                            font_style.as_deref(),
                            text_anchor.as_deref(),
                            *letter_spacing,
                            style,
                            palette,
                        )?;
                    }
                    Err(e) => {
                        notes.push(format!("text outlining failed ({e}); emitted raw <text>"));
                        emit_raw_text(
                            out,
                            &pad,
                            content,
                            *x,
                            *y,
                            *font_size,
                            font_family.as_deref(),
                            font_weight.as_deref(),
                            font_style.as_deref(),
                            text_anchor.as_deref(),
                            *letter_spacing,
                            style,
                            palette,
                        )?;
                    }
                }
            } else {
                emit_raw_text(
                    out,
                    &pad,
                    content,
                    *x,
                    *y,
                    *font_size,
                    font_family.as_deref(),
                    font_weight.as_deref(),
                    font_style.as_deref(),
                    text_anchor.as_deref(),
                    *letter_spacing,
                    style,
                    palette,
                )?;
            }
        }
        NodeSpec::Group { children, style } => {
            write!(out, "{pad}<g")?;
            write_style_attrs(out, style, palette)?;
            writeln!(out, ">")?;
            for child in children {
                emit_node(out, child, palette, view_box, indent + 1, notes)?;
            }
            writeln!(out, "{pad}</g>")?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_raw_text(
    out: &mut String,
    pad: &str,
    content: &str,
    x: f64,
    y: f64,
    font_size: f64,
    font_family: Option<&str>,
    font_weight: Option<&str>,
    font_style: Option<&str>,
    text_anchor: Option<&str>,
    letter_spacing: Option<f64>,
    style: &StyleSpec,
    palette: &BTreeMap<String, ResolvedPaletteColor>,
) -> anyhow::Result<()> {
    write!(
        out,
        r#"{pad}<text x="{}" y="{}" font-size="{}""#,
        fmt_num(x),
        fmt_num(y),
        fmt_num(font_size)
    )?;
    if let Some(ff) = font_family {
        write!(out, r#" font-family="{}""#, escape_xml(ff))?;
    }
    if let Some(fw) = font_weight {
        write!(out, r#" font-weight="{}""#, escape_xml(fw))?;
    }
    if let Some(fs) = font_style {
        write!(out, r#" font-style="{}""#, escape_xml(fs))?;
    }
    if let Some(ta) = text_anchor {
        write!(out, r#" text-anchor="{}""#, escape_xml(ta))?;
    }
    if let Some(ls) = letter_spacing {
        write!(out, r#" letter-spacing="{}""#, fmt_num(ls))?;
    }
    write_style_attrs(out, style, palette)?;
    writeln!(out, ">{}</text>", escape_xml(content))?;
    Ok(())
}

/// Convert a `<text>` element into flattened `<path>` elements via `usvg` + system `FONTS`.
#[allow(clippy::too_many_arguments)]
fn flatten_text_to_paths(
    content: &str,
    x: f64,
    y: f64,
    font_size: f64,
    font_family: Option<&str>,
    font_weight: Option<&str>,
    font_style: Option<&str>,
    text_anchor: Option<&str>,
    letter_spacing: Option<f64>,
    style: &StyleSpec,
    palette: &BTreeMap<String, ResolvedPaletteColor>,
    view_box: [f64; 4],
) -> anyhow::Result<String> {
    let [vx, vy, vw, vh] = view_box;
    let mut temp = String::new();
    writeln!(
        temp,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{} {} {} {}" width="{}" height="{}">"#,
        fmt_num(vx),
        fmt_num(vy),
        fmt_num(vw),
        fmt_num(vh),
        fmt_num(vw),
        fmt_num(vh)
    )?;
    let mut resolved_style = style.clone();
    let uses_current_fill = resolved_style
        .fill
        .as_deref()
        .map(|s| resolve_color(s, palette) == "currentColor")
        .unwrap_or(false);
    let uses_current_stroke = resolved_style
        .stroke
        .as_deref()
        .map(|s| resolve_color(s, palette) == "currentColor")
        .unwrap_or(false);
    if uses_current_fill {
        resolved_style.fill = Some(CURRENT_COLOR_SENTINEL.to_owned());
    }
    if uses_current_stroke {
        resolved_style.stroke = Some(CURRENT_COLOR_SENTINEL.to_owned());
    }
    emit_raw_text(
        &mut temp,
        "  ",
        content,
        x,
        y,
        font_size,
        font_family.or(Some("sans-serif")),
        font_weight,
        font_style,
        text_anchor,
        letter_spacing,
        &resolved_style,
        palette,
    )?;
    writeln!(temp, "</svg>")?;

    let tree = parse_svg_tree(temp.as_bytes())?;
    let serialized = tree.to_string(&WriteOptions {
        indent: usvg::Indent::None,
        attributes_indent: usvg::Indent::None,
        coordinates_precision: 3,
        transforms_precision: 4,
        ..WriteOptions::default()
    });

    // Extract inner elements between `<svg ...>` and `</svg>`.
    let start = serialized
        .find('>')
        .ok_or_else(|| anyhow!("unexpected usvg output"))?
        + 1;
    let end = serialized
        .rfind("</svg>")
        .ok_or_else(|| anyhow!("missing </svg> in usvg output"))?;
    let mut inner = serialized[start..end].trim().to_owned();
    if uses_current_fill || uses_current_stroke {
        inner = inner
            .replace(CURRENT_COLOR_SENTINEL, "currentColor")
            .replace(&CURRENT_COLOR_SENTINEL.to_uppercase(), "currentColor")
            .replace("rgb(254,1,253)", "currentColor")
            .replace("rgb(254, 1, 253)", "currentColor");
    }
    if let Some(id) = &style.id
        && !inner.is_empty()
    {
        return Ok(format!(r#"<g id="{}">{inner}</g>"#, escape_xml(id)));
    }
    Ok(inner)
}

/// Convert a [`NodeSpec`] into a `kurbo::BezPath` (with its transform applied) for boolean ops
/// or stroke expansion.
pub fn node_to_bezpath(node: &NodeSpec) -> anyhow::Result<BezPath> {
    let mut path = match node {
        NodeSpec::Rect {
            x,
            y,
            width,
            height,
            rx,
            ry,
            ..
        } => {
            let rx_v = rx.or(*ry).unwrap_or(0.0).max(0.0).min(width * 0.5);
            let ry_v = ry.or(*rx).unwrap_or(0.0).max(0.0).min(height * 0.5);
            if rx_v > 1e-6 || ry_v > 1e-6 {
                if (rx_v - ry_v).abs() < 1e-6 {
                    RoundedRect::new(*x, *y, *x + *width, *y + *height, rx_v).to_path(0.05)
                } else {
                    rounded_rect_xy(*x, *y, *width, *height, rx_v, ry_v)
                }
            } else {
                Rect::new(*x, *y, *x + *width, *y + *height).to_path(0.05)
            }
        }
        NodeSpec::Circle { cx, cy, r, .. } => Circle::new((*cx, *cy), *r).to_path(0.05),
        NodeSpec::Ellipse { cx, cy, rx, ry, .. } => {
            Ellipse::new((*cx, *cy), (*rx, *ry), 0.0).to_path(0.05)
        }
        NodeSpec::Line { x1, y1, x2, y2, .. } => {
            let mut p = BezPath::new();
            p.move_to((*x1, *y1));
            p.line_to((*x2, *y2));
            p
        }
        NodeSpec::Polyline { points, .. } => points_to_bezpath(points, false),
        NodeSpec::Polygon { points, .. } => points_to_bezpath(points, true),
        NodeSpec::Path { d, .. } => {
            BezPath::from_svg(d).map_err(|e| anyhow!("invalid SVG path `{d}`: {e}"))?
        }
        NodeSpec::Arc {
            cx,
            cy,
            rx,
            ry,
            start_angle_deg,
            sweep_angle_deg,
            close_pie,
            ..
        } => arc_to_bezpath(
            *cx,
            *cy,
            *rx,
            ry.unwrap_or(*rx),
            *start_angle_deg,
            *sweep_angle_deg,
            *close_pie,
        ),
        NodeSpec::Star {
            cx,
            cy,
            outer_r,
            inner_r,
            points,
            rotation_deg,
            ..
        } => {
            let pts = star_points(
                *cx,
                *cy,
                *outer_r,
                *inner_r,
                (*points).max(3),
                *rotation_deg,
            );
            points_to_bezpath(&pts, true)
        }
        NodeSpec::RegularPolygon {
            cx,
            cy,
            r,
            sides,
            rotation_deg,
            ..
        } => {
            let pts = regular_polygon_points(*cx, *cy, *r, (*sides).max(3), *rotation_deg);
            points_to_bezpath(&pts, true)
        }
        NodeSpec::Boolean {
            op,
            fill_rule,
            shapes,
            ..
        } => evaluate_boolean(*op, *fill_rule, shapes)?,
        NodeSpec::StrokeOutline { shape, style } => expand_node_stroke(shape, style)?,
        NodeSpec::Group { children, .. } => {
            let mut combined = BezPath::new();
            for child in children {
                let cp = node_to_bezpath(child)?;
                for el in cp.elements() {
                    combined.push(*el);
                }
            }
            combined
        }
        NodeSpec::Text { .. } => {
            return Err(anyhow!(
                "text cannot be directly converted to a kurbo BezPath operand; use geometric shapes or raw paths"
            ));
        }
    };

    if let Some(tf) = &node_style(node).transform {
        let aff = tf.to_affine().map_err(|e| anyhow!(e))?;
        path.apply_affine(aff);
    }
    Ok(path)
}

/// Ensure every subpath in a `BezPath` is explicitly closed (required by `linesweeper`).
fn ensure_closed(path: &BezPath) -> BezPath {
    let mut out = BezPath::new();
    let mut subpath_open = false;
    for el in path.elements() {
        match el {
            PathEl::MoveTo(_) => {
                if subpath_open {
                    out.close_path();
                }
                out.push(*el);
                subpath_open = true;
            }
            PathEl::ClosePath => {
                out.push(*el);
                subpath_open = false;
            }
            _ => {
                out.push(*el);
            }
        }
    }
    if subpath_open {
        out.close_path();
    }
    out
}

/// Evaluate a boolean operation across 2+ operand shapes using `linesweeper::binary_op`.
fn evaluate_boolean(
    op: BoolOpKind,
    fill_rule: FillRuleSpec,
    shapes: &[NodeSpec],
) -> anyhow::Result<BezPath> {
    if shapes.len() < 2 {
        return Err(anyhow!(
            "boolean op requires at least 2 shapes (got {})",
            shapes.len()
        ));
    }
    let mut acc = ensure_closed(&node_to_bezpath(&shapes[0])?);
    let ls_rule = fill_rule.to_linesweeper();
    let ls_op = op.to_linesweeper();
    for shape in &shapes[1..] {
        let rhs = ensure_closed(&node_to_bezpath(shape)?);
        let contours = linesweeper::binary_op(&acc, &rhs, ls_rule, ls_op)
            .map_err(|e| anyhow!("linesweeper boolean op failed: {e}"))?;
        let mut next = BezPath::new();
        for contour in contours.contours() {
            for el in contour.path.elements() {
                next.push(*el);
            }
        }
        acc = next;
    }
    Ok(acc)
}

/// Expand a shape's stroke into a filled outline using `kurbo::stroke`.
fn expand_node_stroke(shape: &NodeSpec, style: &StyleSpec) -> anyhow::Result<BezPath> {
    let mut path = node_to_bezpath(shape)?;
    if let Some(tf) = &style.transform {
        let aff = tf.to_affine().map_err(|e| anyhow!(e))?;
        path.apply_affine(aff);
    }
    let width = style.stroke_width.unwrap_or(2.0).max(0.01);
    let mut stroke = Stroke::new(width);
    if let Some(cap) = style.stroke_linecap {
        stroke = stroke.with_caps(cap.to_kurbo());
    }
    if let Some(join) = style.stroke_linejoin {
        stroke = stroke.with_join(join.to_kurbo());
    }
    if let Some(ml) = style.stroke_miterlimit {
        stroke = stroke.with_miter_limit(ml);
    }
    if let Some(dashes) = &style.stroke_dasharray
        && !dashes.is_empty()
    {
        stroke = stroke.with_dashes(style.stroke_dashoffset.unwrap_or(0.0), dashes.clone());
    }
    Ok(kurbo::stroke(
        path.iter(),
        &stroke,
        &StrokeOpts::default(),
        0.1,
    ))
}

fn rounded_rect_xy(x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> BezPath {
    // Magic kappa for cubic Bezier quarter-ellipse approximation.
    const K: f64 = 0.552_284_749_830_793_6;
    let kx = rx * K;
    let ky = ry * K;
    let mut p = BezPath::new();
    p.move_to((x + rx, y));
    p.line_to((x + w - rx, y));
    p.curve_to((x + w - rx + kx, y), (x + w, y + ry - ky), (x + w, y + ry));
    p.line_to((x + w, y + h - ry));
    p.curve_to(
        (x + w, y + h - ry + ky),
        (x + w - rx + kx, y + h),
        (x + w - rx, y + h),
    );
    p.line_to((x + rx, y + h));
    p.curve_to((x + rx - kx, y + h), (x, y + h - ry + ky), (x, y + h - ry));
    p.line_to((x, y + ry));
    p.curve_to((x, y + ry - ky), (x + rx - kx, y), (x + rx, y));
    p.close_path();
    p
}

fn arc_to_bezpath(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    start_deg: f64,
    sweep_deg: f64,
    close_pie: bool,
) -> BezPath {
    let arc = KurboArc::new(
        (cx, cy),
        (rx, ry),
        start_deg.to_radians(),
        sweep_deg.to_radians(),
        0.0,
    );
    let mut path = BezPath::new();
    if close_pie {
        path.move_to((cx, cy));
        for (i, el) in arc.to_path(0.05).elements().iter().enumerate() {
            if i == 0 {
                if let PathEl::MoveTo(pt) = el {
                    path.line_to(*pt);
                }
            } else {
                path.push(*el);
            }
        }
        path.close_path();
    } else {
        path = arc.to_path(0.05);
    }
    path
}

fn star_points(
    cx: f64,
    cy: f64,
    outer_r: f64,
    inner_r: f64,
    points: u32,
    rotation_deg: f64,
) -> Vec<[f64; 2]> {
    let n = points as usize * 2;
    let base = rotation_deg.to_radians();
    (0..n)
        .map(|i| {
            let r = if i % 2 == 0 { outer_r } else { inner_r };
            let a = base + (i as f64) * PI / (points as f64);
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect()
}

fn regular_polygon_points(
    cx: f64,
    cy: f64,
    r: f64,
    sides: u32,
    rotation_deg: f64,
) -> Vec<[f64; 2]> {
    let base = rotation_deg.to_radians();
    (0..sides as usize)
        .map(|i| {
            let a = base + (i as f64) * 2.0 * PI / (sides as f64);
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect()
}

fn points_to_bezpath(points: &[[f64; 2]], close: bool) -> BezPath {
    let mut p = BezPath::new();
    if let Some((first, rest)) = points.split_first() {
        p.move_to((first[0], first[1]));
        for pt in rest {
            p.line_to((pt[0], pt[1]));
        }
        if close {
            p.close_path();
        }
    }
    p
}

fn parse_svg_transform_to_affine(raw: &str) -> Result<Affine, String> {
    let mut aff = Affine::IDENTITY;
    for token in svgtypes::TransformListParser::from(raw) {
        let token = token.map_err(|e| format!("invalid transform `{raw}`: {e}"))?;
        let step = match token {
            svgtypes::TransformListToken::Matrix { a, b, c, d, e, f } => {
                Affine::new([a, b, c, d, e, f])
            }
            svgtypes::TransformListToken::Translate { tx, ty } => Affine::translate((tx, ty)),
            svgtypes::TransformListToken::Scale { sx, sy } => Affine::scale_non_uniform(sx, sy),
            svgtypes::TransformListToken::Rotate { angle } => Affine::rotate(angle.to_radians()),
            svgtypes::TransformListToken::SkewX { angle } => {
                Affine::skew(angle.to_radians().tan(), 0.0)
            }
            svgtypes::TransformListToken::SkewY { angle } => {
                Affine::skew(0.0, angle.to_radians().tan())
            }
        };
        aff *= step;
    }
    Ok(aff)
}

fn write_style_attrs(
    out: &mut String,
    s: &StyleSpec,
    palette: &BTreeMap<String, ResolvedPaletteColor>,
) -> anyhow::Result<()> {
    if let Some(id) = &s.id {
        write!(out, r#" id="{}""#, escape_xml(id))?;
    }
    if let Some(fill) = &s.fill {
        write!(
            out,
            r#" fill="{}""#,
            escape_xml(&resolve_color(fill, palette))
        )?;
    }
    if let Some(op) = s.fill_opacity {
        write!(out, r#" fill-opacity="{}""#, fmt_num(op.clamp(0.0, 1.0)))?;
    }
    if let Some(fr) = s.fill_rule {
        write!(out, r#" fill-rule="{}""#, fr.as_svg())?;
    }
    if let Some(stroke) = &s.stroke {
        write!(
            out,
            r#" stroke="{}""#,
            escape_xml(&resolve_color(stroke, palette))
        )?;
    }
    if let Some(sw) = s.stroke_width {
        write!(out, r#" stroke-width="{}""#, fmt_num(sw))?;
    }
    if let Some(op) = s.stroke_opacity {
        write!(out, r#" stroke-opacity="{}""#, fmt_num(op.clamp(0.0, 1.0)))?;
    }
    if let Some(cap) = s.stroke_linecap {
        write!(out, r#" stroke-linecap="{}""#, cap.as_svg())?;
    }
    if let Some(join) = s.stroke_linejoin {
        write!(out, r#" stroke-linejoin="{}""#, join.as_svg())?;
    }
    if let Some(ml) = s.stroke_miterlimit {
        write!(out, r#" stroke-miterlimit="{}""#, fmt_num(ml))?;
    }
    if let Some(dashes) = &s.stroke_dasharray
        && !dashes.is_empty()
    {
        let joined = dashes
            .iter()
            .map(|d| fmt_num(*d))
            .collect::<Vec<_>>()
            .join(" ");
        write!(out, r#" stroke-dasharray="{joined}""#)?;
    }
    if let Some(off) = s.stroke_dashoffset {
        write!(out, r#" stroke-dashoffset="{}""#, fmt_num(off))?;
    }
    if let Some(op) = s.opacity {
        write!(out, r#" opacity="{}""#, fmt_num(op.clamp(0.0, 1.0)))?;
    }
    if let Some(cp) = &s.clip_path {
        let val = if cp.trim().starts_with("url(") {
            cp.trim().to_owned()
        } else {
            format!("url(#{})", cp.trim().trim_start_matches('#'))
        };
        write!(out, r#" clip-path="{}""#, escape_xml(&val))?;
    }
    if let Some(tf) = &s.transform {
        let attr = tf.to_svg_attr();
        if !attr.is_empty() {
            write!(out, r#" transform="{}""#, escape_xml(&attr))?;
        }
    }
    Ok(())
}

fn node_style(node: &NodeSpec) -> &StyleSpec {
    match node {
        NodeSpec::Rect { style, .. }
        | NodeSpec::Circle { style, .. }
        | NodeSpec::Ellipse { style, .. }
        | NodeSpec::Line { style, .. }
        | NodeSpec::Polyline { style, .. }
        | NodeSpec::Polygon { style, .. }
        | NodeSpec::Path { style, .. }
        | NodeSpec::Arc { style, .. }
        | NodeSpec::Star { style, .. }
        | NodeSpec::RegularPolygon { style, .. }
        | NodeSpec::Boolean { style, .. }
        | NodeSpec::StrokeOutline { style, .. }
        | NodeSpec::Text { style, .. }
        | NodeSpec::Group { style, .. } => style,
    }
}

fn node_style_mut(node: &mut NodeSpec) -> &mut StyleSpec {
    match node {
        NodeSpec::Rect { style, .. }
        | NodeSpec::Circle { style, .. }
        | NodeSpec::Ellipse { style, .. }
        | NodeSpec::Line { style, .. }
        | NodeSpec::Polyline { style, .. }
        | NodeSpec::Polygon { style, .. }
        | NodeSpec::Path { style, .. }
        | NodeSpec::Arc { style, .. }
        | NodeSpec::Star { style, .. }
        | NodeSpec::RegularPolygon { style, .. }
        | NodeSpec::Boolean { style, .. }
        | NodeSpec::StrokeOutline { style, .. }
        | NodeSpec::Text { style, .. }
        | NodeSpec::Group { style, .. } => style,
    }
}

fn fmt_points(points: &[[f64; 2]]) -> String {
    points
        .iter()
        .map(|[x, y]| format!("{},{}", fmt_num(*x), fmt_num(*y)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Format a floating-point coordinate cleanly with up to 3 decimals and no trailing zeros.
pub(crate) fn fmt_num(v: f64) -> String {
    let rounded = (v * 1000.0).round() / 1000.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        let s = format!("{rounded:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

pub(crate) fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The `svg_build` runtime tool.
pub struct SvgBuildTool;

#[async_trait::async_trait]
impl Tool for SvgBuildTool {
    const NAME: &'static str = "svg_build";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = SvgBuildArgs;

    fn description(&self) -> String {
        "Build a clean SVG from a structured JSON spec (`view_box`, shapes: `rect`, `circle`, \
         `ellipse`, `line`, `polyline`, `polygon`, `path`, `arc`, `star`, `regular_polygon`, \
         `boolean` union/difference/intersection/xor via linesweeper, `stroke_outline` or \
         `stroke_to_outline: true` via kurbo, outlined `text` via usvg, `group`, `gradients`, \
         `clip_paths`, OKLCH `palette` tokens + WCAG `contrast_checks`). Writes `.svg` and a \
         preview `.png` to the session artifacts directory and attaches the preview PNG."
            .to_owned()
    }

    async fn call(&self, args: SvgBuildArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let optimize = args.optimize.unwrap_or(true);
        let spec = args.spec;
        let built = match tokio::task::spawn_blocking(move || build_svg(&spec, optimize))
            .await
            .context("svg_build worker failed")?
        {
            Ok(b) => b,
            Err(e) => return Ok(ToolOutput::err(format!("svg_build: {e:#}"))),
        };

        let svg_bytes = built.svg.as_bytes().to_vec();
        let raster = tokio::task::spawn_blocking(move || {
            rasterize_preview_png(&svg_bytes, MAX_PREVIEW_EDGE)
        })
        .await
        .context("svg_build preview worker failed")?;

        let (png, width, height) = match raster {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("svg_build preview: {e:#}"))),
        };

        let out_dir = session_out_dir(&cx);
        let stem = pick_stem(args.name.as_deref(), built.svg.as_bytes(), "svg");
        let unique = unique_stem(&out_dir, &stem, &["svg", "png"]).await;
        let svg_path = out_dir.join(format!("{unique}.svg"));
        let png_path = out_dir.join(format!("{unique}.preview.png"));

        write_atomic(&svg_path, built.svg.as_bytes()).await?;
        write_atomic(&png_path, &png).await?;

        let structured = serde_json::json!({
            "svg_path": svg_path.display().to_string(),
            "preview_path": png_path.display().to_string(),
            "bytes": built.svg.len(),
            "preview_width": width,
            "preview_height": height,
            "palette": built.palette,
            "contrast_checks": built.contrast_checks,
            "notes": built.notes,
        });

        let summary = format!(
            "svg_build ok · {} ({} bytes) · preview {} ({width}x{height})",
            svg_path.display(),
            built.svg.len(),
            png_path.display()
        );

        let files: Vec<PathBuf> = vec![png_path];
        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: Some(structured),
            files,
        })
    }
}
