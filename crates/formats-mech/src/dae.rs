//! COLLADA (.dae) import via `dae-parser`: mesh primitives placed by the visual-scene node hierarchy, with
//! profile_COMMON diffuse colours.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use dae_parser as d;
use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};

use crate::import::{self, Mat4, Up};
use crate::model::{Part, Scene};

/// Node nesting (including `<instance_node>` indirection) deeper than this is not walked.
const MAX_DEPTH: usize = 256;

pub fn sniff(head: &[u8]) -> u8 {
    let head = import::text_head(head);
    let mut h: &[u8] = &head;
    if let Some(rest) = h.strip_prefix(b"\xEF\xBB\xBF") {
        h = rest;
    }
    let start = h
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(h.len());
    if !h[start..].starts_with(b"<") {
        return 0;
    }
    if h.windows(8).any(|w| w == b"<COLLADA") {
        95
    } else {
        0
    }
}

fn frag(u: &d::Url) -> Option<&str> {
    match u {
        d::Url::Fragment(s) => Some(s),
        d::Url::Other(_) => None,
    }
}

/// COLLADA `<matrix>` is written row-major; `Mat4` is `m[col][row]`.
fn row_major(v: &[f32; 16]) -> Mat4 {
    let mut m = import::IDENTITY;
    for (r, row) in v.as_chunks::<4>().0.iter().enumerate() {
        for (c, &x) in row.iter().enumerate() {
            m[c][r] = x as f64;
        }
    }
    m
}

fn v3(v: &[f32; 3]) -> [f64; 3] {
    v.map(|x| x as f64)
}

fn color_of(p: &Option<d::WithSid<d::ColorParam>>) -> Result<Option<[f32; 4]>, &'static str> {
    match p.as_deref() {
        Some(d::ColorParam::Color(c)) => Ok(Some(**c)),
        Some(d::ColorParam::Texture(_)) => Err("textured diffuse ignored (no colour)"),
        Some(d::ColorParam::Param(_)) => Err("diffuse given by <param> reference ignored"),
        None => Ok(None),
    }
}

struct Loader<'a> {
    ctx: &'a Ctx,
    up: Up,
    geoms: HashMap<&'a str, &'a d::Geometry>,
    controllers: HashMap<&'a str, &'a d::Controller>,
    nodes: HashMap<&'a str, &'a d::Node>,
    /// material id → (display name, colour)
    materials: HashMap<&'a str, (String, Option<[f32; 4]>)>,
    parts: Vec<Part>,
    hierarchy: Vec<Value>,
    node_count: usize,
    notes: BTreeMap<String, usize>,
}

impl<'a> Loader<'a> {
    fn note(&mut self, s: impl Into<String>) {
        *self.notes.entry(s.into()).or_default() += 1;
    }

