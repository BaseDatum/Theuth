//! Model-native GLB, Wavefront OBJ, and 3MF exporters.
//!
//! Writes `Part` geometry directly from [`Model`] so per-vertex UVs (`TEXCOORD_0` / `vt`),
//! per-vertex normals (`NORMAL` / `vn`), and per-part/per-face materials (glTF `materials`,
//! OBJ `usemtl`, 3MF `<basematerials>`) survive export without loss.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;

use crate::backend::KernelError;
use crate::scene::{Material, Model, Part, Unit};

/// Convert a single sRGB channel `[0, 1]` to linear light (IEC 61966-2-1) for glTF 2.0.
#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn srgb_rgba_to_linear(rgba: [f32; 4]) -> [f32; 4] {
    [
        srgb_to_linear(rgba[0]),
        srgb_to_linear(rgba[1]),
        srgb_to_linear(rgba[2]),
        rgba[3].clamp(0.0, 1.0),
    ]
}

#[inline]
fn is_alpha_blended(mat: &Material) -> bool {
    mat.base_color[3] < 1.0 - 1e-4
}

#[inline]
fn has_emissive(mat: &Material) -> bool {
    mat.emissive_strength > 1e-4
        && (mat.emissive[0] > 1e-6 || mat.emissive[1] > 1e-6 || mat.emissive[2] > 1e-6)
}

