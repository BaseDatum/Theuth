//! Readers for glTF/GLB, OBJ, STL and 3MF, and writers for STL, OBJ and 3MF.
//!
//! Every reader returns a Z-up scene (glTF and OBJ are Y-up by convention and are rotated).

use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::Path;

use base64::Engine;
use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};

use crate::model::{Part, Scene};

/// Files above this are refused (meshes are loaded whole).
pub const MAX_MESH_FILE: u64 = 2 << 30;

fn y_up_to_z_up(p: [f64; 3]) -> [f64; 3] {
    [p[0], -p[2], p[1]]
}
fn z_up_to_y_up(p: [f64; 3]) -> [f64; 3] {
    [p[0], p[2], -p[1]]
}

fn check_size(path: &Path) -> Result<(), FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_MESH_FILE {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; mesh files above {MAX_MESH_FILE} bytes are not loaded"
        )));
    }
    Ok(())
}

// ---------------- glTF / GLB ----------------

fn mat_mul(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    // Column-major: m[col][row].
    let mut out = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    out
}

fn apply(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f64; 3] {
    let mut o = [0.0f64; 3];
    for (r, v) in o.iter_mut().enumerate() {
        *v = (m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r]) as f64;
    }
    o
}

fn load_buffers(
    doc: &gltf::Document,
    blob: Option<&[u8]>,
    base: &Path,
) -> Result<Vec<Vec<u8>>, FmtError> {
    let mut out = Vec::new();
    for b in doc.buffers() {
        let data = match b.source() {
            gltf::buffer::Source::Bin => blob
                .map(|d| d.to_vec())
                .ok_or_else(|| FmtError::Parse("GLB buffer without a BIN chunk".into()))?,
            gltf::buffer::Source::Uri(uri) => {
                if let Some(rest) = uri.strip_prefix("data:") {
                    let (_, payload) = rest
                        .split_once(";base64,")
                        .ok_or_else(|| FmtError::Parse("data URI buffer is not base64".into()))?;
                    base64::engine::general_purpose::STANDARD
                        .decode(payload)
                        .map_err(|e| FmtError::Parse(format!("buffer data URI: {e}")))?
                } else {
                    let rel = uri.replace("%20", " ");
                    let p = base.join(&rel);
                    std::fs::read(&p).map_err(|e| {
                        FmtError::Parse(format!("external buffer {}: {e}", p.display()))
                    })?
                }
            }
        };
        if data.len() < b.length() {
            return Err(FmtError::Parse(format!(
                "buffer {} is shorter than declared",
                b.index()
            )));
        }
        out.push(data);
    }
    Ok(out)
}

/// glTF details for inspect.
pub struct GltfInfo {
    pub meta: Map<String, Value>,
}

