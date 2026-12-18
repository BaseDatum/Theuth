//! STEP (ISO 10303-21; AP203, AP214, AP242): header, units, product structure, tessellation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};
use stepmesh::p21::{self, Exchange, Value as PV};

use crate::model::{Part, Scene};

/// Reads the file, gunzipping `.stpz` / gzip input.
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, FmtError> {
    let raw = std::fs::read(path)?;
    if raw.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::MultiGzDecoder::new(&raw[..])
            .read_to_end(&mut out)
            .map_err(|e| FmtError::Parse(format!("gzip: {e}")))?;
        return Ok(out);
    }
    Ok(raw)
}

pub fn sniff(head: &[u8]) -> bool {
    let h = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = h
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(h.len());
    h[start..].starts_with(b"ISO-10303-21")
}

fn p21_err(e: stepmesh::Error) -> FmtError {
    match e {
        stepmesh::Error::NotStep | stepmesh::Error::Syntax { .. } => FmtError::Parse(e.to_string()),
        other => FmtError::Other(format!("STEP: {other}")),
    }
}

pub fn parse(bytes: &[u8]) -> Result<Exchange, FmtError> {
    p21::parse(bytes).map_err(p21_err)
}

// ---------- header ----------

/// Splits the HEADER section into `NAME(...)` record texts (quotes and nesting respected).
fn header_records(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(1 << 20)]);
    let Some(start) = text.find("HEADER;") else {
        return Vec::new();
    };
    let body = &text[start + 7..];
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut in_comment = false;
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if in_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_comment = false;
            }
            continue;
        }
        if in_str {
            cur.push(c);
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    cur.push(chars.next().unwrap_or('\''));
                } else {
                    in_str = false;
                }
            }
            continue;
        }
        match c {
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                in_comment = true;
            }
            '\'' => {
                in_str = true;
                cur.push(c);
            }
            ';' => {
                let rec = cur.trim().to_string();
                cur.clear();
                if rec == "ENDSEC" {
                    break;
                }
                if !rec.is_empty() {
                    out.push(rec);
                }
            }
            _ => cur.push(c),
        }
    }
    out
}

fn pv_json(v: &PV) -> Value {
    match v {
        PV::Int(i) => json!(i),
        PV::Real(f) => json!(f),
        PV::Str(s) | PV::Enum(s) | PV::Binary(s) => json!(s),
        PV::Ref(r) => json!(format!("#{r}")),
        PV::List(l) => Value::Array(l.iter().map(pv_json).filter(|v| v != "").collect()),
        PV::Typed(_, b) => pv_json(b),
        PV::Unset | PV::Derived => Value::Null,
    }
}

fn pstr(v: Option<&PV>) -> Option<String> {
    match v {
        Some(PV::Str(s)) if !s.is_empty() => Some(s.clone()),
        Some(PV::Typed(_, b)) => pstr(Some(b)),
        _ => None,
    }
}

/// FILE_DESCRIPTION, FILE_NAME and FILE_SCHEMA as named fields.
pub fn header(bytes: &[u8]) -> Value {
    let recs = header_records(bytes);
    // Reuse the Part 21 parser: wrap each header record as a data instance.
    let mut fake = String::from("ISO-10303-21;\nDATA;\n");
    for (i, r) in recs.iter().enumerate() {
        fake.push_str(&format!("#{}={};\n", i + 1, r));
    }
    fake.push_str("ENDSEC;\nEND-ISO-10303-21;\n");
    let mut out = Map::new();
    let Ok(x) = p21::parse(fake.as_bytes()) else {
        out.insert("raw".into(), json!(recs));
        return Value::Object(out);
    };
    let mut ids: Vec<_> = x.entities.keys().copied().collect();
    ids.sort();
    for id in ids {
        for rec in &x.entities[&id].records {
            let p = &rec.params;
            let g = |i: usize| p.get(i).map(pv_json).unwrap_or(Value::Null);
            match rec.name.as_str() {
                "FILE_DESCRIPTION" => {
                    out.insert("description".into(), g(0));
                    out.insert("implementation_level".into(), g(1));
                }
                "FILE_NAME" => {
                    out.insert("name".into(), g(0));
                    out.insert("time_stamp".into(), g(1));
                    out.insert("author".into(), g(2));
                    out.insert("organization".into(), g(3));
                    out.insert("preprocessor_version".into(), g(4));
                    out.insert("originating_system".into(), g(5));
                    out.insert("authorization".into(), g(6));
                }
                "FILE_SCHEMA" => {
                    out.insert("schema".into(), g(0));
                }
                other => {
                    out.insert(
                        other.to_ascii_lowercase(),
                        Value::Array(p.iter().map(pv_json).collect()),
                    );
                }
            }
        }
    }
    Value::Object(out)
}