    fn walk(
        &mut self,
        node: &'a d::Node,
        parent: Option<&str>,
        world: &Mat4,
        depth: usize,
    ) -> Result<(), FmtError> {
        if depth > MAX_DEPTH {
            self.note(format!("nodes nested deeper than {MAX_DEPTH} skipped"));
            return Ok(());
        }
        self.ctx.check_deadline()?;
        let mut m = *world;
        for t in &node.transforms {
            let local = match t {
                d::Transform::Matrix(x) => row_major(&x.0),
                d::Transform::Translate(x) => import::translate(v3(&x.0)),
                d::Transform::Scale(x) => import::scale(v3(&x.0)),
                d::Transform::Rotate(x) => import::rotate(
                    [x.0[0] as f64, x.0[1] as f64, x.0[2] as f64],
                    (x.0[3] as f64).to_radians(),
                ),
                d::Transform::LookAt(_) => {
                    self.note("<lookat> transforms ignored");
                    continue;
                }
                d::Transform::Skew(_) => {
                    self.note("<skew> transforms ignored");
                    continue;
                }
            };
            m = import::mul(&m, &local);
        }
        let name = node
            .name
            .clone()
            .or_else(|| node.id.clone())
            .unwrap_or_else(|| format!("node{}", self.node_count));
        self.node_count += 1;
        if self.hierarchy.len() < self.ctx.max_rows {
            let ty = match node.ty {
                d::NodeType::Joint => "joint",
                d::NodeType::Node => "node",
            };
            let mut row = json!({"name": name, "parent": parent, "type": ty});
            if let Some(id) = &node.id {
                row["id"] = json!(id);
            }
            let inst: Vec<String> = node
                .instance_geometry
                .iter()
                .map(|g| format!("geometry {}", g.url.val))
                .chain(
                    node.instance_controller
                        .iter()
                        .map(|g| format!("controller {}", g.url.val)),
                )
                .chain(
                    node.instance_node
                        .iter()
                        .map(|g| format!("node {}", g.url.val)),
                )
                .collect();
            if !inst.is_empty() {
                row["instances"] = json!(inst);
            }
            self.hierarchy.push(row);
        }
        if !node.instance_camera.is_empty() {
            self.note("cameras ignored");
        }
        if !node.instance_light.is_empty() {
            self.note("lights ignored");
        }
        for ig in &node.instance_geometry {
            match frag(&ig.url.val).and_then(|id| self.geoms.get(id).copied()) {
                Some(g) => self.emit(g, ig.data.bind_material.as_ref(), &m, &name)?,
                None => self.note(format!("unresolved geometry reference {}", ig.url.val)),
            }
        }
        for ic in &node.instance_controller {
            let Some(c) = frag(&ic.url.val).and_then(|id| self.controllers.get(id).copied()) else {
                self.note(format!("unresolved controller reference {}", ic.url.val));
                continue;
            };
            let (src, bind) = match &c.element {
                d::ControlElement::Skin(s) => {
                    self.note("skin controllers placed at bind pose (skinning ignored)");
                    (&s.source.val, s.bind_shape_matrix.as_deref().map(row_major))
                }
                d::ControlElement::Morph(mo) => {
                    self.note("morph controllers use the base geometry (morph targets ignored)");
                    (&mo.source.val, None)
                }
            };
            match frag(src).and_then(|id| self.geoms.get(id).copied()) {
                Some(g) => {
                    let wm = bind.map_or(m, |b| import::mul(&m, &b));
                    self.emit(g, ic.data.bind_material.as_ref(), &wm, &name)?;
                }
                None => self.note(format!("controller source {src} not a geometry; skipped")),
            }
        }
        for inode in &node.instance_node {
            match frag(&inode.url.val).and_then(|id| self.nodes.get(id).copied()) {
                Some(n) => self.walk(n, Some(&name), &m, depth + 1)?,
                None => self.note(format!("unresolved node reference {}", inode.url.val)),
            }
        }
        for child in &node.children {
            self.walk(child, Some(&name), &m, depth + 1)?;
        }
        Ok(())
    }

    fn positions(&mut self, mesh: &d::Mesh) -> Option<Vec<[f64; 3]>> {
        let verts = mesh.vertices.as_ref()?;
        let input = verts.inputs.get(verts.position).or_else(|| {
            verts
                .inputs
                .iter()
                .find(|i| i.semantic == d::Semantic::Position)
        })?;
        let id = frag(&input.source)?;
        let src = mesh.sources.iter().find(|s| s.id.as_deref() == Some(id))?;
        let Some(d::ArrayElement::Float(arr)) = &src.array else {
            self.note("POSITION source without a float_array skipped");
            return None;
        };
        let acc = &src.accessor;
        let stride = acc.stride.max(1);
        if stride < 3 {
            self.note("POSITION accessor with stride < 3 skipped");
            return None;
        }
        let val = &arr.val;
        let avail = val.len().saturating_sub(acc.offset) / stride;
        let n = acc.count.min(avail);
        Some(
            (0..n)
                .map(|i| {
                    let b = acc.offset + i * stride;
                    [val[b] as f64, val[b + 1] as f64, val[b + 2] as f64]
                })
                .collect(),
        )
    }

