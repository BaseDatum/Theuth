//! Format-independent ops over the mesh model: inspect, query, render, convert, diff.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use formats::mesh::Mesh;
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Map, Value, json};

use crate::model::{Element, Kind, Model, Set, Transform, quality_stats, round, round3};

pub fn stem(p: &Path) -> String {
    p.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mesh")
        .to_string()
}

fn cap<T: Clone>(ctx: &Ctx, v: &[T], truncated: &mut bool) -> Vec<T> {
    if v.len() > ctx.max_rows {
        *truncated = true;
    }
    v.iter().take(ctx.max_rows).cloned().collect()
}

// ---------------------------------------------------------------- inspect

pub fn inspect(ctx: &Ctx, m: &Model) -> Result<OpResult, FmtError> {
    let mut truncated = false;
    let by_kind: Map<String, Value> = m
        .counts_by_kind()
        .into_iter()
        .map(|(k, n)| (k.name().to_string(), json!(n)))
        .collect();
    let by_type: Map<String, Value> = m
        .counts_by_raw()
        .into_iter()
        .map(|(k, n)| (k, json!(n)))
        .collect();
    let groups: Vec<Value> = m
        .groups()
        .into_iter()
        .map(|(g, n)| json!({"name": g, "elements": n}))
        .collect();
    let set_json = |s: &Set| {
        let mut v = json!({"name": s.name, "count": s.ids.len()});
        if s.part != 0 {
            v["part"] = json!(m.part_name(s.part));
        }
        v
    };
    let nsets: Vec<Value> = m.node_sets.iter().map(set_json).collect();
    let esets: Vec<Value> = m.elem_sets.iter().map(set_json).collect();
    let mut parts = Vec::new();
    if m.parts.len() > 1 {
        for (i, p) in m.parts.iter().enumerate() {
            let i = i as u32;
            let nn = m.nodes.iter().filter(|n| n.part == i).count();
            let ne = m.elements.iter().filter(|e| e.part == i).count();
            if i == 0 && nn == 0 && ne == 0 {
                continue;
            }
            parts.push(json!({"name": if i == 0 { "(assembly/top level)" } else { p.as_str() }, "nodes": nn, "elements": ne}));
        }
    }
    let instances: Vec<Value> = m
        .instances
        .iter()
        .map(|i| json!({"name": i.name, "part": m.part_name(i.part), "translate": round3(i.translate), "rotate": i.rotate.map(|(a, b, d)| json!({"axis_a": round3(a), "axis_b": round3(b), "degrees": d}))}))
        .collect();
    // Dangling node references.
    let idx = m.node_index();
    let dangling = m
        .elements
        .iter()
        .flat_map(|e| e.nodes.iter().map(move |n| (e.part, *n)))
        .filter(|k| k.1 != 0 && !idx.contains_key(k))
        .count();
    let bounds = m.node_bounds().map(|(lo, hi)| json!({"min": round3(lo), "max": round3(hi), "size": round3([hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]])}));
    let mut summary = json!({
        "format": m.format,
        "version": m.version,
        "counts": {
            "nodes": m.nodes.len(),
            "elements": m.elements.len(),
            "parts": m.parts.len() - 1,
            "instances": m.instances.len(),
            "node_sets": m.node_sets.len(),
            "element_sets": m.elem_sets.len(),
            "materials": m.materials.len(),
            "sections_or_properties": m.sections.len(),
            "steps": m.steps.len(),
        },
        "elements_by_kind": by_kind,
        "elements_by_type": by_type,
        "groups": cap(ctx, &groups, &mut truncated),
        "node_sets": cap(ctx, &nsets, &mut truncated),
        "element_sets": cap(ctx, &esets, &mut truncated),
        "bounds": bounds,
        "units": m.units.clone().unwrap_or_else(|| json!("not declared (the format is unit-agnostic; units follow the analyst's consistent system)")),
        "quality": quality_stats(m),
    });
    if !parts.is_empty() {
        summary["parts"] = json!(parts);
    }
    if !instances.is_empty() {
        summary["instances"] = json!(cap(ctx, &instances, &mut truncated));
    }
    if !m.materials.is_empty() {
        let mats: Map<String, Value> = m
            .materials
            .iter()
            .take(ctx.max_rows)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        summary["materials"] = Value::Object(mats);
    }
    if !m.sections.is_empty() {
        summary["sections_or_properties"] = json!(cap(ctx, &m.sections, &mut truncated));
    }
    if !m.steps.is_empty() {
        summary["steps"] = json!(cap(ctx, &m.steps, &mut truncated));
    }
    if dangling > 0 {
        summary["dangling_node_references"] = json!(dangling);
    }
    if !m.includes.is_empty() {
        summary["includes"] = json!(m.includes);
    }
    if !m.meta.is_empty() {
        summary["meta"] = Value::Object(m.meta.clone());
    }
    if !m.warnings.is_empty() {
        summary["warnings"] = json!(m.warnings);
    }
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

// ---------------------------------------------------------------- query

pub fn query_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "target": {"type": "string", "enum": ["elements", "nodes"], "default": "elements", "description": "Return element rows or node rows."},
            "ids": {"type": "array", "items": {"type": "integer"}, "description": "Only these ids."},
            "id_range": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2, "description": "Inclusive [first, last] id range."},
            "set": {"type": "string", "description": "Members of this node set (target=nodes) or element set (target=elements); for nodes, an element set selects the nodes of its elements. Case-insensitive. Nastran sets are named \"PID n\", \"SPC n\", \"SET1 n\"; Gmsh sets are physical group names."},
            "kind": {"type": "string", "description": "Element kind (tri3, quad4, tet4, tet10, hex8, hex20, wedge6, pyr5, line2, rigid, ...) or source type name (C3D8R, CHEXA, gmsh:4)."},
            "group": {"type": "string", "description": "Element group (Gmsh physical name, Abaqus ELSET of the *ELEMENT block, Nastran \"PID n\")."},
            "part": {"type": "string", "description": "Abaqus part name."},
            "box": {"type": "object", "properties": {"min": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "max": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}}, "required": ["min", "max"], "description": "Axis-aligned box (part coordinates): nodes inside it, or elements whose centroid is inside it."},
            "csv": {"type": "boolean", "description": "Always write the full result as CSV (written automatically above 100 rows)."}
        }
    })
}

