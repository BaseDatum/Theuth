//! Off-thread 3D model loaders for GLB, glTF, STL, OBJ, PLY, and Forma sources.
//!
//! Includes a bounded LRU cache (8 entries, matching `useModel.ts`), external
//! URI refusal for in-memory glTF bytes (matching `findExternalGltfRefs`),
//! node-hierarchy matrix baking, PBR material color/metallic/roughness
//! extraction, and clean automatic normal computation.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::three_d::camera::{
    Bounds3, IDENTITY_MAT4, cross3_f32, mul_mat4_f32, normalize3_f32, sub3_f32,
    transform_normal_f32, transform_point_f32,
};
use crate::three_d::geometry::{
    MeshVertex, PickPart, RenderScene, build_wire_edges, compute_vertex_normals,
};
use crate::three_d::scene3d;
use crate::three_d::theme::{ModelTheme, format_hex_rgb, srgb_to_linear};
use crate::three_d::{ModelFormat, ModelSource};

/// Maximum number of decoded models retained in memory (mirrors `CACHE_MAX = 8` in `useModel.ts`).
const CACHE_MAX: usize = 8;

/// Cache key identifying a decoded model asset + theme dark flag.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    fingerprint: u64,
    dark: bool,
}

static MODEL_CACHE: OnceLock<Mutex<VecDeque<(CacheKey, Arc<RenderScene>)>>> = OnceLock::new();

fn cache() -> &'static Mutex<VecDeque<(CacheKey, Arc<RenderScene>)>> {
    MODEL_CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(CACHE_MAX)))
}

fn cache_get(key: &CacheKey) -> Option<Arc<RenderScene>> {
    let mut guard = cache().lock().ok()?;
    let pos = guard.iter().position(|(k, _)| k == key)?;
    let entry = guard.remove(pos)?;
    let scene = entry.1.clone();
    guard.push_back(entry);
    Some(scene)
}

fn cache_put(key: CacheKey, scene: Arc<RenderScene>) {
    if let Ok(mut guard) = cache().lock() {
        if let Some(pos) = guard.iter().position(|(k, _)| k == &key) {
            guard.remove(pos);
        }
        while guard.len() >= CACHE_MAX {
            guard.pop_front();
        }
        guard.push_back((key, scene));
    }
}

/// FNV-1a 64-bit hash for stable cache keys without pulling in extra crates.
pub fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Compute a stable fingerprint for a `ModelSource`.
pub fn fingerprint_source(source: &ModelSource) -> u64 {
    match source {
        ModelSource::Bytes { data, format } => {
            let mut h = fnv1a_bytes(data);
            h ^= (*format as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            h
        }
        ModelSource::Path(p) => fnv1a_bytes(p.to_string_lossy().as_bytes()) ^ 0x1111_2222_3333_4444,
        ModelSource::Url(u) => fnv1a_bytes(u.as_bytes()) ^ 0x5555_6666_7777_8888,
    }
}

/// Detect `ModelFormat` from a file path extension.
pub fn format_from_path(path: &Path) -> Result<ModelFormat, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "glb" => Ok(ModelFormat::Glb),
        "gltf" => Ok(ModelFormat::Gltf),
        "stl" => Ok(ModelFormat::Stl),
        "obj" => Ok(ModelFormat::Obj),
        "ply" => Ok(ModelFormat::Ply),
        "forma" | "scene3d" => Ok(ModelFormat::Forma),
        other => Err(format!("Unsupported 3D model extension: .{other}")),
    }
}

/// Load and tessellate a `ModelSource` into a `RenderScene`.
/// MUST be called on a background thread (never on the UI thread).
pub fn load_model(
    source: &ModelSource,
    theme: &ModelTheme,
    revision: u64,
) -> Result<Arc<RenderScene>, String> {
    let key = CacheKey {
        fingerprint: fingerprint_source(source),
        dark: theme.dark,
    };
    if let Some(hit) = cache_get(&key) {
        return Ok(hit);
    }

    let scene = match source {
        ModelSource::Bytes { data, format } => decode_bytes(data, *format, None, theme, revision)?,
        ModelSource::Path(path) => {
            let format = format_from_path(path)?;
            let bytes = std::fs::read(path)
                .map_err(|e| format!("Failed to read 3D model {}: {e}", path.display()))?;
            decode_bytes(&bytes, format, path.parent(), theme, revision)?
        }
        ModelSource::Url(url) => load_url(url, theme, revision)?,
    };

    let arc = Arc::new(scene);
    cache_put(key, arc.clone());
    Ok(arc)
}

