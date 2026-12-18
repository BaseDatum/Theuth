//! Mechanical CAD and mesh formats: STEP (AP203/AP214/AP242, `.stpz` gzip), glTF/GLB, OBJ, STL, 3MF, and the
//! imported scene formats: PLY meshes, OFF, 3DS, AMF, COLLADA, FBX, USD (usda/usdc/usdz), VRML97 / X3D classic
//! (`.wrl`, `.wrz`, `.x3dv`, `.x3dvz`) and X3D XML (`.x3d`, `.x3dz`).
//!
//! STEP is tessellated by `stepmesh` (closed solids in millimetres, assembly placements applied); its header,
//! units and product structure are read from the Part 21 exchange directly. Every format loads into a Z-up
//! [`model::Scene`] of named parts, so measurement, rendering, conversion and diff are shared. Imported formats
//! keep geometry, material colour and the node hierarchy (flattened into world-space parts); skinning,
//! animation, scripts and USD variants beyond the default selection are out of scope.

mod amf;
mod dae;
mod fbx;
mod import;
mod meshio;
mod model;
mod off;
mod ply;
mod step;
mod stepgeom;
mod tds;
mod usd;
mod vrml;
mod vtk;
mod vtkzlib;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{Map, Value, json};

use model::{Part, Scene, Stats, palette, part_keys, r, r3, stats};

pub fn register(reg: &mut Registry) {
    for k in ALL_KINDS {
        reg.add(Box::new(Mech(k)));
    }
    reg.add(Box::new(vtk::VtkFormat));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Step,
    Gltf,
    Obj,
    Stl,
    ThreeMf,
    PlyMesh,
    Off,
    ThreeDs,
    Amf,
    Dae,
    Fbx,
    Usd,
    Vrml,
    X3d,
}

const ALL_KINDS: [Kind; 14] = [
    Kind::Step,
    Kind::Gltf,
    Kind::Obj,
    Kind::Stl,
    Kind::ThreeMf,
    Kind::PlyMesh,
    Kind::Off,
    Kind::ThreeDs,
    Kind::Amf,
    Kind::Dae,
    Kind::Fbx,
    Kind::Usd,
    Kind::Vrml,
    Kind::X3d,
];

struct Mech(Kind);

const OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];
const CONVERT_TO: &[&str] = &["glb", "stl", "obj", "3mf", "csv", "png"];