pub fn query(ctx: &Ctx, m: &Model, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    let target = args["target"].as_str().unwrap_or("elements");
    let ids: Option<BTreeSet<u64>> = args["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).collect());
    let range = args["id_range"]
        .as_array()
        .and_then(|a| Some((a.first()?.as_u64()?, a.get(1)?.as_u64()?)));
    let part = match args["part"].as_str() {
        Some(p) => Some(
            m.parts
                .iter()
                .position(|x| x.eq_ignore_ascii_case(p))
                .ok_or_else(|| {
                    FmtError::Args(format!("no part {p:?}; parts: {:?}", &m.parts[1..]))
                })? as u32,
        ),
        None => None,
    };
    let bx = match &args["box"] {
        Value::Null => None,
        b => {
            let v = |k: &str| -> Result<[f64; 3], FmtError> {
                let a = b[k]
                    .as_array()
                    .filter(|a| a.len() == 3)
                    .ok_or_else(|| FmtError::Args(format!("box.{k} must be [x,y,z]")))?;
                Ok([
                    a[0].as_f64().unwrap_or(0.0),
                    a[1].as_f64().unwrap_or(0.0),
                    a[2].as_f64().unwrap_or(0.0),
                ])
            };
            Some((v("min")?, v("max")?))
        }
    };
    let inside =
        |p: [f64; 3]| bx.is_none_or(|(lo, hi)| (0..3).all(|k| p[k] >= lo[k] && p[k] <= hi[k]));
    let id_ok = |id: u64| {
        ids.as_ref().is_none_or(|s| s.contains(&id))
            && range.is_none_or(|(a, b)| id >= a && id <= b)
    };
    let idx = m.node_index();
    let set_name = args["set"].as_str();
    let headers: Vec<String>;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut json_rows: Vec<Value> = Vec::new();
    match target {
        "nodes" => {
            let members: Option<BTreeSet<(u32, u64)>> = match set_name {
                Some(s) => Some(if let Some(ns) = m.find_node_set(s) {
                    ns.ids.iter().map(|&i| (ns.part, i)).collect()
                } else if let Some(es) = m.find_elem_set(s) {
                    let eids: BTreeSet<u64> = es.ids.iter().copied().collect();
                    m.elements
                        .iter()
                        .filter(|e| e.part == es.part && eids.contains(&e.id))
                        .flat_map(|e| e.nodes.iter().map(|&n| (e.part, n)))
                        .collect()
                } else {
                    return Err(FmtError::Args(format!("no node or element set {s:?}")));
                }),
                None => None,
            };
            headers = ["id", "part", "x", "y", "z"].map(String::from).to_vec();
            for (i, n) in m.nodes.iter().enumerate() {
                if i % 65536 == 0 {
                    ctx.check_deadline()?;
                }
                if !id_ok(n.id)
                    || part.is_some_and(|p| p != n.part)
                    || !inside(n.xyz)
                    || members
                        .as_ref()
                        .is_some_and(|s| !s.contains(&(n.part, n.id)))
                {
                    continue;
                }
                if json_rows.len() < ctx.max_rows {
                    let mut r = json!({"id": n.id, "xyz": [n.xyz[0], n.xyz[1], n.xyz[2]]});
                    if n.part != 0 {
                        r["part"] = json!(m.part_name(n.part));
                    }
                    json_rows.push(r);
                }
                rows.push(vec![
                    n.id.to_string(),
                    m.part_name(n.part).to_string(),
                    n.xyz[0].to_string(),
                    n.xyz[1].to_string(),
                    n.xyz[2].to_string(),
                ]);
            }
        }
        "elements" => {
            let members: Option<BTreeSet<(u32, u64)>> = match set_name {
                Some(s) => {
                    let es = m.find_elem_set(s).ok_or_else(|| {
                        FmtError::Args(format!(
                            "no element set {s:?}; sets: {:?}",
                            m.elem_sets
                                .iter()
                                .take(30)
                                .map(|s| &s.name)
                                .collect::<Vec<_>>()
                        ))
                    })?;
                    Some(es.ids.iter().map(|&i| (es.part, i)).collect())
                }
                None => None,
            };
            let kind = args["kind"].as_str();
            let group = args["group"].as_str();
            headers = ["id", "part", "kind", "type", "group", "property", "nodes"]
                .map(String::from)
                .to_vec();
            for (i, e) in m.elements.iter().enumerate() {
                if i % 65536 == 0 {
                    ctx.check_deadline()?;
                }
                if !id_ok(e.id)
                    || part.is_some_and(|p| p != e.part)
                    || members
                        .as_ref()
                        .is_some_and(|s| !s.contains(&(e.part, e.id)))
                    || kind.is_some_and(|k| {
                        !e.kind.name().eq_ignore_ascii_case(k) && !e.raw.eq_ignore_ascii_case(k)
                    })
                    || group.is_some_and(|g| !e.group.eq_ignore_ascii_case(g))
                {
                    continue;
                }
                if bx.is_some() {
                    let pts: Vec<[f64; 3]> = e
                        .nodes
                        .iter()
                        .filter_map(|n| idx.get(&(e.part, *n)).map(|&i| m.nodes[i as usize].xyz))
                        .collect();
                    if pts.is_empty() {
                        continue;
                    }
                    let c = pts
                        .iter()
                        .fold([0.0; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
                    let k = pts.len() as f64;
                    if !inside([c[0] / k, c[1] / k, c[2] / k]) {
                        continue;
                    }
                }
                if json_rows.len() < ctx.max_rows {
                    let mut r = json!({"id": e.id, "kind": e.kind.name(), "type": e.raw, "group": e.group, "nodes": e.nodes});
                    if let Some(p) = &e.prop {
                        r["property"] = json!(p);
                    }
                    if e.part != 0 {
                        r["part"] = json!(m.part_name(e.part));
                    }
                    json_rows.push(r);
                }
                rows.push(vec![
                    e.id.to_string(),
                    m.part_name(e.part).to_string(),
                    e.kind.name().to_string(),
                    e.raw.clone(),
                    e.group.clone(),
                    e.prop.clone().unwrap_or_default(),
                    e.nodes
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(" "),
                ]);
            }
        }
        t => {
            return Err(FmtError::Args(format!(
                "target must be \"elements\" or \"nodes\", not {t:?}"
            )));
        }
    }
    let total = rows.len();
    let truncated = total > json_rows.len();
    let mut outputs = Vec::new();
    if total > 100 || args["csv"].as_bool() == Some(true) {
        let p = ctx.out_path(&format!("{stem}-{target}"), "csv");
        formats::table::write_csv(&headers, &rows, &p)?;
        outputs.push(Output::file(p));
    }
    Ok(OpResult {
        summary: json!({"target": target, "matched": total, "rows": json_rows}),
        outputs,
        truncated,
    })
}

// ---------------------------------------------------------------- surface extraction

const PALETTE: [[u8; 3]; 20] = [
    [31, 119, 180],
    [255, 127, 14],
    [44, 160, 44],
    [214, 39, 40],
    [148, 103, 189],
    [140, 86, 75],
    [227, 119, 194],
    [127, 127, 127],
    [188, 189, 34],
    [23, 190, 207],
    [174, 199, 232],
    [255, 187, 120],
    [152, 223, 138],
    [255, 152, 150],
    [197, 176, 213],
    [196, 156, 148],
    [247, 182, 210],
    [199, 199, 199],
    [219, 219, 141],
    [158, 218, 229],
];

/// Display colour: the rasteriser shades the given values directly, so pass sRGB fractions.
fn lin(c: [u8; 3]) -> [f32; 4] {
    let f = |v: u8| v as f32 / 255.0;
    [f(c[0]), f(c[1]), f(c[2]), 1.0]
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Placement of the model's parts: one block per (part, transform).
pub struct Placed {
    pub blocks: Vec<(u32, Transform, String)>,
    /// Per placed vertex: node index.
    pub verts: Vec<[f64; 3]>,
    base: Vec<usize>,
    rank: Vec<u32>,
    idx: HashMap<(u32, u64), u32>,
}

impl Placed {
    pub fn new(m: &Model) -> Placed {
        let mut part_nodes: Vec<Vec<u32>> = vec![Vec::new(); m.parts.len().max(1)];
        let mut rank = vec![0u32; m.nodes.len()];
        for (i, n) in m.nodes.iter().enumerate() {
            let v = &mut part_nodes[n.part as usize];
            rank[i] = v.len() as u32;
            v.push(i as u32);
        }
        let tf = m.transforms();
        let mut blocks = Vec::new();
        for p in 0..m.parts.len() as u32 {
            match tf.get(&p) {
                Some(ts) => {
                    for (t, inst) in ts.iter().zip(m.instances.iter().filter(|i| i.part == p)) {
                        blocks.push((p, *t, inst.name.clone()));
                    }
                }
                None => blocks.push((p, Transform::IDENTITY, m.part_name(p).to_string())),
            }
        }
        let mut verts = Vec::new();
        let mut base = Vec::new();
        for (p, t, _) in &blocks {
            base.push(verts.len());
            for &ni in &part_nodes[*p as usize] {
                verts.push(t.apply(m.nodes[ni as usize].xyz));
            }
        }
        Placed {
            blocks,
            verts,
            base,
            rank,
            idx: m.node_index(),
        }
    }

    pub fn vertex(&self, block: usize, part: u32, id: u64) -> Option<u32> {
        let ni = *self.idx.get(&(part, id))?;
        Some((self.base[block] + self.rank[ni as usize] as usize) as u32)
    }

    pub fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for p in &self.verts {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k] as f32);
                hi[k] = hi[k].max(p[k] as f32);
            }
        }
        if lo[0].is_finite() {
            (lo, hi)
        } else {
            ([0.0; 3], [1.0; 3])
        }
    }
}