/// Application protocol named by the schema identifiers.
pub fn application_protocol(schemas: &[String]) -> &'static str {
    let s = schemas.join(" ").to_ascii_uppercase();
    if s.contains("AP242") || s.contains("AP242_MANAGED_MODEL_BASED_3D_ENGINEERING") {
        "AP242"
    } else if s.contains("AUTOMOTIVE_DESIGN") || s.contains("AP214") {
        "AP214"
    } else if s.contains("CONFIG_CONTROL_DESIGN") || s.contains("AP203") {
        "AP203"
    } else if s.contains("IFC") {
        "IFC (not a mechanical AP)"
    } else {
        "unknown"
    }
}

// ---------- units ----------

fn si_prefix(p: &str) -> &'static str {
    match p {
        "MILLI" => "m",
        "CENTI" => "c",
        "DECI" => "d",
        "KILO" => "k",
        "MICRO" => "µ",
        "NANO" => "n",
        _ => "",
    }
}

fn si_symbol(n: &str) -> &'static str {
    match n {
        "METRE" => "m",
        "RADIAN" => "rad",
        "STERADIAN" => "sr",
        "GRAM" => "g",
        "SQUARE_METRE" => "m²",
        "CUBIC_METRE" => "m³",
        _ => "?",
    }
}

/// Declared length, angle and solid-angle units (from the representation contexts' unit records).
pub fn units(x: &Exchange) -> Value {
    let mut found: BTreeMap<&'static str, BTreeMap<String, usize>> = BTreeMap::new();
    for e in x.entities.values() {
        let kind = if e.records.iter().any(|r| r.name == "LENGTH_UNIT") {
            "length"
        } else if e.records.iter().any(|r| r.name == "PLANE_ANGLE_UNIT") {
            "plane_angle"
        } else if e.records.iter().any(|r| r.name == "SOLID_ANGLE_UNIT") {
            "solid_angle"
        } else {
            continue;
        };
        let mut label = None;
        for r in &e.records {
            match r.name.as_str() {
                "SI_UNIT" => {
                    let pre = match r.params.first() {
                        Some(PV::Enum(p)) => si_prefix(p),
                        _ => "",
                    };
                    let name = match r.params.get(1) {
                        Some(PV::Enum(n)) => si_symbol(n),
                        _ => "?",
                    };
                    label = Some(format!("{pre}{name}"));
                }
                "CONVERSION_BASED_UNIT" => {
                    label = Some(
                        pstr(r.params.first())
                            .unwrap_or_else(|| "conversion-based".into())
                            .to_ascii_lowercase(),
                    );
                }
                _ => {}
            }
        }
        if let Some(l) = label {
            *found.entry(kind).or_default().entry(l).or_default() += 1;
        }
    }
    let mut out = Map::new();
    for (k, v) in found {
        out.insert(k.into(), json!(v.keys().cloned().collect::<Vec<_>>()));
    }
    if let Some((label, mm)) = geometry_length_unit(x) {
        out.insert(
            "geometry_length".into(),
            json!({"unit": label, "mm_per_unit": mm}),
        );
    }
    out.insert(
        "mesh_output".into(),
        json!("mm (all geometry is converted to millimetres)"),
    );
    Value::Object(out)
}

// ---------- product structure ----------