fn load_url(url: &str, theme: &ModelTheme, revision: u64) -> Result<RenderScene, String> {
    if let Some(rest) = url.strip_prefix("file://") {
        let path = Path::new(rest);
        let format = format_from_path(path)?;
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Failed to read file URL {}: {e}", path.display()))?;
        return decode_bytes(&bytes, format, path.parent(), theme, revision);
    }
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, body) = rest
            .split_once(',')
            .ok_or_else(|| "Malformed data: URI for 3D model".to_owned())?;
        let bytes = if meta.ends_with(";base64") {
            base64_decode(body)?
        } else {
            body.as_bytes().to_vec()
        };
        let format = if meta.contains("gltf-binary") || bytes.starts_with(b"glTF") {
            ModelFormat::Glb
        } else if meta.contains("gltf") {
            ModelFormat::Gltf
        } else if meta.contains("stl") {
            ModelFormat::Stl
        } else if meta.contains("obj") {
            ModelFormat::Obj
        } else if meta.contains("ply") {
            ModelFormat::Ply
        } else {
            ModelFormat::Glb
        };
        return decode_bytes(&bytes, format, None, theme, revision);
    }
    Err(format!(
        "Remote model URLs ({url}) must be fetched to ModelSource::Bytes or a local file path"
    ))
}

fn decode_bytes(
    bytes: &[u8],
    format: ModelFormat,
    base_dir: Option<&Path>,
    theme: &ModelTheme,
    revision: u64,
) -> Result<RenderScene, String> {
    if bytes.is_empty() {
        return Err("3D model payload is empty".to_owned());
    }
    match format {
        ModelFormat::Glb | ModelFormat::Gltf => decode_gltf(bytes, base_dir, theme, revision),
        ModelFormat::Stl => decode_stl(bytes, theme, revision),
        ModelFormat::Obj => decode_obj(bytes, base_dir, theme, revision),
        ModelFormat::Ply => decode_ply(bytes, theme, revision),
        ModelFormat::Forma => decode_forma(bytes, base_dir, theme, revision),
    }
}

/// Handle `ModelFormat::Forma`: supports GLB payload (evaluated Forma output),
/// `.scene3d` JSON payload, or returns a clear diagnostic for unevaluated Forma source.
fn decode_forma(
    bytes: &[u8],
    base_dir: Option<&Path>,
    theme: &ModelTheme,
    revision: u64,
) -> Result<RenderScene, String> {
    if bytes.len() >= 4 && &bytes[0..4] == b"glTF" {
        return decode_gltf(bytes, base_dir, theme, revision);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if val.get("layers").is_some() {
                    let parsed = scene3d::parse_and_validate(&val)?;
                    return Ok(scene3d::build_render_scene(&parsed, theme, revision));
                }
                if val.get("asset").is_some() && val.get("meshes").is_some() {
                    return decode_gltf(bytes, base_dir, theme, revision);
                }
            }
        }
    }
    Err(
        "Forma source must be evaluated to GLB by the engine (`model_eval`) before direct 3D rendering"
            .to_owned(),
    )
}

// ── GLB / glTF ─────────────────────────────────────────────────────────────