pub struct Surface {
    /// color key → (triangles as placed-vertex triples)
    pub tris: BTreeMap<String, Vec<[u32; 3]>>,
    /// color key → line segments (beams, rigid spokes)
    pub lines: BTreeMap<String, Vec<[u32; 2]>>,
    /// color key → element edges of the drawn faces (no triangulation diagonals)
    pub edges: BTreeMap<String, BTreeSet<(u32, u32)>>,
    /// key → element count
    pub elems: BTreeMap<String, usize>,
}

impl Surface {
    fn polygon(&mut self, key: &str, vs: &[u32]) {
        let t = self.tris.entry(key.to_string()).or_default();
        for j in 1..vs.len() - 1 {
            t.push([vs[0], vs[j], vs[j + 1]]);
        }
        let e = self.edges.entry(key.to_string()).or_default();
        for j in 0..vs.len() {
            let (a, b) = (vs[j], vs[(j + 1) % vs.len()]);
            e.insert((a.min(b), a.max(b)));
        }
    }
}

/// Boundary faces of solids + all shell faces + line elements, keyed by `key(element)`.
pub fn surface(
    ctx: &Ctx,
    m: &Model,
    pl: &Placed,
    key: &dyn Fn(&Element) -> Option<String>,
) -> Result<Surface, FmtError> {
    let mut face_count: HashMap<[u32; 4], (u32, usize, usize, usize)> = HashMap::new();
    let mut shell_faces: std::collections::HashSet<[u32; 4]> = std::collections::HashSet::new();
    let mut s = Surface {
        tris: BTreeMap::new(),
        lines: BTreeMap::new(),
        edges: BTreeMap::new(),
        elems: BTreeMap::new(),
    };
    let mut keys: Vec<String> = Vec::new();
    let mut key_of: HashMap<String, usize> = HashMap::new();
    let mut elem_key: Vec<Option<usize>> = Vec::with_capacity(m.elements.len());
    for e in &m.elements {
        elem_key.push(key(e).map(|k| {
            *key_of.entry(k.clone()).or_insert_with(|| {
                keys.push(k);
                keys.len() - 1
            })
        }));
    }
    for (b, (part, _, _)) in pl.blocks.iter().enumerate() {
        for (ei, e) in m.elements.iter().enumerate() {
            if ei % 65536 == 0 {
                ctx.check_deadline()?;
            }
            if e.part != *part {
                continue;
            }
            let Some(k) = elem_key[ei] else { continue };
            *s.elems.entry(keys[k].clone()).or_insert(0) += 1;
            let v: Vec<Option<u32>> = e.nodes.iter().map(|&n| pl.vertex(b, e.part, n)).collect();
            match e.kind.dim() {
                3 => {
                    for (fi, f) in e.kind.faces().iter().enumerate() {
                        let mut kk = [u32::MAX; 4];
                        let mut ok = true;
                        for (j, &c) in f.iter().enumerate() {
                            match v.get(c).copied().flatten() {
                                Some(x) => kk[j] = x,
                                None => ok = false,
                            }
                        }
                        if !ok {
                            continue;
                        }
                        kk.sort_unstable();
                        let ent = face_count.entry(kk).or_insert((0, ei, fi, b));
                        ent.0 += 1;
                    }
                }
                2 => {
                    let f = e.kind.faces()[0];
                    let vs: Option<Vec<u32>> =
                        f.iter().map(|&c| v.get(c).copied().flatten()).collect();
                    if let Some(vs) = vs {
                        let mut kk = [u32::MAX; 4];
                        for (j, &x) in vs.iter().take(4).enumerate() {
                            kk[j] = x;
                        }
                        kk.sort_unstable();
                        shell_faces.insert(kk);
                        s.polygon(&keys[k], &vs);
                    }
                }
                1 => {
                    if let (Some(Some(a)), Some(Some(c))) = (v.first(), v.get(1)) {
                        s.lines.entry(keys[k].clone()).or_default().push([*a, *c]);
                    }
                }
                _ => {
                    if e.kind == Kind::Rigid
                        && let Some(Some(c)) = v.first()
                    {
                        let l = s.lines.entry(keys[k].clone()).or_default();
                        for o in v.iter().skip(1).flatten() {
                            l.push([*c, *o]);
                        }
                    }
                }
            }
        }
    }
    for (kk, (count, ei, fi, b)) in face_count {
        // Interior faces, and boundary faces already drawn by a coincident shell/surface element, are skipped.
        if count != 1 || shell_faces.contains(&kk) {
            continue;
        }
        let e = &m.elements[ei];
        let Some(k) = elem_key[ei] else { continue };
        let f = e.kind.faces()[fi];
        let vs: Option<Vec<u32>> = f
            .iter()
            .map(|&c| pl.vertex(b, e.part, e.nodes[c]))
            .collect();
        if let Some(vs) = vs {
            s.polygon(&keys[k], &vs);
        }
    }
    // Deterministic triangle order (HashMap iteration above is not).
    for t in s.tris.values_mut() {
        t.sort_unstable();
    }
    Ok(s)
}

fn tube(a: [f32; 3], b: [f32; 3], r: f32, pos: &mut Vec<[f32; 3]>, idx: &mut Vec<u32>) {
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if l <= 0.0 {
        return;
    }
    let d = [d[0] / l, d[1] / l, d[2] / l];
    let h = if d[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let c = |u: [f32; 3], v: [f32; 3]| {
        [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ]
    };
    let u = c(d, h);
    let ul = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
    let u = [u[0] / ul * r, u[1] / ul * r, u[2] / ul * r];
    let w = c(d, u);
    let base = pos.len() as u32;
    for p in [a, b] {
        for (su, sw) in [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)] {
            pos.push([
                p[0] + su * u[0] + sw * w[0],
                p[1] + su * u[1] + sw * w[1],
                p[2] + su * u[2] + sw * w[2],
            ]);
        }
    }
    for k in 0..4u32 {
        let n = (k + 1) % 4;
        idx.extend_from_slice(&[
            base + k,
            base + n,
            base + 4 + n,
            base + k,
            base + 4 + n,
            base + 4 + k,
        ]);
    }
}

/// Most element edges drawn as an overlay on shaded faces; above this the overlay is dropped (it would be noise).
const EDGE_OVERLAY_MAX: usize = 150_000;