#[inline]
fn f32_bits_canon(x: f32) -> u32 {
    if !x.is_finite() || x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

fn material_dedup_key(mat: &Material) -> String {
    format!(
        "{}:{:?}:{}:{}:{:?}:{}:{}:{}:{}",
        mat.name,
        mat.base_color.map(f32_bits_canon),
        f32_bits_canon(mat.metallic),
        f32_bits_canon(mat.roughness),
        mat.emissive.map(f32_bits_canon),
        f32_bits_canon(mat.emissive_strength),
        f32_bits_canon(mat.transmission),
        f32_bits_canon(mat.ior),
        mat.double_sided,
    )
}

fn build_gltf_material(
    mat: &Material,
    used_extensions: &mut BTreeSet<&'static str>,
) -> serde_json::Value {
    let base_color = srgb_rgba_to_linear(mat.base_color);
    let mut obj = serde_json::json!({
        "name": mat.name,
        "pbrMetallicRoughness": {
            "baseColorFactor": base_color,
            "metallicFactor": mat.metallic.clamp(0.0, 1.0),
            "roughnessFactor": mat.roughness.clamp(0.0, 1.0),
        }
    });
    if is_alpha_blended(mat) {
        obj["alphaMode"] = serde_json::json!("BLEND");
    }
    if mat.double_sided {
        obj["doubleSided"] = serde_json::json!(true);
    }
    let mut mat_exts = serde_json::Map::new();
    if has_emissive(mat) {
        let em = [
            srgb_to_linear(mat.emissive[0]),
            srgb_to_linear(mat.emissive[1]),
            srgb_to_linear(mat.emissive[2]),
        ];
        obj["emissiveFactor"] = serde_json::json!(em);
        if (mat.emissive_strength - 1.0).abs() > 1e-4 {
            used_extensions.insert("KHR_materials_emissive_strength");
            mat_exts.insert(
                "KHR_materials_emissive_strength".into(),
                serde_json::json!({ "emissiveStrength": mat.emissive_strength.max(0.0) }),
            );
        }
    }
    let trans = mat.transmission.clamp(0.0, 1.0);
    if trans > 1e-4 {
        used_extensions.insert("KHR_materials_transmission");
        mat_exts.insert(
            "KHR_materials_transmission".into(),
            serde_json::json!({ "transmissionFactor": trans }),
        );
    }
    let ior = mat.ior.clamp(1.0, 3.0);
    if (ior - 1.5).abs() > 1e-4 {
        used_extensions.insert("KHR_materials_ior");
        mat_exts.insert(
            "KHR_materials_ior".into(),
            serde_json::json!({ "ior": ior }),
        );
    }
    if !mat_exts.is_empty() {
        obj["extensions"] = serde_json::Value::Object(mat_exts);
    }
    obj
}

#[inline]
fn zup_to_yup_pos(p: [f32; 3], scale: f64) -> [f32; 3] {
    [
        (f64::from(p[0]) * scale) as f32,
        (f64::from(p[2]) * scale) as f32,
        (-f64::from(p[1]) * scale) as f32,
    ]
}

#[inline]
fn zup_to_yup_dir(n: [f32; 3]) -> [f32; 3] {
    [n[0], n[2], -n[1]]
}

#[inline]
fn normalize_unit_yup(n: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    for cand in [n, fallback] {
        if cand[0].is_finite() && cand[1].is_finite() && cand[2].is_finite() {
            let l2 = f64::from(cand[0]) * f64::from(cand[0])
                + f64::from(cand[1]) * f64::from(cand[1])
                + f64::from(cand[2]) * f64::from(cand[2]);
            if l2 > 1e-12 {
                let inv = 1.0 / l2.sqrt();
                return [
                    (f64::from(cand[0]) * inv) as f32,
                    (f64::from(cand[1]) * inv) as f32,
                    (f64::from(cand[2]) * inv) as f32,
                ];
            }
        }
    }
    [0.0, 1.0, 0.0]
}

#[inline]
fn tri_flat_normal_zup(p0: [f32; 3], p1: [f32; 3], p2: [f32; 3]) -> [f32; 3] {
    let e1 = [
        f64::from(p1[0]) - f64::from(p0[0]),
        f64::from(p1[1]) - f64::from(p0[1]),
        f64::from(p1[2]) - f64::from(p0[2]),
    ];
    let e2 = [
        f64::from(p2[0]) - f64::from(p0[0]),
        f64::from(p2[1]) - f64::from(p0[1]),
        f64::from(p2[2]) - f64::from(p0[2]),
    ];
    let cx = e1[1] * e2[2] - e1[2] * e2[1];
    let cy = e1[2] * e2[0] - e1[0] * e2[2];
    let cz = e1[0] * e2[1] - e1[1] * e2[0];
    let len = (cx * cx + cy * cy + cz * cz).sqrt();
    if len > 1e-18 {
        [(cx / len) as f32, (cy / len) as f32, (cz / len) as f32]
    } else {
        [0.0, 0.0, 1.0]
    }
}

struct PackedGlbGroup {
    local_mat_idx: usize,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    bmin: [f32; 3],
    bmax: [f32; 3],
}

fn pack_part_glb_groups(part: &Part, scale: f64) -> Vec<PackedGlbGroup> {
    let uvs_slice = part.uvs.as_deref().filter(|u| u.len() == part.verts.len());
    let nrms_slice = part
        .normals
        .as_deref()
        .filter(|n| n.len() == part.verts.len());
    let palette_len = part.material_palette().len();

    type VertKey = ([u32; 3], [u32; 3], [u32; 2]);
    struct Builder {
        positions: Vec<[f32; 3]>,
        normals: Vec<[f32; 3]>,
        uvs: Vec<[f32; 2]>,
        indices: Vec<u32>,
        bmin: [f32; 3],
        bmax: [f32; 3],
        cache: HashMap<VertKey, u32>,
    }

    let mut groups: Vec<Builder> = (0..palette_len)
        .map(|_| Builder {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            indices: Vec::new(),
            bmin: [f32::INFINITY; 3],
            bmax: [f32::NEG_INFINITY; 3],
            cache: HashMap::new(),
        })
        .collect();

    for (tri_idx, tri) in part.indices.as_chunks::<3>().0.iter().enumerate() {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= part.verts.len() || i1 >= part.verts.len() || i2 >= part.verts.len() {
            continue;
        }
        let local_mat_idx = part.triangle_material_index(tri_idx);
        let grp = &mut groups[local_mat_idx];
        let fallback_yup = zup_to_yup_dir(tri_flat_normal_zup(
            part.verts[i0],
            part.verts[i1],
            part.verts[i2],
        ));

        let mut out_tri = [0u32; 3];
        for (slot, vi) in [i0, i1, i2].into_iter().enumerate() {
            let p = zup_to_yup_pos(part.verts[vi], scale);
            let n = match nrms_slice {
                Some(ns) => normalize_unit_yup(zup_to_yup_dir(ns[vi]), fallback_yup),
                None => normalize_unit_yup(fallback_yup, [0.0, 1.0, 0.0]),
            };
            let uv_opt = uvs_slice.map(|us| {
                let u = us[vi];
                [
                    if u[0].is_finite() { u[0] } else { 0.0 },
                    if u[1].is_finite() { u[1] } else { 0.0 },
                ]
            });
            let uv_key = match uv_opt {
                Some(uv) => [f32_bits_canon(uv[0]), f32_bits_canon(uv[1])],
                None => [0, 0],
            };
            let key: VertKey = (
                [
                    f32_bits_canon(p[0]),
                    f32_bits_canon(p[1]),
                    f32_bits_canon(p[2]),
                ],
                [
                    f32_bits_canon(n[0]),
                    f32_bits_canon(n[1]),
                    f32_bits_canon(n[2]),
                ],
                uv_key,
            );
            let idx = *grp.cache.entry(key).or_insert_with(|| {
                let id = grp.positions.len() as u32;
                for (k, &coord) in p.iter().enumerate() {
                    grp.bmin[k] = grp.bmin[k].min(coord);
                    grp.bmax[k] = grp.bmax[k].max(coord);
                }
                grp.positions.push(p);
                grp.normals.push(n);
                if let Some(uv) = uv_opt {
                    grp.uvs.push(uv);
                }
                id
            });
            out_tri[slot] = idx;
        }
        if out_tri[0] != out_tri[1] && out_tri[1] != out_tri[2] && out_tri[2] != out_tri[0] {
            grp.indices.extend_from_slice(&out_tri);
        }
    }

    groups
        .into_iter()
        .enumerate()
        .filter(|(_, g)| !g.indices.is_empty() && !g.positions.is_empty())
        .map(|(local_mat_idx, g)| PackedGlbGroup {
            local_mat_idx,
            positions: g.positions,
            normals: g.normals,
            uvs: g.uvs,
            indices: g.indices,
            bmin: g.bmin,
            bmax: g.bmax,
        })
        .collect()
}

/// Serialize a multi-part [`Model`] to binary glTF 2.0 (`.glb`) preserving per-part names,
/// per-vertex `NORMAL`, optional `TEXCOORD_0` (omitted when `part.uvs` is `None`), and
/// per-part/per-face PBR materials.
pub(crate) fn write_model_glb(model: &Model) -> Result<Vec<u8>, KernelError> {
    if model.parts.is_empty() {
        return Err(KernelError::Failed(
            "cannot export a model with no parts".into(),
        ));
    }

    let scale = model.unit.meters_per_unit();
    let mut bin: Vec<u8> = Vec::new();
    let mut bviews: Vec<serde_json::Value> = Vec::new();
    let mut accessors: Vec<serde_json::Value> = Vec::new();
    let mut gltf_materials: Vec<serde_json::Value> = Vec::new();
    let mut mat_dedup: HashMap<String, usize> = HashMap::new();
    let mut used_extensions: BTreeSet<&'static str> = BTreeSet::new();
    let mut gltf_meshes: Vec<serde_json::Value> = Vec::new();
    let mut gltf_nodes: Vec<serde_json::Value> = Vec::new();

    for part in &model.parts {
        if part.verts.is_empty() || part.indices.len() < 3 {
            continue;
        }
        let packed = pack_part_glb_groups(part, scale);
        if packed.is_empty() {
            continue;
        }
        let palette = part.material_palette();
        let mut prims: Vec<serde_json::Value> = Vec::with_capacity(packed.len());

        for g in &packed {
            while (bin.len() & 3) != 0 {
                bin.push(0);
            }
            let pos_off = bin.len();
            for v in &g.positions {
                for c in v {
                    bin.extend_from_slice(&c.to_le_bytes());
                }
            }
            let pos_bv = bviews.len();
            bviews.push(serde_json::json!({
                "buffer": 0,
                "byteOffset": pos_off,
                "byteLength": g.positions.len() * 12,
                "target": 34962
            }));
            let pos_acc = accessors.len();
            accessors.push(serde_json::json!({
                "bufferView": pos_bv,
                "componentType": 5126,
                "count": g.positions.len(),
                "type": "VEC3",
                "min": g.bmin,
                "max": g.bmax
            }));

            let nrm_off = bin.len();
            for n in &g.normals {
                for c in n {
                    bin.extend_from_slice(&c.to_le_bytes());
                }
            }
            let nrm_bv = bviews.len();
            bviews.push(serde_json::json!({
                "buffer": 0,
                "byteOffset": nrm_off,
                "byteLength": g.normals.len() * 12,
                "target": 34962
            }));
            let nrm_acc = accessors.len();
            accessors.push(serde_json::json!({
                "bufferView": nrm_bv,
                "componentType": 5126,
                "count": g.normals.len(),
                "type": "VEC3"
            }));

            let uv_acc = if !g.uvs.is_empty() {
                let uv_off = bin.len();
                for uv in &g.uvs {
                    bin.extend_from_slice(&uv[0].to_le_bytes());
                    bin.extend_from_slice(&uv[1].to_le_bytes());
                }
                let uv_bv = bviews.len();
                bviews.push(serde_json::json!({
                    "buffer": 0,
                    "byteOffset": uv_off,
                    "byteLength": g.uvs.len() * 8,
                    "target": 34962
                }));
                let acc = accessors.len();
                accessors.push(serde_json::json!({
                    "bufferView": uv_bv,
                    "componentType": 5126,
                    "count": g.uvs.len(),
                    "type": "VEC2"
                }));
                Some(acc)
            } else {
                None
            };

            let idx_off = bin.len();
            let use_u16 = g.positions.len() < u16::MAX as usize;
            let (idx_ctype, idx_blen) = if use_u16 {
                for &ix in &g.indices {
                    bin.extend_from_slice(&(ix as u16).to_le_bytes());
                }
                (5123u32, g.indices.len() * 2)
            } else {
                for &ix in &g.indices {
                    bin.extend_from_slice(&ix.to_le_bytes());
                }
                (5125u32, g.indices.len() * 4)
            };
            while (bin.len() & 3) != 0 {
                bin.push(0);
            }
            let idx_bv = bviews.len();
            bviews.push(serde_json::json!({
                "buffer": 0,
                "byteOffset": idx_off,
                "byteLength": idx_blen,
                "target": 34963
            }));
            let idx_acc = accessors.len();
            accessors.push(serde_json::json!({
                "bufferView": idx_bv,
                "componentType": idx_ctype,
                "count": g.indices.len(),
                "type": "SCALAR"
            }));

            let mat = &palette[g.local_mat_idx.min(palette.len() - 1)];
            let key = material_dedup_key(mat);
            let mat_idx = *mat_dedup.entry(key).or_insert_with(|| {
                let id = gltf_materials.len();
                gltf_materials.push(build_gltf_material(mat, &mut used_extensions));
                id
            });

            let mut attrs = serde_json::json!({
                "POSITION": pos_acc,
                "NORMAL": nrm_acc
            });
            if let Some(uacc) = uv_acc {
                attrs["TEXCOORD_0"] = serde_json::json!(uacc);
            }
            prims.push(serde_json::json!({
                "attributes": attrs,
                "indices": idx_acc,
                "material": mat_idx,
                "mode": 4
            }));
        }

        let mesh_idx = gltf_meshes.len();
        gltf_meshes.push(serde_json::json!({
            "name": part.name,
            "primitives": prims
        }));
        gltf_nodes.push(serde_json::json!({
            "name": part.name,
            "mesh": mesh_idx
        }));
    }

    if gltf_meshes.is_empty() {
        return Err(KernelError::Failed(
            "cannot export empty model to GLB".into(),
        ));
    }

    let root_nodes: Vec<usize> = (0..gltf_nodes.len()).collect();
    let mut doc = serde_json::json!({
        "asset": {
            "version": "2.0",
            "generator": "theuth-3d (sculta-core 0.4.7)",
            "extras": { "forma_yup": true }
        },
        "scene": 0,
        "scenes": [{ "nodes": root_nodes }],
        "nodes": gltf_nodes,
        "meshes": gltf_meshes,
        "materials": gltf_materials,
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": bviews,
        "accessors": accessors
    });
    if !used_extensions.is_empty() {
        let exts: Vec<&str> = used_extensions.into_iter().collect();
        doc["extensionsUsed"] = serde_json::json!(exts);
    }

    let mut json_bytes = serde_json::to_vec(&doc)
        .map_err(|e| KernelError::Failed(format!("serialize GLB JSON: {e}")))?;
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0x4654_6C67u32.to_le_bytes()); // "glTF"
    out.extend_from_slice(&2u32.to_le_bytes()); // version 2
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // "JSON"
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // "BIN\0"
    out.extend_from_slice(&bin);
    Ok(out)
}