pub fn load_gltf(path: &Path, ctx: &Ctx) -> Result<(Scene, GltfInfo), FmtError> {
    check_size(path)?;
    let bytes = std::fs::read(path)?;
    let g = gltf::Gltf::from_slice(&bytes).map_err(|e| FmtError::Parse(format!("glTF: {e}")))?;
    let base = path.parent().unwrap_or(Path::new("."));
    let buffers = load_buffers(&g.document, g.blob.as_deref(), base)?;
    let doc = &g.document;

    let mut scene = Scene {
        parts: Vec::new(),
        units: "m",
    };
    let mut skipped_modes: HashMap<String, usize> = HashMap::new();
    let identity = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    let roots: Vec<gltf::Node> = match doc.default_scene().or_else(|| doc.scenes().next()) {
        Some(s) => s.nodes().collect(),
        None => {
            // No scene: every node that is nobody's child.
            let mut child = vec![false; doc.nodes().len()];
            for n in doc.nodes() {
                for c in n.children() {
                    child[c.index()] = true;
                }
            }
            doc.nodes().filter(|n| !child[n.index()]).collect()
        }
    };
    let mut stack: Vec<(gltf::Node, [[f32; 4]; 4], usize)> =
        roots.into_iter().map(|n| (n, identity, 0)).collect();
    while let Some((node, parent, depth)) = stack.pop() {
        ctx.check_deadline()?;
        if depth > 128 {
            return Err(FmtError::Parse(
                "node hierarchy deeper than 128 (cycle?)".into(),
            ));
        }
        let world = mat_mul(&parent, &node.transform().matrix());
        if let Some(mesh) = node.mesh() {
            let base_name = node
                .name()
                .or(mesh.name())
                .map(str::to_string)
                .unwrap_or_else(|| format!("mesh {}", mesh.index()));
            let prim_count = mesh.primitives().len();
            for prim in mesh.primitives() {
                let mode = prim.mode();
                let reader = prim.reader(|b| buffers.get(b.index()).map(|v| v.as_slice()));
                let Some(pos) = reader.read_positions() else {
                    continue;
                };
                let positions: Vec<[f64; 3]> =
                    pos.map(|p| y_up_to_z_up(apply(&world, p))).collect();
                let idx: Vec<u32> = match reader.read_indices() {
                    Some(i) => i.into_u32().collect(),
                    None => (0..positions.len() as u32).collect(),
                };
                let mut tris: Vec<[u32; 3]> = match mode {
                    gltf::mesh::Mode::Triangles => idx.as_chunks::<3>().0.to_vec(),
                    gltf::mesh::Mode::TriangleStrip => (2..idx.len())
                        .map(|i| {
                            if i % 2 == 0 {
                                [idx[i - 2], idx[i - 1], idx[i]]
                            } else {
                                [idx[i - 1], idx[i - 2], idx[i]]
                            }
                        })
                        .collect(),
                    gltf::mesh::Mode::TriangleFan => (2..idx.len())
                        .map(|i| [idx[0], idx[i - 1], idx[i]])
                        .collect(),
                    other => {
                        *skipped_modes.entry(format!("{other:?}")).or_default() += 1;
                        continue;
                    }
                };
                tris.retain(|t| t.iter().all(|&i| (i as usize) < positions.len()));
                // A mirroring transform flips the winding.
                let m = world;
                let det = m[0][0] * (m[1][1] * m[2][2] - m[2][1] * m[1][2])
                    - m[1][0] * (m[0][1] * m[2][2] - m[2][1] * m[0][2])
                    + m[2][0] * (m[0][1] * m[1][2] - m[1][1] * m[0][2]);
                if det < 0.0 {
                    for t in &mut tris {
                        t.swap(1, 2);
                    }
                }
                let material = prim.material();
                let color = material.pbr_metallic_roughness().base_color_factor();
                let name = if prim_count > 1 {
                    format!("{base_name}/{}", prim.index())
                } else {
                    base_name.clone()
                };
                scene.parts.push(Part {
                    name,
                    positions,
                    triangles: tris,
                    color: material.index().map(|_| color),
                    material: material
                        .name()
                        .map(str::to_string)
                        .or_else(|| material.index().map(|i| format!("material {i}"))),
                });
            }
        }
        for c in node.children() {
            stack.push((c, world, depth + 1));
        }
    }
    // Keep file order (the stack walks in reverse).
    scene.parts.reverse();

    let mut meta = Map::new();
    let asset = &doc.as_json().asset;
    meta.insert(
        "asset".into(),
        json!({"version": asset.version, "generator": asset.generator, "copyright": asset.copyright}),
    );
    meta.insert(
        "container".into(),
        json!(if g.blob.is_some() || bytes.starts_with(b"glTF") {
            "glb"
        } else {
            "gltf"
        }),
    );
    meta.insert(
        "extensions_used".into(),
        json!(doc.extensions_used().collect::<Vec<_>>()),
    );
    meta.insert(
        "extensions_required".into(),
        json!(doc.extensions_required().collect::<Vec<_>>()),
    );
    meta.insert(
        "counts".into(),
        json!({
            "scenes": doc.scenes().len(), "nodes": doc.nodes().len(), "meshes": doc.meshes().len(),
            "primitives": doc.meshes().map(|m| m.primitives().len()).sum::<usize>(),
            "materials": doc.materials().len(), "textures": doc.textures().len(), "images": doc.images().len(),
            "animations": doc.animations().len(), "skins": doc.skins().len(), "cameras": doc.cameras().len(),
            "buffers": doc.buffers().len(), "accessors": doc.accessors().len(),
        }),
    );
    meta.insert(
        "materials".into(),
        Value::Array(
            doc.materials()
                .map(|m| {
                    let pbr = m.pbr_metallic_roughness();
                    json!({
                        "name": m.name(),
                        "base_color": pbr.base_color_factor(),
                        "metallic": pbr.metallic_factor(),
                        "roughness": pbr.roughness_factor(),
                        "has_base_color_texture": pbr.base_color_texture().is_some(),
                        "double_sided": m.double_sided(),
                        "alpha_mode": format!("{:?}", m.alpha_mode()),
                    })
                })
                .collect(),
        ),
    );
    if !skipped_modes.is_empty() {
        meta.insert(
            "skipped_non_triangle_primitives".into(),
            json!(skipped_modes),
        );
    }
    meta.insert(
        "axis_note".into(),
        json!("glTF is Y-up; coordinates reported here are Z-up (x, -z, y), metres"),
    );
    Ok((scene, GltfInfo { meta }))
}