/// Build render meshes: one per key with its colour, tubes for line elements, and optionally the element edges
/// (a dark overlay on shaded faces, or the only geometry in wireframe mode). Returns whether edges were drawn.
pub fn build_meshes(
    pl: &Placed,
    s: &Surface,
    colors: &HashMap<String, [f32; 4]>,
    wireframe: bool,
    edges: bool,
) -> Result<(Vec<Mesh>, bool), FmtError> {
    let (lo, hi) = pl.bounds();
    let diag = ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2))
        .sqrt()
        .max(1e-9);
    let r = diag * 0.0012;
    let p32 = |i: u32| {
        let p = pl.verts[i as usize];
        [p[0] as f32, p[1] as f32, p[2] as f32]
    };
    let total_edges: usize = s.edges.values().map(BTreeSet::len).sum();
    if wireframe && total_edges > 400_000 {
        return Err(FmtError::TooLarge(format!(
            "{total_edges} wireframe edges; render shaded or filter groups"
        )));
    }
    let mut meshes = Vec::new();
    let keys: BTreeSet<&String> = s.tris.keys().chain(s.lines.keys()).collect();
    for key in keys {
        let color = colors.get(key).copied().unwrap_or([0.6, 0.6, 0.6, 1.0]);
        let mut pos = Vec::new();
        let mut idx = Vec::new();
        let mut local: HashMap<u32, u32> = HashMap::new();
        if !wireframe {
            for t in s.tris.get(key).into_iter().flatten() {
                for &v in t {
                    let li = *local.entry(v).or_insert_with(|| {
                        pos.push(p32(v));
                        (pos.len() - 1) as u32
                    });
                    idx.push(li);
                }
            }
        }
        let mut segs: Vec<[u32; 2]> = s.lines.get(key).cloned().unwrap_or_default();
        if wireframe {
            segs.extend(s.edges.get(key).into_iter().flatten().map(|&(a, b)| [a, b]));
        }
        for sg in &segs {
            tube(p32(sg[0]), p32(sg[1]), r, &mut pos, &mut idx);
        }
        if !idx.is_empty() {
            meshes.push(Mesh {
                name: key.clone(),
                positions: pos,
                normals: None,
                indices: idx,
                color: Some(color),
            });
        }
    }
    let overlay = !wireframe && edges && total_edges > 0 && total_edges <= EDGE_OVERLAY_MAX;
    if overlay {
        let mut all: BTreeSet<(u32, u32)> = BTreeSet::new();
        for e in s.edges.values() {
            all.extend(e.iter().copied());
        }
        let (mut pos, mut idx) = (Vec::new(), Vec::new());
        for (a, b) in all {
            tube(p32(a), p32(b), diag * 0.0005, &mut pos, &mut idx);
        }
        meshes.push(Mesh {
            name: "element edges".into(),
            positions: pos,
            normals: None,
            indices: idx,
            color: Some([0.12, 0.13, 0.15, 1.0]),
        });
    }
    Ok((meshes, overlay))
}

fn color_key(by: &str) -> Result<Box<dyn Fn(&Model, &Element) -> String>, FmtError> {
    Ok(match by {
        "group" => Box::new(|_, e| e.group.clone()),
        "part" => Box::new(|m, e| {
            let p = m.part_name(e.part);
            if p.is_empty() {
                "(top level)".into()
            } else {
                p.to_string()
            }
        }),
        "prop" | "property" | "material" => {
            Box::new(|_, e| e.prop.clone().unwrap_or_else(|| "(none)".into()))
        }
        "type" | "kind" => Box::new(|_, e| e.raw.clone()),
        o => {
            return Err(FmtError::Args(format!(
                "color_by must be group|part|property|type, not {o:?}"
            )));
        }
    })
}

pub fn render_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "view": {"type": "string", "enum": ["iso", "top", "bottom", "front", "back", "right", "left"], "default": "iso", "description": "Orthographic camera (Z-up)."},
            "width": {"type": "integer", "minimum": 200, "maximum": 8000, "default": 1600, "description": "PNG width in pixels."},
            "color_by": {"type": "string", "enum": ["group", "part", "property", "type"], "default": "group", "description": "Colour surfaces by element group (Gmsh physical group / Abaqus ELSET / Nastran PID), Abaqus part, material/property, or element type."},
            "wireframe": {"type": "boolean", "default": false, "description": "Draw only the element edges of the outer surface (coloured by key) instead of shaded faces."},
            "edges": {"type": "boolean", "default": true, "description": "Overlay dark element edges on shaded faces (skipped above 150k edges)."},
            "groups": {"type": "array", "items": {"type": "string"}, "description": "Only these colour keys (e.g. group names)."},
            "glb": {"type": "boolean", "default": true, "description": "Also write the surface mesh as GLB."}
        }
    })
}

fn sel_groups(args: &Value) -> Option<BTreeSet<String>> {
    args["groups"].as_array().map(|a| {
        a.iter()
            .filter_map(|v| v.as_str().map(|s| s.to_ascii_lowercase()))
            .collect()
    })
}

pub fn render(ctx: &Ctx, m: &Model, args: &Value, stem: &str) -> Result<OpResult, FmtError> {
    let view = args["view"].as_str().unwrap_or("iso");
    let width = args["width"].as_u64().unwrap_or(1600).clamp(200, 8000) as u32;
    let by = args["color_by"].as_str().unwrap_or("group");
    let wire = args["wireframe"].as_bool().unwrap_or(false);
    let keyf = color_key(by)?;
    let only = sel_groups(args);
    let pl = Placed::new(m);
    let surf = surface(ctx, m, &pl, &|e| {
        let k = keyf(m, e);
        only.as_ref()
            .is_none_or(|o| o.contains(&k.to_ascii_lowercase()))
            .then_some(k)
    })?;
    if surf.elems.is_empty() {
        return Err(FmtError::Args(
            "nothing to render: no elements match".into(),
        ));
    }
    let mut colors = HashMap::new();
    let mut legend = Vec::new();
    for (i, (k, n)) in surf.elems.iter().enumerate() {
        let c = PALETTE[i % PALETTE.len()];
        colors.insert(k.clone(), lin(c));
        legend.push((k.clone(), c, *n));
    }
    let (meshes, edges_drawn) = build_meshes(
        &pl,
        &surf,
        &colors,
        wire,
        args["edges"].as_bool().unwrap_or(true),
    )?;
    if meshes.is_empty() {
        return Err(FmtError::Args(
            "the selection has no drawable faces or lines (point/unknown elements only)".into(),
        ));
    }
    let raw = ctx.out_path(&format!("{stem}-{view}-raw"), "png");
    formats::mesh::render_png(&meshes, &raw, view, width)?;
    let png = ctx.out_path(&format!("{stem}-{view}"), "png");
    let title = format!(
        "{stem} · {} nodes · {} elements · {view}{}",
        m.nodes.len(),
        m.elements.len(),
        if wire { " · wireframe" } else { "" }
    );
    compose(
        &raw,
        &png,
        &title,
        &format!("colour by {by}"),
        &legend,
        width,
    )?;
    let _ = std::fs::remove_file(&raw);
    let mut outputs = vec![Output::file(&png).with_role(view)];
    if args["glb"].as_bool().unwrap_or(true) && !wire {
        let glb = ctx.out_path(stem, "glb");
        let faces: Vec<Mesh> = meshes
            .iter()
            .filter(|m| m.name != "element edges")
            .cloned()
            .collect();
        formats::mesh::write_glb(&faces, &glb)?;
        outputs.push(Output::file(glb));
    }
    let tris: usize = surf.tris.values().map(Vec::len).sum();
    let segs: usize = surf.lines.values().map(Vec::len).sum();
    Ok(OpResult {
        summary: json!({
            "view": view,
            "color_by": by,
            "wireframe": wire,
            "edges": edges_drawn,
            "surface_triangles": tris,
            "line_segments": segs,
            "legend": legend.iter().map(|(k, c, n)| json!({"key": k, "color": hex(*c), "elements": n})).collect::<Vec<_>>(),
        }),
        outputs,
        truncated: false,
    })
}