fn sanitize_obj_token(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        fallback.to_owned()
    } else {
        clean
    }
}

/// Serialize a [`Model`] to Wavefront `.obj` bytes with `vt`, `vn`, and `usemtl`.
///
/// Note: `Kernel::export` returns a single in-memory byte buffer, so no separate `.mtl`
/// sidecar file is written alongside the `.obj` text.
/// Parts with `uvs == None`, `normals == None`, and default material emit plain `v` + `f v1 v2 v3`
/// without `vt`, `vn`, or slash face syntax.
pub(crate) fn write_model_obj(model: &Model) -> Result<Vec<u8>, KernelError> {
    let non_empty: Vec<&Part> = model
        .parts
        .iter()
        .filter(|p| !p.verts.is_empty() && p.indices.len() >= 3)
        .collect();
    if non_empty.is_empty() {
        return Err(KernelError::Failed(
            "cannot export empty model to OBJ".into(),
        ));
    }

    let default_mat = Material::default();
    let any_custom_mat = non_empty
        .iter()
        .any(|p| p.materials.len() > 1 || p.material != default_mat);
    let single_plain = non_empty.len() == 1
        && non_empty[0].uvs.is_none()
        && non_empty[0].normals.is_none()
        && !any_custom_mat;

    let mut out = Vec::with_capacity(
        non_empty
            .iter()
            .map(|p| p.verts.len() * 48 + p.indices.len() * 12)
            .sum(),
    );
    writeln!(out, "# Exported by sculta-core 0.4")
        .map_err(|e| KernelError::Failed(format!("write OBJ header: {e}")))?;

    let mut v_off = 0usize;
    let mut vt_off = 0usize;
    let mut vn_off = 0usize;

    for part in non_empty {
        if !single_plain {
            let obj_name = sanitize_obj_token(&part.name, "part");
            writeln!(out, "o {obj_name}")
                .map_err(|e| KernelError::Failed(format!("write OBJ object: {e}")))?;
        }

        for v in &part.verts {
            writeln!(out, "v {:.6} {:.6} {:.6}", v[0], v[1], v[2])
                .map_err(|e| KernelError::Failed(format!("write OBJ vertex: {e}")))?;
        }

        let uvs = part.uvs.as_deref().filter(|u| u.len() == part.verts.len());
        if let Some(uvs) = uvs {
            for uv in uvs {
                let u = if uv[0].is_finite() { uv[0] } else { 0.0 };
                let v = if uv[1].is_finite() { uv[1] } else { 0.0 };
                writeln!(out, "vt {:.6} {:.6}", u, v)
                    .map_err(|e| KernelError::Failed(format!("write OBJ uv: {e}")))?;
            }
        }

        let nrms = part
            .normals
            .as_deref()
            .filter(|n| n.len() == part.verts.len());
        if let Some(nrms) = nrms {
            for n in nrms {
                let nx = if n[0].is_finite() { n[0] } else { 0.0 };
                let ny = if n[1].is_finite() { n[1] } else { 0.0 };
                let nz = if n[2].is_finite() { n[2] } else { 1.0 };
                writeln!(out, "vn {:.6} {:.6} {:.6}", nx, ny, nz)
                    .map_err(|e| KernelError::Failed(format!("write OBJ normal: {e}")))?;
            }
        }

        let emit_usemtl = any_custom_mat || part.materials.len() > 1;
        let mut active_mat: Option<usize> = None;

        for (tri_idx, tri) in part.indices.as_chunks::<3>().0.iter().enumerate() {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= part.verts.len() || i1 >= part.verts.len() || i2 >= part.verts.len() {
                continue;
            }
            if emit_usemtl {
                let mid = part.triangle_material_index(tri_idx);
                if active_mat != Some(mid) {
                    let mat_name =
                        sanitize_obj_token(&part.material_palette()[mid].name, "default");
                    writeln!(out, "usemtl {mat_name}")
                        .map_err(|e| KernelError::Failed(format!("write OBJ usemtl: {e}")))?;
                    active_mat = Some(mid);
                }
            }
            let (v0, v1, v2) = (v_off + i0 + 1, v_off + i1 + 1, v_off + i2 + 1);
            match (uvs.is_some(), nrms.is_some()) {
                (true, true) => {
                    let (t0, t1, t2) = (vt_off + i0 + 1, vt_off + i1 + 1, vt_off + i2 + 1);
                    let (n0, n1, n2) = (vn_off + i0 + 1, vn_off + i1 + 1, vn_off + i2 + 1);
                    writeln!(out, "f {v0}/{t0}/{n0} {v1}/{t1}/{n1} {v2}/{t2}/{n2}")
                }
                (true, false) => {
                    let (t0, t1, t2) = (vt_off + i0 + 1, vt_off + i1 + 1, vt_off + i2 + 1);
                    writeln!(out, "f {v0}/{t0} {v1}/{t1} {v2}/{t2}")
                }
                (false, true) => {
                    let (n0, n1, n2) = (vn_off + i0 + 1, vn_off + i1 + 1, vn_off + i2 + 1);
                    writeln!(out, "f {v0}//{n0} {v1}//{n1} {v2}//{n2}")
                }
                (false, false) => writeln!(out, "f {v0} {v1} {v2}"),
            }
            .map_err(|e| KernelError::Failed(format!("write OBJ face: {e}")))?;
        }

        v_off += part.verts.len();
        if uvs.is_some() {
            vt_off += part.verts.len();
        }
        if nrms.is_some() {
            vn_off += part.verts.len();
        }
    }

    Ok(out)
}