// ---------------- OBJ ----------------

pub fn load_obj(
    path: &Path,
    ctx: &Ctx,
    y_up: bool,
) -> Result<(Scene, Map<String, Value>), FmtError> {
    check_size(path)?;
    let opts = tobj::LoadOptions {
        triangulate: true,
        ignore_points: true,
        ignore_lines: true,
        ..Default::default()
    };
    let (models, mats) =
        tobj::load_obj(path, &opts).map_err(|e| FmtError::Parse(format!("OBJ: {e}")))?;
    ctx.check_deadline()?;
    let mut meta = Map::new();
    let (mats, mtl_error) = match mats {
        Ok(m) => (m, None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let mut parts = Vec::new();
    for m in models {
        let mesh = &m.mesh;
        let positions: Vec<[f64; 3]> = mesh
            .positions
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| {
                let p = [c[0] as f64, c[1] as f64, c[2] as f64];
                if y_up { y_up_to_z_up(p) } else { p }
            })
            .collect();
        let triangles: Vec<[u32; 3]> = mesh.indices.as_chunks::<3>().0.to_vec();
        let mat = mesh.material_id.and_then(|i| mats.get(i));
        parts.push(Part {
            name: if m.name.is_empty() {
                format!("object {}", parts.len() + 1)
            } else {
                m.name.clone()
            },
            positions,
            triangles,
            color: mat.and_then(|m| m.diffuse).map(|d| [d[0], d[1], d[2], 1.0]),
            material: mat.map(|m| m.name.clone()),
        });
    }
    meta.insert(
        "materials".into(),
        Value::Array(mats.iter().map(|m| json!({"name": m.name, "diffuse": m.diffuse, "diffuse_texture": m.diffuse_texture})).collect()),
    );
    if let Some(e) = mtl_error {
        meta.insert("material_library_error".into(), json!(e));
    }
    meta.insert(
        "axis_note".into(),
        json!(if y_up {
            "OBJ read as Y-up and rotated to Z-up (x, -z, y); pass y_up=false for Z-up files"
        } else {
            "OBJ read as Z-up (y_up=false)"
        }),
    );
    Ok((
        Scene {
            parts,
            units: "unitless",
        },
        meta,
    ))
}

// ---------------- STL ----------------

/// Binary STL: size is exactly 84 + 50 * count.
pub fn stl_is_binary(path: &Path) -> Result<bool, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len < 84 {
        return Ok(false);
    }
    let mut f = std::fs::File::open(path)?;
    let mut head = [0u8; 84];
    std::io::Read::read_exact(&mut f, &mut head)?;
    let n = u32::from_le_bytes([head[80], head[81], head[82], head[83]]) as u64;
    Ok(84 + 50 * n == len)
}