#[derive(Debug, Clone)]
pub struct Product {
    pub pd: u64,
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Default)]
pub struct Structure {
    /// Product definitions in file order.
    pub products: Vec<Product>,
    /// Parent product definition -> (child product definition, occurrence name/designator).
    pub children: BTreeMap<u64, Vec<(u64, String)>>,
    pub roots: Vec<u64>,
}

fn first_record<'a>(x: &'a Exchange, id: u64, name: &str) -> Option<&'a stepmesh::p21::Record> {
    x.entities.get(&id)?.records.iter().find(|r| r.name == name)
}

fn pref(v: Option<&PV>) -> Option<u64> {
    match v {
        Some(PV::Ref(r)) => Some(*r),
        _ => None,
    }
}

pub fn structure(x: &Exchange) -> Structure {
    let mut s = Structure::default();
    let mut ids: Vec<u64> = x.entities.keys().copied().collect();
    ids.sort();
    let mut is_child = HashSet::new();
    for &id in &ids {
        for rec in &x.entities[&id].records {
            match rec.name.as_str() {
                "PRODUCT_DEFINITION" | "PRODUCT_DEFINITION_WITH_ASSOCIATED_DOCUMENTS" => {
                    let formation = pref(rec.params.get(2));
                    let product = formation
                        .and_then(|f| x.entities.get(&f))
                        .and_then(|e| e.records.first())
                        .and_then(|r| pref(r.params.get(2)))
                        .and_then(|p| first_record(x, p, "PRODUCT"));
                    let (pid, name, desc) = match product {
                        Some(p) => (
                            pstr(p.params.first()).unwrap_or_default(),
                            pstr(p.params.get(1)).unwrap_or_default(),
                            pstr(p.params.get(2)).unwrap_or_default(),
                        ),
                        None => (String::new(), String::new(), String::new()),
                    };
                    let name = if name.is_empty() { pid.clone() } else { name };
                    s.products.push(Product {
                        pd: id,
                        id: pid,
                        name,
                        description: desc,
                    });
                }
                "NEXT_ASSEMBLY_USAGE_OCCURRENCE" => {
                    let (Some(parent), Some(child)) =
                        (pref(rec.params.get(3)), pref(rec.params.get(4)))
                    else {
                        continue;
                    };
                    let occ = pstr(rec.params.get(5))
                        .or_else(|| pstr(rec.params.get(1)))
                        .or_else(|| pstr(rec.params.first()))
                        .unwrap_or_default();
                    s.children.entry(parent).or_default().push((child, occ));
                    is_child.insert(child);
                }
                _ => {}
            }
        }
    }
    s.roots = s
        .products
        .iter()
        .map(|p| p.pd)
        .filter(|pd| !is_child.contains(pd))
        .collect();
    s
}

impl Structure {
    fn product(&self, pd: u64) -> Option<&Product> {
        self.products.iter().find(|p| p.pd == pd)
    }

    /// Times each product definition is placed when the tree is expanded from its roots.
    pub fn instance_counts(&self) -> HashMap<u64, u64> {
        let mut counts = HashMap::new();
        fn walk(s: &Structure, pd: u64, mult: u64, depth: usize, counts: &mut HashMap<u64, u64>) {
            if depth > 64 {
                return;
            }
            *counts.entry(pd).or_insert(0) += mult;
            if let Some(kids) = s.children.get(&pd) {
                let mut per: BTreeMap<u64, u64> = BTreeMap::new();
                for (c, _) in kids {
                    *per.entry(*c).or_insert(0) += 1;
                }
                for (c, n) in per {
                    walk(s, c, mult.saturating_mul(n), depth + 1, counts);
                }
            }
        }
        for &r in &self.roots {
            walk(self, r, 1, 0, &mut counts);
        }
        counts
    }

