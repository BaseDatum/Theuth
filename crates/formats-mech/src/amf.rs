//! AMF (ISO/ASTM 52915): XML `<amf unit>` with `<object><mesh><vertices>` and `<volume><triangle>`, materials
//! with `<color>`, and `<constellation>` instances (delta translation, rotation in degrees). The file may be a
//! zip holding one `.amf` member (inflated under the bomb guard; member names are never used as paths).

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use formats::{Ctx, FmtError};
use roxmltree::Node;
use serde_json::{Map, Value, json};

use crate::import::{
    IDENTITY, Mat4, apply, det3, inflate_capped, mul, num, read_maybe_gz, rotate, scene_unit,
    translate,
};
use crate::model::{Part, Scene};

pub fn sniff(path: &Path, head: &[u8]) -> u8 {
    let t = String::from_utf8_lossy(&head[..head.len().min(2048)]);
    if t.contains("<amf")
        && (t.trim_start().starts_with("<?xml") || t.trim_start().starts_with("<amf"))
    {
        return 95;
    }
    if head.starts_with(b"PK\x03\x04") && formats::ext_of(path) == "amf" {
        return 70;
    }
    0
}

/// The AMF XML text: the file itself, or its zip's `.amf` member (else its only member).
fn xml_bytes(path: &Path) -> Result<Vec<u8>, FmtError> {
    let raw = read_maybe_gz(path)?;
    if !raw.starts_with(b"PK\x03\x04") {
        return Ok(raw);
    }
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(&raw))
        .map_err(|e| FmtError::Parse(format!("AMF zip: {e}")))?;
    let names: Vec<String> = z
        .file_names()
        .filter_map(|n| n.ok())
        .map(|n| n.into_owned())
        .collect();
    let pick = names
        .iter()
        .find(|n| n.to_ascii_lowercase().ends_with(".amf"))
        .or_else(|| (names.len() == 1).then(|| &names[0]))
        .ok_or_else(|| {
            FmtError::Parse(format!("AMF zip holds no .amf member (members: {names:?})"))
        })?
        .clone();
    let f = z
        .by_name(&pick)
        .map_err(|e| FmtError::Parse(format!("AMF zip member: {e}")))?;
    let compressed = f.compressed_size();
    inflate_capped(f.take(u64::MAX), compressed, "AMF zip member")
}

fn child<'a, 'i>(n: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(tag))
}

fn child_num(n: Node, tag: &str) -> Option<f64> {
    child(n, tag)
        .and_then(|c| c.text())
        .and_then(|t| num(t.trim()))
}

fn color_of(n: Node) -> Option<[f32; 4]> {
    let c = child(n, "color")?;
    let ch = |t: &str| child_num(c, t).map(|v| v as f32);
    Some([ch("r")?, ch("g")?, ch("b")?, ch("a").unwrap_or(1.0)])
}

fn metres(unit: &str) -> f64 {
    match unit.to_ascii_lowercase().as_str() {
        "inch" => 0.0254,
        "feet" | "foot" => 0.3048,
        "meter" | "metre" => 1.0,
        "centimeter" | "centimetre" => 0.01,
        "micron" | "micrometer" => 1e-6,
        _ => 0.001,
    }
}

/// (volume label, material id, colour, triangles)
type Volume = (String, Option<String>, Option<[f32; 4]>, Vec<[u32; 3]>);