pub fn sniff_stl(path: &Path, head: &[u8]) -> u8 {
    if head.len() >= 84 {
        let n = u32::from_le_bytes([head[80], head[81], head[82], head[83]]) as u64;
        if std::fs::metadata(path)
            .map(|m| m.len() == 84 + 50 * n)
            .unwrap_or(false)
        {
            return 95;
        }
    }
    let t = String::from_utf8_lossy(head);
    let t = t.trim_start();
    if t.starts_with("solid") && t.contains("facet") {
        return 95;
    }
    0
}

pub fn load_stl(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    check_size(path)?;
    let binary = stl_is_binary(path)?;
    let file = std::fs::File::open(path)?;
    let mut r = BufReader::new(file);
    // Header text: the 80-byte binary header, or the `solid <name>` line.
    let head = formats::read_head(path)?;
    let header_text = if binary {
        String::from_utf8_lossy(&head[..80.min(head.len())])
            .trim_end_matches(['\0', ' '])
            .to_string()
    } else {
        String::from_utf8_lossy(&head)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let name = header_text
        .strip_prefix("solid")
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| !c.is_control()))
        .map(str::to_string)
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("stl")
                .to_string()
        });
    let iter =
        stl_io::create_stl_reader(&mut r).map_err(|e| FmtError::Parse(format!("STL: {e}")))?;
    let mut weld: HashMap<[u32; 3], u32> = HashMap::new();
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    for (i, t) in iter.enumerate() {
        if i % 65536 == 0 {
            ctx.check_deadline()?;
        }
        let t = t.map_err(|e| FmtError::Parse(format!("STL triangle {i}: {e}")))?;
        let mut tri = [0u32; 3];
        for (k, v) in t.vertices.iter().enumerate() {
            let key = v.0.map(|f| (f + 0.0).to_bits());
            let n = positions.len() as u32;
            tri[k] = *weld.entry(key).or_insert_with(|| {
                positions.push([v.0[0] as f64, v.0[1] as f64, v.0[2] as f64]);
                n
            });
        }
        triangles.push(tri);
    }
    let mut meta = Map::new();
    meta.insert(
        "encoding".into(),
        json!(if binary { "binary" } else { "ascii" }),
    );
    if header_text.chars().all(|c| !c.is_control()) && !header_text.is_empty() {
        meta.insert("header".into(), json!(header_text));
    }
    meta.insert(
        "axis_note".into(),
        json!("STL coordinates as stored (Z-up assumed, no unit in the format)"),
    );
    Ok((
        Scene {
            parts: vec![Part {
                name,
                positions,
                triangles,
                color: None,
                material: None,
            }],
            units: "unitless",
        },
        meta,
    ))
}

pub fn write_stl(scene: &Scene, out: &Path) -> Result<(), FmtError> {
    let mut tris = Vec::new();
    for p in &scene.parts {
        for t in &p.triangles {
            let v = t.map(|i| p.positions[i as usize]);
            let n = normal(v);
            tris.push(stl_io::Triangle {
                normal: stl_io::Vector::new(n.map(|x| x as f32)),
                vertices: v.map(|q| stl_io::Vector::new(q.map(|x| x as f32))),
            });
        }
    }
    let mut f = std::fs::File::create(out)?;
    stl_io::write_stl(&mut f, tris.iter())?;
    Ok(())
}

fn normal(v: [[f64; 3]; 3]) -> [f64; 3] {
    let a = [v[1][0] - v[0][0], v[1][1] - v[0][1], v[1][2] - v[0][2]];
    let b = [v[2][0] - v[0][0], v[2][1] - v[0][1], v[2][2] - v[0][2]];
    let n = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if l > 0.0 {
        n.map(|x| x / l)
    } else {
        [0.0, 0.0, 1.0]
    }
}

// ---------------- OBJ writer ----------------