/// Wrap a raster render in a titled frame with a colour legend.
pub fn compose(
    raw: &Path,
    out: &Path,
    title: &str,
    subtitle: &str,
    legend: &[(String, [u8; 3], usize)],
    width: u32,
) -> Result<(), FmtError> {
    let bytes = std::fs::read(raw)?;
    let (w, h) = png_size(&bytes).unwrap_or((width, width * 3 / 4));
    let shown: Vec<&(String, [u8; 3], usize)> = legend.iter().take(24).collect();
    let row = 26u32;
    let head = 64u32;
    let mut svg = String::new();
    let total_h = head + h;
    let _ = write!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{total_h}" viewBox="0 0 {w} {total_h}"><rect width="100%" height="100%" fill="#ffffff"/><image x="0" y="{head}" width="{w}" height="{h}" href="data:image/png;base64,{}"/><text x="24" y="34" font-family="Helvetica, Arial, sans-serif" font-size="22" font-weight="600" fill="#1f2328">{}</text><text x="24" y="56" font-family="Helvetica, Arial, sans-serif" font-size="15" fill="#57606a">{}</text>"##,
        b64(&bytes),
        esc(title),
        esc(subtitle)
    );
    if !shown.is_empty() {
        let lw = shown
            .iter()
            .map(|(k, _, n)| (k.chars().count() + n.to_string().len() + 3) as u32 * 9)
            .max()
            .unwrap_or(100)
            .clamp(120, 520)
            + 44;
        let lh = shown.len() as u32 * row + 16 + if legend.len() > shown.len() { row } else { 0 };
        let x0 = w.saturating_sub(lw + 20);
        let y0 = head + 12;
        let _ = write!(
            svg,
            r##"<rect x="{x0}" y="{y0}" width="{lw}" height="{lh}" rx="6" fill="#ffffff" fill-opacity="0.92" stroke="#d0d7de"/>"##
        );
        for (i, (k, c, n)) in shown.iter().enumerate() {
            let y = y0 + 10 + i as u32 * row;
            let _ = write!(
                svg,
                r##"<rect x="{}" y="{}" width="16" height="16" rx="3" fill="{}"/><text x="{}" y="{}" font-family="Helvetica, Arial, sans-serif" font-size="15" fill="#1f2328">{} <tspan fill="#57606a">({n})</tspan></text>"##,
                x0 + 12,
                y + 2,
                hex(*c),
                x0 + 36,
                y + 15,
                esc(k)
            );
        }
        if legend.len() > shown.len() {
            let y = y0 + 10 + shown.len() as u32 * row;
            let _ = write!(
                svg,
                r##"<text x="{}" y="{}" font-family="Helvetica, Arial, sans-serif" font-size="14" fill="#57606a">+{} more</text>"##,
                x0 + 12,
                y + 15,
                legend.len() - shown.len()
            );
        }
    }
    svg.push_str("</svg>");
    formats::render::svg_to_png(&svg, out, w)
}

fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[1..4] != b"PNG" {
        return None;
    }
    Some((
        u32::from_be_bytes(b[16..20].try_into().ok()?),
        u32::from_be_bytes(b[20..24].try_into().ok()?),
    ))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

// ---------------------------------------------------------------- convert

/// A single-part model with instance placement applied and ids made unique across instances.
pub fn flatten(m: &Model) -> (Model, Vec<String>) {
    if m.parts.len() <= 1 && m.instances.is_empty() {
        return (m.clone(), Vec::new());
    }
    let pl = Placed::new(m);
    let mut out = Model {
        format: m.format,
        version: m.version.clone(),
        parts: vec![String::new()],
        materials: m.materials.clone(),
        sections: m.sections.clone(),
        steps: m.steps.clone(),
        units: m.units.clone(),
        meta: m.meta.clone(),
        ..Default::default()
    };
    let mut notes = Vec::new();
    let live: Vec<usize> = (0..pl.blocks.len())
        .filter(|&b| {
            let p = pl.blocks[b].0;
            m.nodes.iter().any(|n| n.part == p) || m.elements.iter().any(|e| e.part == p)
        })
        .collect();
    let multi = live.len() > 1;
    let (mut noff, mut eoff) = (0u64, 0u64);
    for &b in &live {
        let (p, t, name) = &pl.blocks[b];
        let prefix = if multi && !name.is_empty() {
            format!("{name}.")
        } else {
            String::new()
        };
        let (mut nmax, mut emax) = (0u64, 0u64);
        for n in m.nodes.iter().filter(|n| n.part == *p) {
            out.nodes.push(crate::model::Node {
                id: n.id + noff,
                part: 0,
                xyz: t.apply(n.xyz),
            });
            nmax = nmax.max(n.id);
        }
        for e in m.elements.iter().filter(|e| e.part == *p) {
            let mut e2 = e.clone();
            e2.id += eoff;
            e2.part = 0;
            e2.nodes = e.nodes.iter().map(|n| n + noff).collect();
            e2.group = format!("{prefix}{}", e.group);
            out.elements.push(e2);
            emax = emax.max(e.id);
        }
        for s in m.node_sets.iter().filter(|s| s.part == *p) {
            out.node_sets.push(Set {
                name: format!("{prefix}{}", s.name),
                part: 0,
                ids: s.ids.iter().map(|i| i + noff).collect(),
            });
        }
        for s in m.elem_sets.iter().filter(|s| s.part == *p) {
            out.elem_sets.push(Set {
                name: format!("{prefix}{}", s.name),
                part: 0,
                ids: s.ids.iter().map(|i| i + eoff).collect(),
            });
        }
        if multi && (noff > 0 || eoff > 0) {
            notes.push(format!(
                "{}: node ids +{noff}, element ids +{eoff}",
                if name.is_empty() { "(top level)" } else { name }
            ));
        }
        noff += nmax;
        eoff += emax;
    }
    (out, notes)
}

pub fn convert_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "version": {"type": "string", "enum": ["4.1", "2.2"], "default": "4.1", "description": "MSH version when converting to msh (ASCII)."},
            "view": {"type": "string", "description": "glb only: ignored (GLB is view-independent)."}
        },
        "description": "Targets: msh (Gmsh 4.1/2.2 ASCII), inp (Abaqus), bdf (Nastran bulk data, GRID large field), vtu (VTK XML ASCII, cell data group/element_id), csv (nodes + elements tables), json (whole model), glb (outer surface). Multi-instance Abaqus models are flattened: instance placement applied, ids offset per instance (listed in the summary)."
    })
}

pub const CONVERT_TO: &[&str] = &["msh", "inp", "bdf", "vtu", "csv", "json", "glb"];