fn decode_gltf(
    bytes: &[u8],
    base_dir: Option<&Path>,
    theme: &ModelTheme,
    revision: u64,
) -> Result<RenderScene, String> {
    // Refuse external non-data: URIs when loading purely from in-memory bytes (matching `useModel.ts`).
    let gltf::Gltf { document, blob } =
        gltf::Gltf::from_slice(bytes).map_err(|e| format!("glTF parse failed: {e}"))?;
    if base_dir.is_none() {
        for buf in document.buffers() {
            if let gltf::buffer::Source::Uri(uri) = buf.source() {
                if !uri.starts_with("data:") {
                    return Err(format!(
                        "glTF references external buffer '{uri}'; use a self-contained .glb or supply a file path"
                    ));
                }
            }
        }
    }

    let buffers = gltf::import_buffers(&document, base_dir, blob)
        .map_err(|e| format!("glTF buffer load failed: {e}"))?;

    let mut vertices = Vec::<MeshVertex>::new();
    let mut indices = Vec::<u32>::new();
    let mut parts = Vec::<PickPart>::new();
    let mut bounds = Bounds3::EMPTY;

    let mut visit_node = |doc_node: gltf::Node<'_>, parent_mat: [[f32; 4]; 4]| {
        // Recursive traversal via explicit stack
        let mut stack: Vec<(gltf::Node<'_>, [[f32; 4]; 4])> = vec![(doc_node, parent_mat)];
        while let Some((node, p_mat)) = stack.pop() {
            let local = node.transform().matrix();
            let world = mul_mat4_f32(p_mat, local);

            if let Some(mesh) = node.mesh() {
                let mesh_name = node
                    .name()
                    .or_else(|| mesh.name())
                    .unwrap_or("Mesh")
                    .to_owned();

                for (prim_i, prim) in mesh.primitives().enumerate() {
                    if prim.mode() != gltf::mesh::Mode::Triangles {
                        continue;
                    }
                    let reader = prim.reader(|b| buffers.get(b.index()).map(|d| d.0.as_slice()));
                    let Some(pos_iter) = reader.read_positions() else {
                        continue;
                    };
                    let raw_pos: Vec<[f32; 3]> = pos_iter.collect();
                    if raw_pos.is_empty() {
                        continue;
                    }

                    let world_pos: Vec<[f32; 3]> =
                        raw_pos.iter().map(|&p| transform_point_f32(&world, p)).collect();

                    let prim_indices: Vec<u32> = match reader.read_indices() {
                        Some(idx) => idx.into_u32().collect(),
                        None => (0..world_pos.len() as u32).collect(),
                    };
                    if prim_indices.len() < 3 {
                        continue;
                    }

                    let world_normals: Vec<[f32; 3]> = match reader.read_normals() {
                        Some(n_iter) => n_iter
                            .map(|n| transform_normal_f32(&world, n))
                            .collect(),
                        None => compute_vertex_normals(&world_pos, &prim_indices),
                    };

                    let vcolors: Option<Vec<[f32; 4]>> =
                        reader.read_colors(0).map(|c| c.into_rgba_f32().collect());

                    let mat = prim.material();
                    let pbr = mat.pbr_metallic_roughness();
                    // glTF base_color_factor is already in linear space per spec.
                    let base_lin = pbr.base_color_factor();
                    let default_lin = srgb_to_linear(theme.default_mesh);
                    let has_explicit_mat = mat.index().is_some();
                    let mat_lin = if has_explicit_mat {
                        base_lin
                    } else {
                        [default_lin[0], default_lin[1], default_lin[2], 1.0]
                    };
                    let metallic = if has_explicit_mat {
                        pbr.metallic_factor().clamp(0.0, 1.0)
                    } else {
                        0.15
                    };
                    let roughness = if has_explicit_mat {
                        pbr.roughness_factor().clamp(0.08, 1.0)
                    } else {
                        0.55
                    };

                    let base_vert = vertices.len() as u32;
                    let tri_start = indices.len() / 3;
                    let mut part_bounds = Bounds3::EMPTY;

                    for (i, &p) in world_pos.iter().enumerate() {
                        part_bounds.include_point_f32(p);
                        bounds.include_point_f32(p);
                        let normal = world_normals
                            .get(i)
                            .copied()
                            .unwrap_or([0.0, 1.0, 0.0]);
                        let vc = vcolors
                            .as_ref()
                            .and_then(|c| c.get(i).copied())
                            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
                        let color = [
                            mat_lin[0] * vc[0],
                            mat_lin[1] * vc[1],
                            mat_lin[2] * vc[2],
                            (mat_lin[3] * vc[3]).clamp(0.05, 1.0),
                        ];
                        vertices.push(MeshVertex {
                            pos: p,
                            normal,
                            color,
                            mr: [metallic, roughness],
                        });
                    }

                    let valid_tris = prim_indices.len() / 3;
                    for t in 0..valid_tris {
                        let a = prim_indices[t * 3];
                        let b = prim_indices[t * 3 + 1];
                        let c = prim_indices[t * 3 + 2];
                        if (a as usize) < world_pos.len()
                            && (b as usize) < world_pos.len()
                            && (c as usize) < world_pos.len()
                        {
                            indices.push(base_vert + a);
                            indices.push(base_vert + b);
                            indices.push(base_vert + c);
                        }
                    }

                    let part_name = if mesh.primitives().len() > 1 {
                        format!("{mesh_name} #{prim_i}")
                    } else {
                        mesh_name.clone()
                    };
                    let tri_count = (indices.len() / 3).saturating_sub(tri_start);
                    if tri_count > 0 {
                        parts.push(PickPart::Mesh {
                            name: part_name,
                            tri_start,
                            tri_count,
                            bounds: part_bounds,
                            color_hex: Some(format_hex_rgb([
                                mat_lin[0].powf(1.0 / 2.2),
                                mat_lin[1].powf(1.0 / 2.2),
                                mat_lin[2].powf(1.0 / 2.2),
                            ])),
                            is_surface: false,
                        });
                    }
                }
            }

            for child in node.children() {
                stack.push((child, world));
            }
        }
    };

    if let Some(scene) = document.default_scene().or_else(|| document.scenes().next()) {
        for root in scene.nodes() {
            visit_node(root, IDENTITY_MAT4);
        }
    } else {
        for node in document.nodes() {
            visit_node(node, IDENTITY_MAT4);
        }
    }

    if indices.is_empty() {
        return Err("glTF asset contains no triangle geometry".to_owned());
    }

    Ok(finalize_model_scene(
        vertices,
        indices,
        parts,
        bounds,
        theme,
        revision,
    ))
}