static STEP: FormatInfo = FormatInfo {
    id: "step",
    name: "STEP (ISO 10303-21: AP203, AP214, AP242)",
    family: "mech",
    extensions: &["step", "stp", "stpz", "p21"],
    used_for: "CAD exchange of B-rep parts and assemblies: header/authoring system, units, product tree, tessellated volumes, areas and bounding boxes, renders and mesh export",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static GLTF: FormatInfo = FormatInfo {
    id: "gltf",
    name: "glTF 2.0 / GLB",
    family: "mech",
    extensions: &["gltf", "glb"],
    used_for: "3D scenes and meshes: nodes, materials, triangle counts, bounds, watertightness, renders, conversion to STL/OBJ/3MF",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static OBJ: FormatInfo = FormatInfo {
    id: "obj",
    name: "Wavefront OBJ",
    family: "mech",
    extensions: &["obj"],
    used_for: "Polygon meshes with MTL materials: objects, counts, bounds, measurements, renders and conversion",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static STL: FormatInfo = FormatInfo {
    id: "stl",
    name: "STL (ASCII and binary)",
    family: "mech",
    extensions: &["stl"],
    used_for: "3D-printing and CAD triangle meshes: triangle count, bounds, watertight/manifold check, volume, renders and conversion",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static THREEMF: FormatInfo = FormatInfo {
    id: "3mf",
    name: "3MF (3D Manufacturing Format)",
    family: "mech",
    extensions: &["3mf"],
    used_for: "Additive-manufacturing packages: build items, objects, components, materials, units, measurements, renders and conversion",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static PLY_MESH: FormatInfo = FormatInfo {
    id: "ply-mesh",
    name: "PLY (Polygon File Format / Stanford) mesh",
    family: "mech",
    extensions: &["ply"],
    used_for: "PLY files with faces (scans, photogrammetry, Stanford models): triangle counts, bounds, watertightness, vertex colours, renders and conversion; vertex-only PLY is the `ply` point cloud",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static OFF: FormatInfo = FormatInfo {
    id: "off",
    name: "OFF (Object File Format)",
    family: "mech",
    extensions: &["off"],
    used_for: "Geomview / computational-geometry polygon meshes (OFF, COFF, NOFF, ...): counts, bounds, measurements, renders and conversion",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static THREEDS: FormatInfo = FormatInfo {
    id: "3ds",
    name: "3D Studio (.3ds)",
    family: "mech",
    extensions: &["3ds"],
    used_for: "Legacy 3ds Max / 3D Studio scenes: named objects, triangle meshes, local transforms, material colours, renders and conversion",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static AMF: FormatInfo = FormatInfo {
    id: "amf",
    name: "AMF (Additive Manufacturing File Format, ISO/ASTM 52915)",
    family: "mech",
    extensions: &["amf"],
    used_for: "3D-printing packages (plain or zipped XML): objects, volumes, materials, units, constellations, measurements, renders and conversion",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static DAE: FormatInfo = FormatInfo {
    id: "dae",
    name: "COLLADA (.dae)",
    family: "mech",
    extensions: &["dae"],
    used_for: "COLLADA scenes: node hierarchy, geometries, materials, unit and up-axis, triangle counts, bounds, renders and conversion to GLB/STL/OBJ",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static FBX: FormatInfo = FormatInfo {
    id: "fbx",
    name: "Autodesk FBX (binary and ASCII)",
    family: "mech",
    extensions: &["fbx"],
    used_for: "FBX scenes from DCC tools and game engines: models, meshes, materials, unit scale and up-axis, bounds, renders and conversion (no skinning/animation)",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static USD: FormatInfo = FormatInfo {
    id: "usd",
    name: "Universal Scene Description (usda, usdc, usdz)",
    family: "mech",
    extensions: &["usd", "usda", "usdc", "usdz"],
    used_for: "OpenUSD stages and USDZ packages: prim hierarchy, meshes and gprims, display colours, metersPerUnit and upAxis, renders and conversion (composition resolved; no skinning/animation)",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static VRML: FormatInfo = FormatInfo {
    id: "vrml",
    name: "VRML97 / X3D classic encoding (.wrl, .wrz, .x3dv, .x3dvz)",
    family: "mech",
    extensions: &["wrl", "vrml", "wrz", "x3dv", "x3dvz"],
    used_for: "VRML and X3D classic-encoding scenes (plain or gzipped): Transform hierarchy, IndexedFaceSet/IndexedTriangleSet and primitive shapes, material colours, renders and conversion (scripts, PROTOs and routes ignored)",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static X3D: FormatInfo = FormatInfo {
    id: "x3d",
    name: "X3D XML encoding (.x3d, .x3dz)",
    family: "mech",
    extensions: &["x3d", "x3dz"],
    used_for: "X3D XML scenes (plain or gzipped): Transform hierarchy, IndexedFaceSet/IndexedTriangleSet and primitive shapes, material colours, renders and conversion (scripts, PROTOs and routes ignored)",
    ops: OPS,
    convert_to: CONVERT_TO,
};

// ---------------- loading ----------------

struct Loaded {
    scene: Scene,
    meta: Map<String, Value>,
    truncated: bool,
}

fn obj_y_up(args: &Value) -> bool {
    args.get("y_up").and_then(Value::as_bool).unwrap_or(true)
}

impl Mech {
    /// `tessellate=false` (STEP only) skips meshing; `require_mesh` turns a meshing failure into an error.
    fn load(
        &self,
        ctx: &Ctx,
        path: &Path,
        args: &Value,
        tessellate: bool,
        require_mesh: bool,
    ) -> Result<Loaded, FmtError> {
        match self.0 {
            Kind::Step => {
                let bytes = step::read_bytes(path)?;
                let x = step::parse(&bytes)?;
                let (mut meta, truncated) = step::overview(&bytes, &x, ctx.max_rows);
                let size = step::size_mm(&x);
                drop(x);
                let mut scene = Scene {
                    parts: Vec::new(),
                    units: "mm",
                };
                if tessellate {
                    let opts = step::MeshOpts::from_args(args, size)?;
                    match step::mesh(&bytes, &opts, ctx) {
                        Ok(s) => scene = s,
                        Err(e)
                            if !require_mesh
                                && !matches!(e, FmtError::Timeout | FmtError::Args(_)) =>
                        {
                            meta.insert("mesh_error".into(), json!(e.to_string()));
                        }
                        Err(e) => return Err(e),
                    }
                    meta.insert(
                        "tessellation".into(),
                        json!({"linear_deflection_mm": opts.linear_deflection, "angular_deflection_rad": opts.angular_deflection,
                               "max_boundary_gap_mm": opts.max_boundary_gap}),
                    );
                }
                Ok(Loaded {
                    scene,
                    meta,
                    truncated,
                })
            }
            Kind::Gltf => {
                let (scene, info) = meshio::load_gltf(path, ctx)?;
                Ok(Loaded {
                    scene,
                    meta: info.meta,
                    truncated: false,
                })
            }
            Kind::Obj => {
                let (scene, meta) = meshio::load_obj(path, ctx, obj_y_up(args))?;
                Ok(Loaded {
                    scene,
                    meta,
                    truncated: false,
                })
            }
            Kind::Stl => {
                let (scene, meta) = meshio::load_stl(path, ctx)?;
                Ok(Loaded {
                    scene,
                    meta,
                    truncated: false,
                })
            }
            Kind::ThreeMf => {
                let (scene, meta) = meshio::load_3mf(path, ctx)?;
                Ok(Loaded {
                    scene,
                    meta,
                    truncated: false,
                })
            }
            k => {
                let (scene, meta) = match k {
                    Kind::PlyMesh => ply::load(path, ctx)?,
                    Kind::Off => off::load(path, ctx)?,
                    Kind::ThreeDs => tds::load(path, ctx)?,
                    Kind::Amf => amf::load(path, ctx)?,
                    Kind::Dae => dae::load(path, ctx)?,
                    Kind::Fbx => fbx::load(path, ctx)?,
                    Kind::Usd => usd::load(path, ctx)?,
                    Kind::Vrml => vrml::load_classic(path, ctx)?,
                    Kind::X3d => vrml::load_xml(path, ctx)?,
                    Kind::Step | Kind::Gltf | Kind::Obj | Kind::Stl | Kind::ThreeMf => {
                        unreachable!("handled above")
                    }
                };
                Ok(Loaded {
                    scene,
                    meta,
                    truncated: false,
                })
            }
        }
    }
}

// ---------------- shared helpers ----------------

fn select<'a>(scene: &'a Scene, args: &Value) -> Result<Vec<(String, &'a Part)>, FmtError> {
    let keys = part_keys(&scene.parts);
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let exact = args.get("exact").and_then(Value::as_bool).unwrap_or(false);
    let sel: Vec<(String, &Part)> = keys
        .into_iter()
        .zip(scene.parts.iter())
        .filter(|(k, p)| match &name {
            None => true,
            Some(n) if exact => p.name.to_lowercase() == *n || k.to_lowercase() == *n,
            Some(n) => k.to_lowercase().contains(n.as_str()),
        })
        .collect();
    if sel.is_empty() && name.is_some() {
        let names: BTreeSet<&str> = scene
            .parts
            .iter()
            .map(|p| p.name.as_str())
            .take(50)
            .collect();
        return Err(FmtError::Args(format!(
            "no part matches name {:?}; parts include {names:?}",
            name.unwrap_or_default()
        )));
    }
    Ok(sel)
}

fn colors(parts: &[&Part], color_by: &str) -> Vec<[f32; 4]> {
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| match color_by {
            "part" => palette(i),
            _ => p.color.unwrap_or_else(|| palette(i)),
        })
        .collect()
}

/// Metres per scene unit, for glTF output.
fn metres_per_unit(units: &str) -> f32 {
    match units {
        "mm" => 0.001,
        "inch" => 0.0254,
        _ => 1.0,
    }
}

/// Meshes for `formats::mesh`; `flat` unwelds every triangle with its face normal (crisp CAD edges).
fn to_meshes(
    parts: &[&Part],
    cols: &[[f32; 4]],
    scale: f32,
    flat: bool,
) -> Vec<formats::mesh::Mesh> {
    parts
        .iter()
        .zip(cols)
        .map(|(p, c)| {
            let pos = |i: u32| p.positions[i as usize].map(|v| v as f32 * scale);
            if flat {
                let mut positions = Vec::with_capacity(p.triangles.len() * 3);
                let mut normals = Vec::with_capacity(p.triangles.len() * 3);
                for t in &p.triangles {
                    let v = t.map(pos);
                    let a = formats_sub(v[1], v[0]);
                    let b = formats_sub(v[2], v[0]);
                    let n = [
                        a[1] * b[2] - a[2] * b[1],
                        a[2] * b[0] - a[0] * b[2],
                        a[0] * b[1] - a[1] * b[0],
                    ];
                    let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                    let n = if l > 0.0 {
                        n.map(|x| x / l)
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    positions.extend_from_slice(&v);
                    normals.extend_from_slice(&[n, n, n]);
                }
                formats::mesh::Mesh {
                    name: p.name.clone(),
                    positions,
                    normals: Some(normals),
                    indices: Vec::new(),
                    color: Some(*c),
                }
            } else {
                formats::mesh::Mesh {
                    name: p.name.clone(),
                    positions: (0..p.positions.len() as u32).map(pos).collect(),
                    normals: None,
                    indices: p.triangles.iter().flatten().copied().collect(),
                    color: Some(*c),
                }
            }
        })
        .collect()
}

fn formats_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Up to this many triangles, GLB output gets flat (unwelded) normals.
const FLAT_GLB_LIMIT: usize = 3_000_000;

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model")
        .to_string()
}

fn width(args: &Value) -> u32 {
    args.get("width")
        .and_then(Value::as_u64)
        .map(|w| w.clamp(200, 4096) as u32)
        .unwrap_or(1600)
}

fn views(args: &Value) -> Result<Vec<String>, FmtError> {
    let all = ["iso", "top", "front", "right"];
    let v = match args.get("view") {
        None | Some(Value::Null) => vec!["iso".to_string()],
        Some(Value::String(s)) if s == "all" => all.iter().map(|s| s.to_string()).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(_) => {
            return Err(FmtError::Args(
                "view must be a string or an array of strings".into(),
            ));
        }
    };
    for s in &v {
        if !all.contains(&s.as_str()) {
            return Err(FmtError::Args(format!(
                "unknown view {s:?}; use iso, top, front, right or all"
            )));
        }
    }
    Ok(v)
}

fn part_row(key: &str, p: &Part, s: &Stats, count: Option<usize>) -> Value {
    let mut o = json!({"key": key, "name": p.name});
    if let Some(c) = count {
        o["instances"] = json!(c);
    }
    if let Some(m) = &p.material {
        o["material"] = json!(m);
    }
    if let (Value::Object(o), Value::Object(st)) = (&mut o, s.to_json()) {
        o.extend(st);
    }
    o
}

const CSV_HEADERS: [&str; 20] = [
    "key",
    "name",
    "instances",
    "material",
    "vertices",
    "triangles",
    "min_x",
    "min_y",
    "min_z",
    "max_x",
    "max_y",
    "max_z",
    "size_x",
    "size_y",
    "size_z",
    "surface_area",
    "volume",
    "centroid_x",
    "centroid_y",
    "centroid_z",
];

fn csv_row(v: &Value) -> Vec<String> {
    let s = |k: &str| match v.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(x) => x.to_string(),
    };
    let a = |k: &str, i: usize| {
        v.get(k)
            .and_then(|x| x.get(i))
            .map(|x| x.to_string())
            .unwrap_or_default()
    };
    vec![
        s("key"),
        s("name"),
        s("instances"),
        s("material"),
        s("vertices"),
        s("triangles"),
        a("bbox_min", 0),
        a("bbox_min", 1),
        a("bbox_min", 2),
        a("bbox_max", 0),
        a("bbox_max", 1),
        a("bbox_max", 2),
        a("size", 0),
        a("size", 1),
        a("size", 2),
        s("surface_area"),
        s("volume"),
        a("centroid", 0),
        a("centroid", 1),
        a("centroid", 2),
    ]
}

fn write_rows_csv(rows: &[Value], out: &Path) -> Result<(), FmtError> {
    let headers: Vec<String> = CSV_HEADERS.iter().map(|s| s.to_string()).collect();
    let rows: Vec<Vec<String>> = rows.iter().map(csv_row).collect();
    formats::table::write_csv(&headers, &rows, out)
}

fn units_label(units: &str) -> Value {
    let (len, area, vol) = match units {
        "mm" => ("mm", "mm²", "mm³"),
        "m" => ("m", "m²", "m³"),
        "inch" => ("in", "in²", "in³"),
        _ => ("file units", "file units²", "file units³"),
    };
    json!({"length": len, "area": area, "volume": vol})
}

/// Per-part rows: one per part, or grouped by name (instances counted, measurements of one instance).
fn rows(sel: &[(String, &Part)], group_by_name: bool, ctx: &Ctx) -> Result<Vec<Value>, FmtError> {
    let mut out = Vec::new();
    if group_by_name {
        let mut groups: BTreeMap<&str, Vec<&Part>> = BTreeMap::new();
        let mut order = Vec::new();
        for (_, p) in sel {
            let e = groups.entry(p.name.as_str()).or_default();
            if e.is_empty() {
                order.push(p.name.as_str());
            }
            e.push(p);
        }
        for name in order {
            ctx.check_deadline()?;
            let g = &groups[name];
            let s = stats(&[g[0]]);
            out.push(part_row(name, g[0], &s, Some(g.len())));
        }
    } else {
        for (k, p) in sel {
            ctx.check_deadline()?;
            out.push(part_row(k, p, &stats(&[p]), None));
        }
    }
    Ok(out)
}

// ---------------- schemas ----------------

fn props(extra: Value, step_mesh: bool) -> Value {
    let mut p = Map::new();
    if step_mesh && let Value::Object(m) = step::mesh_schema() {
        p.extend(m);
    }
    p.insert("y_up".into(), json!({"type": "boolean", "default": true,
        "description": "OBJ only: the file is Y-up (the OBJ convention) and is rotated to Z-up. false = use coordinates as stored."}));
    if let Value::Object(m) = extra {
        p.extend(m);
    }
    json!({"type": "object", "additionalProperties": false, "properties": p})
}

fn name_filter() -> Value {
    json!({
        "name": {"type": "string", "description": "Only parts whose name (or key, e.g. 'bolt#3' for the 3rd instance) contains this text, case-insensitive."},
        "exact": {"type": "boolean", "default": false, "description": "Match `name` exactly instead of as a substring."}
    })
}

fn render_props() -> Value {
    json!({
        "view": {"description": "Camera: iso (default), top (looking down -Z), front (along +Y), right (along -X), all, or an array of these.",
            "oneOf": [{"type": "string", "enum": ["iso", "top", "front", "right", "all"]},
                      {"type": "array", "items": {"type": "string", "enum": ["iso", "top", "front", "right"]}}]},
        "width": {"type": "integer", "minimum": 200, "maximum": 4096, "default": 1600, "description": "PNG width in pixels."},
        "color_by": {"type": "string", "enum": ["file", "part"], "default": "file",
            "description": "file: the file's own colours (STEP presentation styles, glTF/OBJ/3MF materials), parts without one get a distinct palette colour; part: a distinct palette colour per part. 'material' is accepted as an alias of 'file'."}
    })
}

fn merge(a: Value, b: Value) -> Value {
    let mut m = match a {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if let Value::Object(b) = b {
        m.extend(b);
    }
    Value::Object(m)
}

// ---------------- the Format impl ----------------

impl Format for Mech {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            Kind::Step => &STEP,
            Kind::Gltf => &GLTF,
            Kind::Obj => &OBJ,
            Kind::Stl => &STL,
            Kind::ThreeMf => &THREEMF,
            Kind::PlyMesh => &PLY_MESH,
            Kind::Off => &OFF,
            Kind::ThreeDs => &THREEDS,
            Kind::Amf => &AMF,
            Kind::Dae => &DAE,
            Kind::Fbx => &FBX,
            Kind::Usd => &USD,
            Kind::Vrml => &VRML,
            Kind::X3d => &X3D,
        }
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        match self.0 {
            Kind::Step => {
                if step::sniff(head) {
                    100
                } else if head.starts_with(&[0x1f, 0x8b]) && matches!(ext.as_str(), "stpz" | "gz") {
                    90
                } else if matches!(ext.as_str(), "step" | "stp" | "stpz") {
                    30
                } else {
                    0
                }
            }
            Kind::Gltf => {
                if head.starts_with(b"glTF") {
                    100
                } else if ext == "gltf" && String::from_utf8_lossy(head).contains("\"asset\"") {
                    95
                } else if ext == "gltf" || ext == "glb" {
                    30
                } else {
                    0
                }
            }
            Kind::Stl => {
                let s = meshio::sniff_stl(path, head);
                if s > 0 || ext != "stl" { s } else { 30 }
            }
            Kind::Obj => {
                let t = String::from_utf8_lossy(head);
                let hits = t
                    .lines()
                    .filter(|l| {
                        l.starts_with("v ") || l.starts_with("f ") || l.starts_with("mtllib ")
                    })
                    .count();
                match (ext == "obj", hits > 0) {
                    (true, true) => 95,
                    (true, false) => 40,
                    (false, true) if hits > 10 => 20,
                    _ => 0,
                }
            }
            Kind::ThreeMf => {
                if ext == "3mf" && head.starts_with(b"PK") {
                    95
                } else if head.starts_with(b"PK")
                    && String::from_utf8_lossy(head).contains("3D/3dmodel.model")
                {
                    80
                } else {
                    0
                }
            }
            Kind::PlyMesh => ply::sniff(head),
            Kind::Off => off::sniff(head),
            Kind::ThreeDs => tds::sniff(path, head),
            Kind::Amf => amf::sniff(path, head),
            Kind::Dae => dae::sniff(head),
            Kind::Fbx => fbx::sniff(head),
            Kind::Usd => usd::sniff(head),
            Kind::Vrml => vrml::sniff_classic(path, head),
            Kind::X3d => vrml::sniff_xml(path, head),
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let step = self.0 == Kind::Step;
        match op {
            Op::Inspect => props(
                json!({
                    "tessellate": {"type": "boolean", "default": true,
                        "description": "STEP only: mesh the solids to report triangle counts, bounding box, volume and watertightness (slower on big assemblies). false = header, units and product tree only."},
                    "parts": {"type": "boolean", "default": true, "description": "Include the per-part table (capped at max_rows)."}
                }),
                step,
            ),
            Op::Query => props(
                merge(
                    name_filter(),
                    json!({
                        "group_by": {"type": "string", "enum": ["part", "name", "total"], "default": "part",
                            "description": "part: one row per placed part/instance; name: one row per distinct part name with an instance count; total: one row measuring the whole selection together."},
                        "sort_by": {"type": "string", "enum": ["file", "name", "volume", "surface_area", "triangles", "size"], "default": "file",
                            "description": "Row order; numeric keys sort descending ('size' = bbox diagonal)."},
                        "csv": {"type": "boolean", "default": false, "description": "Also write the rows as CSV (always written above 50 rows)."}
                    }),
                ),
                step,
            ),
            Op::Render => props(
                merge(
                    merge(render_props(), name_filter()),
                    json!({"glb": {"type": "boolean", "default": true, "description": "Also write a GLB (metres, Y-up) of the rendered parts."}}),
                ),
                step,
            ),
            Op::Convert => props(
                merge(
                    name_filter(),
                    merge(
                        render_props(),
                        json!({"to_note": {"type": "string", "description": "Targets: glb (metres, Y-up, coloured parts), stl (binary, all parts merged, Z-up), obj (+ .mtl, Y-up), 3mf (mm when the source is mm), csv (parts table), png (same as render)."}}),
                    ),
                ),
                step,
            ),
            Op::Diff => props(
                merge(
                    render_props(),
                    json!({
                        "rel_tol": {"type": "number", "minimum": 0, "default": 1e-6,
                            "description": "Relative tolerance (of the model's bbox diagonal for lengths, of the value for areas/volumes) below which a part counts as unchanged."},
                        "images": {"type": "boolean", "default": true, "description": "Write before/after PNGs at one shared camera."}
                    }),
                ),
                step,
            ),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let tess = args
            .get("tessellate")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let l = self.load(ctx, path, args, tess, false)?;
        let mut summary = Map::new();
        summary.insert("format".into(), json!(self.info().id));
        summary.insert("file".into(), json!(path.display().to_string()));
        summary.insert("file_bytes".into(), json!(std::fs::metadata(path)?.len()));
        summary.insert("units".into(), units_label(l.scene.units));
        summary.extend(l.meta);
        let mut truncated = l.truncated;
        if !(self.0 == Kind::Step && !tess) {
            let all: Vec<&Part> = l.scene.parts.iter().collect();
            let total = stats(&all);
            summary.insert("part_count".into(), json!(l.scene.parts.len()));
            let distinct: BTreeSet<&str> = l.scene.parts.iter().map(|p| p.name.as_str()).collect();
            summary.insert("distinct_part_names".into(), json!(distinct.len()));
            summary.insert(
                "totals".into(),
                merge(
                    total.to_json(),
                    json!({"volume_sum_of_closed_parts": r(l.scene.parts.iter().filter_map(|p| stats(&[p]).volume).sum::<f64>())}),
                ),
            );
            if args.get("parts").and_then(Value::as_bool).unwrap_or(true) {
                let sel: Vec<(String, &Part)> = part_keys(&l.scene.parts)
                    .into_iter()
                    .zip(l.scene.parts.iter())
                    .collect();
                let cap = ctx.max_rows.min(sel.len());
                truncated |= sel.len() > cap;
                let mut parts = Vec::new();
                for (k, p) in &sel[..cap] {
                    ctx.check_deadline()?;
                    let s = stats(&[p]);
                    let mut row = json!({"key": k, "triangles": s.triangles,
                        "bbox_min": s.bbox.map(|b| r3(b.0)), "bbox_max": s.bbox.map(|b| r3(b.1)),
                        "watertight": s.topology.watertight() && s.triangles > 0, "volume": s.volume.map(r)});
                    if let Some(m) = &p.material {
                        row["material"] = json!(m);
                    }
                    if let Some(c) = p.color {
                        row["color"] = json!(hex(c));
                    }
                    parts.push(row);
                }
                summary.insert("parts".into(), Value::Array(parts));
            }
        }
        Ok(OpResult {
            summary: Value::Object(summary),
            outputs: Vec::new(),
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let l = self.load(ctx, path, args, true, true)?;
        let sel = select(&l.scene, args)?;
        let group_by = args
            .get("group_by")
            .and_then(Value::as_str)
            .unwrap_or("part");
        let mut rows = match group_by {
            "part" => rows(&sel, false, ctx)?,
            "name" => rows(&sel, true, ctx)?,
            "total" => {
                let parts: Vec<&Part> = sel.iter().map(|(_, p)| *p).collect();
                let s = stats(&parts);
                let mut row = merge(
                    json!({"key": "total", "name": format!("{} parts", parts.len()), "instances": parts.len()}),
                    s.to_json(),
                );
                row["volume_sum_of_closed_parts"] = json!(r(parts
                    .iter()
                    .filter_map(|p| stats(&[p]).volume)
                    .sum::<f64>()));
                vec![row]
            }
            other => {
                return Err(FmtError::Args(format!(
                    "group_by {other:?}: use part, name or total"
                )));
            }
        };
        let num = |v: &Value, k: &str| -> f64 {
            if k == "size" {
                let s = v.get("size").and_then(Value::as_array);
                return s
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_f64)
                            .map(|x| x * x)
                            .sum::<f64>()
                            .sqrt()
                    })
                    .unwrap_or(0.0);
            }
            v.get(k)
                .and_then(Value::as_f64)
                .unwrap_or(f64::NEG_INFINITY)
        };
        match args
            .get("sort_by")
            .and_then(Value::as_str)
            .unwrap_or("file")
        {
            "file" => {}
            "name" => rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str())),
            k @ ("volume" | "surface_area" | "triangles" | "size") => rows.sort_by(|a, b| {
                num(b, k)
                    .partial_cmp(&num(a, k))
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            other => return Err(FmtError::Args(format!("unknown sort_by {other:?}"))),
        }
        let mut outputs = Vec::new();
        if rows.len() > 50 || args.get("csv").and_then(Value::as_bool).unwrap_or(false) {
            let out = ctx.out_path(&format!("{}-parts", stem(path)), "csv");
            write_rows_csv(&rows, &out)?;
            outputs.push(Output::file(out));
        }
        let total_rows = rows.len();
        let truncated = rows.len() > ctx.max_rows;
        rows.truncate(ctx.max_rows);
        Ok(OpResult {
            summary: json!({"units": units_label(l.scene.units), "rows_total": total_rows, "rows": rows}),
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let l = self.load(ctx, path, args, true, true)?;
        let sel = select(&l.scene, args)?;
        let parts: Vec<&Part> = sel.iter().map(|(_, p)| *p).collect();
        let cols = colors(
            &parts,
            args.get("color_by")
                .and_then(Value::as_str)
                .unwrap_or("file"),
        );
        let mut outputs = Vec::new();
        let w = width(args);
        let base = stem(path);
        let meshes = to_meshes(&parts, &cols, 1.0, false);
        for v in views(args)? {
            ctx.check_deadline()?;
            let out = ctx.out_path(&format!("{base}-{v}"), "png");
            formats::mesh::render_png(&meshes, &out, &v, w)?;
            outputs.push(Output::file(out).with_role(v));
        }
        drop(meshes);
        if args.get("glb").and_then(Value::as_bool).unwrap_or(true) {
            let tris: usize = parts.iter().map(|p| p.triangles.len()).sum();
            let out = ctx.out_path(&base, "glb");
            formats::mesh::write_glb(
                &to_meshes(
                    &parts,
                    &cols,
                    metres_per_unit(l.scene.units),
                    tris <= FLAT_GLB_LIMIT,
                ),
                &out,
            )?;
            outputs.push(Output::file(out));
        }
        let legend: Vec<Value> = sel
            .iter()
            .zip(&cols)
            .take(ctx.max_rows)
            .map(|((k, p), c)| json!({"key": k, "rgb": hex(*c), "from_file": p.color.is_some()}))
            .collect();
        let all: Vec<&Part> = parts.clone();
        let s = stats(&all);
        Ok(OpResult {
            summary: json!({"parts": parts.len(), "triangles": s.triangles, "units": units_label(l.scene.units),
                "bbox_min": s.bbox.map(|b| r3(b.0)), "bbox_max": s.bbox.map(|b| r3(b.1)),
                "axes": "Z-up; top looks down -Z, front along +Y, right along -X", "legend": legend}),
            outputs,
            truncated: sel.len() > ctx.max_rows,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let to = to.trim_start_matches('.').to_ascii_lowercase();
        if to == "png" {
            return self.render(ctx, path, &merge(args.clone(), json!({"glb": false})));
        }
        if !CONVERT_TO.contains(&to.as_str()) {
            return Err(FmtError::Unsupported(format!(
                "convert to {to}; targets: {CONVERT_TO:?}"
            )));
        }
        let l = self.load(ctx, path, args, true, true)?;
        let sel = select(&l.scene, args)?;
        let parts: Vec<&Part> = sel.iter().map(|(_, p)| *p).collect();
        let cols = colors(
            &parts,
            args.get("color_by")
                .and_then(Value::as_str)
                .unwrap_or("file"),
        );
        let base = stem(path);
        let out = ctx.out_path(&base, &to);
        let sub = Scene {
            parts: parts.iter().map(|p| (*p).clone()).collect(),
            units: l.scene.units,
        };
        let mut outputs = Vec::new();
        match to.as_str() {
            "glb" => {
                let tris: usize = parts.iter().map(|p| p.triangles.len()).sum();
                formats::mesh::write_glb(
                    &to_meshes(
                        &parts,
                        &cols,
                        metres_per_unit(l.scene.units),
                        tris <= FLAT_GLB_LIMIT,
                    ),
                    &out,
                )?
            }
            "stl" => meshio::write_stl(&sub, &out)?,
            "obj" => {
                meshio::write_obj(&sub, &out, &cols)?;
                outputs.push(Output::file(out.with_extension("mtl")));
            }
            "3mf" => meshio::write_3mf(&sub, &out)?,
            "csv" => write_rows_csv(&rows(&sel, false, ctx)?, &out)?,
            _ => unreachable!("checked against CONVERT_TO"),
        }
        outputs.insert(0, Output::file(&out));
        Ok(OpResult {
            summary: json!({"to": to, "path": out.display().to_string(), "parts": parts.len(),
                "triangles": parts.iter().map(|p| p.triangles.len()).sum::<usize>(),
                "units": match to.as_str() { "glb" => "m".to_string(), "3mf" if l.scene.units != "m" && l.scene.units != "inch" => "mm".into(), _ => l.scene.units.to_string() }}),
            outputs,
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let la = self.load(ctx, a, args, true, true)?;
        // The second file may be another mesh format: detect it among ours.
        let other = mech_for(b)?;
        let lb = other.load(ctx, b, args, true, true)?;
        let rel_tol = args.get("rel_tol").and_then(Value::as_f64).unwrap_or(1e-6);

        let ka = part_keys(&la.scene.parts);
        let kb = part_keys(&lb.scene.parts);
        let all_a: Vec<&Part> = la.scene.parts.iter().collect();
        let all_b: Vec<&Part> = lb.scene.parts.iter().collect();
        let (ta, tb) = (stats(&all_a), stats(&all_b));
        let diag = |s: &Stats| {
            s.bbox
                .map(|(lo, hi)| {
                    ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2))
                        .sqrt()
                })
                .unwrap_or(0.0)
        };
        let len_tol = rel_tol * diag(&ta).max(diag(&tb)).max(f64::MIN_POSITIVE);

        let map_b: BTreeMap<&str, &Part> = kb
            .iter()
            .map(String::as_str)
            .zip(lb.scene.parts.iter())
            .collect();
        let set_a: BTreeSet<&str> = ka.iter().map(String::as_str).collect();
        let map_a: BTreeMap<&str, &Part> = ka
            .iter()
            .map(String::as_str)
            .zip(la.scene.parts.iter())
            .collect();
        let mut removed: Vec<&str> = ka
            .iter()
            .map(String::as_str)
            .filter(|k| !map_b.contains_key(k))
            .collect();
        let mut added: Vec<&str> = kb
            .iter()
            .map(String::as_str)
            .filter(|k| !set_a.contains(k))
            .collect();
        // Matched by key; leftovers of equal count are paired in file order as renames.
        let mut pairs: Vec<(&str, &str)> = ka
            .iter()
            .map(String::as_str)
            .filter(|k| map_b.contains_key(k))
            .map(|k| (k, k))
            .collect();
        let renamed = !removed.is_empty() && removed.len() == added.len();
        if renamed {
            pairs.extend(removed.iter().copied().zip(added.iter().copied()));
        }
        let mut changed = Vec::new();
        let mut renames = Vec::new();
        let mut unchanged = 0usize;
        for &(k, kb_) in &pairs {
            ctx.check_deadline()?;
            let (pa, pb) = (map_a[k], map_b[kb_]);
            let (sa, sb) = (stats(&[pa]), stats(&[pb]));
            let mut d = Map::new();
            if k != kb_ {
                renames.push(json!({"before": k, "after": kb_}));
                d.insert("renamed_to".into(), json!(kb_));
            }
            if sa.triangles != sb.triangles {
                d.insert("triangles".into(), json!({"before": sa.triangles, "after": sb.triangles, "delta": sb.triangles as i64 - sa.triangles as i64}));
            }
            if let (Some((alo, ahi)), Some((blo, bhi))) = (sa.bbox, sb.bbox) {
                let moved = (0..3).any(|i| {
                    (alo[i] - blo[i]).abs() > len_tol || (ahi[i] - bhi[i]).abs() > len_tol
                });
                if moved {
                    d.insert(
                        "bbox".into(),
                        json!({"before": [r3(alo), r3(ahi)], "after": [r3(blo), r3(bhi)],
                        "size_delta": r3([0, 1, 2].map(|i| (bhi[i] - blo[i]) - (ahi[i] - alo[i]))),
                        "min_shift": r3([0, 1, 2].map(|i| blo[i] - alo[i]))}),
                    );
                }
            }
            let rel = |x: f64, y: f64| {
                (x - y).abs() > rel_tol * x.abs().max(y.abs()).max(f64::MIN_POSITIVE)
            };
            match (sa.volume, sb.volume) {
                (Some(va), Some(vb)) if rel(va, vb) => {
                    d.insert("volume".into(), json!({"before": r(va), "after": r(vb), "delta": r(vb - va), "percent": r((vb - va) / va * 100.0)}));
                }
                (Some(_), None) | (None, Some(_)) => {
                    d.insert("volume".into(), json!({"before": sa.volume.map(r), "after": sb.volume.map(r), "note": "one side is not closed"}));
                }
                _ => {}
            }
            if rel(sa.area, sb.area) {
                d.insert("surface_area".into(), json!({"before": r(sa.area), "after": r(sb.area), "delta": r(sb.area - sa.area)}));
            }
            if d.is_empty() || (d.len() == 1 && d.contains_key("renamed_to")) {
                unchanged += 1;
            } else {
                d.insert("key".into(), json!(k));
                changed.push(Value::Object(d));
            }
        }
        if renamed {
            removed.clear();
            added.clear();
        }
        let mut summary = Map::new();
        summary.insert(
            "units".into(),
            json!({"before": units_label(la.scene.units), "after": units_label(lb.scene.units)}),
        );
        summary.insert("renamed".into(), Value::Array(renames));
        summary.insert("parts".into(), json!({"before": la.scene.parts.len(), "after": lb.scene.parts.len(),
            "added": added.len(), "removed": removed.len(), "changed": changed.len(), "unchanged": unchanged}));
        summary.insert("totals".into(), json!({
            "triangles": {"before": ta.triangles, "after": tb.triangles},
            "bbox": {"before": ta.bbox.map(|b| [r3(b.0), r3(b.1)]), "after": tb.bbox.map(|b| [r3(b.0), r3(b.1)])},
            "surface_area": {"before": r(ta.area), "after": r(tb.area)},
            "volume_sum_of_closed_parts": {
                "before": r(all_a.iter().filter_map(|p| stats(&[p]).volume).sum::<f64>()),
                "after": r(all_b.iter().filter_map(|p| stats(&[p]).volume).sum::<f64>())},
        }));
        let cap = ctx.max_rows;
        let truncated = added.len() > cap || removed.len() > cap || changed.len() > cap;
        summary.insert(
            "added".into(),
            json!(added.iter().take(cap).collect::<Vec<_>>()),
        );
        summary.insert(
            "removed".into(),
            json!(removed.iter().take(cap).collect::<Vec<_>>()),
        );
        changed.truncate(cap);
        summary.insert("changed".into(), Value::Array(changed));
        // Product-structure and header changes for STEP pairs.
        if let (Some(pa), Some(pb)) = (la.meta.get("products"), lb.meta.get("products")) {
            let names = |v: &Value| -> BTreeMap<String, u64> {
                v.as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| {
                        (
                            p["name"].as_str().unwrap_or("").to_string(),
                            p["instances"].as_u64().unwrap_or(0),
                        )
                    })
                    .collect()
            };
            let (na, nb) = (names(pa), names(pb));
            let prod_added: Vec<&String> = nb.keys().filter(|k| !na.contains_key(*k)).collect();
            let prod_removed: Vec<&String> = na.keys().filter(|k| !nb.contains_key(*k)).collect();
            let count_changed: Vec<Value> = na
                .iter()
                .filter_map(|(k, ca)| {
                    nb.get(k)
                        .filter(|cb| *cb != ca)
                        .map(|cb| json!({"product": k, "before": ca, "after": cb}))
                })
                .collect();
            summary.insert("products".into(), json!({"added": prod_added, "removed": prod_removed, "instance_count_changed": count_changed}));
            let mut hdr = Map::new();
            if let (Some(Value::Object(ha)), Some(Value::Object(hb))) =
                (la.meta.get("header"), lb.meta.get("header"))
            {
                for (k, va) in ha {
                    if hb.get(k) != Some(va) {
                        hdr.insert(k.clone(), json!({"before": va, "after": hb.get(k)}));
                    }
                }
            }
            summary.insert("header_changes".into(), Value::Object(hdr));
        }

        let mut outputs = Vec::new();
        if args.get("images").and_then(Value::as_bool).unwrap_or(true) {
            let w = width(args);
            let view = views(args)?
                .into_iter()
                .next()
                .unwrap_or_else(|| "iso".into());
            // One key -> colour map across both sides so the same part has the same colour.
            let mut key_color: BTreeMap<&str, [f32; 4]> = BTreeMap::new();
            for k in ka.iter().chain(kb.iter()) {
                let n = key_color.len();
                key_color.entry(k.as_str()).or_insert_with(|| palette(n));
            }
            let (lo_a, hi_a) = bbox32(&ta);
            let (lo_b, hi_b) = bbox32(&tb);
            let lo = [0, 1, 2].map(|i| lo_a[i].min(lo_b[i]));
            let hi = [0, 1, 2].map(|i| hi_a[i].max(hi_b[i]));
            let by_part = args.get("color_by").and_then(Value::as_str) == Some("part");
            for (role, keys, parts) in [("before", &ka, &all_a), ("after", &kb, &all_b)] {
                let cols: Vec<[f32; 4]> = keys
                    .iter()
                    .zip(parts.iter())
                    .map(|(k, p)| {
                        if by_part {
                            key_color[k.as_str()]
                        } else {
                            p.color.unwrap_or(key_color[k.as_str()])
                        }
                    })
                    .collect();
                let meshes = to_meshes(parts, &cols, 1.0, false);
                let out = ctx.out_path(
                    &format!("{}-{role}", stem(if role == "before" { a } else { b })),
                    "png",
                );
                let frame = lo
                    .iter()
                    .chain(&hi)
                    .all(|v| v.is_finite())
                    .then_some((lo, hi));
                formats::mesh::render_png_framed(&meshes, &out, &view, w, frame)?;
                outputs.push(Output::file(out).with_role(role));
            }
        }
        Ok(OpResult {
            summary: Value::Object(summary),
            outputs,
            truncated,
        })
    }
}

fn hex(c: [f32; 4]) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
}

fn bbox32(s: &Stats) -> ([f32; 3], [f32; 3]) {
    match s.bbox {
        Some((lo, hi)) => (lo.map(|v| v as f32), hi.map(|v| v as f32)),
        None => ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]),
    }
}

/// The format of this crate that best matches `path`.
fn mech_for(path: &Path) -> Result<Mech, FmtError> {
    let head = formats::read_head(path)?;
    ALL_KINDS
        .into_iter()
        .map(Mech)
        .map(|m| (m.sniff(path, &head), m))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, _)| *s)
        .map(|(_, m)| m)
        .ok_or_else(|| {
            FmtError::Unsupported(format!(
                "{} is not a mesh or scene file this crate reads",
                path.display()
            ))
        })
}
