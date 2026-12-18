//! Point-cloud formats for theuth: LAS/LAZ, COPC, E57, PLY, PCD, and XYZ/PTS text point lists.
//!
//! Every reader streams fixed-size chunks into a uniform point model (`model::P`), so inspect, query,
//! render, convert and diff work the same for each format and never hold a whole cloud in memory
//! (except PLY, whose parser materialises the vertex payload; it is capped). COPC reads only the octree
//! nodes an op needs.

mod copc;
mod model;
mod ops;
mod text;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use model::Kind;
use serde_json::{Value, json};
use std::path::Path;

const OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];
const TARGETS: &[&str] = &["las", "laz", "copc", "csv"];

static LAS: FormatInfo = FormatInfo {
    id: "las",
    name: "LAS / LAZ (ASPRS LiDAR point cloud)",
    family: "pointcloud",
    extensions: &["las", "laz"],
    used_for: "Airborne/mobile LiDAR and photogrammetry point clouds: classification, returns, intensity, RGB, GPS time, CRS in VLRs",
    ops: OPS,
    convert_to: TARGETS,
};

static COPC: FormatInfo = FormatInfo {
    id: "copc",
    name: "COPC (Cloud Optimized Point Cloud, .copc.laz)",
    family: "pointcloud",
    extensions: &["laz"],
    used_for: "Huge LiDAR clouds as LAZ with an octree: render reads only the levels a point budget needs, spatial queries only intersecting nodes",
    ops: OPS,
    convert_to: TARGETS,
};

static E57: FormatInfo = FormatInfo {
    id: "e57",
    name: "ASTM E57 (3D imaging data)",
    family: "pointcloud",
    extensions: &["e57"],
    used_for: "Terrestrial laser scans: multiple registered scans with poses, intensity, colour and panoramic/pinhole images",
    ops: OPS,
    convert_to: TARGETS,
};

static PLY: FormatInfo = FormatInfo {
    id: "ply",
    name: "PLY (Polygon File Format / Stanford) point cloud",
    family: "pointcloud",
    extensions: &["ply"],
    used_for: "Scanner and photogrammetry exports (vertices with colour/normals/scalars); a PLY with faces is detected as the `ply-mesh` format, but this one still reads its vertices as a cloud",
    ops: OPS,
    convert_to: TARGETS,
};

static PCD: FormatInfo = FormatInfo {
    id: "pcd",
    name: "PCD (Point Cloud Library)",
    family: "pointcloud",
    extensions: &["pcd"],
    used_for: "Robotics / ROS / PCL point clouds (ascii, binary, binary_compressed; packed rgb, intensity, label)",
    ops: OPS,
    convert_to: TARGETS,
};

static XYZ: FormatInfo = FormatInfo {
    id: "xyz",
    name: "XYZ text point list",
    family: "pointcloud",
    extensions: &["xyz", "xyzrgb", "xyzn"],
    used_for: "Plain-text point exports (x y z [intensity] [r g b] [nx ny nz], space/comma/semicolon separated) from scanners, CloudCompare and MeshLab",
    ops: OPS,
    convert_to: TARGETS,
};

static PTS: FormatInfo = FormatInfo {
    id: "pts",
    name: "PTS (Leica text point cloud)",
    family: "pointcloud",
    extensions: &["pts"],
    used_for: "Leica Cyclone / laser-scanner text exports: per-scan point counts, then x y z intensity r g b lines",
    ops: OPS,
    convert_to: TARGETS,
};

struct PointCloudFormat {
    kind: Kind,
    info: &'static FormatInfo,
}

/// Register LAS/LAZ, COPC, E57, PLY, PCD, XYZ and PTS.
pub fn register(reg: &mut Registry) {
    for (kind, info) in [
        (Kind::Las, &LAS),
        (Kind::Copc, &COPC),
        (Kind::E57, &E57),
        (Kind::Ply, &PLY),
        (Kind::Pcd, &PCD),
        (Kind::Xyz, &XYZ),
        (Kind::Pts, &PTS),
    ] {
        reg.add(Box::new(PointCloudFormat { kind, info }));
    }
}

fn ext_is(path: &Path, exts: &[&str]) -> bool {
    exts.contains(&formats::ext_of(path).as_str())
}

/// PLY header text: confident for vertex-only clouds, less so for meshes (a mesh crate may claim them).
fn sniff_ply(head: &[u8]) -> u8 {
    if !(head.starts_with(b"ply\n") || head.starts_with(b"ply\r\n")) {
        return 0;
    }
    let text = String::from_utf8_lossy(&head[..head.len().min(4096)]);
    let mut vertex = false;
    let mut faces = 0u64;
    for line in text.lines().take_while(|l| !l.starts_with("end_header")) {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.len() == 3 && w[0] == "element" {
            let n = w[2].parse().unwrap_or(0);
            match w[1] {
                "vertex" => vertex = true,
                "face" => faces = n,
                _ => {}
            }
        }
    }
    match (vertex, faces) {
        (false, _) => 10,
        (true, 0) => 90,
        (true, _) => 50,
    }
}