// ── STL ────────────────────────────────────────────────────────────────────

fn decode_stl(bytes: &[u8], theme: &ModelTheme, revision: u64) -> Result<RenderScene, String> {
    let mut cursor = Cursor::new(bytes);
    let mesh = stl_io::read_stl(&mut cursor).map_err(|e| format!("STL parse failed: {e}"))?;
    if mesh.faces.is_empty() {
        return Err("STL mesh contains no triangles".to_owned());
    }

    let lin = srgb_to_linear(theme.default_mesh);
    let color = [lin[0], lin[1], lin[2], 1.0];
    let mr = [0.15, 0.52];

    let mut vertices = Vec::with_capacity(mesh.faces.len() * 3);
    let mut indices = Vec::with_capacity(mesh.faces.len() * 3);
    let mut bounds = Bounds3::EMPTY;

    for face in &mesh.faces {
        let [i0, i1, i2] = face.vertices;
        if i0 >= mesh.vertices.len() || i1 >= mesh.vertices.len() || i2 >= mesh.vertices.len() {
            continue;
        }
        let p0 = mesh.vertices[i0].0;
        let p1 = mesh.vertices[i1].0;
        let p2 = mesh.vertices[i2].0;

        let raw_n = face.normal.0;
        let n_len = (raw_n[0] * raw_n[0] + raw_n[1] * raw_n[1] + raw_n[2] * raw_n[2]).sqrt();
        let normal = if n_len > 1e-5 && n_len.is_finite() {
            [raw_n[0] / n_len, raw_n[1] / n_len, raw_n[2] / n_len]
        } else {
            normalize3_f32(cross3_f32(sub3_f32(p1, p0), sub3_f32(p2, p0)))
        };

        let base = vertices.len() as u32;
        for p in [p0, p1, p2] {
            bounds.include_point_f32(p);
            vertices.push(MeshVertex {
                pos: p,
                normal,
                color,
                mr,
            });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2]);
    }

    let tri_count = indices.len() / 3;
    let parts = vec![PickPart::Mesh {
        name: "STL Mesh".to_owned(),
        tri_start: 0,
        tri_count,
        bounds,
        color_hex: Some(theme.default_mesh_hex.to_owned()),
        is_surface: false,
    }];

    Ok(finalize_model_scene(
        vertices,
        indices,
        parts,
        bounds,
        theme,
        revision,
    ))
}

// ── OBJ ────────────────────────────────────────────────────────────────────