    /// Nested tree; repeated children are grouped with a `count`. Stops after `max_nodes` nodes.
    pub fn tree(&self, max_nodes: usize) -> (Value, bool) {
        let mut budget = max_nodes;
        let mut truncated = false;
        fn node(
            s: &Structure,
            pd: u64,
            count: usize,
            depth: usize,
            budget: &mut usize,
            trunc: &mut bool,
        ) -> Value {
            *budget = budget.saturating_sub(1);
            let p = s.product(pd);
            let mut o = Map::new();
            o.insert(
                "name".into(),
                json!(p.map(|p| p.name.as_str()).unwrap_or("?")),
            );
            if let Some(p) = p
                && !p.id.is_empty()
                && p.id != p.name
            {
                o.insert("id".into(), json!(p.id));
            }
            if count > 1 {
                o.insert("count".into(), json!(count));
            }
            if let Some(kids) = s.children.get(&pd) {
                if depth >= 32 || *budget == 0 {
                    *trunc = true;
                    o.insert("children_omitted".into(), json!(kids.len()));
                } else {
                    let mut grouped: Vec<(u64, usize)> = Vec::new();
                    for (c, _) in kids {
                        match grouped.iter_mut().find(|(g, _)| g == c) {
                            Some(g) => g.1 += 1,
                            None => grouped.push((*c, 1)),
                        }
                    }
                    let mut arr = Vec::new();
                    for (c, n) in grouped {
                        if *budget == 0 {
                            *trunc = true;
                            break;
                        }
                        arr.push(node(s, c, n, depth + 1, budget, trunc));
                    }
                    o.insert("children".into(), Value::Array(arr));
                }
            }
            Value::Object(o)
        }
        let roots: Vec<Value> = self
            .roots
            .iter()
            .map(|&r| node(self, r, 1, 0, &mut budget, &mut truncated))
            .collect();
        (Value::Array(roots), truncated)
    }
}

// ---------- tessellation ----------

#[derive(Debug, Clone)]
pub struct MeshOpts {
    pub linear_deflection: f64,
    pub angular_deflection: f64,
    pub max_triangles: usize,
    pub max_boundary_gap: Option<f64>,
}

impl MeshOpts {
    /// `size_mm`: the model's bounding-box diagonal (see [`size_mm`]), for the default deflection.
    pub fn from_args(args: &Value, size_mm: Option<f64>) -> Result<Self, FmtError> {
        let num = |k: &str| args.get(k).and_then(Value::as_f64);
        let o = MeshOpts {
            linear_deflection: num("linear_deflection")
                .unwrap_or_else(|| default_deflection(size_mm)),
            angular_deflection: num("angular_deflection").unwrap_or(0.35),
            max_triangles: args
                .get("max_triangles")
                .and_then(Value::as_u64)
                .unwrap_or(5_000_000) as usize,
            max_boundary_gap: match args.get("max_boundary_gap") {
                Some(Value::Null) => None,
                Some(v) => Some(v.as_f64().ok_or_else(|| {
                    FmtError::Args("max_boundary_gap must be a number or null".into())
                })?),
                None => Some(0.5),
            },
        };
        if o.linear_deflection.is_nan() || o.linear_deflection <= 0.0 {
            return Err(FmtError::Args("linear_deflection must be > 0 (mm)".into()));
        }
        if o.angular_deflection.is_nan()
            || o.angular_deflection <= 0.0
            || o.angular_deflection > std::f64::consts::PI
        {
            return Err(FmtError::Args(
                "angular_deflection must be in (0, pi] radians".into(),
            ));
        }
        Ok(o)
    }
}

/// 1/5000 of the model diagonal, between 0.01 mm and 2 mm.
fn default_deflection(size_mm: Option<f64>) -> f64 {
    size_mm
        .map(|d| (d / 5000.0).clamp(0.01, 2.0))
        .unwrap_or(0.05)
}

