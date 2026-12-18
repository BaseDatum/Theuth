//! PLY meshes (the files with a `face` element): vertices, polygon faces (fan-triangulated) and vertex colours,
//! via `ply-rs-bw`. Vertex-only PLY files are point clouds (`formats-pointcloud`), so `sniff` claims only meshes.

use std::path::Path;

use formats::{Ctx, FmtError};
use ply_rs_bw::ply::{Property, PropertyAccess};
use serde_json::{Map, Value, json};

use crate::import::fan;
use crate::meshio::MAX_MESH_FILE;
use crate::model::{Part, Scene};

/// The parser holds whole elements in memory: refuse above these counts.
const MAX_VERTICES: usize = 40_000_000;
const MAX_FACES: usize = 80_000_000;

/// `(has a vertex element, face count)` from the header text in `head`, or `None` when it is not PLY.
fn header_counts(head: &[u8]) -> Option<(bool, u64)> {
    if !(head.starts_with(b"ply\n") || head.starts_with(b"ply\r\n")) {
        return None;
    }
    let text = String::from_utf8_lossy(&head[..head.len().min(4096)]);
    let mut vertex = false;
    let mut faces = 0u64;
    for line in text.lines().take_while(|l| !l.starts_with("end_header")) {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.len() == 3 && w[0] == "element" {
            match w[1] {
                "vertex" => vertex = true,
                "face" => faces = w[2].parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    Some((vertex, faces))
}

/// 95 for a PLY with a vertex element and at least one face (beats the point-cloud reader's 50), else 0.
pub fn sniff(head: &[u8]) -> u8 {
    match header_counts(head) {
        Some((true, f)) if f > 0 => 95,
        _ => 0,
    }
}

#[derive(Default)]
struct V {
    p: [f64; 3],
    rgb: Option<[f32; 3]>,
}

fn scalar(p: &Property) -> Option<f64> {
    Some(match *p {
        Property::Char(v) => v as f64,
        Property::UChar(v) => v as f64,
        Property::Short(v) => v as f64,
        Property::UShort(v) => v as f64,
        Property::Int(v) => v as f64,
        Property::UInt(v) => v as f64,
        Property::Float(v) => v as f64,
        Property::Double(v) => v,
        _ => return None,
    })
}

impl PropertyAccess for V {
    fn new() -> Self {
        V::default()
    }
    fn set_property(&mut self, name: &str, prop: Property) -> ply_rs_bw::ply::PropertyAccessResult {
        use ply_rs_bw::ply::PropertyAccessResult as R;
        let k = match name {
            "x" => 0,
            "y" => 1,
            "z" => 2,
            "red" | "r" | "diffuse_red" => 3,
            "green" | "g" | "diffuse_green" => 4,
            "blue" | "b" | "diffuse_blue" => 5,
            _ => return R::Ignored,
        };
        // 8-bit channels are 0..255; float channels 0..1.
        let is_byte = matches!(prop, Property::UChar(_) | Property::Char(_));
        let Some(v) = scalar(&prop) else {
            return R::Ignored;
        };
        if k < 3 {
            self.p[k] = v;
        } else {
            let c = self.rgb.get_or_insert([0.0; 3]);
            c[k - 3] = if is_byte {
                (v / 255.0) as f32
            } else {
                v as f32
            };
        }
        R::Set
    }
}

#[derive(Default)]
struct F(Vec<u32>);

impl PropertyAccess for F {
    fn new() -> Self {
        F::default()
    }
    fn set_property(&mut self, name: &str, prop: Property) -> ply_rs_bw::ply::PropertyAccessResult {
        use ply_rs_bw::ply::PropertyAccessResult as R;
        if name != "vertex_indices" && name != "vertex_index" {
            return R::Ignored;
        }
        // Negative indices are invalid: map them past any vertex so `fan` drops the face.
        self.0 = match prop {
            Property::ListInt(v) => v
                .into_iter()
                .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
                .collect(),
            Property::ListUInt(v) => v,
            Property::ListShort(v) => v
                .into_iter()
                .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
                .collect(),
            Property::ListUShort(v) => v.into_iter().map(u32::from).collect(),
            Property::ListChar(v) => v
                .into_iter()
                .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
                .collect(),
            Property::ListUChar(v) => v.into_iter().map(u32::from).collect(),
            _ => return R::Ignored,
        };
        R::Set
    }
}

struct Skip;
impl PropertyAccess for Skip {
    fn new() -> Self {
        Skip
    }
}

fn perr<E: std::fmt::Display>(e: E) -> FmtError {
    FmtError::Parse(format!("PLY: {e}"))
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    use ply_rs_bw::parser::{Parser, Reader};
    let len = std::fs::metadata(path)?.len();
    if len > MAX_MESH_FILE {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; mesh files above {MAX_MESH_FILE} bytes are not loaded"
        )));
    }
    let mut r = Reader::new(std::io::BufReader::new(std::fs::File::open(path)?));
    let header = Parser::<Skip>::new().read_header(&mut r).map_err(perr)?;
    let mut verts: Vec<V> = Vec::new();
    let mut faces: Vec<F> = Vec::new();
    let mut elements = Vec::new();
    for el in header.elements.values() {
        ctx.check_deadline()?;
        elements.push(json!({"name": el.name, "count": el.count,
            "properties": el.properties.keys().collect::<Vec<_>>()}));
        match el.name.as_str() {
            "vertex" => {
                if el.count > MAX_VERTICES {
                    return Err(FmtError::TooLarge(format!(
                        "PLY vertex count {} exceeds {MAX_VERTICES}",
                        el.count
                    )));
                }
                verts = Parser::<V>::new()
                    .read_payload_for_element(&mut r, el, &header)
                    .map_err(perr)?;
            }
            "face" => {
                if el.count > MAX_FACES {
                    return Err(FmtError::TooLarge(format!(
                        "PLY face count {} exceeds {MAX_FACES}",
                        el.count
                    )));
                }
                faces = Parser::<F>::new()
                    .read_payload_for_element(&mut r, el, &header)
                    .map_err(perr)?;
            }
            _ => {
                Parser::<Skip>::new()
                    .read_payload_for_element(&mut r, el, &header)
                    .map_err(perr)?;
            }
        }
    }
    ctx.check_deadline()?;
    let n = verts.len();
    let mut triangles = Vec::with_capacity(faces.len());
    let mut polygons = 0usize;
    for f in &faces {
        if f.0.len() > 3 {
            polygons += 1;
        }
        fan(&f.0, n, &mut triangles);
    }
    let coloured: Vec<[f32; 3]> = verts.iter().filter_map(|v| v.rgb).collect();
    let color = (!coloured.is_empty()).then(|| {
        let k = coloured.len() as f32;
        let s = coloured
            .iter()
            .fold([0.0f32; 3], |a, c| [a[0] + c[0], a[1] + c[1], a[2] + c[2]]);
        [s[0] / k, s[1] / k, s[2] / k, 1.0]
    });
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ply")
        .to_string();
    let part = Part {
        name,
        positions: verts.iter().map(|v| v.p).collect(),
        triangles,
        color,
        material: None,
    };
    let mut meta = Map::new();
    meta.insert("encoding".into(), json!(format!("{:?}", header.encoding)));
    meta.insert(
        "version".into(),
        json!(format!("{}.{}", header.version.major, header.version.minor)),
    );
    meta.insert("comments".into(), json!(header.comments));
    meta.insert("elements".into(), Value::Array(elements));
    meta.insert(
        "faces".into(),
        json!({"count": faces.len(), "polygons_triangulated": polygons}),
    );
    meta.insert("vertex_colors".into(), json!(!coloured.is_empty()));
    if color.is_some() {
        meta.insert(
            "color_note".into(),
            json!("per-vertex colours are averaged into one part colour for renders and GLB"),
        );
    }
    meta.insert(
        "up_axis".into(),
        json!("as stored (PLY has no axis convention; read as Z-up)"),
    );
    Ok((
        Scene {
            parts: vec![part],
            units: "unitless",
        },
        meta,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_needs_faces() {
        assert_eq!(sniff(b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nelement face 1\nend_header\n"), 95);
        assert_eq!(
            sniff(b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nend_header\n"),
            0
        );
        assert_eq!(sniff(b"plyx"), 0);
    }
}