fn decode_obj(
    bytes: &[u8],
    base_dir: Option<&Path>,
    theme: &ModelTheme,
    revision: u64,
) -> Result<RenderScene, String> {
    let mut cursor = BufReader::new(Cursor::new(bytes));
    let opts = tobj::LoadOptions {
        single_index: true,
        triangulate: true,
        ..Default::default()
    };

    let (models, materials_res) = tobj::load_obj_buf(&mut cursor, &opts, |mtl_path| {
        if let Some(dir) = base_dir {
            let full = dir.join(mtl_path);
            if let Ok(file) = std::fs::File::open(full) {
                let mut r = BufReader::new(file);
                return tobj::load_mtl_buf(&mut r);
            }
        }
        Ok(Default::default())
    })
    .map_err(|e| format!("OBJ parse failed: {e}"))?;

    let materials = materials_res.unwrap_or_default();
    let mut vertices = Vec::<MeshVertex>::new();
    let mut indices = Vec::<u32>::new();
    let mut parts = Vec::<PickPart>::new();
    let mut bounds = Bounds3::EMPTY;

    for model in models {
        let m = model.mesh;
        let vcount = m.positions.len() / 3;
        if vcount == 0 || m.indices.len() < 3 {
            continue;
        }
        let positions: Vec<[f32; 3]> = m
            .positions
            .chunks_exact(3)
            .map(|c| [c[0], c[1], c[2]])
            .collect();
        let normals: Vec<[f32; 3]> = if m.normals.len() == m.positions.len() {
            m.normals
                .chunks_exact(3)
                .map(|c| normalize3_f32([c[0], c[1], c[2]]))
                .collect()
        } else {
            compute_vertex_normals(&positions, &m.indices)
        };

        let srgb = m
            .material_id
            .and_then(|id| materials.get(id))
            .and_then(|mat| mat.diffuse)
            .unwrap_or(theme.default_mesh);
        let lin = srgb_to_linear(srgb);
        let color = [lin[0], lin[1], lin[2], 1.0];
        let mr = [0.12, 0.55];

        let base = vertices.len() as u32;
        let tri_start = indices.len() / 3;
        let mut part_bounds = Bounds3::EMPTY;
        for i in 0..vcount {
            let p = positions[i];
            part_bounds.include_point_f32(p);
            bounds.include_point_f32(p);
            vertices.push(MeshVertex {
                pos: p,
                normal: normals[i],
                color,
                mr,
            });
        }
        for &idx in &m.indices {
            if (idx as usize) < vcount {
                indices.push(base + idx);
            }
        }
        let tri_count = (indices.len() / 3).saturating_sub(tri_start);
        if tri_count > 0 {
            parts.push(PickPart::Mesh {
                name: if model.name.is_empty() {
                    "OBJ Mesh".to_owned()
                } else {
                    model.name
                },
                tri_start,
                tri_count,
                bounds: part_bounds,
                color_hex: Some(format_hex_rgb(srgb)),
                is_surface: false,
            });
        }
    }

    if indices.is_empty() {
        return Err("OBJ asset contains no triangle geometry".to_owned());
    }

    Ok(finalize_model_scene(
        vertices,
        indices,
        parts,
        bounds,
        theme,
        revision,
    ))
}

// ── PLY (ASCII + Binary Little/Big Endian) ─────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlyFormat {
    Ascii,
    BinaryLe,
    BinaryBe,
}

#[derive(Clone, Copy)]
enum PlyType {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl PlyType {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "char" | "int8" => Some(Self::I8),
            "uchar" | "uint8" => Some(Self::U8),
            "short" | "int16" => Some(Self::I16),
            "ushort" | "uint16" => Some(Self::U16),
            "int" | "int32" => Some(Self::I32),
            "uint" | "uint32" => Some(Self::U32),
            "float" | "float32" => Some(Self::F32),
            "double" | "float64" => Some(Self::F64),
            _ => None,
        }
    }

    fn read_bin<R: Read>(self, r: &mut R, le: bool) -> Result<f64, String> {
        let err = |e: std::io::Error| format!("PLY binary read error: {e}");
        match self {
            Self::I8 => {
                let mut b = [0u8; 1];
                r.read_exact(&mut b).map_err(err)?;
                Ok((b[0] as i8) as f64)
            }
            Self::U8 => {
                let mut b = [0u8; 1];
                r.read_exact(&mut b).map_err(err)?;
                Ok(b[0] as f64)
            }
            Self::I16 => {
                let mut b = [0u8; 2];
                r.read_exact(&mut b).map_err(err)?;
                Ok((if le { i16::from_le_bytes(b) } else { i16::from_be_bytes(b) }) as f64)
            }
            Self::U16 => {
                let mut b = [0u8; 2];
                r.read_exact(&mut b).map_err(err)?;
                Ok((if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }) as f64)
            }
            Self::I32 => {
                let mut b = [0u8; 4];
                r.read_exact(&mut b).map_err(err)?;
                Ok((if le { i32::from_le_bytes(b) } else { i32::from_be_bytes(b) }) as f64)
            }
            Self::U32 => {
                let mut b = [0u8; 4];
                r.read_exact(&mut b).map_err(err)?;
                Ok((if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }) as f64)
            }
            Self::F32 => {
                let mut b = [0u8; 4];
                r.read_exact(&mut b).map_err(err)?;
                Ok((if le { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) }) as f64)
            }
            Self::F64 => {
                let mut b = [0u8; 8];
                r.read_exact(&mut b).map_err(err)?;
                Ok(if le { f64::from_le_bytes(b) } else { f64::from_be_bytes(b) })
            }
        }
    }
}

enum PlyProp {
    Scalar(PlyType, String),
    List(PlyType, PlyType, String),
}

struct PlyElement {
    name: String,
    count: usize,
    props: Vec<PlyProp>,
}