fn sniff_pcd(head: &[u8]) -> u8 {
    let text = String::from_utf8_lossy(&head[..head.len().min(2048)]);
    let keys: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    let has = |k: &str| keys.contains(&k);
    if has("FIELDS") && has("DATA") && (has("POINTS") || has("WIDTH")) {
        95
    } else {
        0
    }
}

fn filter_schema() -> Value {
    json!({
        "type": "object",
        "description": "Point filter; all given conditions must hold.",
        "properties": {
            "bbox": {"type": "array", "items": {"type": "number"}, "description": "[minx,miny,maxx,maxy] or [minx,miny,minz,maxx,maxy,maxz] in file coordinates"},
            "polygon": {"type": "array", "items": {"type": "array", "items": {"type": "number"}, "minItems": 2}, "minItems": 3, "description": "XY polygon ring [[x,y],...] in file coordinates (closing vertex optional)"},
            "classification": {"type": "array", "items": {"type": "integer", "minimum": 0, "maximum": 255}, "description": "Keep only these ASPRS classes (2 ground, 6 building, 9 water, ...)"},
            "exclude_classification": {"type": "array", "items": {"type": "integer"}, "description": "Drop these classes (e.g. [7,18] noise)"},
            "returns": {"description": "first | last | single | multiple | intermediate, or a return number", "oneOf": [{"type": "string", "enum": ["first", "last", "single", "multiple", "intermediate"]}, {"type": "integer"}]},
            "z_min": {"type": "number"}, "z_max": {"type": "number"},
            "intensity_min": {"type": "number"}, "intensity_max": {"type": "number"},
            "source_ids": {"type": "array", "items": {"type": "integer"}, "description": "LAS point_source_id (flight line) or E57 scan index to keep"}
        }
    })
}

fn up_schema() -> Value {
    json!({"type": "string", "enum": ["auto", "z", "y"], "default": "auto",
           "description": "Which source axis points up; renders are drawn Z-up. auto: LAS and posed E57 scans are Z-up; unposed E57/PLY/PCD object scans in local coordinates whose Y extent clearly exceeds Z are treated as Y-up"})
}

fn color_schema() -> Value {
    json!({"type": "string", "enum": ["auto", "rgb", "intensity", "height", "classification"], "default": "auto",
           "description": "Point colouring. auto = rgb when stored, else classification when there are several classes, else height"})
}

fn views_schema(default: &[&str]) -> Value {
    json!({"type": "array", "items": {"type": "string", "enum": ["top", "iso", "front", "right"]}, "default": default,
           "description": "Camera views; one PNG each (top looks down -Z)"})
}

