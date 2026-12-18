//! Legality and cap validation for [`Scene3d`] documents (contract §2).

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::limits::{
    MAX_AXIS_LABEL_CHARS, MAX_BARS, MAX_CAPTION_CHARS, MAX_EDGES, MAX_ITEM_LABEL_CHARS, MAX_LABELS,
    MAX_LAYERS, MAX_NODES, MAX_POINTS, MAX_SEGMENTS, MAX_SPEC_BYTES, MAX_SURFACE, MAX_TICKS,
    MAX_TITLE_CHARS, MAX_TRIANGLES,
};
use crate::scene::{
    Axes, BarsLayer, Camera, CameraMode, Color, GraphLayer, LabelsLayer, Layer, Legend, LinesLayer,
    MeshLayer, PointsLayer, SCENE_VERSION, Scene3d, SurfaceLayer,
};

/// A validation error pinpointing the offending field via a JSON Pointer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecError {
    /// RFC 6901 JSON Pointer (e.g. `"/layers/0/points/3"`).
    pub at: String,
    /// Actionable description of why the field was rejected.
    pub msg: String,
}

impl SpecError {
    /// Construct a new [`SpecError`].
    pub fn new(at: impl Into<String>, msg: impl Into<String>) -> Self {
        Self {
            at: at.into(),
            msg: msg.into(),
        }
    }
}

impl fmt::Display for SpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.msg)
    }
}

impl std::error::Error for SpecError {}

/// Validation options controlling context-specific rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidateOpts {
    /// Reject any [`GraphLayer`] node missing `pos` (required by the server-side PNG path, design O2).
    pub require_graph_pos: bool,
    /// Maximum serialized spec size in bytes (used when validating raw JSON bytes).
    pub max_bytes: usize,
}

impl Default for ValidateOpts {
    fn default() -> Self {
        Self {
            require_graph_pos: false,
            max_bytes: MAX_SPEC_BYTES,
        }
    }
}

/// Validate a [`Scene3d`] document for interactive viewer / Deck / fence use.
pub fn validate(scene: &Scene3d) -> Result<(), SpecError> {
    validate_with_opts(scene, ValidateOpts::default())
}

/// Validate a [`Scene3d`] document for server-side PNG rendering (requires explicit graph node positions).
pub fn validate_for_png(scene: &Scene3d) -> Result<(), SpecError> {
    validate_with_opts(
        scene,
        ValidateOpts {
            require_graph_pos: true,
            ..ValidateOpts::default()
        },
    )
}

/// Validate a [`Scene3d`] document with explicit [`ValidateOpts`].
pub fn validate_with_opts(scene: &Scene3d, opts: ValidateOpts) -> Result<(), SpecError> {
    if scene.v != SCENE_VERSION {
        return Err(SpecError::new(
            "/v",
            format!(
                "unsupported scene version {} (expected {SCENE_VERSION})",
                scene.v
            ),
        ));
    }

    if let Some(title) = &scene.title
        && title.chars().count() > MAX_TITLE_CHARS
    {
        return Err(SpecError::new(
            "/title",
            format!("title exceeds {MAX_TITLE_CHARS} chars"),
        ));
    }

    if let Some(caption) = &scene.caption
        && caption.chars().count() > MAX_CAPTION_CHARS
    {
        return Err(SpecError::new(
            "/caption",
            format!("caption exceeds {MAX_CAPTION_CHARS} chars"),
        ));
    }

    validate_camera(&scene.camera, "/camera")?;

    if let Some(axes) = &scene.axes {
        validate_axes(axes, "/axes")?;
    }

    if let Some(legend) = &scene.legend {
        validate_legend(legend, "/legend")?;
    }

    if scene.layers.is_empty() {
        return Err(SpecError::new(
            "/layers",
            "scene must have at least 1 layer",
        ));
    }
    if scene.layers.len() > MAX_LAYERS {
        return Err(SpecError::new(
            "/layers",
            format!(
                "{} layers exceeds MAX_LAYERS ({MAX_LAYERS})",
                scene.layers.len()
            ),
        ));
    }

    for (idx, layer) in scene.layers.iter().enumerate() {
        let base = format!("/layers/{idx}");
        match layer {
            Layer::Points(l) => validate_points(l, &base)?,
            Layer::Lines(l) => validate_lines(l, &base)?,
            Layer::Mesh(l) => validate_mesh(l, &base)?,
            Layer::Surface(l) => validate_surface(l, &base)?,
            Layer::Graph(l) => validate_graph(l, &base, opts.require_graph_pos)?,
            Layer::Bars(l) => validate_bars(l, &base)?,
            Layer::Labels(l) => validate_labels(l, &base)?,
        }
    }

    Ok(())
}