pub fn convert(
    ctx: &Ctx,
    m: &Model,
    to: &str,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let (flat, notes) = flatten(m);
    let mut warnings: Vec<String> = Vec::new();
    let mut outputs = Vec::new();
    let mut summary = json!({"to": to, "nodes": flat.nodes.len(), "elements": flat.elements.len()});
    match to {
        "msh" => {
            let v = args["version"].as_str().unwrap_or("4.1");
            if v != "4.1" && v != "2.2" {
                return Err(FmtError::Args("version must be \"4.1\" or \"2.2\"".into()));
            }
            let p = ctx.out_path(stem, "msh");
            std::fs::write(&p, crate::gmsh::write(&flat, v == "4.1", &mut warnings))?;
            summary["version"] = json!(v);
            outputs.push(Output::file(p));
        }
        "inp" => {
            let p = ctx.out_path(stem, "inp");
            std::fs::write(&p, crate::abaqus::write(&flat, &mut warnings))?;
            outputs.push(Output::file(p));
        }
        "bdf" | "nas" | "dat" => {
            let p = ctx.out_path(stem, to);
            std::fs::write(&p, crate::nastran::write(&flat, &mut warnings))?;
            outputs.push(Output::file(p));
        }
        "vtu" => {
            let p = ctx.out_path(stem, "vtu");
            std::fs::write(&p, write_vtu(&flat, &mut warnings))?;
            outputs.push(Output::file(p));
        }
        "csv" => {
            let np = ctx.out_path(&format!("{stem}-nodes"), "csv");
            let rows: Vec<Vec<String>> = flat
                .nodes
                .iter()
                .map(|n| {
                    vec![
                        n.id.to_string(),
                        n.xyz[0].to_string(),
                        n.xyz[1].to_string(),
                        n.xyz[2].to_string(),
                    ]
                })
                .collect();
            formats::table::write_csv(&["id", "x", "y", "z"].map(String::from), &rows, &np)?;
            let ep = ctx.out_path(&format!("{stem}-elements"), "csv");
            let rows: Vec<Vec<String>> = flat
                .elements
                .iter()
                .map(|e| {
                    vec![
                        e.id.to_string(),
                        e.kind.name().into(),
                        e.raw.clone(),
                        e.group.clone(),
                        e.prop.clone().unwrap_or_default(),
                        e.nodes
                            .iter()
                            .map(u64::to_string)
                            .collect::<Vec<_>>()
                            .join(" "),
                    ]
                })
                .collect();
            formats::table::write_csv(
                &["id", "kind", "type", "group", "property", "nodes"].map(String::from),
                &rows,
                &ep,
            )?;
            outputs.push(Output::file(np).with_role("nodes"));
            outputs.push(Output::file(ep).with_role("elements"));
        }
        "json" => {
            let p = ctx.out_path(stem, "json");
            let v = model_json(m);
            std::fs::write(
                &p,
                serde_json::to_vec(&v).map_err(|e| FmtError::Other(e.to_string()))?,
            )?;
            outputs.push(Output::file(p));
        }
        "glb" => {
            let pl = Placed::new(m);
            let surf = surface(ctx, m, &pl, &|e| Some(e.group.clone()))?;
            let colors: HashMap<String, [f32; 4]> = surf
                .elems
                .keys()
                .enumerate()
                .map(|(i, k)| (k.clone(), lin(PALETTE[i % PALETTE.len()])))
                .collect();
            let (meshes, _) = build_meshes(&pl, &surf, &colors, false, false)?;
            let p = ctx.out_path(stem, "glb");
            formats::mesh::write_glb(&meshes, &p)?;
            summary["meshes"] = json!(meshes.len());
            outputs.push(Output::file(p));
        }
        o => {
            return Err(FmtError::Unsupported(format!(
                "convert to {o:?}; targets: {CONVERT_TO:?}"
            )));
        }
    }
    if !notes.is_empty() {
        summary["flattened"] = json!(notes);
    }
    if !warnings.is_empty() {
        summary["warnings"] = json!(warnings);
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated: false,
    })
}

pub fn model_json(m: &Model) -> Value {
    json!({
        "format": m.format,
        "version": m.version,
        "parts": m.parts,
        "instances": m.instances.iter().map(|i| json!({"name": i.name, "part": m.part_name(i.part), "translate": i.translate, "rotate": i.rotate})).collect::<Vec<_>>(),
        "nodes": m.nodes.iter().map(|n| json!([n.id, m.part_name(n.part), n.xyz[0], n.xyz[1], n.xyz[2]])).collect::<Vec<_>>(),
        "node_columns": ["id", "part", "x", "y", "z"],
        "elements": m.elements.iter().map(|e| json!({"id": e.id, "part": m.part_name(e.part), "kind": e.kind.name(), "type": e.raw, "group": e.group, "property": e.prop, "nodes": e.nodes})).collect::<Vec<_>>(),
        "node_sets": m.node_sets.iter().map(|s| json!({"name": s.name, "part": m.part_name(s.part), "ids": s.ids})).collect::<Vec<_>>(),
        "element_sets": m.elem_sets.iter().map(|s| json!({"name": s.name, "part": m.part_name(s.part), "ids": s.ids})).collect::<Vec<_>>(),
        "materials": m.materials,
        "sections": m.sections,
        "steps": m.steps,
        "meta": m.meta,
    })
}

fn vtk_type(k: Kind) -> Option<u8> {
    Some(match k {
        Kind::Point1 => 1,
        Kind::Line2 => 3,
        Kind::Line3 => 21,
        Kind::Tri3 => 5,
        Kind::Tri6 => 22,
        Kind::Quad4 => 9,
        Kind::Quad8 => 23,
        Kind::Quad9 => 28,
        Kind::Tet4 => 10,
        Kind::Tet10 => 24,
        Kind::Hex8 => 12,
        Kind::Hex20 => 25,
        Kind::Hex27 => 29,
        Kind::Wedge6 => 13,
        Kind::Wedge15 => 26,
        Kind::Pyr5 => 14,
        Kind::Pyr13 => 27,
        Kind::Rigid | Kind::Other => return None,
    })
}

pub fn write_vtu(m: &Model, warnings: &mut Vec<String>) -> String {
    let idx: HashMap<u64, usize> = m.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let cells: Vec<(&Element, u8)> = m
        .elements
        .iter()
        .filter_map(|e| vtk_type(e.kind).map(|t| (e, t)))
        .filter(|(e, _)| e.nodes.iter().all(|n| idx.contains_key(n)))
        .collect();
    if cells.len() < m.elements.len() {
        warnings.push(format!(
            "{} elements skipped (rigid/unknown type or dangling nodes)",
            m.elements.len() - cells.len()
        ));
    }
    let groups: BTreeMap<&str, usize> = {
        let mut g = BTreeMap::new();
        for (e, _) in &cells {
            let n = g.len();
            g.entry(e.group.as_str()).or_insert(n);
        }
        g
    };
    let mut s = String::new();
    let _ = writeln!(
        s,
        r#"<?xml version="1.0"?>
<VTKFile type="UnstructuredGrid" version="1.0" byte_order="LittleEndian" header_type="UInt64">
<UnstructuredGrid>
<Piece NumberOfPoints="{}" NumberOfCells="{}">
<Points>
<DataArray type="Float64" NumberOfComponents="3" format="ascii">"#,
        m.nodes.len(),
        cells.len()
    );
    for n in &m.nodes {
        let _ = writeln!(s, "{:?} {:?} {:?}", n.xyz[0], n.xyz[1], n.xyz[2]);
    }
    s.push_str("</DataArray>\n</Points>\n<Cells>\n<DataArray type=\"Int64\" Name=\"connectivity\" format=\"ascii\">\n");
    for (e, _) in &cells {
        let v: Vec<String> = e.nodes.iter().map(|n| idx[n].to_string()).collect();
        let _ = writeln!(s, "{}", v.join(" "));
    }
    s.push_str("</DataArray>\n<DataArray type=\"Int64\" Name=\"offsets\" format=\"ascii\">\n");
    let mut off = 0;
    for (e, _) in &cells {
        off += e.nodes.len();
        let _ = write!(s, "{off} ");
    }
    s.push_str("\n</DataArray>\n<DataArray type=\"UInt8\" Name=\"types\" format=\"ascii\">\n");
    for (_, t) in &cells {
        let _ = write!(s, "{t} ");
    }
    s.push_str("\n</DataArray>\n</Cells>\n<CellData Scalars=\"group\">\n<DataArray type=\"Int32\" Name=\"group\" format=\"ascii\">\n");
    for (e, _) in &cells {
        let _ = write!(s, "{} ", groups[e.group.as_str()]);
    }
    s.push_str("\n</DataArray>\n<DataArray type=\"Int64\" Name=\"element_id\" format=\"ascii\">\n");
    for (e, _) in &cells {
        let _ = write!(s, "{} ", e.id);
    }
    s.push_str("\n</DataArray>\n</CellData>\n<PointData>\n<DataArray type=\"Int64\" Name=\"node_id\" format=\"ascii\">\n");
    for n in &m.nodes {
        let _ = write!(s, "{} ", n.id);
    }
    s.push_str("\n</DataArray>\n</PointData>\n</Piece>\n</UnstructuredGrid>\n");
    // Group names as field data comments for readers.
    for (g, i) in &groups {
        let _ = writeln!(s, "<!-- group {i}: {} -->", esc(g));
    }
    s.push_str("</VTKFile>\n");
    s
}