impl Format for PointCloudFormat {
    fn info(&self) -> &'static FormatInfo {
        self.info
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let by_ext = ext_is(path, self.info.extensions);
        let s = match self.kind {
            // A COPC file is valid LAZ too; the COPC format claims it with a higher score.
            Kind::Las => {
                if copc::is_copc(head) {
                    80
                } else if head.starts_with(b"LASF") {
                    100
                } else {
                    0
                }
            }
            Kind::Copc => {
                if copc::is_copc(head) {
                    100
                } else {
                    0
                }
            }
            Kind::E57 => {
                if head.starts_with(b"ASTM-E57") {
                    100
                } else {
                    0
                }
            }
            Kind::Ply => sniff_ply(head),
            Kind::Pcd => sniff_pcd(head),
            Kind::Xyz | Kind::Pts => text::sniff(self.kind, head),
        };
        if s == 0 && by_ext { 20 } else { s }
    }

    fn args_schema(&self, op: Op) -> Value {
        let max_scan = json!({"type": "integer", "minimum": 1, "default": ops::DEFAULT_SCAN_POINTS,
                              "description": "Stop the statistics pass after this many points (stats then report complete=false)"});
        match op {
            Op::Inspect => {
                let mut props = json!({
                    "stats": {"type": "boolean", "default": true, "description": "Stream the points for bounds, per-attribute min/max/mean/std, classification histogram and return counts. false = header only (instant)"},
                    "max_scan_points": max_scan,
                });
                if self.kind == Kind::E57 {
                    props["extract_images"] = json!({"type": "boolean", "default": false, "description": "Write every embedded scan image (JPEG/PNG) as an output file"});
                }
                json!({"type": "object", "properties": props, "additionalProperties": false})
            }
            Op::Query => json!({
                "type": "object",
                "properties": {
                    "filter": filter_schema(),
                    "mode": {"type": "string", "enum": ["stats", "points", "sample"], "default": "stats",
                             "description": "stats: count + attribute stats + class histogram of matching points; points: the first `limit` matches as rows (CSV output when more than fit the summary); sample: `n` uniformly sampled matches (CSV output)"},
                    "limit": {"type": "integer", "minimum": 1, "default": 1000, "description": "points mode: rows to return/write"},
                    "n": {"type": "integer", "minimum": 1, "default": 1000, "description": "sample mode: sample size"},
                    "columns": {"type": "array", "items": {"type": "string"}, "description": "Row columns (default all present): x,y,z,intensity,red,green,blue,classification,return_number,number_of_returns,gps_time,point_source_id|scan_index,user_data,scan_angle"},
                    "write": {"type": "string", "enum": ["las", "laz", "csv"], "description": "Also write ALL matching points (crop/extract) to a file of this type"},
                    "out": {"type": "string", "description": "Path for `write` (default: in the output directory)"}
                },
                "additionalProperties": false
            }),
            Op::Render => json!({
                "type": "object",
                "properties": {
                    "views": views_schema(&["top", "iso"]),
                    "color_by": color_schema(),
                    "up_axis": up_schema(),
                    "width": {"type": "integer", "minimum": 200, "maximum": 8000, "default": 1600, "description": "PNG width in pixels"},
                    "max_points": {"type": "integer", "minimum": 1, "default": ops::DEFAULT_RENDER_POINTS, "description": "Decimate (uniform stride while streaming) to about this many points"},
                    "filter": filter_schema()
                },
                "additionalProperties": false
            }),
            Op::Convert => json!({
                "type": "object",
                "description": "Targets: las, laz (LAS/COPC sources are copied losslessly with header, VLRs/CRS and extra bytes; others get a LAS 1.2 header, or 1.4 when classes > 31), copc (LAS 1.4 point format 6/7 octree built in bounded memory, temp-file spill above 4M points; LAS flags and WKT CRS kept, extra bytes dropped), csv",
                "properties": {
                    "filter": filter_schema(),
                    "max_points": {"type": "integer", "minimum": 1, "description": "Decimate to about this many points (uniform stride). csv default 1000000; las/laz default all"},
                    "columns": {"type": "array", "items": {"type": "string"}, "description": "csv columns (default all present)"},
                    "copc_leaf_points": {"type": "integer", "minimum": 10, "default": 100000, "description": "copc: target points per leaf node; sets the octree depth"},
                    "copc_memory_points": {"type": "integer", "minimum": 0, "default": 4000000, "description": "copc: above this many points, octree tiles are spilled to temp files to bound memory"},
                    "out": {"type": "string", "description": "Output path (default: <stem>.<to> in the output directory)"}
                },
                "additionalProperties": false
            }),
            Op::Diff => json!({
                "type": "object",
                "description": "Compares counts, bounds, attributes, attribute stats, classification histogram, header/CRS fields and a grid of point density; renders before/after at the same camera and extent plus a density-change map",
                "properties": {
                    "filter": filter_schema(),
                    "views": views_schema(&["top"]),
                    "color_by": color_schema(),
                    "up_axis": up_schema(),
                    "width": {"type": "integer", "minimum": 200, "maximum": 8000, "default": 1600},
                    "grid": {"type": "integer", "minimum": 4, "maximum": 256, "default": 64, "description": "Cells per side of the XY density-change grid"},
                    "max_points": {"type": "integer", "minimum": 1, "default": ops::DEFAULT_RENDER_POINTS / 2, "description": "Points rendered per side"},
                    "max_scan_points": max_scan
                },
                "additionalProperties": false
            }),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::inspect(self.kind, ctx, path, args)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::query(self.kind, ctx, path, args)
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::render(self.kind, ctx, path, args)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        ops::convert(self.kind, ctx, path, to, args)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        // The other side may be any point-cloud format (e.g. an E57 scan against its LAZ export).
        let kind_b = detect_kind(b).unwrap_or(self.kind);
        ops::diff(self.kind, kind_b, ctx, a, b, args)
    }
}

fn detect_kind(path: &Path) -> Option<Kind> {
    let head = formats::read_head(path).ok()?;
    if copc::is_copc(&head) {
        return Some(Kind::Copc);
    }
    if head.starts_with(b"LASF") {
        return Some(Kind::Las);
    }
    if head.starts_with(b"ASTM-E57") {
        return Some(Kind::E57);
    }
    if sniff_ply(&head) > 0 {
        return Some(Kind::Ply);
    }
    if sniff_pcd(&head) > 0 {
        return Some(Kind::Pcd);
    }
    if text::sniff(Kind::Pts, &head) > 0 {
        return Some(Kind::Pts);
    }
    if text::sniff(Kind::Xyz, &head) > 0 {
        return Some(Kind::Xyz);
    }
    None
}
