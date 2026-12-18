//! 3D Studio `.3ds`: a little-endian chunk tree (`id: u16`, `len: u32` including the 6-byte header).
//! MAIN `4D4D` → EDIT `3D3D` → OBJECT `4000` (name) → TRI_MESH `4100` → vertices `4110`, faces `4120` (with
//! material groups `4130`); materials `AFFF` (name `A000`, diffuse `A020`); the keyframer `B000` holds the node
//! hierarchy (`B002` → `B010` name + parent). Vertices are stored in world space, so no transform is applied.

use std::collections::HashMap;
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};

use crate::meshio::MAX_MESH_FILE;
use crate::model::{Part, Scene};

const MAIN: u16 = 0x4D4D;
const VERSION: u16 = 0x0002;
const EDIT: u16 = 0x3D3D;
const MASTER_SCALE: u16 = 0x0100;
const MATERIAL: u16 = 0xAFFF;
const MAT_NAME: u16 = 0xA000;
const MAT_DIFFUSE: u16 = 0xA020;
const COLOR_F: u16 = 0x0010;
const COLOR_24: u16 = 0x0011;
const COLOR_24_GAMMA: u16 = 0x0012;
const COLOR_F_GAMMA: u16 = 0x0013;
const OBJECT: u16 = 0x4000;
const TRI_MESH: u16 = 0x4100;
const VERTICES: u16 = 0x4110;
const FACES: u16 = 0x4120;
const FACE_MAT: u16 = 0x4130;
const LIGHT: u16 = 0x4600;
const CAMERA: u16 = 0x4700;
const KEYFRAMER: u16 = 0xB000;
const OBJECT_NODE: u16 = 0xB002;
const NODE_HDR: u16 = 0xB010;

pub fn sniff(path: &Path, head: &[u8]) -> u8 {
    if head.len() < 12 || u16::from_le_bytes([head[0], head[1]]) != MAIN {
        return 0;
    }
    let len = u32::from_le_bytes([head[2], head[3], head[4], head[5]]) as u64;
    let first = u16::from_le_bytes([head[6], head[7]]);
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len == size && matches!(first, VERSION | EDIT | KEYFRAMER) {
        100
    } else if matches!(first, VERSION | EDIT) && len >= 12 {
        80
    } else {
        0
    }
}

/// The chunks directly inside `data`: `(id, body)`. A length running past the parent ends the walk.
fn chunks(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut off = 0usize;
    std::iter::from_fn(move || {
        if off + 6 > data.len() {
            return None;
        }
        let id = u16::from_le_bytes([data[off], data[off + 1]]);
        let len = u32::from_le_bytes([data[off + 2], data[off + 3], data[off + 4], data[off + 5]])
            as usize;
        if len < 6 || off.checked_add(len)? > data.len() {
            return None;
        }
        let body = &data[off + 6..off + len];
        off += len;
        Some((id, body))
    })
}

/// A NUL-terminated string and the rest.
fn cstr(b: &[u8]) -> (String, &[u8]) {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = String::from_utf8_lossy(&b[..end]).into_owned();
    (s, b.get(end + 1..).unwrap_or(&[]))
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]))
}