    fn emit(
        &mut self,
        g: &'a d::Geometry,
        bind: Option<&'a d::BindMaterial>,
        m: &Mat4,
        node: &str,
    ) -> Result<(), FmtError> {
        let mesh = match &g.element {
            d::GeometryElement::Mesh(mesh) => mesh,
            d::GeometryElement::Spline(_) => {
                self.note("spline geometry ignored");
                return Ok(());
            }
            d::GeometryElement::ConvexHullOf(_) => {
                self.note("convex_hull_of geometry ignored");
                return Ok(());
            }
        };
        let Some(pos) = self.positions(mesh) else {
            self.note("mesh without a resolvable POSITION source skipped");
            return Ok(());
        };
        let npos = pos.len();
        let gname = g.name.as_deref().or(g.id.as_deref()).unwrap_or("geometry");
        let flip = import::det3(m) < 0.0;
        let tris_prims = mesh
            .elements
            .iter()
            .filter(|p| !matches!(p, d::Primitive::Lines(_) | d::Primitive::LineStrips(_)))
            .count();
        for (k, prim) in mesh.elements.iter().enumerate() {
            self.ctx.check_deadline()?;
            let (inputs, material, count) = match prim {
                d::Primitive::Lines(p) => (&p.inputs, &p.material, p.count),
                d::Primitive::LineStrips(p) => (&p.inputs, &p.material, p.count),
                d::Primitive::Polygons(p) => (&p.inputs, &p.material, p.count),
                d::Primitive::PolyList(p) => (&p.inputs, &p.material, p.count),
                d::Primitive::Triangles(p) => (&p.inputs, &p.material, p.count),
                d::Primitive::TriFans(p) => (&p.inputs, &p.material, p.count),
                d::Primitive::TriStrips(p) => (&p.inputs, &p.material, p.count),
            };
            if matches!(prim, d::Primitive::Lines(_) | d::Primitive::LineStrips(_)) {
                self.note("line primitives skipped");
                continue;
            }
            let Some(vin) = inputs.iter().find(|i| i.semantic == d::Semantic::Vertex) else {
                self.note("primitive without a VERTEX input skipped");
                continue;
            };
            let off = vin.offset as usize;
            let stride = inputs.stride.max(off + 1);
            // Vertex index of every corner of `p` (the interleaved stream's VERTEX column), bad indices as u32::MAX.
            let corners = |p: &[u32]| -> Vec<u32> {
                p.chunks(stride)
                    .filter_map(|c| c.get(off).copied())
                    .map(|i| if (i as usize) < npos { i } else { u32::MAX })
                    .collect()
            };
            let mut tris: Vec<[u32; 3]> = Vec::new();
            match prim {
                d::Primitive::Triangles(p) => {
                    if let Some(pr) = &p.data.prim {
                        for t in corners(pr).as_chunks::<3>().0 {
                            import::fan(t, npos, &mut tris);
                        }
                    }
                }
                d::Primitive::PolyList(p) => {
                    let c = corners(&p.data.prim);
                    let mut at = 0usize;
                    for (i, &n) in p.data.vcount.iter().enumerate() {
                        if i % 4096 == 0 {
                            self.ctx.check_deadline()?;
                        }
                        let n = n as usize;
                        let Some(face) = at.checked_add(n).and_then(|e| c.get(at..e)) else {
                            self.note("polylist vcount runs past <p>; truncated");
                            break;
                        };
                        import::fan(face, npos, &mut tris);
                        at += n;
                    }
                }
                d::Primitive::Polygons(p) => {
                    for ph in &p.data.0 {
                        if !ph.hole.is_empty() {
                            self.note("polygon holes ignored");
                        }
                        import::fan(&corners(&ph.verts), npos, &mut tris);
                    }
                }
                d::Primitive::TriFans(p) => {
                    for f in &p.data.prim {
                        import::fan(&corners(f), npos, &mut tris);
                    }
                }
                d::Primitive::TriStrips(p) => {
                    for s in &p.data.prim {
                        let c = corners(s);
                        for (i, w) in c.windows(3).enumerate() {
                            let t = if i % 2 == 0 {
                                [w[0], w[1], w[2]]
                            } else {
                                [w[1], w[0], w[2]]
                            };
                            import::fan(&t, npos, &mut tris);
                        }
                    }
                }
                d::Primitive::Lines(_) | d::Primitive::LineStrips(_) => {}
            }
            if tris.is_empty() {
                if count > 0 {
                    self.note("primitives with no valid triangles skipped");
                }
                continue;
            }
            // Compact to the vertices this primitive uses, in world space, Z-up.
            let mut remap: HashMap<u32, u32> = HashMap::new();
            let mut positions = Vec::new();
            for t in &mut tris {
                for v in t.iter_mut() {
                    *v = *remap.entry(*v).or_insert_with(|| {
                        positions.push(self.up.to_z_up(import::apply(m, pos[*v as usize])));
                        (positions.len() - 1) as u32
                    });
                }
                if flip {
                    t.swap(1, 2);
                }
            }
            let (mat_name, color) = match material.as_deref() {
                Some(sym) => {
                    let target = bind
                        .and_then(|b| b.instance_material.iter().find(|im| im.symbol == sym))
                        .and_then(|im| frag(&im.target.val));
                    match target.and_then(|id| self.materials.get(id)) {
                        Some((n, c)) => (Some(n.clone()), *c),
                        None => {
                            self.note(format!("unbound material symbol {sym}"));
                            (Some(sym.to_string()), None)
                        }
                    }
                }
                None => (None, None),
            };
            let name = if tris_prims > 1 {
                format!("{node}/{gname}#{k}")
            } else {
                format!("{node}/{gname}")
            };
            self.parts.push(Part {
                name,
                positions,
                triangles: tris,
                color,
                material: mat_name,
            });
        }
        Ok(())
    }
}