/// Writes Y-up OBJ (the convention), one `o` group per part, with an `.mtl` of part colours.
pub fn write_obj(scene: &Scene, out: &Path, colors: &[[f32; 4]]) -> Result<(), FmtError> {
    let mtl_path = out.with_extension("mtl");
    let mtl_name = mtl_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("parts.mtl")
        .to_string();
    let mut f = std::io::BufWriter::new(std::fs::File::create(out)?);
    let mut m = std::io::BufWriter::new(std::fs::File::create(&mtl_path)?);
    writeln!(
        f,
        "# written by theuth formats-mech (Y-up, units: {})",
        scene.units
    )?;
    writeln!(f, "mtllib {mtl_name}")?;
    let mut base = 1u64;
    for (i, p) in scene.parts.iter().enumerate() {
        let c = colors.get(i).copied().unwrap_or([0.7, 0.7, 0.7, 1.0]);
        let mat = format!("part_{i}");
        writeln!(
            m,
            "newmtl {mat}\nKd {} {} {}\nd {}\n",
            c[0], c[1], c[2], c[3]
        )?;
        let clean: String = p
            .name
            .chars()
            .map(|c| if c.is_whitespace() { '_' } else { c })
            .collect();
        writeln!(
            f,
            "o {}",
            if clean.is_empty() {
                format!("part_{i}")
            } else {
                clean
            }
        )?;
        writeln!(f, "usemtl {mat}")?;
        for q in &p.positions {
            let y = z_up_to_y_up(*q);
            writeln!(f, "v {} {} {}", y[0], y[1], y[2])?;
        }
        for t in &p.triangles {
            writeln!(
                f,
                "f {} {} {}",
                base + t[0] as u64,
                base + t[1] as u64,
                base + t[2] as u64
            )?;
        }
        base += p.positions.len() as u64;
    }
    f.flush()?;
    m.flush()?;
    Ok(())
}

// ---------------- 3MF ----------------

use threemf2::model::domain::model::{Model as TModel, Unit};
use threemf2::model::domain::object::ObjectKind;

fn unit_mm(u: Option<&Unit>) -> (f64, &'static str) {
    match u.cloned().unwrap_or_default() {
        Unit::Micron => (0.001, "micron"),
        Unit::Millimeter => (1.0, "millimeter"),
        Unit::Centimeter => (10.0, "centimeter"),
        Unit::Inch => (25.4, "inch"),
        Unit::Foot => (304.8, "foot"),
        Unit::Meter => (1000.0, "meter"),
    }
}

/// 3MF row-vector affine (m00 m01 m02 m10 m11 m12 m20 m21 m22 m30 m31 m32): p' = p * M.
type Affine = [f64; 12];
const IDENT: Affine = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];

fn tx(m: &Affine, p: [f64; 3]) -> [f64; 3] {
    [
        p[0] * m[0] + p[1] * m[3] + p[2] * m[6] + m[9],
        p[0] * m[1] + p[1] * m[4] + p[2] * m[7] + m[10],
        p[0] * m[2] + p[1] * m[5] + p[2] * m[8] + m[11],
    ]
}

/// First `a`, then `b`.
fn then(a: &Affine, b: &Affine) -> Affine {
    let mut o = [0.0; 12];
    for r in 0..4 {
        for c in 0..3 {
            let row = |i: usize| if r < 3 { a[r * 3 + i] } else { a[9 + i] };
            o[r * 3 + c] = row(0) * b[c]
                + row(1) * b[3 + c]
                + row(2) * b[6 + c]
                + if r == 3 { b[9 + c] } else { 0.0 };
        }
    }
    o
}

fn det3(m: &Affine) -> f64 {
    m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6])
        + m[2] * (m[3] * m[7] - m[4] * m[6])
}

fn hex_color(s: &str) -> Option<[f32; 4]> {
    let h = s.trim().strip_prefix('#')?;
    let b = |i: usize| {
        u8::from_str_radix(h.get(i..i + 2)?, 16)
            .ok()
            .map(|v| v as f32 / 255.0)
    };
    match h.len() {
        6 => Some([b(0)?, b(2)?, b(4)?, 1.0]),
        8 => Some([b(0)?, b(2)?, b(4)?, b(6)?]),
        _ => None,
    }
}

struct Walk<'a> {
    root: &'a TModel,
    subs: &'a HashMap<String, &'a TModel>,
    scale: f64,
    parts: Vec<Part>,
    beam_lattices: usize,
    unsupported: Vec<String>,
}