fn f32_at(b: &[u8], i: usize) -> Option<f32> {
    Some(f32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn read_color(body: &[u8]) -> Option<[f32; 4]> {
    // Prefer the gamma-corrected variants' siblings in file order; take the first colour given.
    for (id, b) in chunks(body) {
        match id {
            COLOR_F | COLOR_F_GAMMA if b.len() >= 12 => {
                return Some([f32_at(b, 0)?, f32_at(b, 4)?, f32_at(b, 8)?, 1.0]);
            }
            COLOR_24 | COLOR_24_GAMMA if b.len() >= 3 => {
                return Some([
                    b[0] as f32 / 255.0,
                    b[1] as f32 / 255.0,
                    b[2] as f32 / 255.0,
                    1.0,
                ]);
            }
            _ => {}
        }
    }
    None
}

struct Mesh {
    name: String,
    positions: Vec<[f64; 3]>,
    faces: Vec<[u32; 3]>,
    /// Material name per face (empty = none).
    groups: Vec<(String, Vec<u16>)>,
}

fn read_trimesh(name: &str, body: &[u8]) -> Mesh {
    let mut m = Mesh {
        name: name.to_string(),
        positions: Vec::new(),
        faces: Vec::new(),
        groups: Vec::new(),
    };
    for (id, b) in chunks(body) {
        match id {
            VERTICES => {
                let n = u16_at(b, 0).unwrap_or(0) as usize;
                m.positions = (0..n)
                    .map_while(|i| {
                        let o = 2 + i * 12;
                        Some([
                            f32_at(b, o)? as f64,
                            f32_at(b, o + 4)? as f64,
                            f32_at(b, o + 8)? as f64,
                        ])
                    })
                    .collect();
            }
            FACES => {
                let n = u16_at(b, 0).unwrap_or(0) as usize;
                let end = (2 + n * 8).min(b.len());
                m.faces = (0..n)
                    .map_while(|i| {
                        let o = 2 + i * 8;
                        Some([
                            u16_at(b, o)? as u32,
                            u16_at(b, o + 2)? as u32,
                            u16_at(b, o + 4)? as u32,
                        ])
                    })
                    .collect();
                for (sid, sb) in chunks(&b[end..]) {
                    if sid == FACE_MAT {
                        let (mat, rest) = cstr(sb);
                        let k = u16_at(rest, 0).unwrap_or(0) as usize;
                        let faces = (0..k).map_while(|i| u16_at(rest, 2 + i * 2)).collect();
                        m.groups.push((mat, faces));
                    }
                }
            }
            _ => {}
        }
    }
    m
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_MESH_FILE {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; mesh files above {MAX_MESH_FILE} bytes are not loaded"
        )));
    }
    let data = std::fs::read(path)?;
    let Some((MAIN, main)) = chunks(&data).next() else {
        return Err(FmtError::Parse("3DS: no MAIN (4D4D) chunk".into()));
    };
    let mut version = None;
    let mut master_scale = None;
    let mut materials: Vec<(String, Option<[f32; 4]>)> = Vec::new();
    let mut meshes = Vec::new();
    let (mut lights, mut cameras) = (0usize, 0usize);
    let mut nodes = Vec::new();
    for (id, b) in chunks(main) {
        ctx.check_deadline()?;
        match id {
            VERSION => {
                version = b
                    .get(..4)
                    .map(|v| u32::from_le_bytes(v.try_into().unwrap_or([0; 4])))
            }
            EDIT => {
                for (eid, eb) in chunks(b) {
                    ctx.check_deadline()?;
                    match eid {
                        MASTER_SCALE => master_scale = f32_at(eb, 0),
                        MATERIAL => {
                            let mut name = String::new();
                            let mut color = None;
                            for (mid, mb) in chunks(eb) {
                                match mid {
                                    MAT_NAME => name = cstr(mb).0,
                                    MAT_DIFFUSE => color = read_color(mb),
                                    _ => {}
                                }
                            }
                            materials.push((name, color));
                        }
                        OBJECT => {
                            let (name, rest) = cstr(eb);
                            for (oid, ob) in chunks(rest) {
                                match oid {
                                    TRI_MESH => meshes.push(read_trimesh(&name, ob)),
                                    LIGHT => lights += 1,
                                    CAMERA => cameras += 1,
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            KEYFRAMER => {
                for (kid, kb) in chunks(b) {
                    if kid == OBJECT_NODE
                        && let Some((_, hb)) = chunks(kb).find(|(i, _)| *i == NODE_HDR)
                    {
                        let (name, rest) = cstr(hb);
                        let parent = u16_at(rest, 4)
                            .map(|p| if p == 0xFFFF { -1 } else { p as i64 })
                            .unwrap_or(-1);
                        nodes.push(json!({"name": name, "parent": parent}));
                    }
                }
            }
            _ => {}
        }
    }
    let mat_color: HashMap<&str, Option<[f32; 4]>> =
        materials.iter().map(|(n, c)| (n.as_str(), *c)).collect();
    let mut parts = Vec::new();
    for m in &meshes {
        let nv = m.positions.len() as u32;
        let tris: Vec<[u32; 3]> = m
            .faces
            .iter()
            .copied()
            .filter(|t| t.iter().all(|&i| i < nv) && t[0] != t[1] && t[1] != t[2] && t[0] != t[2])
            .collect();
        // The material covering the most faces names the part's colour.
        let main_mat = m
            .groups
            .iter()
            .max_by_key(|(_, f)| f.len())
            .map(|(n, _)| n.clone());
        parts.push(Part {
            name: m.name.clone(),
            positions: m.positions.clone(),
            triangles: tris,
            color: main_mat
                .as_deref()
                .and_then(|n| mat_color.get(n).copied().flatten()),
            material: main_mat,
        });
    }
    let mut meta = Map::new();
    meta.insert("version".into(), json!(version));
    meta.insert("master_scale".into(), json!(master_scale));
    meta.insert(
        "counts".into(),
        json!({"objects": meshes.len(), "materials": materials.len(), "lights": lights,
        "cameras": cameras, "keyframer_nodes": nodes.len()}),
    );
    meta.insert(
        "materials".into(),
        Value::Array(
            materials
                .iter()
                .take(ctx.max_rows)
                .map(|(n, c)| json!({"name": n, "diffuse": c.map(|c| [c[0], c[1], c[2]])}))
                .collect(),
        ),
    );
    if !nodes.is_empty() {
        nodes.truncate(ctx.max_rows);
        meta.insert("hierarchy".into(), Value::Array(nodes));
    }
    meta.insert("up_axis".into(), json!("Z (3D Studio convention)"));
    meta.insert(
        "units_note".into(),
        json!("3DS stores no length unit (master_scale is the editor's display scale)"),
    );
    Ok((
        Scene {
            parts,
            units: "unitless",
        },
        meta,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_walk_stops_on_bad_length() {
        let mut d = vec![0x10, 0x00, 6, 0, 0, 0];
        d.extend_from_slice(&[0x11, 0x00, 200, 0, 0, 0, 1, 2]);
        let v: Vec<_> = chunks(&d).collect();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, 0x10);
    }
}
