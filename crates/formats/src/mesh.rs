//! Triangle meshes: glTF binary export and a CPU rasteriser (meshes and point clouds).
//!
//! Coordinates are **Z-up** (the engineering convention: IFC, LAS, STEP, GIS). `write_glb` adds a root node that
//! rotates Z-up into glTF's Y-up; the renderers' views are named in Z-up terms ("top" looks down −Z).

use std::path::Path;

use crate::FmtError;

#[derive(Debug, Clone, Default)]
/// A triangle mesh (Z-up).
pub struct Mesh {
    /// Part name (glTF node/material name).
    pub name: String,
    /// Vertex positions.
    pub positions: Vec<[f32; 3]>,
    /// Per-vertex normals (same length as `positions`); computed when absent.
    pub normals: Option<Vec<[f32; 3]>>,
    /// Triangle list; empty means the positions are an unindexed triangle list.
    pub indices: Vec<u32>,
    /// Linear RGBA, 0..1.
    pub color: Option<[f32; 4]>,
}

impl Mesh {
    /// The triangle indices (generated `0..n` when `indices` is empty), truncated to whole triangles.
    fn tri_indices(&self) -> std::borrow::Cow<'_, [u32]> {
        if self.indices.is_empty() {
            let n = (self.positions.len() / 3 * 3) as u32;
            std::borrow::Cow::Owned((0..n).collect())
        } else {
            let n = self.indices.len() / 3 * 3;
            std::borrow::Cow::Borrowed(&self.indices[..n])
        }
    }
}

const DEFAULT_COLOR: [f32; 4] = [0.72, 0.75, 0.80, 1.0];

/// Write `meshes` as a glTF 2.0 binary (`.glb`): one node + mesh + material per input mesh (empty ones skipped),
/// under a root node rotating Z-up to Y-up. Normals are written as given, else computed (area-weighted smooth).
pub fn write_glb(meshes: &[Mesh], out: &Path) -> Result<(), FmtError> {
    use serde_json::json;

    let mut bin: Vec<u8> = Vec::new();
    let mut views = Vec::new();
    let mut accessors = Vec::new();
    let mut gl_meshes = Vec::new();
    let mut materials = Vec::new();
    let mut nodes = vec![
        json!({"name": "root", "rotation": [-std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2], "children": []}),
    ];
    let mut children = Vec::new();

    let mut push_view = |bin: &mut Vec<u8>, bytes: &[u8], target: u32| -> usize {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let off = bin.len();
        bin.extend_from_slice(bytes);
        views.push(
            json!({"buffer": 0, "byteOffset": off, "byteLength": bytes.len(), "target": target}),
        );
        views.len() - 1
    };

    for m in meshes {
        let idx = m.tri_indices();
        let nv = m.positions.len();
        if nv == 0 || idx.is_empty() {
            continue;
        }
        if let Some(bad) = idx.iter().find(|&&i| i as usize >= nv) {
            return Err(FmtError::Args(format!(
                "mesh {:?}: index {bad} out of range ({nv} vertices)",
                m.name
            )));
        }
        let (lo, hi) = bounds(std::slice::from_ref(m));
        let pos_bytes: Vec<u8> = m
            .positions
            .iter()
            .flat_map(|p| p.iter().flat_map(|c| c.to_le_bytes()))
            .collect();
        let normals = match &m.normals {
            Some(n) if n.len() == nv => std::borrow::Cow::Borrowed(n.as_slice()),
            _ => std::borrow::Cow::Owned(smooth_normals(&m.positions, &idx)),
        };
        let nrm_bytes: Vec<u8> = normals
            .iter()
            .flat_map(|p| p.iter().flat_map(|c| c.to_le_bytes()))
            .collect();
        let idx_bytes: Vec<u8> = idx.iter().flat_map(|i| i.to_le_bytes()).collect();

        let pv = push_view(&mut bin, &pos_bytes, 34962);
        let nvw = push_view(&mut bin, &nrm_bytes, 34962);
        let iv = push_view(&mut bin, &idx_bytes, 34963);
        let pa = accessors.len();
        accessors.push(json!({"bufferView": pv, "componentType": 5126, "count": nv, "type": "VEC3", "min": lo, "max": hi}));
        accessors
            .push(json!({"bufferView": nvw, "componentType": 5126, "count": nv, "type": "VEC3"}));
        accessors.push(
            json!({"bufferView": iv, "componentType": 5125, "count": idx.len(), "type": "SCALAR"}),
        );

        let c = m.color.unwrap_or(DEFAULT_COLOR);
        let mut mat = json!({
            "name": m.name,
            "doubleSided": true,
            "pbrMetallicRoughness": {"baseColorFactor": c, "metallicFactor": 0.0, "roughnessFactor": 0.8}
        });
        if c[3] < 0.999 {
            mat["alphaMode"] = json!("BLEND");
        }
        materials.push(mat);
        gl_meshes.push(json!({
            "name": m.name,
            "primitives": [{"attributes": {"POSITION": pa, "NORMAL": pa + 1}, "indices": pa + 2, "material": materials.len() - 1, "mode": 4}]
        }));
        nodes.push(json!({"name": m.name, "mesh": gl_meshes.len() - 1}));
        children.push(nodes.len() - 1);
    }
    nodes[0]["children"] = json!(children);
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let mut doc = json!({
        "asset": {"version": "2.0", "generator": "theuth formats"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": nodes,
    });
    if !gl_meshes.is_empty() {
        doc["meshes"] = json!(gl_meshes);
        doc["materials"] = json!(materials);
        doc["accessors"] = json!(accessors);
        doc["bufferViews"] = json!(views);
        doc["buffers"] = json!([{"byteLength": bin.len()}]);
    }
    let mut js = serde_json::to_vec(&doc).map_err(|e| FmtError::Other(e.to_string()))?;
    while !js.len().is_multiple_of(4) {
        js.push(b' ');
    }
    let total = 12 + 8 + js.len() + if bin.is_empty() { 0 } else { 8 + bin.len() };
    if total > u32::MAX as usize {
        return Err(FmtError::TooLarge(format!(
            "glb of {total} bytes exceeds 4 GiB"
        )));
    }
    let mut f = std::io::BufWriter::new(std::fs::File::create(out)?);
    use std::io::Write;
    f.write_all(b"glTF")?;
    f.write_all(&2u32.to_le_bytes())?;
    f.write_all(&(total as u32).to_le_bytes())?;
    f.write_all(&(js.len() as u32).to_le_bytes())?;
    f.write_all(b"JSON")?;
    f.write_all(&js)?;
    if !bin.is_empty() {
        f.write_all(&(bin.len() as u32).to_le_bytes())?;
        f.write_all(b"BIN\0")?;
        f.write_all(&bin)?;
    }
    f.flush()?;
    Ok(())
}

/// Area-weighted vertex normals.
fn smooth_normals(pos: &[[f32; 3]], idx: &[u32]) -> Vec<[f32; 3]> {
    let mut n = vec![[0f32; 3]; pos.len()];
    for t in idx.as_chunks::<3>().0 {
        let (a, b, c) = (pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]);
        let fnrm = cross(sub(b, a), sub(c, a));
        for &i in t {
            let v = &mut n[i as usize];
            v[0] += fnrm[0];
            v[1] += fnrm[1];
            v[2] += fnrm[2];
        }
    }
    for v in &mut n {
        *v = normalize(*v).unwrap_or([0.0, 0.0, 1.0]);
    }
    n
}

