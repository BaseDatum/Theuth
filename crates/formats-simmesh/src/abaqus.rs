//! Abaqus input deck (.inp) reader, writer and text-preserving editor.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Value, json};

use crate::model::{Element, Instance, Kind, Model, Node, Set, generate};

pub fn sniff(head: &[u8]) -> u8 {
    let s = String::from_utf8_lossy(head).to_ascii_uppercase();
    let hits = [
        "*HEADING",
        "*NODE",
        "*ELEMENT",
        "*PART",
        "*MATERIAL",
        "*NSET",
        "*ELSET",
        "*STEP",
        "*INCLUDE",
    ]
    .iter()
    .filter(|k| s.contains(*k))
    .count();
    match hits {
        0 => 0,
        1 => 40,
        2 => 70,
        _ => 90,
    }
}

/// An Abaqus keyword line.
#[derive(Debug, Clone)]
pub struct Kw {
    /// Uppercase, single-spaced ("SOLID SECTION").
    pub name: String,
    /// (UPPERCASE key, value) in order.
    pub params: Vec<(String, Option<String>)>,
}

impl Kw {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.as_deref())
    }
    pub fn has(&self, key: &str) -> bool {
        self.params.iter().any(|(k, _)| k == key)
    }
}

pub fn is_keyword(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('*') && !t.starts_with("**")
}

pub fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with("**")
}

pub fn parse_kw(line: &str) -> Kw {
    let body = line.trim().trim_start_matches('*');
    let mut parts = split_params(body).into_iter();
    let name = parts
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    let params = parts
        .filter(|p| !p.trim().is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (norm_key(k), Some(v.trim().trim_matches('"').to_string())),
            None => (norm_key(&p), None),
        })
        .collect();
    Kw { name, params }
}

fn norm_key(k: &str) -> String {
    k.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase()
}

/// Split on commas outside double quotes.
fn split_params(s: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut q = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                q = !q;
                if let Some(l) = out.last_mut() {
                    l.push(ch);
                }
            }
            ',' if !q => out.push(String::new()),
            _ => {
                if let Some(l) = out.last_mut() {
                    l.push(ch);
                }
            }
        }
    }
    out
}

pub fn fields(line: &str) -> Vec<&str> {
    let mut v: Vec<&str> = line.split(',').map(str::trim).collect();
    while v.last() == Some(&"") {
        v.pop();
    }
    v
}

/// Read `path` with every *INCLUDE expanded in place (relative to the including file).
pub fn load_lines(
    path: &Path,
    includes: &mut Vec<String>,
    warnings: &mut Vec<String>,
    depth: u32,
) -> Result<Vec<String>, FmtError> {
    let text = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
    let mut out = Vec::new();
    for line in text.lines() {
        if is_keyword(line) {
            let kw = parse_kw(line);
            if kw.name == "INCLUDE" {
                let Some(inp) = kw.get("INPUT") else {
                    warnings.push(format!("*INCLUDE without INPUT=: {line}"));
                    continue;
                };
                let p = path.parent().unwrap_or(Path::new(".")).join(inp);
                if depth > 16 {
                    return Err(FmtError::Parse(
                        "*INCLUDE nested deeper than 16 levels".into(),
                    ));
                }
                if !p.exists() {
                    warnings.push(format!("included file not found: {inp}"));
                    out.push(line.to_string());
                    continue;
                }
                includes.push(inp.to_string());
                out.push(format!("** >>> begin *INCLUDE, INPUT={inp}"));
                out.extend(load_lines(&p, includes, warnings, depth + 1)?);
                out.push(format!("** <<< end *INCLUDE, INPUT={inp}"));
                continue;
            }
        }
        out.push(line.to_string());
    }
    Ok(out)
}