/// Validate a [`Camera`].
pub fn validate_camera(cam: &Camera, base: &str) -> Result<(), SpecError> {
    for (i, &c) in cam.target.iter().enumerate() {
        if !c.is_finite() || c.abs() > 1e6 {
            return Err(SpecError::new(
                format!("{base}/target/{i}"),
                "camera target coordinate must be finite and within [-1e6, 1e6]",
            ));
        }
    }
    if !cam.distance.is_finite() || !(0.01..=1e5).contains(&cam.distance) {
        return Err(SpecError::new(
            format!("{base}/distance"),
            "camera distance must be finite and in 0.01..=1e5",
        ));
    }
    if !cam.yaw.is_finite() || !(-360.0..=360.0).contains(&cam.yaw) {
        return Err(SpecError::new(
            format!("{base}/yaw"),
            "camera yaw must be finite and in -360..=360 degrees",
        ));
    }
    if !cam.pitch.is_finite() || !(-89.0..=89.0).contains(&cam.pitch) {
        return Err(SpecError::new(
            format!("{base}/pitch"),
            "camera pitch must be finite and in -89..=89 degrees",
        ));
    }
    if let Some(fov) = cam.fov {
        if cam.mode != CameraMode::Perspective {
            return Err(SpecError::new(
                format!("{base}/fov"),
                "fov is only valid for perspective cameras",
            ));
        }
        if !fov.is_finite() || !(10.0..=100.0).contains(&fov) {
            return Err(SpecError::new(
                format!("{base}/fov"),
                "camera fov must be finite and in 10..=100 degrees",
            ));
        }
    }
    Ok(())
}

fn validate_axes(axes: &Axes, base: &str) -> Result<(), SpecError> {
    for (name, axis) in [("x", &axes.x), ("y", &axes.y), ("z", &axes.z)] {
        if let Some(lbl) = axis
            && lbl.label.chars().count() > MAX_AXIS_LABEL_CHARS
        {
            return Err(SpecError::new(
                format!("{base}/{name}/label"),
                format!("axis label exceeds {MAX_AXIS_LABEL_CHARS} chars"),
            ));
        }
    }
    if let Some(ticks) = axes.ticks
        && (ticks == 0 || ticks > MAX_TICKS)
    {
        return Err(SpecError::new(
            format!("{base}/ticks"),
            format!("ticks must be in 1..={MAX_TICKS}"),
        ));
    }
    Ok(())
}

fn validate_legend(legend: &Legend, base: &str) -> Result<(), SpecError> {
    for (i, item) in legend.items.iter().enumerate() {
        if item.label.chars().count() > MAX_ITEM_LABEL_CHARS {
            return Err(SpecError::new(
                format!("{base}/items/{i}/label"),
                format!("legend label exceeds {MAX_ITEM_LABEL_CHARS} chars"),
            ));
        }
        validate_hex(&item.color, &format!("{base}/items/{i}/color"))?;
    }
    Ok(())
}

fn validate_points(l: &PointsLayer, base: &str) -> Result<(), SpecError> {
    if l.points.len() > MAX_POINTS {
        return Err(SpecError::new(
            format!("{base}/points"),
            format!(
                "{} points exceeds MAX_POINTS ({MAX_POINTS})",
                l.points.len()
            ),
        ));
    }
    for (i, p) in l.points.iter().enumerate() {
        check_vec3(*p, &format!("{base}/points/{i}"))?;
    }
    validate_color(&l.color, &format!("{base}/color"))?;
    if let Some(size) = l.size
        && (!size.is_finite() || !(1.0..=24.0).contains(&size))
    {
        return Err(SpecError::new(
            format!("{base}/size"),
            "point size must be finite and in 1..=24 px",
        ));
    }
    validate_optional_label(&l.label, &format!("{base}/label"))?;
    validate_optional_opacity(l.opacity, &format!("{base}/opacity"))?;
    Ok(())
}