/// Bounding-box diagonal of the B-rep vertices (VERTEX_POINT; every CARTESIAN_POINT when there are none), in mm
/// (scaled by the file's first length unit). PMI and annotation points are left out where vertices exist.
pub fn size_mm(x: &Exchange) -> Option<f64> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let vertex_points: Vec<u64> = x
        .entities
        .values()
        .filter_map(|e| {
            e.records
                .first()
                .filter(|r| r.name == "VERTEX_POINT")
                .and_then(|r| pref(r.params.get(1)))
        })
        .collect();
    let points: Box<dyn Iterator<Item = &stepmesh::p21::Entity>> = if vertex_points.is_empty() {
        Box::new(x.entities.values())
    } else {
        Box::new(vertex_points.iter().filter_map(|id| x.entities.get(id)))
    };
    for e in points {
        let Some(r) = e.records.first().filter(|r| r.name == "CARTESIAN_POINT") else {
            continue;
        };
        let Some(PV::List(c)) = r.params.get(1) else {
            continue;
        };
        for (i, v) in c.iter().take(3).enumerate() {
            let v = match v {
                PV::Real(f) => *f,
                PV::Int(n) => *n as f64,
                _ => continue,
            };
            lo[i] = lo[i].min(v);
            hi[i] = hi[i].max(v);
        }
    }
    let d: f64 = (0..3)
        .filter(|&i| hi[i] >= lo[i])
        .map(|i| (hi[i] - lo[i]).powi(2))
        .sum::<f64>()
        .sqrt();
    if !(d > 0.0 && d.is_finite()) {
        return None;
    }
    Some(d * geometry_length_unit(x).map(|u| u.1).unwrap_or(1.0))
}

fn unit_label_mm(x: &Exchange, unit: u64) -> Option<(String, f64)> {
    let e = x.entities.get(&unit)?;
    for r in &e.records {
        match r.name.as_str() {
            "SI_UNIT" => {
                let pre = match r.params.first() {
                    Some(PV::Enum(p)) => p.as_str(),
                    _ => "",
                };
                let f = match pre {
                    "MILLI" => 1.0,
                    "CENTI" => 10.0,
                    "DECI" => 100.0,
                    "KILO" => 1e6,
                    "MICRO" => 1e-3,
                    "NANO" => 1e-6,
                    _ => 1000.0,
                };
                return Some((format!("{}m", si_prefix(pre)), f));
            }
            "CONVERSION_BASED_UNIT" => {
                let name = pstr(r.params.first())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let f = match name.as_str() {
                    "inch" | "in" => 25.4,
                    "foot" | "ft" => 304.8,
                    "yard" => 914.4,
                    "mile" => 1_609_344.0,
                    "millimetre" | "millimeter" | "mm" => 1.0,
                    "centimetre" | "centimeter" | "cm" => 10.0,
                    "metre" | "meter" | "m" => 1000.0,
                    "micron" | "micrometre" => 1e-3,
                    _ => return Some((name, f64::NAN)),
                };
                return Some((name, f));
            }
            _ => {}
        }
    }
    None
}

/// Length unit of the representation context most representations use: (label, mm per unit).
pub fn geometry_length_unit(x: &Exchange) -> Option<(String, f64)> {
    let contexts: Vec<(u64, u64)> = x
        .entities
        .iter()
        .filter_map(|(&id, e)| {
            let g = e
                .records
                .iter()
                .find(|r| r.name == "GLOBAL_UNIT_ASSIGNED_CONTEXT")?;
            let PV::List(units) = g.params.first()? else {
                return None;
            };
            let len = units.iter().filter_map(|u| pref(Some(u))).find(|u| {
                x.entities
                    .get(u)
                    .is_some_and(|e| e.records.iter().any(|r| r.name == "LENGTH_UNIT"))
            })?;
            Some((id, len))
        })
        .collect();
    if contexts.is_empty() {
        return None;
    }
    let mut uses: HashMap<u64, usize> = contexts.iter().map(|(c, _)| (*c, 0)).collect();
    for e in x.entities.values() {
        for r in &e.records {
            if r.name.contains("REPRESENTATION") {
                for p in &r.params {
                    if let PV::Ref(id) = p
                        && let Some(n) = uses.get_mut(id)
                    {
                        *n += 1;
                    }
                }
            }
        }
    }
    let (_, unit) = contexts
        .iter()
        .max_by_key(|(c, _)| (uses[c], std::cmp::Reverse(*c)))?;
    unit_label_mm(x, *unit).filter(|(_, f)| f.is_finite())
}