/// Canonical kind for an Abaqus element type name.
pub fn kind_of(t: &str) -> Kind {
    let t = t.to_ascii_uppercase();
    let alpha: String = t.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let rest = &t[alpha.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: usize = digits.parse().unwrap_or(0);
    let solid = |n: usize| match n {
        4 => Kind::Tet4,
        10 => Kind::Tet10,
        8 => Kind::Hex8,
        20 => Kind::Hex20,
        27 => Kind::Hex27,
        6 => Kind::Wedge6,
        15 => Kind::Wedge15,
        5 => Kind::Pyr5,
        _ => Kind::Other,
    };
    let planar = |n: usize| match n {
        3 => Kind::Tri3,
        4 => Kind::Quad4,
        6 => Kind::Tri6,
        8 => Kind::Quad8,
        9 => Kind::Quad9,
        _ => Kind::Other,
    };
    match alpha.as_str() {
        "STRI" if digits == "65" => Kind::Tri6,
        "STRI" => Kind::Tri3,
        "C" | "DC" | "DCC" | "AC" | "SC" | "CSS" | "Q" if rest.starts_with("3D") => solid(
            rest[2..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0),
        ),
        "C" | "DC" | "AC" | "M" | "R" | "SFM"
            if rest.starts_with("3D") || rest.starts_with("2D") =>
        {
            planar(
                rest[2..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0),
            )
        }
        "CPS" | "CPE" | "CPEG" | "CAX" | "CGAX" | "DCAX" | "DS" | "S" | "CPEGH" | "CAXA" => {
            planar(first_digits(n))
        }
        "SC" => solid(n),
        "B" | "PIPE" | "ELBOW" => {
            // B31: 3D first order (2 nodes); B32: second order (3 nodes); B33: cubic (2 nodes).
            if digits.len() >= 2 && digits.as_bytes()[1] == b'2' {
                Kind::Line3
            } else {
                Kind::Line2
            }
        }
        "T" if rest.starts_with("3D") || rest.starts_with("2D") => {
            if rest[2..].starts_with('3') {
                Kind::Line3
            } else {
                Kind::Line2
            }
        }
        "CONN" | "SPRINGA" | "DASHPOTA" | "GAPUNI" | "JOINTC" | "SPRING" | "DASHPOT" => {
            if t.ends_with('1') {
                Kind::Point1
            } else {
                Kind::Line2
            }
        }
        "MASS" | "ROTARYI" | "HEATCAP" => Kind::Point1,
        _ => Kind::Other,
    }
}

/// Planar type numbers: CPS4R → 4, S8R5 → 8, CAX6M → 6, S4 → 4. Multi-digit codes keep the leading node count.
fn first_digits(n: usize) -> usize {
    match n {
        0..=9 => n,
        _ => {
            let s = n.to_string();
            s[..1].parse().unwrap_or(0)
        }
    }
}

/// Abaqus type name for a canonical kind (mesh conversion); `solid_2d` = planar elements as plane-stress
/// continuum (CPS*) instead of shells (S*).
pub fn type_for(k: Kind) -> Option<&'static str> {
    Some(match k {
        Kind::Point1 => "MASS",
        Kind::Line2 => "B31",
        Kind::Line3 => "B32",
        Kind::Tri3 => "S3",
        Kind::Tri6 => "STRI65",
        Kind::Quad4 => "S4",
        Kind::Quad8 => "S8R",
        Kind::Quad9 => "S9R5",
        Kind::Tet4 => "C3D4",
        Kind::Tet10 => "C3D10",
        Kind::Hex8 => "C3D8",
        Kind::Hex20 => "C3D20",
        Kind::Hex27 => "C3D27",
        Kind::Wedge6 => "C3D6",
        Kind::Wedge15 => "C3D15",
        Kind::Pyr5 => "C3D5",
        Kind::Pyr13 | Kind::Rigid | Kind::Other => return None,
    })
}

const MATERIAL_OPTIONS: &[&str] = &[
    "ELASTIC",
    "DENSITY",
    "PLASTIC",
    "EXPANSION",
    "CONDUCTIVITY",
    "SPECIFIC HEAT",
    "DAMPING",
    "HYPERELASTIC",
    "HYPERFOAM",
    "VISCOELASTIC",
    "VISCOUS",
    "CREEP",
    "DEPVAR",
    "USER MATERIAL",
    "DAMAGE",
    "LATENT HEAT",
    "MULLINS",
    "POTENTIAL",
    "RATE DEPENDENT",
    "ELECTRICAL",
    "DIELECTRIC",
    "PIEZOELECTRIC",
    "DIFFUSIVITY",
    "SOLUBILITY",
    "MAGNETIC",
    "CONCRETE",
    "POROUS",
    "FAIL",
    "CAP",
    "DRUCKER",
    "MOHR",
    "CYCLIC HARDENING",
    "TENSION STIFFENING",
    "SHEAR FAILURE",
    "TENSILE FAILURE",
    "EOS",
    "BRITTLE",
    "SWELLING",
    "TRS",
    "ORNL",
    "ANNEAL",
    "INELASTIC",
    "HYSTERESIS",
    "LOW DENSITY FOAM",
    "CRUSHABLE FOAM",
    "GASKET",
    "ACOUSTIC MEDIUM",
    "PERMEABILITY",
    "SORPTION",
    "MOISTURE SWELLING",
    "HEAT GENERATION",
    "JOULE HEAT",
    "SUPERELASTIC",
    "CLAY",
    "GEL",
    "PRONY",
];