fn index_nodes<'a>(n: &'a d::Node, out: &mut HashMap<&'a str, &'a d::Node>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    if let Some(id) = &n.id {
        out.entry(id.as_str()).or_insert(n);
    }
    for c in &n.children {
        index_nodes(c, out, depth + 1);
    }
}

fn effect_color(e: &d::Effect) -> (Option<[f32; 4]>, Option<&'static str>) {
    for p in &e.profile {
        if let d::Profile::Common(pc) = p {
            for sh in &pc.technique.data.shaders {
                let r = match sh {
                    d::Shader::Phong(s) => color_of(&s.diffuse),
                    d::Shader::Blinn(s) => color_of(&s.diffuse),
                    d::Shader::Lambert(s) => color_of(&s.diffuse),
                    d::Shader::Constant(s) => color_of(&s.emission),
                };
                match r {
                    Ok(Some(c)) => return (Some(c), None),
                    Ok(None) => {}
                    Err(n) => return (None, Some(n)),
                }
            }
        }
    }
    (None, None)
}

fn date(d: &d::MaybeDateTime) -> String {
    match d {
        d::MaybeDateTime::Ok(t) => t.to_rfc3339(),
        d::MaybeDateTime::Error(s) => s.clone(),
    }
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let bytes = import::read_maybe_gz(path)?;
    let doc =
        std::panic::catch_unwind(|| d::Document::from_reader(std::io::Cursor::new(&bytes[..])))
            .map_err(|_| FmtError::Parse("COLLADA parser panicked on malformed input".into()))?
            .map_err(|e| FmtError::Parse(format!("COLLADA: {e:?}")))?;
    drop(bytes);

    let up = match doc.asset.up_axis {
        d::UpAxis::XUp => Up::X,
        d::UpAxis::YUp => Up::Y,
        d::UpAxis::ZUp => Up::Z,
    };
    let meter = doc.asset.unit.meter as f64;

    let mut ld = Loader {
        ctx,
        up,
        geoms: HashMap::new(),
        controllers: HashMap::new(),
        nodes: HashMap::new(),
        materials: HashMap::new(),
        parts: Vec::new(),
        hierarchy: Vec::new(),
        node_count: 0,
        notes: BTreeMap::new(),
    };
    for g in doc.iter::<d::Geometry>() {
        if let Some(id) = &g.id {
            ld.geoms.entry(id.as_str()).or_insert(g);
        }
    }
    for c in doc.iter::<d::Controller>() {
        if let Some(id) = &c.id {
            ld.controllers.entry(id.as_str()).or_insert(c);
        }
    }
    for n in doc.iter::<d::Node>() {
        index_nodes(n, &mut ld.nodes, 0);
    }
    let scenes: Vec<&d::VisualScene> = doc.iter::<d::VisualScene>().collect();
    for vs in &scenes {
        for n in &vs.nodes {
            index_nodes(n, &mut ld.nodes, 0);
        }
    }
    let effects: HashMap<&str, &d::Effect> = doc
        .iter::<d::Effect>()
        .map(|e| (e.id.as_str(), e))
        .collect();
    let mut mat_rows = Vec::new();
    for m in doc.iter::<d::Material>() {
        let (color, why) = match frag(&m.instance_effect.url.val).and_then(|id| effects.get(id)) {
            Some(e) => effect_color(e),
            None => (None, Some("material with unresolved effect")),
        };
        if let Some(w) = why {
            ld.note(w);
        }
        let name = m
            .name
            .clone()
            .or_else(|| m.id.clone())
            .unwrap_or_else(|| "material".into());
        if mat_rows.len() < ctx.max_rows {
            mat_rows.push(json!({"name": name, "id": m.id, "color": color}));
        }
        if let Some(id) = &m.id {
            ld.materials.entry(id.as_str()).or_insert((name, color));
        }
    }

    let chosen = doc
        .scene
        .as_ref()
        .and_then(|s| s.instance_visual_scene.as_ref())
        .and_then(|i| frag(&i.url.val))
        .and_then(|id| scenes.iter().find(|v| v.id.as_deref() == Some(id)).copied())
        .or_else(|| scenes.first().copied());
    match chosen {
        Some(vs) => {
            for n in &vs.nodes {
                ld.walk(n, None, &import::IDENTITY, 0)?;
            }
        }
        None => ld.note("no visual scene; nothing placed"),
    }

    let counts = json!({
        "geometries": doc.iter::<d::Geometry>().count(),
        "nodes": ld.node_count,
        "materials": doc.iter::<d::Material>().count(),
        "effects": effects.len(),
        "images": doc.iter::<d::Image>().count(),
        "controllers": doc.iter::<d::Controller>().count(),
        "cameras": doc.iter::<d::Camera>().count(),
        "lights": doc.iter::<d::Light>().count(),
        "animations": doc.iter::<d::Animation>().count(),
        "visual_scenes": scenes.len(),
    });
    if doc.iter::<d::Animation>().next().is_some() {
        ld.note("animations ignored");
    }

    let mut meta = Map::new();
    meta.insert(
        "up_axis".into(),
        json!(format!("{} (converted to Z-up)", up.label())),
    );
    meta.insert(
        "unit".into(),
        json!({"name": doc.asset.unit.name, "meter": meter}),
    );
    let mut asset = Map::new();
    if let Some(t) = doc
        .asset
        .contributor
        .iter()
        .find_map(|c| c.authoring_tool.clone())
    {
        asset.insert("authoring_tool".into(), json!(t));
    }
    asset.insert("created".into(), json!(date(&doc.asset.created)));
    asset.insert("modified".into(), json!(date(&doc.asset.modified)));
    meta.insert("asset".into(), Value::Object(asset));
    meta.insert("counts".into(), counts);
    meta.insert("materials".into(), json!(mat_rows));
    meta.insert("hierarchy".into(), json!(ld.hierarchy));
    if ld.node_count > ld.hierarchy.len() {
        meta.insert("hierarchy_truncated".into(), json!(true));
    }
    let notes: Vec<String> = ld
        .notes
        .iter()
        .map(|(n, &c)| {
            if c > 1 {
                format!("{n} (×{c})")
            } else {
                n.clone()
            }
        })
        .collect();
    meta.insert("notes".into(), json!(notes));

    let (units, k) = import::scene_unit(meter);
    let mut scene = Scene {
        parts: ld.parts,
        units,
    };
    import::scale_scene(&mut scene, k);
    Ok((scene, meta))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_collada() {
        assert_eq!(
            sniff(b"\xEF\xBB\xBF  <?xml version=\"1.0\"?>\n<COLLADA xmlns=\"x\">"),
            95
        );
        assert_eq!(sniff(b"<?xml version=\"1.0\"?><svg/>"), 0);
        assert_eq!(sniff(b"solid x <COLLADA"), 0);
    }
}