fn validate_lines(l: &LinesLayer, base: &str) -> Result<(), SpecError> {
    if l.segments.len() > MAX_SEGMENTS {
        return Err(SpecError::new(
            format!("{base}/segments"),
            format!(
                "{} segments exceeds MAX_SEGMENTS ({MAX_SEGMENTS})",
                l.segments.len()
            ),
        ));
    }
    for (i, seg) in l.segments.iter().enumerate() {
        check_vec3(seg[0], &format!("{base}/segments/{i}/0"))?;
        check_vec3(seg[1], &format!("{base}/segments/{i}/1"))?;
    }
    validate_color(&l.color, &format!("{base}/color"))?;
    if let Some(w) = l.width
        && (!w.is_finite() || !(1.0..=8.0).contains(&w))
    {
        return Err(SpecError::new(
            format!("{base}/width"),
            "line width must be finite and in 1..=8 px",
        ));
    }
    validate_optional_label(&l.label, &format!("{base}/label"))?;
    validate_optional_opacity(l.opacity, &format!("{base}/opacity"))?;
    Ok(())
}

fn validate_mesh(l: &MeshLayer, base: &str) -> Result<(), SpecError> {
    if !l.indices.len().is_multiple_of(3) {
        return Err(SpecError::new(
            format!("{base}/indices"),
            format!(
                "mesh indices length ({}) must be a multiple of 3",
                l.indices.len()
            ),
        ));
    }
    let tris = l.indices.len() / 3;
    if tris > MAX_TRIANGLES {
        return Err(SpecError::new(
            format!("{base}/indices"),
            format!("{tris} triangles exceeds MAX_TRIANGLES ({MAX_TRIANGLES})"),
        ));
    }
    for (i, v) in l.vertices.iter().enumerate() {
        check_vec3(*v, &format!("{base}/vertices/{i}"))?;
    }
    let nv = l.vertices.len();
    for (i, &idx) in l.indices.iter().enumerate() {
        if (idx as usize) >= nv {
            return Err(SpecError::new(
                format!("{base}/indices/{i}"),
                format!("vertex index {idx} out of range (vertices len {nv})"),
            ));
        }
    }
    validate_color(&l.color, &format!("{base}/color"))?;
    validate_optional_opacity(l.opacity, &format!("{base}/opacity"))?;
    Ok(())
}

fn validate_surface(l: &SurfaceLayer, base: &str) -> Result<(), SpecError> {
    let nx = l.grid.nx as usize;
    let ny = l.grid.ny as usize;
    if nx == 0 || nx > MAX_SURFACE {
        return Err(SpecError::new(
            format!("{base}/grid/nx"),
            format!("grid.nx ({nx}) must be in 1..={MAX_SURFACE}"),
        ));
    }
    if ny == 0 || ny > MAX_SURFACE {
        return Err(SpecError::new(
            format!("{base}/grid/ny"),
            format!("grid.ny ({ny}) must be in 1..={MAX_SURFACE}"),
        ));
    }
    if l.heights.len() != nx {
        return Err(SpecError::new(
            format!("{base}/heights"),
            format!(
                "heights row count ({}) must match grid.nx ({nx})",
                l.heights.len()
            ),
        ));
    }
    for (r, row) in l.heights.iter().enumerate() {
        if row.len() != ny {
            return Err(SpecError::new(
                format!("{base}/heights/{r}"),
                format!(
                    "heights[{r}] length ({}) must match grid.ny ({ny})",
                    row.len()
                ),
            ));
        }
        for (c, &h) in row.iter().enumerate() {
            if !h.is_finite() {
                return Err(SpecError::new(
                    format!("{base}/heights/{r}/{c}"),
                    "surface height must be finite",
                ));
            }
        }
    }
    validate_color(&l.color, &format!("{base}/color"))?;
    validate_optional_opacity(l.opacity, &format!("{base}/opacity"))?;
    Ok(())
}