fn xml_escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn threemf_unit_name(unit: Unit) -> &'static str {
    match unit {
        Unit::Metre => "meter",
        Unit::Centimetre => "centimeter",
        Unit::Millimetre => "millimeter",
        Unit::Micrometre => "micron",
        Unit::Inch => "inch",
        Unit::Foot => "foot",
    }
}

fn rgba_to_3mf_hex(rgba: [f32; 4]) -> String {
    let ch = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    format!(
        "#{:02X}{:02X}{:02X}{:02X}",
        ch(rgba[0]),
        ch(rgba[1]),
        ch(rgba[2]),
        ch(rgba[3])
    )
}

fn zip_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn package_3mf_zip(model_xml: &str) -> Vec<u8> {
    let content_types = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
        r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
        r#"<Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>"#,
        r#"</Types>"#
    );
    let rels = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>"#,
        r#"</Relationships>"#
    );
    let files: [(&str, &[u8]); 3] = [
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("3D/3dmodel.model", model_xml.as_bytes()),
    ];

    let mut zip = Vec::with_capacity(model_xml.len() + 1024);
    let mut central = Vec::with_capacity(256);
    for (name, data) in &files {
        let off = zip.len() as u32;
        let crc = zip_crc32(data);
        let len = data.len() as u32;
        let nb = name.as_bytes();
        zip.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(nb);
        zip.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&off.to_le_bytes());
        central.extend_from_slice(nb);
    }
    let cd_off = zip.len() as u32;
    let cd_len = central.len() as u32;
    zip.extend_from_slice(&central);
    zip.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
    zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
    zip.extend_from_slice(&cd_len.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}