pub fn mesh_schema() -> Value {
    json!({
        "linear_deflection": {"type": "number", "exclusiveMinimum": 0,
            "description": "STEP only: largest distance between mesh and exact surface, in mm. Smaller = finer, more triangles. Default: 1/5000 of the model's diagonal, clamped to 0.01..2 mm."},
        "angular_deflection": {"type": "number", "exclusiveMinimum": 0, "maximum": std::f64::consts::PI, "default": 0.35,
            "description": "STEP only: largest angle between neighbouring mesh edges along a curve, radians."},
        "max_triangles": {"type": "integer", "minimum": 1, "default": 5000000,
            "description": "STEP only: fail instead of producing more triangles than this."},
        "max_boundary_gap": {"type": ["number", "null"], "minimum": 0, "default": 0.5,
            "description": "STEP only: tolerated distance (mm) between a face's boundary edges and its surface (CAD modelling tolerance). null = strict: such faces fail."}
    })
}

/// Meshes every placed solid (assembly placements applied), in millimetres.
/// Runs on a worker thread so `ctx.deadline` holds even though stepmesh cannot be interrupted (a timed-out
/// worker finishes in the background, bounded by `max_triangles`).
pub fn mesh(bytes: &[u8], opts: &MeshOpts, ctx: &Ctx) -> Result<Scene, FmtError> {
    ctx.check_deadline()?;
    let owned = bytes.to_vec();
    let opts = opts.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("stepmesh".into())
        .spawn(move || {
            let _ = tx.send(mesh_now(&owned, &opts));
        })
        .map_err(FmtError::Io)?;
    let wait = ctx
        .deadline
        .saturating_duration_since(std::time::Instant::now());
    match rx.recv_timeout(wait) {
        Ok(r) => r,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(FmtError::Timeout),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(FmtError::Other("STEP tessellation worker panicked".into()))
        }
    }
}

fn mesh_err(e: stepmesh::Error) -> FmtError {
    match e {
        stepmesh::Error::TriangleLimit { count, limit } => FmtError::TooLarge(format!(
            "tessellation needs {count}+ triangles (limit {limit}); raise linear_deflection or max_triangles"
        )),
        stepmesh::Error::NotStep | stepmesh::Error::Syntax { .. } => FmtError::Parse(e.to_string()),
        other => FmtError::Other(format!("STEP tessellation failed: {other}")),
    }
}

fn part_name(name: Option<String>, i: usize) -> String {
    name.filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("solid {}", i + 1))
}