fn validate_graph(l: &GraphLayer, base: &str, require_pos: bool) -> Result<(), SpecError> {
    if l.nodes.len() > MAX_NODES {
        return Err(SpecError::new(
            format!("{base}/nodes"),
            format!("{} nodes exceeds MAX_NODES ({MAX_NODES})", l.nodes.len()),
        ));
    }
    if l.edges.len() > MAX_EDGES {
        return Err(SpecError::new(
            format!("{base}/edges"),
            format!("{} edges exceeds MAX_EDGES ({MAX_EDGES})", l.edges.len()),
        ));
    }
    let mut ids: HashSet<&str> = HashSet::with_capacity(l.nodes.len());
    for (i, n) in l.nodes.iter().enumerate() {
        if n.id.is_empty() {
            return Err(SpecError::new(
                format!("{base}/nodes/{i}/id"),
                "graph node id must be non-empty",
            ));
        }
        if !ids.insert(n.id.as_str()) {
            return Err(SpecError::new(
                format!("{base}/nodes/{i}/id"),
                format!("duplicate graph node id '{}'", n.id),
            ));
        }
        if let Some(pos) = n.pos {
            check_vec3(pos, &format!("{base}/nodes/{i}/pos"))?;
        } else if require_pos {
            return Err(SpecError::new(
                format!("{base}/nodes/{i}/pos"),
                format!(
                    "graph node '{}' is missing explicit `pos`, which is required for PNG rendering",
                    n.id
                ),
            ));
        }
        if let Some(size) = n.size
            && (!size.is_finite() || size <= 0.0 || size > 100.0)
        {
            return Err(SpecError::new(
                format!("{base}/nodes/{i}/size"),
                "graph node size must be finite and in (0, 100]",
            ));
        }
        if let Some(color) = &n.color {
            validate_hex(color, &format!("{base}/nodes/{i}/color"))?;
        }
        validate_optional_label(&n.label, &format!("{base}/nodes/{i}/label"))?;
    }
    for (i, e) in l.edges.iter().enumerate() {
        if !ids.contains(e.from.as_str()) {
            return Err(SpecError::new(
                format!("{base}/edges/{i}/from"),
                format!("edge references unknown node '{}'", e.from),
            ));
        }
        if !ids.contains(e.to.as_str()) {
            return Err(SpecError::new(
                format!("{base}/edges/{i}/to"),
                format!("edge references unknown node '{}'", e.to),
            ));
        }
        if let Some(color) = &e.color {
            validate_hex(color, &format!("{base}/edges/{i}/color"))?;
        }
        if let Some(w) = e.width
            && (!w.is_finite() || !(1.0..=8.0).contains(&w))
        {
            return Err(SpecError::new(
                format!("{base}/edges/{i}/width"),
                "edge width must be finite and in 1..=8 px",
            ));
        }
    }
    Ok(())
}

fn validate_bars(l: &BarsLayer, base: &str) -> Result<(), SpecError> {
    if l.items.len() > MAX_BARS {
        return Err(SpecError::new(
            format!("{base}/items"),
            format!("{} bars exceeds MAX_BARS ({MAX_BARS})", l.items.len()),
        ));
    }
    for (i, b) in l.items.iter().enumerate() {
        if !b.x.is_finite() {
            return Err(SpecError::new(
                format!("{base}/items/{i}/x"),
                "bar x must be finite",
            ));
        }
        if !b.z.is_finite() {
            return Err(SpecError::new(
                format!("{base}/items/{i}/z"),
                "bar z must be finite",
            ));
        }
        if !b.height.is_finite() {
            return Err(SpecError::new(
                format!("{base}/items/{i}/height"),
                "bar height must be finite",
            ));
        }
        if let Some(color) = &b.color {
            validate_hex(color, &format!("{base}/items/{i}/color"))?;
        }
        validate_optional_label(&b.label, &format!("{base}/items/{i}/label"))?;
    }
    Ok(())
}

fn validate_labels(l: &LabelsLayer, base: &str) -> Result<(), SpecError> {
    if l.items.len() > MAX_LABELS {
        return Err(SpecError::new(
            format!("{base}/items"),
            format!("{} labels exceeds MAX_LABELS ({MAX_LABELS})", l.items.len()),
        ));
    }
    for (i, item) in l.items.iter().enumerate() {
        if item.text.is_empty() {
            return Err(SpecError::new(
                format!("{base}/items/{i}/text"),
                "label text must be non-empty",
            ));
        }
        if item.text.chars().count() > MAX_ITEM_LABEL_CHARS {
            return Err(SpecError::new(
                format!("{base}/items/{i}/text"),
                format!("label text exceeds {MAX_ITEM_LABEL_CHARS} chars"),
            ));
        }
        check_vec3(item.at, &format!("{base}/items/{i}/at"))?;
    }
    Ok(())
}

fn check_vec3(v: [f64; 3], at: &str) -> Result<(), SpecError> {
    for (i, &c) in v.iter().enumerate() {
        if !c.is_finite() {
            return Err(SpecError::new(
                format!("{at}/{i}"),
                "coordinate must be finite",
            ));
        }
    }
    Ok(())
}

fn validate_color(color: &Color, at: &str) -> Result<(), SpecError> {
    match color {
        Color::Hex(s) => validate_hex(s, at),
        Color::ByValue { .. } => Ok(()),
    }
}

fn validate_hex(s: &str, at: &str) -> Result<(), SpecError> {
    let bytes = s.as_bytes();
    let valid =
        bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit);
    if !valid {
        return Err(SpecError::new(
            at,
            format!("invalid hex colour '{s}' (expected #rrggbb)"),
        ));
    }
    Ok(())
}