/// Serialize a [`Model`] to 3MF (OPC ZIP + XML) with per-part/per-face `<basematerials>`.
///
/// Note: 3MF UV coordinates (`m:texture2dgroup`) require an embedded raster texture image
/// (`m:texture2d` PNG/JPEG) per the 3MF Materials and Properties Extension; because [`Part`]
/// carries UV coordinates without raster textures, 3MF exports geometry and `<basematerials>`
/// only (no UVs).
pub(crate) fn write_model_3mf(model: &Model) -> Result<Vec<u8>, KernelError> {
    let non_empty: Vec<&Part> = model
        .parts
        .iter()
        .filter(|p| !p.verts.is_empty() && p.indices.len() >= 3)
        .collect();
    if non_empty.is_empty() {
        return Err(KernelError::Failed(
            "cannot export empty model to 3MF".into(),
        ));
    }

    let mut base_mats: Vec<(String, String)> = Vec::new();
    let mut mat_map: HashMap<(String, String), usize> = HashMap::new();
    let mut intern_mat = |mat: &Material| -> usize {
        let name = if mat.name.is_empty() {
            "default".to_owned()
        } else {
            mat.name.clone()
        };
        let color = rgba_to_3mf_hex(mat.base_color);
        let key = (name.clone(), color.clone());
        *mat_map.entry(key).or_insert_with(|| {
            let idx = base_mats.len();
            base_mats.push((name, color));
            idx
        })
    };

    let mut part_mat_indices: Vec<Vec<usize>> = Vec::with_capacity(non_empty.len());
    for part in &non_empty {
        let ids: Vec<usize> = part
            .material_palette()
            .iter()
            .map(&mut intern_mat)
            .collect();
        part_mat_indices.push(ids);
    }

    let est_v: usize = non_empty.iter().map(|p| p.verts.len()).sum();
    let est_f: usize = non_empty.iter().map(|p| p.indices.len() / 3).sum();
    let mut xml = String::with_capacity(est_v * 48 + est_f * 48 + 1024);
    xml.push_str(&format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><model unit="{}" xml:lang="en-US" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources>"#,
        threemf_unit_name(model.unit)
    ));

    xml.push_str(r#"<basematerials id="1">"#);
    for (name, color) in &base_mats {
        xml.push_str(&format!(
            r#"<base name="{}" displaycolor="{}"/>"#,
            xml_escape_attr(name),
            color
        ));
    }
    xml.push_str("</basematerials>");

    let mut obj_ids: Vec<usize> = Vec::with_capacity(non_empty.len());
    for (idx, part) in non_empty.iter().enumerate() {
        let oid = idx + 2;
        obj_ids.push(oid);
        let local_to_global = &part_mat_indices[idx];
        let default_pindex = local_to_global[0];
        let multi_mat = local_to_global.len() > 1;

        xml.push_str(&format!(
            r#"<object id="{oid}" name="{}" type="model" pid="1" pindex="{default_pindex}"><mesh><vertices>"#,
            xml_escape_attr(&part.name)
        ));
        for v in &part.verts {
            xml.push_str(&format!(
                r#"<vertex x="{:.6}" y="{:.6}" z="{:.6}"/>"#,
                v[0], v[1], v[2]
            ));
        }
        xml.push_str("</vertices><triangles>");
        for (tri_idx, tri) in part.indices.as_chunks::<3>().0.iter().enumerate() {
            let (a, b, c) = (tri[0], tri[1], tri[2]);
            if (a as usize) >= part.verts.len()
                || (b as usize) >= part.verts.len()
                || (c as usize) >= part.verts.len()
            {
                continue;
            }
            if multi_mat {
                let local = part.triangle_material_index(tri_idx);
                let global = local_to_global[local];
                xml.push_str(&format!(
                    r#"<triangle v1="{a}" v2="{b}" v3="{c}" pid="1" p1="{global}"/>"#
                ));
            } else {
                xml.push_str(&format!(r#"<triangle v1="{a}" v2="{b}" v3="{c}"/>"#));
            }
        }
        xml.push_str("</triangles></mesh></object>");
    }

    xml.push_str("</resources><build>");
    for oid in obj_ids {
        xml.push_str(&format!(r#"<item objectid="{oid}"/>"#));
    }
    xml.push_str("</build></model>");
    Ok(package_3mf_zip(&xml))
}