struct Obj {
    name: String,
    positions: Vec<[f64; 3]>,
    volumes: Vec<Volume>,
    color: Option<[f32; 4]>,
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let bytes = xml_bytes(path)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| FmtError::Parse(format!("AMF is not UTF-8: {e}")))?;
    let doc =
        roxmltree::Document::parse(text).map_err(|e| FmtError::Parse(format!("AMF XML: {e}")))?;
    let root = doc.root_element();
    if !root.has_tag_name("amf") {
        return Err(FmtError::Parse(format!(
            "root element <{}> is not <amf>",
            root.tag_name().name()
        )));
    }
    let unit = root.attribute("unit").unwrap_or("millimeter").to_string();
    let mut materials: HashMap<String, (String, Option<[f32; 4]>)> = HashMap::new();
    let mut objects: Vec<(String, Obj)> = Vec::new();
    for n in root.children().filter(Node::is_element) {
        ctx.check_deadline()?;
        match n.tag_name().name() {
            "material" => {
                let id = n.attribute("id").unwrap_or("").to_string();
                let name = n
                    .children()
                    .find(|c| c.has_tag_name("metadata") && c.attribute("type") == Some("name"))
                    .and_then(|c| c.text())
                    .unwrap_or(&id)
                    .to_string();
                materials.insert(id, (name, color_of(n)));
            }
            "object" => {
                let id = n.attribute("id").unwrap_or("").to_string();
                let name = n
                    .children()
                    .find(|c| c.has_tag_name("metadata") && c.attribute("type") == Some("name"))
                    .and_then(|c| c.text())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("object {id}"));
                let mut o = Obj {
                    name,
                    positions: Vec::new(),
                    volumes: Vec::new(),
                    color: color_of(n),
                };
                if let Some(mesh) = child(n, "mesh") {
                    if let Some(vs) = child(mesh, "vertices") {
                        for (i, v) in vs
                            .children()
                            .filter(|c| c.has_tag_name("vertex"))
                            .enumerate()
                        {
                            if i.is_multiple_of(65536) {
                                ctx.check_deadline()?;
                            }
                            let c = child(v, "coordinates");
                            let p = c.and_then(|c| {
                                Some([child_num(c, "x")?, child_num(c, "y")?, child_num(c, "z")?])
                            });
                            o.positions.push(p.ok_or_else(|| {
                                FmtError::Parse(format!("AMF object {id}: vertex {i} lacks x/y/z"))
                            })?);
                        }
                    }
                    for (k, vol) in mesh
                        .children()
                        .filter(|c| c.has_tag_name("volume"))
                        .enumerate()
                    {
                        let nv = o.positions.len() as u32;
                        let tris: Vec<[u32; 3]> = vol
                            .children()
                            .filter(|c| c.has_tag_name("triangle"))
                            .filter_map(|t| {
                                let g = |s| child_num(t, s).filter(|v| *v >= 0.0).map(|v| v as u32);
                                Some([g("v1")?, g("v2")?, g("v3")?])
                            })
                            .filter(|t| t.iter().all(|&i| i < nv))
                            .collect();
                        o.volumes.push((
                            format!("volume {}", k + 1),
                            vol.attribute("materialid").map(str::to_string),
                            color_of(vol),
                            tris,
                        ));
                    }
                }
                objects.push((id, o));
            }
            _ => {}
        }
    }
    // Build: constellation instances, else every object once.
    let by_id: HashMap<&str, &Obj> = objects.iter().map(|(id, o)| (id.as_str(), o)).collect();
    let mut placements: Vec<(&Obj, Mat4)> = Vec::new();
    let constellations: Vec<Node> = root
        .children()
        .filter(|c| c.has_tag_name("constellation"))
        .collect();
    let mut instanced = 0usize;
    for c in &constellations {
        for inst in c.children().filter(|i| i.has_tag_name("instance")) {
            let Some(o) = inst.attribute("objectid").and_then(|id| by_id.get(id)) else {
                continue;
            };
            let g = |t: &str| child_num(inst, t).unwrap_or(0.0);
            let rad = |d: f64| d.to_radians();
            // AMF: rotate about x, then y, then z (degrees), then translate.
            let m = mul(
                &translate([g("deltax"), g("deltay"), g("deltaz")]),
                &mul(
                    &rotate([0.0, 0.0, 1.0], rad(g("rz"))),
                    &mul(
                        &rotate([0.0, 1.0, 0.0], rad(g("ry"))),
                        &rotate([1.0, 0.0, 0.0], rad(g("rx"))),
                    ),
                ),
            );
            placements.push((o, m));
            instanced += 1;
        }
    }
    if placements.is_empty() {
        placements = objects.iter().map(|(_, o)| (o, IDENTITY)).collect();
    }
    let mut parts = Vec::new();
    for (o, m) in placements {
        ctx.check_deadline()?;
        let positions: Vec<[f64; 3]> = o.positions.iter().map(|p| apply(&m, *p)).collect();
        let flip = det3(&m) < 0.0;
        let multi = o.volumes.len() > 1;
        for (label, mat, vcol, tris) in &o.volumes {
            let mut tris = tris.clone();
            if flip {
                tris.iter_mut().for_each(|t| t.swap(1, 2));
            }
            let mref = mat.as_deref().and_then(|id| materials.get(id));
            parts.push(Part {
                name: if multi {
                    format!("{}/{label}", o.name)
                } else {
                    o.name.clone()
                },
                positions: positions.clone(),
                triangles: tris,
                color: vcol.or(mref.and_then(|m| m.1)).or(o.color),
                material: mref.map(|m| m.0.clone()),
            });
        }
    }
    let (units, k) = scene_unit(metres(&unit));
    let mut scene = Scene { parts, units };
    crate::import::scale_scene(&mut scene, k);
    let mut meta = Map::new();
    meta.insert("unit".into(), json!(unit));
    meta.insert("version".into(), json!(root.attribute("version")));
    meta.insert(
        "counts".into(),
        json!({"objects": objects.len(), "materials": materials.len(),
        "constellations": constellations.len(), "instances": instanced,
        "volumes": objects.iter().map(|(_, o)| o.volumes.len()).sum::<usize>()}),
    );
    meta.insert(
        "materials".into(),
        Value::Array(
            materials
                .iter()
                .take(ctx.max_rows)
                .map(|(id, (n, c))| json!({"id": id, "name": n, "color": c}))
                .collect(),
        ),
    );
    meta.insert("up_axis".into(), json!("Z (AMF build-platform convention)"));
    Ok((scene, meta))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_xml_root() {
        assert_eq!(
            sniff(
                Path::new("a.xml"),
                b"<?xml version=\"1.0\"?>\n<amf unit=\"inch\">"
            ),
            95
        );
        assert_eq!(
            sniff(Path::new("a.xml"), b"<?xml version=\"1.0\"?>\n<COLLADA>"),
            0
        );
    }
}