fn validate_optional_opacity(opacity: Option<f64>, at: &str) -> Result<(), SpecError> {
    if let Some(op) = opacity
        && (!op.is_finite() || !(0.05..=1.0).contains(&op))
    {
        return Err(SpecError::new(
            at,
            "opacity must be finite and in 0.05..=1.0",
        ));
    }
    Ok(())
}

fn validate_optional_label(label: &Option<String>, at: &str) -> Result<(), SpecError> {
    if let Some(s) = label
        && s.chars().count() > MAX_ITEM_LABEL_CHARS
    {
        return Err(SpecError::new(
            at,
            format!("label exceeds {MAX_ITEM_LABEL_CHARS} chars"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{GraphEdge, GraphNode, Grid, Ramp, ValueField};

    fn base_camera() -> Camera {
        Camera {
            mode: CameraMode::Perspective,
            target: [0.0, 0.0, 0.0],
            distance: 4.0,
            yaw: 35.0,
            pitch: 18.0,
            fov: Some(42.0),
        }
    }

    fn valid_scene() -> Scene3d {
        Scene3d {
            v: SCENE_VERSION,
            title: Some("Sample".into()),
            camera: base_camera(),
            axes: None,
            layers: vec![Layer::Points(PointsLayer {
                points: vec![[0.0, 1.0, 2.0]],
                color: Color::Hex("#7fb2ff".into()),
                size: Some(3.0),
                label: Some("pts".into()),
                opacity: Some(0.9),
            })],
            legend: None,
            caption: None,
        }
    }

    #[test]
    fn valid_scene_passes() {
        assert!(validate(&valid_scene()).is_ok());
    }

    #[test]
    fn rejects_wrong_version_and_bad_hex() {
        let mut s = valid_scene();
        s.v = 2;
        assert_eq!(validate(&s).unwrap_err().at, "/v");

        let mut s = valid_scene();
        s.layers = vec![Layer::Points(PointsLayer {
            points: vec![[0.0, 0.0, 0.0]],
            color: Color::Hex("#2b6".into()),
            size: None,
            label: None,
            opacity: None,
        })];
        assert_eq!(validate(&s).unwrap_err().at, "/layers/0/color");
    }

    #[test]
    fn rejects_non_finite_and_fov_on_ortho() {
        let mut s = valid_scene();
        s.camera.mode = CameraMode::Ortho;
        assert_eq!(validate(&s).unwrap_err().at, "/camera/fov");

        let mut s = valid_scene();
        s.layers = vec![Layer::Points(PointsLayer {
            points: vec![[f64::NAN, 0.0, 0.0]],
            color: Color::ByValue {
                by: ValueField::Residual,
                ramp: Ramp::Viridis,
            },
            size: None,
            label: None,
            opacity: None,
        })];
        assert_eq!(validate(&s).unwrap_err().at, "/layers/0/points/0/0");
    }

    #[test]
    fn graph_without_pos_allowed_for_app_rejected_for_png() {
        let mut s = valid_scene();
        s.layers = vec![Layer::Graph(GraphLayer {
            nodes: vec![
                GraphNode {
                    id: "a".into(),
                    label: None,
                    pos: None,
                    size: None,
                    color: None,
                },
                GraphNode {
                    id: "b".into(),
                    label: None,
                    pos: Some([1.0, 0.0, 0.0]),
                    size: None,
                    color: None,
                },
            ],
            edges: vec![GraphEdge {
                from: "a".into(),
                to: "b".into(),
                color: None,
                width: None,
                arrow: Some(true),
            }],
        })];
        assert!(validate(&s).is_ok());
        assert_eq!(
            validate_for_png(&s).unwrap_err().at,
            "/layers/0/nodes/0/pos"
        );
    }

    #[test]
    fn surface_shape_and_mesh_indices_checked() {
        let mut s = valid_scene();
        s.layers = vec![Layer::Surface(SurfaceLayer {
            grid: Grid { nx: 2, ny: 2 },
            heights: vec![vec![0.0, 1.0]],
            color: Color::Hex("#112233".into()),
            opacity: None,
            ramp: None,
        })];
        assert_eq!(validate(&s).unwrap_err().at, "/layers/0/heights");

        let mut s = valid_scene();
        s.layers = vec![Layer::Mesh(MeshLayer {
            vertices: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            indices: vec![0, 1, 9],
            color: Color::Hex("#112233".into()),
            opacity: None,
            wireframe: None,
        })];
        assert_eq!(validate(&s).unwrap_err().at, "/layers/0/indices/2");
    }
}