fn is_material_option(name: &str) -> bool {
    MATERIAL_OPTIONS.iter().any(|o| name.starts_with(o))
}

fn num(s: &str) -> Option<f64> {
    s.trim().replace(['d', 'D'], "e").parse().ok()
}

fn id(s: &str) -> Option<u64> {
    s.trim()
        .parse::<i64>()
        .ok()
        .filter(|&v| v >= 0)
        .map(|v| v as u64)
}

pub fn parse(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let mut m = Model::new("abaqus");
    let mut includes = Vec::new();
    let mut warnings = Vec::new();
    let lines = load_lines(path, &mut includes, &mut warnings, 0)?;
    m.includes = includes;
    for w in warnings {
        m.warn(w);
    }
    parse_lines(ctx, &lines, &mut m)?;
    Ok(m)
}

#[derive(PartialEq)]
enum Block {
    None,
    Node {
        nset: Option<String>,
    },
    Element {
        kind: Kind,
        raw: String,
        elset: Option<String>,
    },
    Set {
        node: bool,
        name: String,
        generate: bool,
        part: u32,
    },
    Instance,
    /// (material name, current option key)
    Material(String, String),
    Section(usize),
    Other,
}

pub fn parse_lines(ctx: &Ctx, lines: &[String], m: &mut Model) -> Result<(), FmtError> {
    let mut part: u32 = 0;
    let mut in_instance: Option<usize> = None;
    let mut inst_lines = 0;
    let mut block = Block::None;
    let mut heading = Vec::new();
    let mut in_heading = false;
    let mut kw_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut step: Option<usize> = None;
    let mut pending: Option<Element> = None;
    let mut sections: Vec<(u32, String, Option<String>)> = Vec::new();
    // (node?, part, lowercase name) → index in node_sets/elem_sets
    let mut set_idx: HashMap<(bool, u32, String), usize> = HashMap::new();
    let mut instance_names: HashMap<String, u32> = HashMap::new();

    let finish = |pending: &mut Option<Element>, m: &mut Model| {
        if let Some(e) = pending.take() {
            m.elements.push(e);
        }
    };
    for (ln, line) in lines.iter().enumerate() {
        if ln % 65536 == 0 {
            ctx.check_deadline()?;
        }
        if is_comment(line) || line.trim().is_empty() {
            continue;
        }
        if is_keyword(line) {
            finish(&mut pending, m);
            in_heading = false;
            let kw = parse_kw(line);
            *kw_counts.entry(kw.name.clone()).or_insert(0) += 1;
            if let Block::Material(name, _) = &block
                && is_material_option(&kw.name)
            {
                let name = name.clone();
                let opt = kw.name.to_ascii_lowercase();
                if let Some(mat) = m.materials.get_mut(&name) {
                    mat[&opt] = json!({"params": params_json(&kw), "data": []});
                }
                block = Block::Material(name, opt);
                continue;
            }
            if let Some(si) = step {
                if kw.name == "END STEP" {
                    step = None;
                } else if let Some(s) = m.steps.get_mut(si) {
                    if s["procedure"].is_null() {
                        s["procedure"] = json!(kw.name.to_ascii_lowercase());
                    }
                    let k = kw.name.to_ascii_lowercase();
                    let c = s["keywords"][&k].as_u64().unwrap_or(0) + 1;
                    s["keywords"][k] = json!(c);
                }
                block = Block::Other;
                continue;
            }
            block = Block::Other;
            match kw.name.as_str() {
                "HEADING" => in_heading = true,
                "PART" => {
                    part = m.part_index(kw.get("NAME").unwrap_or("part"));
                }
                "END PART" => part = 0,
                "ASSEMBLY" => {
                    m.meta.insert("assembly".into(), json!(kw.get("NAME")));
                }
                "END ASSEMBLY" => part = 0,
                "INSTANCE" => {
                    let name = kw.get("NAME").unwrap_or("instance").to_string();
                    let p = m.part_index(kw.get("PART").unwrap_or(&name));
                    instance_names.insert(name.to_ascii_lowercase(), p);
                    m.instances.push(Instance {
                        name,
                        part: p,
                        translate: [0.0; 3],
                        rotate: None,
                    });
                    in_instance = Some(m.instances.len() - 1);
                    inst_lines = 0;
                    part = p;
                    block = Block::Instance;
                }
                "END INSTANCE" => {
                    in_instance = None;
                    part = 0;
                }
                "NODE" => {
                    block = Block::Node {
                        nset: kw.get("NSET").map(String::from),
                    }
                }
                "ELEMENT" => {
                    let raw = kw.get("TYPE").unwrap_or("UNKNOWN").to_ascii_uppercase();
                    block = Block::Element {
                        kind: kind_of(&raw),
                        raw,
                        elset: kw.get("ELSET").map(String::from),
                    };
                }
                "NSET" | "ELSET" => {
                    let node = kw.name == "NSET";
                    let name = kw
                        .get(if node { "NSET" } else { "ELSET" })
                        .unwrap_or("unnamed")
                        .to_string();
                    let p = kw
                        .get("INSTANCE")
                        .and_then(|i| instance_names.get(&i.to_ascii_lowercase()).copied())
                        .unwrap_or(part);
                    set_slot(m, &mut set_idx, node, p, &name);
                    block = Block::Set {
                        node,
                        name,
                        generate: kw.has("GENERATE"),
                        part: p,
                    };
                }
                "MATERIAL" => {
                    let name = kw.get("NAME").unwrap_or("material").to_string();
                    m.materials.insert(name.clone(), json!({}));
                    block = Block::Material(name, String::new());
                }
                "STEP" => {
                    m.steps.push(json!({"name": kw.get("NAME"), "params": params_json(&kw), "procedure": null, "keywords": {}}));
                    step = Some(m.steps.len() - 1);
                }
                n if n.ends_with("SECTION") && kw.get("ELSET").is_some() => {
                    let elset = kw.get("ELSET").unwrap_or("").to_string();
                    let material = kw.get("MATERIAL").map(String::from);
                    m.sections.push(json!({
                        "type": n.to_ascii_lowercase(),
                        "elset": elset,
                        "material": material,
                        "part": m.part_name(part),
                        "params": params_json(&kw),
                        "data": [],
                    }));
                    sections.push((part, elset, material));
                    block = Block::Section(m.sections.len() - 1);
                }
                _ => {}
            }
            continue;
        }
        if in_heading {
            heading.push(line.trim().to_string());
            continue;
        }
        let f = fields(line);
        match &block {
            Block::Node { nset } => {
                let Some(nid) = f.first().and_then(|s| id(s)) else {
                    m.warn(format!("line {}: bad *NODE data {line:?}", ln + 1));
                    continue;
                };
                let mut xyz = [0.0; 3];
                for (k, v) in f.iter().skip(1).take(3).enumerate() {
                    xyz[k] = num(v).unwrap_or(0.0);
                }
                m.nodes.push(Node { id: nid, part, xyz });
                if let Some(ns) = nset {
                    let i = set_slot(m, &mut set_idx, true, part, ns);
                    m.node_sets[i].ids.push(nid);
                }
            }
            Block::Element { kind, raw, elset } => {
                let mut vals = f.iter().filter_map(|s| id(s));
                let want = kind.nodes();
                if let Some(p) = pending.as_mut() {
                    p.nodes.extend(vals);
                } else if let Some(eid) = vals.next() {
                    let group = elset.clone().unwrap_or_else(|| raw.clone());
                    pending = Some(Element {
                        id: eid,
                        part,
                        kind: *kind,
                        raw: raw.clone(),
                        nodes: vals.collect(),
                        group,
                        prop: None,
                    });
                    if let Some(es) = elset {
                        let i = set_slot(m, &mut set_idx, false, part, es);
                        m.elem_sets[i].ids.push(eid);
                    }
                }
                let done = match (want, pending.as_ref()) {
                    (Some(n), Some(p)) => p.nodes.len() >= n,
                    _ => !line.trim_end().ends_with(','),
                };
                if done {
                    finish(&mut pending, m);
                }
            }
            Block::Set {
                node,
                name,
                generate: gen_,
                part: p,
            } => {
                let (node, p, gen_) = (*node, *p, *gen_);
                let name = name.clone();
                let i = set_slot(m, &mut set_idx, node, p, &name);
                if gen_ {
                    let v: Vec<i64> = f.iter().filter_map(|s| s.parse().ok()).collect();
                    if v.len() >= 2 {
                        let ids = generate(v[0], v[1], v.get(2).copied().unwrap_or(1));
                        if node {
                            &mut m.node_sets[i]
                        } else {
                            &mut m.elem_sets[i]
                        }
                        .ids
                        .extend(ids);
                    }
                } else {
                    for tok in f {
                        if let Some(v) = id(tok) {
                            if node {
                                &mut m.node_sets[i]
                            } else {
                                &mut m.elem_sets[i]
                            }
                            .ids
                            .push(v);
                        } else if !tok.is_empty() {
                            // A set name: copy its members (optionally instance-qualified "Inst.Set").
                            let (sp, sn) = match tok.split_once('.') {
                                Some((inst, s)) => (
                                    instance_names
                                        .get(&inst.to_ascii_lowercase())
                                        .copied()
                                        .unwrap_or(p),
                                    s,
                                ),
                                None => (p, tok),
                            };
                            let src = set_idx.get(&(node, sp, sn.to_ascii_lowercase())).copied();
                            match src {
                                Some(j) => {
                                    let ids = if node {
                                        m.node_sets[j].ids.clone()
                                    } else {
                                        m.elem_sets[j].ids.clone()
                                    };
                                    if node {
                                        &mut m.node_sets[i]
                                    } else {
                                        &mut m.elem_sets[i]
                                    }
                                    .ids
                                    .extend(ids);
                                }
                                None => m.warn(format!(
                                    "line {}: set {name}: unknown member set {tok}",
                                    ln + 1
                                )),
                            }
                        }
                    }
                }
            }
            Block::Instance => {
                if let Some(ii) = in_instance {
                    let v: Vec<f64> = f.iter().filter_map(|s| num(s)).collect();
                    let inst = &mut m.instances[ii];
                    if inst_lines == 0 && v.len() >= 3 {
                        inst.translate = [v[0], v[1], v[2]];
                    } else if inst_lines == 1 && v.len() >= 7 {
                        inst.rotate = Some(([v[0], v[1], v[2]], [v[3], v[4], v[5]], v[6]));
                    }
                    inst_lines += 1;
                }
            }
            Block::Material(name, opt) => {
                if let Some(mat) = m.materials.get_mut(name)
                    && let Some(arr) = mat
                        .get_mut(opt.as_str())
                        .and_then(|o| o["data"].as_array_mut())
                    && arr.len() < 20
                {
                    arr.push(json!(
                        f.iter()
                            .map(|s| num(s).map(Value::from).unwrap_or_else(|| json!(s)))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            Block::Section(si) => {
                if let Some(arr) = m.sections[*si]["data"].as_array_mut()
                    && arr.len() < 4
                {
                    arr.push(json!(
                        f.iter()
                            .map(|s| num(s).map(Value::from).unwrap_or_else(|| json!(s)))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            Block::None | Block::Other => {}
        }
    }
    finish(&mut pending, m);
    // Section → material on elements.
    let mut elem_pos: HashMap<(u32, u64), usize> = HashMap::new();
    for (i, e) in m.elements.iter().enumerate() {
        elem_pos.insert((e.part, e.id), i);
    }
    for (p, elset, mat) in &sections {
        let Some(&si) = set_idx.get(&(false, *p, elset.to_ascii_lowercase())) else {
            m.warn(format!("section references unknown element set {elset}"));
            continue;
        };
        let label = mat.clone().unwrap_or_else(|| format!("section:{elset}"));
        for eid in m.elem_sets[si].ids.clone() {
            if let Some(&i) = elem_pos.get(&(*p, eid)) {
                m.elements[i].prop = Some(label.clone());
            }
        }
    }
    if !heading.is_empty() {
        m.meta.insert("heading".into(), json!(heading.join("\n")));
    }
    m.meta.insert("keywords".into(), json!(kw_counts));
    Ok(())
}

fn set_slot(
    m: &mut Model,
    idx: &mut HashMap<(bool, u32, String), usize>,
    node: bool,
    part: u32,
    name: &str,
) -> usize {
    let key = (node, part, name.to_ascii_lowercase());
    if let Some(&i) = idx.get(&key) {
        return i;
    }
    let v = if node {
        &mut m.node_sets
    } else {
        &mut m.elem_sets
    };
    v.push(Set {
        name: name.to_string(),
        part,
        ids: Vec::new(),
    });
    idx.insert(key, v.len() - 1);
    v.len() - 1
}

fn params_json(kw: &Kw) -> Value {
    let mut o = serde_json::Map::new();
    for (k, v) in &kw.params {
        o.insert(
            k.to_ascii_lowercase(),
            v.clone().map(Value::from).unwrap_or(Value::Bool(true)),
        );
    }
    Value::Object(o)
}

/// Write a flat (single-part) model as an Abaqus deck: nodes, one *ELEMENT block per (type, group) with ELSET=group,
/// node/element sets, materials (names and options) and sections when present.
pub fn write(m: &Model, warnings: &mut Vec<String>) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "*HEADING\nConverted by theuth formats from {} mesh",
        m.format
    );
    let _ = writeln!(s, "*NODE");
    for n in &m.nodes {
        let _ = writeln!(
            s,
            "{}, {:?}, {:?}, {:?}",
            n.id, n.xyz[0], n.xyz[1], n.xyz[2]
        );
    }
    let mut blocks: BTreeMap<(String, String), Vec<&Element>> = BTreeMap::new();
    let mut skipped = 0;
    for e in &m.elements {
        let t = if m.format == "abaqus" && kind_of(&e.raw) == e.kind && e.kind != Kind::Other {
            Some(e.raw.as_str())
        } else {
            type_for(e.kind)
        };
        match t {
            Some(t) => blocks
                .entry((t.to_string(), e.group.clone()))
                .or_default()
                .push(e),
            None => skipped += 1,
        }
    }
    if skipped > 0 {
        warnings.push(format!(
            "{skipped} elements without an Abaqus equivalent (rigid/unknown/pyr13) were skipped"
        ));
    }
    let mut elset_names: Vec<String> = Vec::new();
    for ((t, g), es) in &blocks {
        let name = set_name(g);
        let _ = writeln!(s, "*ELEMENT, TYPE={t}, ELSET={name}");
        elset_names.push(name);
        for e in es {
            let mut vals: Vec<String> = vec![e.id.to_string()];
            vals.extend(e.nodes.iter().map(|n| n.to_string()));
            for (i, chunk) in vals.chunks(16).enumerate() {
                if i > 0 {
                    s.push('\n');
                }
                s.push_str(&chunk.join(", "));
                if (i + 1) * 16 < vals.len() {
                    s.push(',');
                }
            }
            s.push('\n');
        }
    }
    let write_set = |s: &mut String, kw: &str, set: &Set| {
        let _ = writeln!(s, "*{kw}, {kw}={}", set_name(&set.name));
        for chunk in set.ids.chunks(16) {
            let _ = writeln!(
                s,
                "{}",
                chunk
                    .iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    };
    for set in &m.node_sets {
        write_set(&mut s, "NSET", set);
    }
    for set in &m.elem_sets {
        if !elset_names
            .iter()
            .any(|n| n.eq_ignore_ascii_case(&set_name(&set.name)))
        {
            write_set(&mut s, "ELSET", set);
        }
    }
    if m.format == "abaqus" {
        for (name, opts) in &m.materials {
            let _ = writeln!(s, "*MATERIAL, NAME={name}");
            if let Some(o) = opts.as_object() {
                for (opt, v) in o {
                    let _ = writeln!(s, "*{}", opt.to_ascii_uppercase());
                    for row in v["data"].as_array().into_iter().flatten() {
                        let cells: Vec<String> = row
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|c| {
                                c.as_f64()
                                    .map(|f| format!("{f:?}"))
                                    .unwrap_or_else(|| c.as_str().unwrap_or("").to_string())
                            })
                            .collect();
                        let _ = writeln!(s, "{}", cells.join(", "));
                    }
                }
            }
        }
        for sec in &m.sections {
            let t = sec["type"]
                .as_str()
                .unwrap_or("solid section")
                .to_ascii_uppercase();
            let _ = write!(s, "*{t}, ELSET={}", sec["elset"].as_str().unwrap_or(""));
            if let Some(mat) = sec["material"].as_str() {
                let _ = write!(s, ", MATERIAL={mat}");
            }
            s.push('\n');
            for row in sec["data"].as_array().into_iter().flatten() {
                let cells: Vec<String> = row
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| {
                        c.as_f64()
                            .map(|f| format!("{f:?}"))
                            .unwrap_or_else(|| c.as_str().unwrap_or("").to_string())
                    })
                    .collect();
                let _ = writeln!(s, "{}", cells.join(", "));
            }
        }
    }
    s
}

/// Abaqus set/label names: no spaces or commas.
fn set_name(g: &str) -> String {
    let s: String = g
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        s
    } else {
        format!("G_{s}")
    }
}

/// Edits on the include-expanded line list; returns a description of each change.
pub struct Edit<'a> {
    pub rename: &'a [(String, String)],
    pub node_offset: i64,
    pub elem_offset: i64,
    /// (elset, material)
    pub assign: &'a [(String, String)],
}

pub fn edit_lines(lines: &[String], ed: &Edit) -> Result<(Vec<String>, Vec<Value>), FmtError> {
    let mut out = Vec::with_capacity(lines.len());
    let mut changes = Vec::new();
    let mut cur: Option<Kw> = None;
    let mut in_material = false;
    let mut elem_left: Option<usize> = None; // nodes still expected for a continued element
    let mut eq_first = false;
    let renamed = std::cell::RefCell::new(vec![0usize; ed.rename.len()]);
    let mut assigned: HashMap<String, usize> = HashMap::new();
    let rename_tok = |tok: &str| -> Option<String> {
        let (prefix, name) = match tok.rsplit_once('.') {
            Some((p, n)) => (Some(p), n),
            None => (None, tok),
        };
        let i = ed
            .rename
            .iter()
            .position(|(o, _)| o.eq_ignore_ascii_case(name))?;
        renamed.borrow_mut()[i] += 1;
        let n = &ed.rename[i].1;
        Some(match prefix {
            Some(p) => format!("{p}.{n}"),
            None => n.clone(),
        })
    };
    let shift = |tok: &str, off: i64| -> Option<String> {
        let v: i64 = tok.trim().parse().ok()?;
        Some((v + off).to_string())
    };
    for line in lines {
        if is_comment(line) || line.trim().is_empty() {
            out.push(line.clone());
            continue;
        }
        if is_keyword(line) {
            let kw = parse_kw(line);
            elem_left = None;
            eq_first = kw.name == "EQUATION";
            if kw.name == "MATERIAL" {
                in_material = true;
            } else if !is_material_option(&kw.name) {
                in_material = false;
            }
            let mut pieces = split_params(line.trim_end());
            let is_section = kw.name.ends_with("SECTION");
            let sec_elset = kw.get("ELSET").map(str::to_string);
            for p in pieces.iter_mut().skip(1) {
                let Some((k, v)) = p.split_once('=') else {
                    continue;
                };
                let (k, val) = (k.to_string(), v.trim().trim_matches('"').to_string());
                let key = norm_key(&k);
                if matches!(
                    key.as_str(),
                    "NSET" | "ELSET" | "SURFACE" | "REF NODE" | "NODE SET" | "ELEMENT SET"
                ) && let Some(n) = rename_tok(&val)
                {
                    *p = format!("{k}={n}");
                }
                if is_section
                    && key == "MATERIAL"
                    && let Some(es) = &sec_elset
                    && let Some((set, mat)) = ed.assign.iter().find(|(s, _)| {
                        s.eq_ignore_ascii_case(es)
                            || ed.rename.iter().any(|(o, n)| {
                                o.eq_ignore_ascii_case(es) && n.eq_ignore_ascii_case(s)
                            })
                    })
                {
                    changes.push(
                        json!({"change": "assign_material", "elset": set, "from": val, "to": mat}),
                    );
                    *assigned.entry(set.to_ascii_lowercase()).or_insert(0) += 1;
                    *p = format!("{k}={mat}");
                }
            }
            out.push(pieces.join(","));
            cur = Some(kw);
            continue;
        }
        let Some(kw) = &cur else {
            out.push(line.clone());
            continue;
        };
        if in_material || kw.name.ends_with("SECTION") {
            out.push(line.clone());
            continue;
        }
        let toks: Vec<String> = line.split(',').map(|t| t.to_string()).collect();
        let mut new = toks.clone();
        let indent = |orig: &str, newv: String| -> String {
            let lead = orig.len() - orig.trim_start().len();
            format!("{}{}", &orig[..lead], newv)
        };
        match kw.name.as_str() {
            "NODE" if ed.node_offset != 0 => {
                if let Some(v) = shift(&toks[0], ed.node_offset) {
                    new[0] = indent(&toks[0], v);
                }
            }
            "ELEMENT" if ed.node_offset != 0 || ed.elem_offset != 0 => {
                let start = if elem_left.is_some() { 0 } else { 1 };
                if start == 1
                    && let Some(v) = shift(&toks[0], ed.elem_offset)
                {
                    new[0] = indent(&toks[0], v);
                }
                let mut count = 0;
                for i in start..toks.len() {
                    if let Some(v) = shift(&toks[i], ed.node_offset) {
                        new[i] = format!(" {v}");
                        count += 1;
                    }
                }
                let want = kind_of(kw.get("TYPE").unwrap_or("")).nodes();
                let have = elem_left.unwrap_or(want.unwrap_or(0));
                elem_left = match want {
                    Some(_) if count < have => Some(have - count),
                    None if line.trim_end().ends_with(',') => Some(usize::MAX),
                    _ => None,
                };
            }
            "NSET" | "ELSET" => {
                let off = if kw.name == "NSET" {
                    ed.node_offset
                } else {
                    ed.elem_offset
                };
                for i in 0..toks.len() {
                    let t = toks[i].trim();
                    if t.is_empty() {
                        continue;
                    }
                    if let Some(v) = shift(t, off) {
                        if off != 0 && !(kw.has("GENERATE") && i == 2) {
                            new[i] = indent(&toks[i], v);
                        }
                    } else if let Some(n) = rename_tok(t) {
                        new[i] = indent(&toks[i], n);
                    }
                }
            }
            "EQUATION" => {
                if eq_first && toks.iter().filter(|t| !t.trim().is_empty()).count() == 1 {
                    // the term count line
                } else {
                    for i in (0..toks.len()).step_by(3) {
                        let t = toks[i].trim();
                        if let Some(v) = shift(t, ed.node_offset) {
                            if ed.node_offset != 0 {
                                new[i] = indent(&toks[i], v);
                            }
                        } else if let Some(n) = rename_tok(t) {
                            new[i] = indent(&toks[i], n);
                        }
                    }
                }
            }
            name => {
                // Loads/BCs/surfaces: the first field is a node/element number or a set name.
                let node_kw = matches!(
                    name,
                    "BOUNDARY"
                        | "CLOAD"
                        | "TEMPERATURE"
                        | "CFLUX"
                        | "INITIAL CONDITIONS"
                        | "NODE OUTPUT"
                        | "NODE PRINT"
                );
                let elem_kw = matches!(name, "DLOAD" | "DFLUX" | "FILM" | "RADIATE");
                let surf = name == "SURFACE";
                let t = toks[0].trim();
                if let Some(n) = rename_tok(t) {
                    new[0] = indent(&toks[0], n);
                } else if node_kw
                    || (surf
                        && kw
                            .get("TYPE")
                            .is_some_and(|t| t.eq_ignore_ascii_case("NODE")))
                {
                    if ed.node_offset != 0
                        && let Some(v) = shift(t, ed.node_offset)
                    {
                        new[0] = indent(&toks[0], v);
                    }
                } else if (elem_kw || surf)
                    && ed.elem_offset != 0
                    && let Some(v) = shift(t, ed.elem_offset)
                {
                    new[0] = indent(&toks[0], v);
                }
            }
        }
        out.push(new.join(","));
    }
    for (old, newn) in ed.rename {
        let n = renamed.borrow()[ed.rename.iter().position(|(o, _)| o == old).unwrap_or(0)];
        if n == 0 {
            return Err(FmtError::Args(format!("set {old:?} not found in the deck")));
        }
        changes.push(json!({"change": "rename_set", "from": old, "to": newn, "references": n}));
    }
    for (set, mat) in ed.assign {
        if !assigned.contains_key(&set.to_ascii_lowercase()) {
            return Err(FmtError::Args(format!(
                "no *... SECTION with ELSET={set} to assign material {mat} to"
            )));
        }
    }
    if ed.node_offset != 0 || ed.elem_offset != 0 {
        changes.push(json!({"change": "renumber", "node_offset": ed.node_offset, "element_offset": ed.elem_offset}));
    }
    Ok((out, changes))
}