// ---------------------------------------------------------------- diff

pub fn diff_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tol": {"type": "number", "description": "Node move tolerance (model units). Default 1e-6 × bounding-box diagonal."},
            "view": {"type": "string", "default": "iso", "description": "Camera for the before/after images."},
            "width": {"type": "integer", "default": 1600, "description": "Image width in pixels."},
            "images": {"type": "boolean", "default": true, "description": "Write before/after PNGs (changed elements highlighted)."}
        }
    })
}

type Key = (String, u64);

pub fn diff(
    ctx: &Ctx,
    a: &Model,
    b: &Model,
    args: &Value,
    stems: (&str, &str),
) -> Result<OpResult, FmtError> {
    let mut truncated = false;
    let diag = |m: &Model| {
        m.node_bounds()
            .map(|(lo, hi)| crate::model::dist(lo, hi))
            .unwrap_or(1.0)
    };
    let tol = args["tol"]
        .as_f64()
        .unwrap_or(1e-6 * diag(a).max(diag(b)).max(1e-12));
    let nodes = |m: &Model| -> BTreeMap<Key, [f64; 3]> {
        m.nodes
            .iter()
            .map(|n| ((m.part_name(n.part).to_string(), n.id), n.xyz))
            .collect()
    };
    let (na, nb) = (nodes(a), nodes(b));
    let mut n_added = Vec::new();
    let mut n_removed = Vec::new();
    let mut moved = Vec::new();
    let mut max_move = 0.0f64;
    for (k, pa) in &na {
        match nb.get(k) {
            None => n_removed.push(k.clone()),
            Some(pb) => {
                let d = crate::model::dist(*pa, *pb);
                if d > tol {
                    max_move = max_move.max(d);
                    moved.push((k.clone(), d, *pa, *pb));
                }
            }
        }
    }
    for k in nb.keys() {
        if !na.contains_key(k) {
            n_added.push(k.clone());
        }
    }
    ctx.check_deadline()?;
    let elems = |m: &Model| -> BTreeMap<Key, usize> {
        m.elements
            .iter()
            .enumerate()
            .map(|(i, e)| ((m.part_name(e.part).to_string(), e.id), i))
            .collect()
    };
    let (ea, eb) = (elems(a), elems(b));
    let mut e_added = Vec::new();
    let mut e_removed = Vec::new();
    let mut e_changed = Vec::new();
    for (k, &ia) in &ea {
        match eb.get(k) {
            None => e_removed.push(k.clone()),
            Some(&ib) => {
                let (x, y) = (&a.elements[ia], &b.elements[ib]);
                let mut what = Vec::new();
                if x.kind != y.kind || x.raw != y.raw {
                    what.push(json!({"field": "type", "before": x.raw, "after": y.raw}));
                }
                if x.nodes != y.nodes {
                    what.push(json!({"field": "nodes", "before": x.nodes, "after": y.nodes}));
                }
                if x.group != y.group {
                    what.push(json!({"field": "group", "before": x.group, "after": y.group}));
                }
                if x.prop != y.prop {
                    what.push(json!({"field": "property", "before": x.prop, "after": y.prop}));
                }
                if !what.is_empty() {
                    e_changed.push((k.clone(), what));
                }
            }
        }
    }
    for k in eb.keys() {
        if !ea.contains_key(k) {
            e_added.push(k.clone());
        }
    }
    let sets = |v: &[Set], m: &Model| -> BTreeMap<String, BTreeSet<u64>> {
        v.iter()
            .map(|s| {
                (
                    if s.part == 0 {
                        s.name.clone()
                    } else {
                        format!("{}.{}", m.part_name(s.part), s.name)
                    },
                    s.ids.iter().copied().collect(),
                )
            })
            .collect()
    };
    let set_diff = |x: BTreeMap<String, BTreeSet<u64>>,
                    y: BTreeMap<String, BTreeSet<u64>>|
     -> Value {
        let added: Vec<_> = y
            .iter()
            .filter(|(k, _)| !x.contains_key(*k))
            .map(|(k, v)| json!({"name": k, "count": v.len()}))
            .collect();
        let removed: Vec<_> = x
            .iter()
            .filter(|(k, _)| !y.contains_key(*k))
            .map(|(k, v)| json!({"name": k, "count": v.len()}))
            .collect();
        let changed: Vec<_> = x
            .iter()
            .filter_map(|(k, v)| {
                let w = y.get(k)?;
                if v == w {
                    return None;
                }
                let plus: Vec<u64> = w.difference(v).take(20).copied().collect();
                let minus: Vec<u64> = v.difference(w).take(20).copied().collect();
                Some(json!({"name": k, "before": v.len(), "after": w.len(), "added_ids": plus, "removed_ids": minus}))
            })
            .collect();
        json!({"added": added, "removed": removed, "changed": changed})
    };
    let node_sets = set_diff(sets(&a.node_sets, a), sets(&b.node_sets, b));
    let elem_sets = set_diff(sets(&a.elem_sets, a), sets(&b.elem_sets, b));
    let mats: Vec<Value> = a
        .materials
        .keys()
        .chain(b.materials.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|k| match (a.materials.get(k), b.materials.get(k)) {
            (Some(x), Some(y)) if x != y => {
                Some(json!({"name": k, "change": "changed", "before": x, "after": y}))
            }
            (Some(_), None) => Some(json!({"name": k, "change": "removed"})),
            (None, Some(_)) => Some(json!({"name": k, "change": "added"})),
            _ => None,
        })
        .collect();
    let key_json = |k: &Key| {
        if k.0.is_empty() {
            json!(k.1)
        } else {
            json!(format!("{}:{}", k.0, k.1))
        }
    };
    let ids =
        |v: &[Key], tr: &mut bool| -> Vec<Value> { cap(ctx, v, tr).iter().map(key_json).collect() };
    moved.sort_by(|x, y| y.1.total_cmp(&x.1));
    let moved_json: Vec<Value> = moved.iter().take(ctx.max_rows).map(|(k, d, p, q)| json!({"id": key_json(k), "distance": round(*d), "before": round3(*p), "after": round3(*q)})).collect();
    if moved.len() > ctx.max_rows {
        truncated = true;
    }
    let changed_json: Vec<Value> = e_changed
        .iter()
        .take(ctx.max_rows)
        .map(|(k, w)| json!({"id": key_json(k), "changes": w}))
        .collect();
    if e_changed.len() > ctx.max_rows {
        truncated = true;
    }
    let identical = n_added.is_empty()
        && n_removed.is_empty()
        && moved.is_empty()
        && e_added.is_empty()
        && e_removed.is_empty()
        && e_changed.is_empty()
        && mats.is_empty()
        && node_sets["added"].as_array().is_some_and(Vec::is_empty)
        && node_sets["removed"].as_array().is_some_and(Vec::is_empty)
        && node_sets["changed"].as_array().is_some_and(Vec::is_empty)
        && elem_sets["added"].as_array().is_some_and(Vec::is_empty)
        && elem_sets["removed"].as_array().is_some_and(Vec::is_empty)
        && elem_sets["changed"].as_array().is_some_and(Vec::is_empty);
    let mut summary = json!({
        "identical": identical,
        "tolerance": tol,
        "nodes": {
            "before": a.nodes.len(), "after": b.nodes.len(),
            "added": n_added.len(), "removed": n_removed.len(), "moved": moved.len(),
            "max_move": round(max_move),
            "added_ids": ids(&n_added, &mut truncated), "removed_ids": ids(&n_removed, &mut truncated),
            "moved_list": moved_json,
        },
        "elements": {
            "before": a.elements.len(), "after": b.elements.len(),
            "added": e_added.len(), "removed": e_removed.len(), "changed": e_changed.len(),
            "added_ids": ids(&e_added, &mut truncated), "removed_ids": ids(&e_removed, &mut truncated),
            "changed_list": changed_json,
        },
        "node_sets": node_sets,
        "element_sets": elem_sets,
        "materials": mats,
    });
    let mut outputs = Vec::new();
    if args["images"].as_bool().unwrap_or(true) && !identical {
        let view = args["view"].as_str().unwrap_or("iso");
        let width = args["width"].as_u64().unwrap_or(1600).clamp(200, 8000) as u32;
        let moved_ids: BTreeSet<&Key> = moved.iter().map(|m| &m.0).collect();
        let removed: BTreeSet<&Key> = e_removed.iter().collect();
        let added: BTreeSet<&Key> = e_added.iter().collect();
        let changed: BTreeSet<&Key> = e_changed.iter().map(|c| &c.0).collect();
        let pa = Placed::new(a);
        let pb = Placed::new(b);
        let (la, ha) = pa.bounds();
        let (lb, hb) = pb.bounds();
        let frame = (
            [la[0].min(lb[0]), la[1].min(lb[1]), la[2].min(lb[2])],
            [ha[0].max(hb[0]), ha[1].max(hb[1]), ha[2].max(hb[2])],
        );
        let grey = [0.55f32, 0.58, 0.62, 1.0];
        let colors: HashMap<String, [f32; 4]> = [
            ("unchanged".to_string(), grey),
            ("removed".to_string(), lin([214, 39, 40])),
            ("added".to_string(), lin([44, 160, 44])),
            ("changed".to_string(), lin([255, 127, 14])),
        ]
        .into_iter()
        .collect();
        for (role, m, pl, stem) in [("before", a, &pa, stems.0), ("after", b, &pb, stems.1)] {
            let key = |e: &Element| -> Option<String> {
                let k = (m.part_name(e.part).to_string(), e.id);
                let touched = e
                    .nodes
                    .iter()
                    .any(|n| moved_ids.contains(&(m.part_name(e.part).to_string(), *n)));
                Some(
                    if role == "before" && removed.contains(&k) {
                        "removed"
                    } else if role == "after" && added.contains(&k) {
                        "added"
                    } else if changed.contains(&k) || touched {
                        "changed"
                    } else {
                        "unchanged"
                    }
                    .to_string(),
                )
            };
            let surf = surface(ctx, m, pl, &key)?;
            let (meshes, _) = build_meshes(pl, &surf, &colors, false, true)?;
            if meshes.is_empty() {
                continue;
            }
            let raw = ctx.out_path(&format!("{stem}-{role}-raw"), "png");
            formats::mesh::render_png_framed(&meshes, &raw, view, width, Some(frame))?;
            let png = ctx.out_path(&format!("{stem}-{role}"), "png");
            let legend: Vec<(String, [u8; 3], usize)> = surf
                .elems
                .iter()
                .map(|(k, n)| {
                    let c = match k.as_str() {
                        "removed" => [214, 39, 40],
                        "added" => [44, 160, 44],
                        "changed" => [255, 127, 14],
                        _ => [140, 148, 158],
                    };
                    (k.clone(), c, *n)
                })
                .collect();
            compose(
                &raw,
                &png,
                &format!("{role}: {stem}"),
                &format!("{} nodes · {} elements", m.nodes.len(), m.elements.len()),
                &legend,
                width,
            )?;
            let _ = std::fs::remove_file(&raw);
            outputs.push(Output::file(png).with_role(role));
        }
    }
    if summary["materials"].as_array().is_some_and(Vec::is_empty) {
        summary.as_object_mut().map(|o| o.remove("materials"));
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

/// Destination for an edit: args.out, else `<stem>.edited.<ext>` beside the input, or the input when in_place.
pub fn edit_target(path: &Path, args: &Value) -> PathBuf {
    if args["in_place"].as_bool() == Some(true) {
        return path.to_path_buf();
    }
    if let Some(o) = args["out"].as_str() {
        return PathBuf::from(o);
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("txt");
    path.with_file_name(format!("{}.edited.{ext}", stem(path)))
}

pub fn edit_schema(extra: Value) -> Value {
    let mut v = json!({
        "type": "object",
        "properties": {
            "renumber": {"type": "object", "properties": {"node_offset": {"type": "integer", "description": "Added to every node id and node reference."}, "element_offset": {"type": "integer", "description": "Added to every element id and element reference."}}, "description": "Shift ids (e.g. before merging two meshes)."},
            "out": {"type": "string", "description": "Output path. Default: <stem>.edited.<ext> next to the input."},
            "in_place": {"type": "boolean", "default": false, "description": "Overwrite the input instead."}
        },
        "description": "Copy-on-write edit; the result is re-parsed and checked before it is reported."
    });
    if let (Some(o), Some(e)) = (v["properties"].as_object_mut(), extra.as_object()) {
        for (k, x) in e {
            o.insert(k.clone(), x.clone());
        }
    }
    v
}

pub fn renumber_args(args: &Value) -> (i64, i64) {
    (
        args["renumber"]["node_offset"].as_i64().unwrap_or(0),
        args["renumber"]["element_offset"].as_i64().unwrap_or(0),
    )
}

/// Re-parse check shared by every edit: counts unchanged, id shifts applied.
pub fn verify_edit(
    before: &Model,
    after: &Model,
    node_off: i64,
    elem_off: i64,
) -> Result<Value, FmtError> {
    if before.nodes.len() != after.nodes.len() || before.elements.len() != after.elements.len() {
        return Err(FmtError::Other(format!(
            "re-parse check failed: nodes {}→{}, elements {}→{}",
            before.nodes.len(),
            after.nodes.len(),
            before.elements.len(),
            after.elements.len()
        )));
    }
    let min = |it: &mut dyn Iterator<Item = u64>| it.min().unwrap_or(0) as i64;
    let (nb, na) = (
        min(&mut before.nodes.iter().map(|n| n.id)),
        min(&mut after.nodes.iter().map(|n| n.id)),
    );
    let (eb, ea) = (
        min(&mut before.elements.iter().map(|e| e.id)),
        min(&mut after.elements.iter().map(|e| e.id)),
    );
    if !before.nodes.is_empty() && na - nb != node_off {
        return Err(FmtError::Other(format!(
            "re-parse check failed: min node id {nb}→{na}, expected offset {node_off}"
        )));
    }
    if !before.elements.is_empty() && ea - eb != elem_off {
        return Err(FmtError::Other(format!(
            "re-parse check failed: min element id {eb}→{ea}, expected offset {elem_off}"
        )));
    }
    let idx = after.node_index();
    let dangling = after
        .elements
        .iter()
        .flat_map(|e| e.nodes.iter().map(move |n| (e.part, *n)))
        .filter(|k| k.1 != 0 && !idx.contains_key(k))
        .count();
    let idx_b = before.node_index();
    let dangling_b = before
        .elements
        .iter()
        .flat_map(|e| e.nodes.iter().map(move |n| (e.part, *n)))
        .filter(|k| k.1 != 0 && !idx_b.contains_key(k))
        .count();
    if dangling > dangling_b {
        return Err(FmtError::Other(format!(
            "re-parse check failed: {dangling} dangling node references after edit (was {dangling_b})"
        )));
    }
    Ok(
        json!({"ok": true, "nodes": after.nodes.len(), "elements": after.elements.len(), "node_sets": after.node_sets.len(), "element_sets": after.elem_sets.len()}),
    )
}