impl<'a> Walk<'a> {
    fn model(&self, path: Option<&str>) -> Option<&'a TModel> {
        match path {
            None => Some(self.root),
            Some(p) => self.subs.get(p.trim_start_matches('/')).copied(),
        }
    }

    fn object(
        &mut self,
        path: Option<&str>,
        id: u32,
        m: Affine,
        label: &str,
        depth: usize,
        ctx: &Ctx,
    ) -> Result<(), FmtError> {
        ctx.check_deadline()?;
        if depth > 32 {
            return Err(FmtError::Parse(
                "3MF component nesting deeper than 32 (cycle?)".into(),
            ));
        }
        let Some(model) = self.model(path) else {
            self.unsupported
                .push(format!("model part {path:?} missing"));
            return Ok(());
        };
        let Some(obj) = model.resources.object.iter().find(|o| o.id == id) else {
            self.unsupported.push(format!("object {id} not found"));
            return Ok(());
        };
        let name = obj
            .name
            .as_ref()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if label.is_empty() {
                    format!("object {id}")
                } else {
                    label.to_string()
                }
            });
        match &obj.kind {
            Some(ObjectKind::Mesh(mesh)) => {
                let flip = det3(&m) < 0.0;
                let positions: Vec<[f64; 3]> = mesh
                    .vertices
                    .vertex
                    .iter()
                    .map(|v| {
                        tx(&m, [v.x.value(), v.y.value(), v.z.value()]).map(|c| c * self.scale)
                    })
                    .collect();
                let n = positions.len() as u32;
                let triangles = mesh
                    .triangles
                    .triangle
                    .iter()
                    .map(|t| {
                        if flip {
                            [t.v1, t.v3, t.v2]
                        } else {
                            [t.v1, t.v2, t.v3]
                        }
                    })
                    .filter(|t| t.iter().all(|&i| i < n))
                    .collect();
                if mesh.beamlattice.is_some() {
                    self.beam_lattices += 1;
                }
                let (color, material) = self.material(model, obj.pid.get(), obj.pindex.get());
                self.parts.push(Part {
                    name,
                    positions,
                    triangles,
                    color,
                    material,
                });
            }
            Some(ObjectKind::Components(c)) => {
                for comp in &c.component {
                    let cm = comp.transform.as_ref().map(|t| t.0).unwrap_or(IDENT);
                    let p = comp
                        .path
                        .as_ref()
                        .map(|p| p.as_str().to_string())
                        .or_else(|| path.map(str::to_string));
                    self.object(
                        p.as_deref(),
                        comp.objectid,
                        then(&cm, &m),
                        &name,
                        depth + 1,
                        ctx,
                    )?;
                }
            }
            Some(other) => {
                let kind = match other {
                    ObjectKind::BooleanShape(_) => "boolean shape",
                    ObjectKind::DisplacementMesh(_) => "displacement mesh",
                    _ => "other",
                };
                self.unsupported
                    .push(format!("object {id} ({name}) is a {kind}; not meshed"));
            }
            None => {}
        }
        Ok(())
    }

    fn material(
        &self,
        model: &TModel,
        pid: Option<u32>,
        pindex: Option<u32>,
    ) -> (Option<[f32; 4]>, Option<String>) {
        let Some(pid) = pid else { return (None, None) };
        if let Some(bm) = model.resources.basematerials.iter().find(|b| b.id == pid)
            && let Some(base) = bm.base.get(pindex.unwrap_or(0) as usize)
        {
            return (hex_color(&base.displaycolor), Some(base.name.to_string()));
        }
        (None, None)
    }
}