fn decode_ply(bytes: &[u8], theme: &ModelTheme, revision: u64) -> Result<RenderScene, String> {
    let mut reader = BufReader::new(Cursor::new(bytes));
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("PLY read error: {e}"))?;
    if line.trim() != "ply" {
        return Err("Invalid PLY header (missing 'ply' magic)".to_owned());
    }

    let mut format = PlyFormat::Ascii;
    let mut elements: Vec<PlyElement> = Vec::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("PLY header error: {e}"))?;
        if n == 0 {
            return Err("Unexpected EOF in PLY header".to_owned());
        }
        let trimmed = line.trim();
        if trimmed == "end_header" {
            break;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.is_empty() || parts[0] == "comment" || parts[0] == "obj_info" {
            continue;
        }
        match parts[0] {
            "format" if parts.len() >= 2 => {
                format = match parts[1] {
                    "ascii" => PlyFormat::Ascii,
                    "binary_little_endian" => PlyFormat::BinaryLe,
                    "binary_big_endian" => PlyFormat::BinaryBe,
                    other => return Err(format!("Unsupported PLY format: {other}")),
                };
            }
            "element" if parts.len() >= 3 => {
                let count = parts[2]
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid PLY element count: {}", parts[2]))?;
                elements.push(PlyElement {
                    name: parts[1].to_owned(),
                    count,
                    props: Vec::new(),
                });
            }
            "property" => {
                let Some(el) = elements.last_mut() else {
                    continue;
                };
                if parts.len() >= 5 && parts[1] == "list" {
                    let ct = PlyType::from_str(parts[2])
                        .ok_or_else(|| format!("Unknown PLY list count type {}", parts[2]))?;
                    let it = PlyType::from_str(parts[3])
                        .ok_or_else(|| format!("Unknown PLY list item type {}", parts[3]))?;
                    el.props.push(PlyProp::List(ct, it, parts[4].to_owned()));
                } else if parts.len() >= 3 {
                    let st = PlyType::from_str(parts[1])
                        .ok_or_else(|| format!("Unknown PLY scalar type {}", parts[1]))?;
                    el.props.push(PlyProp::Scalar(st, parts[2].to_owned()));
                }
            }
            _ => {}
        }
    }

    let mut positions = Vec::<[f32; 3]>::new();
    let mut normals_raw = Vec::<[f32; 3]>::new();
    let mut colors_srgb = Vec::<[f32; 3]>::new();
    let mut has_normals = false;
    let mut has_colors = false;
    let mut indices = Vec::<u32>::new();

    for el in &elements {
        if el.name == "vertex" {
            positions.reserve(el.count);
            for p in &el.props {
                if let PlyProp::Scalar(_, name) = p {
                    if name == "nx" {
                        has_normals = true;
                    }
                    if name == "red" || name == "r" {
                        has_colors = true;
                    }
                }
            }
            if has_normals {
                normals_raw.reserve(el.count);
            }
            if has_colors {
                colors_srgb.reserve(el.count);
            }
        }

        for _ in 0..el.count {
            if format == PlyFormat::Ascii {
                line.clear();
                reader
                    .read_line(&mut line)
                    .map_err(|e| format!("PLY ascii read error: {e}"))?;
                let toks: Vec<&str> = line.split_whitespace().collect();
                let mut ti = 0usize;

                if el.name == "vertex" {
                    let (mut x, mut y, mut z) = (0.0f32, 0.0f32, 0.0f32);
                    let (mut nx, mut ny, mut nz) = (0.0f32, 1.0f32, 0.0f32);
                    let (mut r, mut g, mut b) = (
                        theme.default_mesh[0],
                        theme.default_mesh[1],
                        theme.default_mesh[2],
                    );
                    for prop in &el.props {
                        if let PlyProp::Scalar(ty, name) = prop {
                            let val = toks
                                .get(ti)
                                .and_then(|s| s.parse::<f64>().ok())
                                .unwrap_or(0.0);
                            ti += 1;
                            match name.as_str() {
                                "x" => x = val as f32,
                                "y" => y = val as f32,
                                "z" => z = val as f32,
                                "nx" => nx = val as f32,
                                "ny" => ny = val as f32,
                                "nz" => nz = val as f32,
                                "red" | "r" => r = norm_ply_color(ty, val),
                                "green" | "g" => g = norm_ply_color(ty, val),
                                "blue" | "b" => b = norm_ply_color(ty, val),
                                _ => {}
                            }
                        }
                    }
                    positions.push([x, y, z]);
                    if has_normals {
                        normals_raw.push(normalize3_f32([nx, ny, nz]));
                    }
                    if has_colors {
                        colors_srgb.push([r, g, b]);
                    }
                } else if el.name == "face" {
                    for prop in &el.props {
                        match prop {
                            PlyProp::List(_, _, name)
                                if name == "vertex_indices" || name == "vertex_index" =>
                            {
                                let cnt = toks
                                    .get(ti)
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .unwrap_or(0);
                                ti += 1;
                                let mut poly = Vec::with_capacity(cnt);
                                for _ in 0..cnt {
                                    if let Some(idx) =
                                        toks.get(ti).and_then(|s| s.parse::<u32>().ok())
                                    {
                                        poly.push(idx);
                                    }
                                    ti += 1;
                                }
                                fan_triangulate(&poly, positions.len(), &mut indices);
                            }
                            PlyProp::List(_, _, _) => {
                                let cnt = toks
                                    .get(ti)
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .unwrap_or(0);
                                ti += 1 + cnt;
                            }
                            PlyProp::Scalar(_, _) => {
                                ti += 1;
                            }
                        }
                    }
                }
            } else {
                let le = format == PlyFormat::BinaryLe;
                if el.name == "vertex" {
                    let (mut x, mut y, mut z) = (0.0f32, 0.0f32, 0.0f32);
                    let (mut nx, mut ny, mut nz) = (0.0f32, 1.0f32, 0.0f32);
                    let (mut r, mut g, mut b) = (
                        theme.default_mesh[0],
                        theme.default_mesh[1],
                        theme.default_mesh[2],
                    );
                    for prop in &el.props {
                        match prop {
                            PlyProp::Scalar(ty, name) => {
                                let val = ty.read_bin(&mut reader, le)?;
                                match name.as_str() {
                                    "x" => x = val as f32,
                                    "y" => y = val as f32,
                                    "z" => z = val as f32,
                                    "nx" => nx = val as f32,
                                    "ny" => ny = val as f32,
                                    "nz" => nz = val as f32,
                                    "red" | "r" => r = norm_ply_color(ty, val),
                                    "green" | "g" => g = norm_ply_color(ty, val),
                                    "blue" | "b" => b = norm_ply_color(ty, val),
                                    _ => {}
                                }
                            }
                            PlyProp::List(ct, it, _) => {
                                let cnt = ct.read_bin(&mut reader, le)? as usize;
                                for _ in 0..cnt {
                                    let _ = it.read_bin(&mut reader, le)?;
                                }
                            }
                        }
                    }
                    positions.push([x, y, z]);
                    if has_normals {
                        normals_raw.push(normalize3_f32([nx, ny, nz]));
                    }
                    if has_colors {
                        colors_srgb.push([r, g, b]);
                    }
                } else if el.name == "face" {
                    for prop in &el.props {
                        match prop {
                            PlyProp::List(ct, it, name) => {
                                let cnt = ct.read_bin(&mut reader, le)? as usize;
                                let want = name == "vertex_indices" || name == "vertex_index";
                                let mut poly = if want {
                                    Vec::with_capacity(cnt)
                                } else {
                                    Vec::new()
                                };
                                for _ in 0..cnt {
                                    let v = it.read_bin(&mut reader, le)?;
                                    if want {
                                        poly.push(v as u32);
                                    }
                                }
                                if want {
                                    fan_triangulate(&poly, positions.len(), &mut indices);
                                }
                            }
                            PlyProp::Scalar(ty, _) => {
                                let _ = ty.read_bin(&mut reader, le)?;
                            }
                        }
                    }
                } else {
                    for prop in &el.props {
                        match prop {
                            PlyProp::Scalar(ty, _) => {
                                let _ = ty.read_bin(&mut reader, le)?;
                            }
                            PlyProp::List(ct, it, _) => {
                                let cnt = ct.read_bin(&mut reader, le)? as usize;
                                for _ in 0..cnt {
                                    let _ = it.read_bin(&mut reader, le)?;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if positions.is_empty() {
        return Err("PLY file contains no vertices".to_owned());
    }

    // If the PLY is a point cloud (no faces), render as a Points scene cleanly!
    if indices.is_empty() {
        let mut bounds = Bounds3::EMPTY;
        let mut pts = Vec::with_capacity(positions.len());
        for (i, &p) in positions.iter().enumerate() {
            bounds.include_point_f32(p);
            let srgb = colors_srgb.get(i).copied().unwrap_or(theme.default_mesh);
            let lin = srgb_to_linear(srgb);
            pts.push(crate::three_d::geometry::PointInstance {
                pos: p,
                size_px: 4.5,
                color: [lin[0], lin[1], lin[2], 1.0],
            });
        }
        let bounds = bounds.sanitized();
        return Ok(RenderScene {
            revision,
            vertices: Vec::new(),
            indices: Vec::new(),
            wire_edges: Vec::new(),
            lines: Vec::new(),
            points: pts,
            bounds,
            triangles: 0,
            parts: vec![PickPart::Points {
                name: "PLY Cloud".to_owned(),
                points: positions,
                color_by: None,
                ramp: None,
                fixed_color: Some(theme.default_mesh_hex.to_owned()),
                bounds,
            }],
            bg_override: None,
            show_grid: true,
            grid_y: bounds.min[1] as f32,
            is_scene3d: false,
            title: None,
            legend: Vec::new(),
            colorbar: None,
            world_labels: Vec::new(),
            axis_labels: Vec::new(),
            initial_camera: None,
            summary_text: format!("{} points", bounds.diagonal().round()),
        });
    }

    let normals = if has_normals && normals_raw.len() == positions.len() {
        normals_raw
    } else {
        compute_vertex_normals(&positions, &indices)
    };
    let mut vertices = Vec::with_capacity(positions.len());
    let mut bounds = Bounds3::EMPTY;
    for (i, &p) in positions.iter().enumerate() {
        bounds.include_point_f32(p);
        let srgb = colors_srgb.get(i).copied().unwrap_or(theme.default_mesh);
        let lin = srgb_to_linear(srgb);
        vertices.push(MeshVertex {
            pos: p,
            normal: normals[i],
            color: [lin[0], lin[1], lin[2], 1.0],
            mr: [0.12, 0.55],
        });
    }

    let tri_count = indices.len() / 3;
    let parts = vec![PickPart::Mesh {
        name: "PLY Mesh".to_owned(),
        tri_start: 0,
        tri_count,
        bounds,
        color_hex: Some(theme.default_mesh_hex.to_owned()),
        is_surface: false,
    }];

    Ok(finalize_model_scene(
        vertices,
        indices,
        parts,
        bounds,
        theme,
        revision,
    ))
}

fn norm_ply_color(ty: &PlyType, val: f64) -> f32 {
    match ty {
        PlyType::U8 | PlyType::I8 => (val as f32 / 255.0).clamp(0.0, 1.0),
        PlyType::U16 | PlyType::I16 => (val as f32 / 65535.0).clamp(0.0, 1.0),
        _ => (val as f32).clamp(0.0, 1.0),
    }
}

fn fan_triangulate(poly: &[u32], vcount: usize, out: &mut Vec<u32>) {
    if poly.len() < 3 {
        return;
    }
    let a = poly[0];
    if (a as usize) >= vcount {
        return;
    }
    for i in 1..(poly.len() - 1) {
        let b = poly[i];
        let c = poly[i + 1];
        if (b as usize) < vcount && (c as usize) < vcount {
            out.extend_from_slice(&[a, b, c]);
        }
    }
}

// ── Shared Model Finalization ──────────────────────────────────────────────

fn finalize_model_scene(
    vertices: Vec<MeshVertex>,
    indices: Vec<u32>,
    parts: Vec<PickPart>,
    bounds: Bounds3,
    theme: &ModelTheme,
    revision: u64,
) -> RenderScene {
    let bounds = bounds.sanitized();
    let wire_col = if theme.dark {
        [0.86, 0.81, 0.73]
    } else {
        [0.24, 0.20, 0.16]
    };
    let wire_edges = build_wire_edges(&vertices, &indices, wire_col, 0.8);
    let triangles = (indices.len() / 3) as u64;
    let sz = bounds.size();
    let summary_text = format!(
        "{} tris · {:.2} × {:.2} × {:.2}",
        format_count(triangles),
        sz[0],
        sz[1],
        sz[2]
    );

    RenderScene {
        revision,
        vertices,
        indices,
        wire_edges,
        lines: Vec::new(),
        points: Vec::new(),
        bounds,
        triangles,
        parts,
        bg_override: None,
        show_grid: true,
        grid_y: bounds.min[1] as f32,
        is_scene3d: false,
        title: None,
        legend: Vec::new(),
        colorbar: None,
        world_labels: Vec::new(),
        axis_labels: Vec::new(),
        initial_camera: None,
        summary_text,
    }
}

fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Minimal dependency-free RFC 4648 base64 decoder for `data:` URIs.
fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("Invalid base64 byte in data: URI".to_owned()),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}