/// Axis-aligned bounds over every finite position (`([0;3],[0;3])` when there are none).
pub fn bounds(meshes: &[Mesh]) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for p in meshes.iter().flat_map(|m| m.positions.iter()) {
        if p.iter().all(|c| c.is_finite()) {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    if !lo[0].is_finite() {
        ([0.0; 3], [0.0; 3])
    } else {
        (lo, hi)
    }
}

/// CPU rasteriser (z-buffer, flat/lambert shading, outlines optional). view: "iso" | "top" | "front" | "right".
/// Two-sided: winding is ignored (no backface culling) and faces are lit with |N·L|.
pub fn render_png(meshes: &[Mesh], out: &Path, view: &str, width_px: u32) -> Result<(), FmtError> {
    render_png_framed(meshes, out, view, width_px, None)
}

/// [`render_png`] framing the world box `bounds` (min, max) instead of the meshes' own extent: give two renders
/// the same box for a before/after pair at one scale, or a robust box to keep outliers out of the frame.
pub fn render_png_framed(
    meshes: &[Mesh],
    out: &Path,
    view: &str,
    width_px: u32,
    bounds: Option<([f32; 3], [f32; 3])>,
) -> Result<(), FmtError> {
    crate::raster::render_meshes(meshes, out, view, width_px, bounds)
}

/// Point splats; colours optional (else by height). Decimate internally above ~4M points.
pub fn render_points_png(
    points: &[[f32; 3]],
    colors: Option<&[[u8; 3]]>,
    out: &Path,
    view: &str,
    width_px: u32,
) -> Result<(), FmtError> {
    render_points_png_framed(points, colors, out, view, width_px, None)
}

/// [`render_points_png`] framing the world box `bounds` (min, max) instead of the cloud's extent; the default
/// height colormap then spans `bounds`' Z range, so framed renders of two clouds use the same colours.
pub fn render_points_png_framed(
    points: &[[f32; 3]],
    colors: Option<&[[u8; 3]]>,
    out: &Path,
    view: &str,
    width_px: u32,
    bounds: Option<([f32; 3], [f32; 3])>,
) -> Result<(), FmtError> {
    crate::raster::render_points(points, colors, out, view, width_px, bounds)
}

pub(crate) fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub(crate) fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(crate) fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(crate) fn normalize(a: [f32; 3]) -> Option<[f32; 3]> {
    let l = dot(a, a).sqrt();
    if l > 1e-20 && l.is_finite() {
        Some([a[0] / l, a[1] / l, a[2] / l])
    } else {
        None
    }
}