pub fn load_3mf(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    check_size(path)?;
    let file = std::fs::File::open(path)?;
    let pkg = threemf2::package::ThreemfPackage::from_reader(BufReader::new(file), true)
        .map_err(|e| FmtError::Parse(format!("3MF: {e}")))?;
    let (scale, unit_name) = unit_mm(pkg.root.unit.as_ref());
    let subs: HashMap<String, &TModel> = pkg
        .sub_models
        .iter()
        .map(|(k, v)| (k.as_str().trim_start_matches('/').to_string(), v))
        .collect();
    let mut w = Walk {
        root: &pkg.root,
        subs: &subs,
        scale,
        parts: Vec::new(),
        beam_lattices: 0,
        unsupported: Vec::new(),
    };
    for item in &pkg.root.build.item {
        let m = item.transform.as_ref().map(|t| t.0).unwrap_or(IDENT);
        let label = item
            .partnumber
            .as_ref()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let p = item.path.as_ref().map(|p| p.as_str().to_string());
        w.object(p.as_deref(), item.objectid, m, &label, 0, ctx)?;
    }
    let mut meta = Map::new();
    meta.insert("unit".into(), json!(unit_name));
    meta.insert(
        "metadata".into(),
        Value::Object(
            pkg.root
                .metadata
                .iter()
                .map(|m| {
                    (
                        m.name.to_string(),
                        json!(m.value.as_ref().map(|v| v.to_string())),
                    )
                })
                .collect(),
        ),
    );
    meta.insert("build_items".into(), json!(pkg.root.build.item.len()));
    meta.insert(
        "objects".into(),
        json!(
            pkg.root.resources.object.len()
                + subs
                    .values()
                    .map(|m| m.resources.object.len())
                    .sum::<usize>()
        ),
    );
    meta.insert("sub_models".into(), json!(subs.keys().collect::<Vec<_>>()));
    meta.insert(
        "thumbnails".into(),
        json!(
            pkg.thumbnails
                .keys()
                .map(|k| k.as_str().to_string())
                .collect::<Vec<_>>()
        ),
    );
    meta.insert(
        "base_materials".into(),
        Value::Array(
            pkg.root
                .resources
                .basematerials
                .iter()
                .flat_map(|b| b.base.iter().map(move |m| json!({"group": b.id, "name": m.name.to_string(), "color": m.displaycolor.to_string()})))
                .collect(),
        ),
    );
    meta.insert(
        "required_extensions".into(),
        json!(
            pkg.root
                .requiredextensions
                .get()
                .iter()
                .map(|n| format!("{n:?}"))
                .collect::<Vec<_>>()
        ),
    );
    if w.beam_lattices > 0 {
        meta.insert("beam_lattice_meshes".into(), json!(w.beam_lattices));
    }
    if !w.unsupported.is_empty() {
        meta.insert("not_meshed".into(), json!(w.unsupported));
    }
    meta.insert(
        "axis_note".into(),
        json!("coordinates converted to millimetres, build-item and component transforms applied"),
    );
    Ok((
        Scene {
            parts: w.parts,
            units: "mm",
        },
        meta,
    ))
}

/// One mesh object + build item per part; unit millimetre when the scene is in mm, else as given.
pub fn write_3mf(scene: &Scene, out: &Path) -> Result<(), FmtError> {
    use threemf2::model::builder::{ModelBuilder, ObjectType};
    let unit = match scene.units {
        "m" => Unit::Meter,
        "inch" => Unit::Inch,
        _ => Unit::Millimeter,
    };
    let err = |e: &dyn std::fmt::Debug| FmtError::Other(format!("3MF write: {e:?}"));
    let mut b = ModelBuilder::new(unit.clone(), true);
    b.unit(unit)
        .add_metadata("Application", Some("theuth formats-mech"));
    let mut ids = Vec::new();
    for p in &scene.parts {
        let id = b
            .add_mesh_object(|o| {
                o.name(&p.name).object_type(ObjectType::Model);
                for v in &p.positions {
                    o.add_vertex(v);
                }
                for t in &p.triangles {
                    o.add_triangle(&t.map(|i| i as usize));
                }
                Ok(())
            })
            .map_err(|e| err(&e))?;
        ids.push(id);
    }
    b.add_build(None).map_err(|e| err(&e))?;
    for id in ids {
        b.add_build_item(id).map_err(|e| err(&e))?;
    }
    let model = b.build().map_err(|e| err(&e))?;
    let mut pb = threemf2::package::ThreemfPackageBuilder::new();
    pb.set_root_model(model);
    let pkg = pb.build().map_err(|e| err(&e))?;
    let f = std::fs::File::create(out)?;
    pkg.write(std::io::BufWriter::new(f)).map_err(|e| err(&e))?;
    Ok(())
}