/// Advanced B-rep solids through stepmesh; FACETED_BREP solids through [`stepgeom::mesh_faceted`]. Colours from
/// the file's presentation styles.
fn mesh_now(bytes: &[u8], opts: &MeshOpts) -> Result<Scene, FmtError> {
    use crate::stepgeom;
    let x = p21::parse(bytes).map_err(p21_err)?;
    let colours = stepgeom::solid_colours(&x);
    let faceted = stepgeom::faceted_ids(&x);
    let mut parts = Vec::new();
    if faceted.is_empty() {
        let o = stepmesh::Options {
            linear_deflection: opts.linear_deflection,
            angular_deflection: opts.angular_deflection,
            max_triangles: Some(opts.max_triangles),
            max_boundary_gap: opts.max_boundary_gap,
        };
        let m = stepmesh::read_step(bytes, &o).map_err(mesh_err)?;
        // Same traversal as read_step: solid i is placement i. Without a match, no file colours.
        let placed = stepgeom::placements(&x)
            .ok()
            .filter(|p| p.len() == m.solids.len())
            .unwrap_or_default();
        for (i, s) in m.solids.into_iter().enumerate() {
            parts.push(Part {
                name: part_name(s.name, i),
                positions: s.positions,
                triangles: s.triangles,
                color: placed.get(i).and_then(|p| colours.get(&p.brep).copied()),
                material: None,
            });
        }
    } else {
        let y = stepgeom::as_manifold(&x, &faceted);
        let mut placed = match stepgeom::placements(&y) {
            Ok(p) => p,
            Err(stepmesh::Error::NoGeometry) => Vec::new(),
            Err(e) => return Err(mesh_err(e)),
        };
        if placed.is_empty() {
            // Faceted solids outside any shape representation: mesh them where they are, in mm.
            let mut ids: Vec<u64> = faceted.iter().copied().collect();
            ids.sort();
            placed = ids
                .into_iter()
                .map(|brep| stepgeom::Placed {
                    brep,
                    units: stepmesh::internals::Units {
                        length_mm: 1.0,
                        angle_rad: 1.0,
                    },
                    transform: stepmesh::internals::Transform::identity(),
                    name: None,
                })
                .collect();
        }
        if let Some(p) = placed.iter().find(|p| !faceted.contains(&p.brep)) {
            return Err(FmtError::Unsupported(format!(
                "file mixes FACETED_BREP with advanced B-rep solids (#{}); only one kind per file is meshed",
                p.brep
            )));
        }
        let mut cache: HashMap<(u64, u64), stepgeom::SolidMesh> = HashMap::new();
        let mut total = 0usize;
        for (i, p) in placed.into_iter().enumerate() {
            let key = (p.brep, p.units.length_mm.to_bits());
            let (pos, tris) = match cache.entry(key) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => v.insert(
                    stepgeom::mesh_faceted(&x, p.brep, p.units.length_mm)
                        .map_err(|e| FmtError::Other(format!("FACETED_BREP #{}: {e}", p.brep)))?,
                ),
            };
            total += tris.len();
            if total > opts.max_triangles {
                return Err(FmtError::TooLarge(format!(
                    "{total}+ triangles exceed max_triangles {}",
                    opts.max_triangles
                )));
            }
            parts.push(Part {
                name: part_name(p.name, i),
                positions: pos.iter().map(|&q| p.transform.apply(q)).collect(),
                triangles: tris.clone(),
                color: colours.get(&p.brep).copied(),
                material: None,
            });
        }
    }
    Ok(Scene { parts, units: "mm" })
}

/// Structured overview without tessellation (header, schema, units, products, tree, entity census).
pub fn overview(bytes: &[u8], x: &Exchange, max_nodes: usize) -> (Map<String, Value>, bool) {
    let mut out = Map::new();
    out.insert("header".into(), header(bytes));
    out.insert("schema".into(), json!(x.schemas));
    out.insert(
        "application_protocol".into(),
        json!(application_protocol(&x.schemas)),
    );
    out.insert("declared_units".into(), units(x));
    out.insert("entity_count".into(), json!(x.entities.len()));
    let mut census: HashMap<&str, usize> = HashMap::new();
    for e in x.entities.values() {
        for r in &e.records {
            *census.entry(r.name.as_str()).or_default() += 1;
        }
    }
    let mut top: Vec<(&str, usize)> = census.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let solids: usize = top
        .iter()
        .filter(|(n, _)| {
            matches!(
                *n,
                "MANIFOLD_SOLID_BREP" | "BREP_WITH_VOIDS" | "FACETED_BREP"
            )
        })
        .map(|(_, c)| c)
        .sum();
    out.insert("brep_solids_defined".into(), json!(solids));
    out.insert(
        "top_entities".into(),
        Value::Object(
            top.iter()
                .take(15)
                .map(|(n, c)| (n.to_string(), json!(c)))
                .collect(),
        ),
    );
    let s = structure(x);
    let counts = s.instance_counts();
    let products: Vec<Value> = s
        .products
        .iter()
        .take(max_nodes)
        .map(|p| {
            json!({
                "name": p.name,
                "id": p.id,
                "description": p.description,
                "instances": counts.get(&p.pd).copied().unwrap_or(0),
                "is_assembly": s.children.contains_key(&p.pd),
            })
        })
        .collect();
    let mut truncated = s.products.len() > max_nodes;
    out.insert("product_count".into(), json!(s.products.len()));
    out.insert("products".into(), Value::Array(products));
    let (tree, t) = s.tree(max_nodes);
    truncated |= t;
    out.insert("assembly_tree".into(), tree);
    (out, truncated)
}
