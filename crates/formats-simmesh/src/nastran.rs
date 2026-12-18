//! Nastran bulk data (.bdf/.dat/.nas/.fem) reader, writer and card-level editor.
//! Small field, large field and free field, continuations, INCLUDE, CORD2R/C/S coordinate systems.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Value, json};

use crate::model::{Element, Kind, Model, Node, Set, cross, dot, sub};

const HEX20: &[usize] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 16, 17, 18, 19, 12, 13, 14, 15,
];
const WEDGE15: &[usize] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 12, 13, 14, 9, 10, 11];

pub fn sniff(head: &[u8]) -> u8 {
    let s = String::from_utf8_lossy(head).to_ascii_uppercase();
    let mut score = 0u8;
    if s.contains("BEGIN BULK") {
        score += 50;
    }
    for card in [
        "\nGRID", "\nCQUAD4", "\nCTRIA3", "\nCHEXA", "\nCTETRA", "\nPSHELL", "\nPSOLID", "\nMAT1",
        "\nSOL ", "\nCEND",
    ] {
        if s.contains(card) || s.starts_with(&card[1..]) {
            score += 15;
        }
    }
    score.min(95)
}

/// A bulk data card: `fields[0]` is the card name; `lines` the physical line range in the expanded deck.
#[derive(Debug, Clone)]
pub struct Card {
    pub name: String,
    pub fields: Vec<String>,
    pub lines: std::ops::Range<usize>,
    /// Some field was wider than 8 characters (large-field or free-field source).
    pub wide: bool,
    /// Data fields per physical line (8 small/free, 4 large): continuations start on the next block.
    pub per: usize,
}

impl Card {
    /// Field `i` (1 = first data field after the name), trimmed.
    pub fn f(&self, i: usize) -> &str {
        self.fields.get(i).map(|s| s.trim()).unwrap_or("")
    }
    pub fn int(&self, i: usize) -> Option<i64> {
        self.f(i).parse().ok()
    }
    pub fn real(&self, i: usize) -> Option<f64> {
        nas_real(self.f(i))
    }
}

/// Nastran real: "1.5", "1.-3", "-2.45-16", "2.9+7", "1.0D-3", "7".
pub fn nas_real(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let t = s.replace(['d', 'D'], "e");
    if let Ok(v) = t.parse::<f64>() {
        return Some(v);
    }
    let b = t.as_bytes();
    for i in 1..b.len() {
        if (b[i] == b'+' || b[i] == b'-') && !matches!(b[i - 1], b'e' | b'E') {
            let fixed = format!("{}e{}", &t[..i], &t[i..]);
            return fixed.parse().ok();
        }
    }
    None
}

fn expand_tabs(s: &str) -> String {
    if !s.contains('\t') {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        if ch == '\t' {
            let n = 8 - out.chars().count() % 8;
            out.extend(std::iter::repeat_n(' ', n));
        } else {
            out.push(ch);
        }
    }
    out
}

fn slice(s: &str, a: usize, b: usize) -> String {
    s.chars()
        .skip(a)
        .take(b.saturating_sub(a))
        .collect::<String>()
}

/// Read `path` with INCLUDE statements expanded (relative to the including file).
pub fn load_lines(
    path: &Path,
    includes: &mut Vec<String>,
    warnings: &mut Vec<String>,
    depth: u32,
) -> Result<Vec<String>, FmtError> {
    let text = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
    let mut out = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let up = line.trim_start().to_ascii_uppercase();
        if up.starts_with("INCLUDE") {
            let mut spec = line.trim_start()[7..].trim().to_string();
            // A quoted name may continue over several lines.
            while spec.matches('\'').count() == 1 {
                match lines.next() {
                    Some(l) => spec.push_str(l.trim()),
                    None => break,
                }
            }
            let name = spec.trim().trim_matches('\'').trim().to_string();
            let p = path.parent().unwrap_or(Path::new(".")).join(&name);
            if depth > 16 {
                return Err(FmtError::Parse(
                    "INCLUDE nested deeper than 16 levels".into(),
                ));
            }
            if !p.exists() {
                warnings.push(format!("included file not found: {name}"));
                out.push(format!("$ INCLUDE '{name}' (not found)"));
                continue;
            }
            includes.push(name.clone());
            out.push(format!("$ >>> begin INCLUDE '{name}'"));
            out.extend(load_lines(&p, includes, warnings, depth + 1)?);
            out.push(format!("$ <<< end INCLUDE '{name}'"));
            continue;
        }
        out.push(line.to_string());
    }
    Ok(out)
}

/// Split the deck into (executive + case control lines range, bulk cards).
pub fn cards(lines: &[String]) -> (usize, Vec<Card>) {
    let bulk_start = lines
        .iter()
        .position(|l| {
            l.trim_start()
                .to_ascii_uppercase()
                .starts_with("BEGIN BULK")
                || l.trim_start()
                    .to_ascii_uppercase()
                    .starts_with("BEGIN SUPER")
        })
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut out: Vec<Card> = Vec::new();
    for (ln, raw) in lines.iter().enumerate().skip(bulk_start) {
        let line = match raw.find('$') {
            Some(0) => continue,
            Some(i) => &raw[..i],
            None => raw.as_str(),
        };
        let line = expand_tabs(line.trim_end());
        if line.trim().is_empty() {
            continue;
        }
        if line
            .trim_start()
            .to_ascii_uppercase()
            .starts_with("ENDDATA")
        {
            break;
        }
        let (head, data, wide): (String, Vec<String>, bool) = if line.contains(',') {
            let toks: Vec<String> = line.split(',').map(|t| t.trim().to_string()).collect();
            let head = toks[0].clone();
            let per = if head.ends_with('*') { 4 } else { 8 };
            let mut data: Vec<String> = toks[1..].to_vec();
            if data.len() > per
                && (data[per].is_empty()
                    || data[per].starts_with('+')
                    || data[per].starts_with('*'))
            {
                data.remove(per);
            }
            let wide = data.iter().any(|d| d.len() > 8);
            (head, data, wide)
        } else {
            let head = slice(&line, 0, 8).trim().to_string();
            if head.ends_with('*') || head.starts_with('*') {
                (
                    head,
                    (0..4)
                        .map(|k| slice(&line, 8 + 16 * k, 24 + 16 * k).trim().to_string())
                        .collect(),
                    true,
                )
            } else {
                (
                    head,
                    (0..8)
                        .map(|k| slice(&line, 8 + 8 * k, 16 + 8 * k).trim().to_string())
                        .collect(),
                    false,
                )
            }
        };
        let is_cont = head.is_empty() || head.starts_with('+') || head.starts_with('*');
        if is_cont {
            if let Some(c) = out.last_mut() {
                while !(c.fields.len() - 1).is_multiple_of(c.per) {
                    c.fields.push(String::new());
                }
                c.fields.extend(data);
                c.lines.end = ln + 1;
                c.wide |= wide;
            }
            continue;
        }
        if !head.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        let name = head.trim_end_matches('*').to_ascii_uppercase();
        let mut fields = vec![name.clone()];
        fields.extend(data);
        let per = if head.ends_with('*') { 4 } else { 8 };
        out.push(Card {
            name,
            fields,
            lines: ln..ln + 1,
            wide,
            per,
        });
    }
    for c in &mut out {
        while c.fields.len() > 1 && c.fields.last().is_some_and(|f| f.is_empty()) {
            c.fields.pop();
        }
    }
    (bulk_start, out)
}

struct Cord {
    kind: char,
    rid: i64,
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
}

fn norm(v: [f64; 3]) -> [f64; 3] {
    let l = dot(v, v).sqrt();
    if l > 0.0 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        v
    }
}

/// Transform a point given in system `cid` into the basic system.
fn to_basic(cords: &HashMap<i64, Cord>, cid: i64, p: [f64; 3], depth: u32) -> Option<[f64; 3]> {
    if cid == 0 {
        return Some(p);
    }
    let c = cords.get(&cid)?;
    if depth > 32 {
        return None;
    }
    let a = to_basic(cords, c.rid, c.a, depth + 1)?;
    let b = to_basic(cords, c.rid, c.b, depth + 1)?;
    let cc = to_basic(cords, c.rid, c.c, depth + 1)?;
    let e3 = norm(sub(b, a));
    let e2 = norm(cross(e3, sub(cc, a)));
    let e1 = cross(e2, e3);
    let local = match c.kind {
        'C' => {
            let (s, co) = p[1].to_radians().sin_cos();
            [p[0] * co, p[0] * s, p[2]]
        }
        'S' => {
            let (st, ct) = p[1].to_radians().sin_cos();
            let (sp, cp) = p[2].to_radians().sin_cos();
            [p[0] * st * cp, p[0] * st * sp, p[0] * ct]
        }
        _ => p,
    };
    Some([
        a[0] + local[0] * e1[0] + local[1] * e2[0] + local[2] * e3[0],
        a[1] + local[0] * e1[1] + local[1] * e2[1] + local[2] * e3[1],
        a[2] + local[0] * e1[2] + local[1] * e2[2] + local[2] * e3[2],
    ])
}

/// (shape, first grid field, max grids, permutation) for solid/shell/line element cards.
fn elem_layout(name: &str) -> Option<(&'static str, usize, usize, bool)> {
    // bool: has PID in field 2
    Some(match name {
        "CQUAD4" | "CQUADR" | "CSHEAR" | "CQUAD" | "CQUADX" => ("quad", 3, 4, true),
        "CTRIA3" | "CTRIAR" | "CTRIAX" => ("tri", 3, 3, true),
        "CQUAD8" => ("quad", 3, 8, true),
        "CTRIA6" | "CTRIAX6" => ("tri", 3, 6, true),
        "CTETRA" => ("tet", 3, 10, true),
        "CHEXA" => ("hex", 3, 20, true),
        "CPENTA" => ("wedge", 3, 15, true),
        "CPYRAM" | "CPYRA" => ("pyr", 3, 13, true),
        "CBAR" | "CBEAM" | "CROD" | "CBUSH" | "CTUBE" | "CVISC" | "CGAP" | "CBEND" => {
            ("line", 3, 2, true)
        }
        "CONROD" => ("line", 2, 2, false),
        _ => return None,
    })
}

pub fn parse(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let mut m = Model::new("nastran");
    let mut includes = Vec::new();
    let mut warnings = Vec::new();
    let lines = load_lines(path, &mut includes, &mut warnings, 0)?;
    m.includes = includes;
    for w in warnings {
        m.warn(w);
    }
    let (bulk_start, cards) = cards(&lines);
    // Executive / case control.
    // Units declared in header comments ("$   Length m", "... consistent SI_K unit system").
    let mut units = serde_json::Map::new();
    for l in lines.iter().take(400) {
        let Some(c) = l.trim().strip_prefix('$') else {
            continue;
        };
        let t: Vec<&str> = c.split_whitespace().collect();
        if t.len() == 2
            && ["length", "mass", "time", "force", "temperature"]
                .contains(&t[0].to_ascii_lowercase().as_str())
        {
            units.insert(t[0].to_ascii_lowercase(), json!(t[1]));
        } else if c.to_ascii_lowercase().contains("unit system")
            || c.trim_end().to_ascii_lowercase().ends_with(" unit")
        {
            units.entry("system").or_insert(json!(c.trim()));
        }
    }
    if !units.is_empty() {
        m.units = Some(Value::Object(units));
    }
    let mut case = serde_json::Map::new();
    let mut subcases = 0;
    for l in lines.iter().take(bulk_start) {
        let t = l.trim().to_ascii_uppercase();
        if t.starts_with('$') || t.is_empty() {
            continue;
        }
        if let Some(sol) = t.strip_prefix("SOL ") {
            case.insert("sol".into(), json!(sol.trim()));
        } else if t.starts_with("SUBCASE") {
            subcases += 1;
        } else if let Some((k, v)) = t.split_once('=') {
            let k = k.trim();
            if ["SPC", "LOAD", "MPC", "METHOD", "TITLE", "SUBTITLE"].contains(&k)
                && !case.contains_key(&k.to_ascii_lowercase())
            {
                case.insert(k.to_ascii_lowercase(), json!(v.trim()));
            }
        }
    }
    if bulk_start > 0 {
        case.insert("subcases".into(), json!(subcases));
        m.meta.insert("case_control".into(), Value::Object(case));
    }
    m.meta.insert("bulk_only".into(), json!(bulk_start == 0));
    m.meta
        .insert("wide_fields".into(), json!(cards.iter().any(|c| c.wide)));

    let mut cords: HashMap<i64, Cord> = HashMap::new();
    let mut grids: Vec<(u64, i64, [f64; 3])> = Vec::new();
    let mut card_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut prop_mat: HashMap<i64, String> = HashMap::new();
    let mut node_sets: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for (i, c) in cards.iter().enumerate() {
        if i % 65536 == 0 {
            ctx.check_deadline()?;
        }
        *card_counts.entry(c.name.clone()).or_insert(0) += 1;
        let name = c.name.as_str();
        match name {
            "GRID" => {
                let Some(id) = c.int(1) else {
                    m.warn(format!("GRID without id: {:?}", c.fields));
                    continue;
                };
                let x = [
                    c.real(3).unwrap_or(0.0),
                    c.real(4).unwrap_or(0.0),
                    c.real(5).unwrap_or(0.0),
                ];
                grids.push((id as u64, c.int(2).unwrap_or(0), x));
            }
            "CORD2R" | "CORD2C" | "CORD2S" => {
                let r = |k| c.real(k).unwrap_or(0.0);
                if let Some(cid) = c.int(1) {
                    cords.insert(
                        cid,
                        Cord {
                            kind: name.chars().last().unwrap_or('R'),
                            rid: c.int(2).unwrap_or(0),
                            a: [r(3), r(4), r(5)],
                            b: [r(6), r(7), r(8)],
                            c: [r(9), r(10), r(11)],
                        },
                    );
                }
            }
            "MAT1" | "MAT2" | "MAT8" | "MAT9" | "MAT4" | "MAT5" | "MAT10" | "MATS1" | "MATT1" => {
                let Some(mid) = c.int(1) else { continue };
                let v = if name == "MAT1" {
                    json!({"card": name, "mid": mid, "E": c.real(2), "G": c.real(3), "NU": c.real(4), "RHO": c.real(5), "A": c.real(6), "TREF": c.real(7), "GE": c.real(8)})
                } else {
                    json!({"card": name, "mid": mid, "fields": c.fields[2..].iter().take(16).collect::<Vec<_>>()})
                };
                m.materials.insert(format!("{name} {mid}"), v);
            }
            "PSHELL" | "PSOLID" | "PBAR" | "PBARL" | "PBEAM" | "PBEAML" | "PROD" | "PTUBE"
            | "PSHEAR" | "PCOMP" | "PCOMPG" | "PBUSH" | "PELAS" | "PGAP" => {
                let Some(pid) = c.int(1) else { continue };
                let mid = match name {
                    "PCOMP" => c.int(9),
                    "PCOMPG" => c.int(10),
                    "PBUSH" | "PELAS" | "PGAP" => None,
                    _ => c.int(2),
                };
                let mut v = json!({"card": name, "pid": pid, "mid": mid});
                match name {
                    "PSHELL" => v["t"] = json!(c.real(3)),
                    "PBAR" | "PROD" => v["A"] = json!(c.real(3)),
                    "PBARL" | "PBEAML" => {
                        v["group"] = json!(c.f(3));
                        v["type"] = json!(c.f(4));
                    }
                    // PCOMP: ply slots of 4 fields (MID T THETA SOUT) from field 9, unused when MID and T are blank.
                    "PCOMP" => {
                        v["plies"] = json!(
                            (9..c.fields.len())
                                .step_by(4)
                                .filter(|&k| !c.f(k).is_empty() || !c.f(k + 1).is_empty())
                                .count()
                        )
                    }
                    // PCOMPG: one 8-field line per ply (GPLYID MID T THETA SOUT).
                    "PCOMPG" => {
                        v["plies"] = json!(
                            (9..c.fields.len())
                                .step_by(8)
                                .filter(|&k| !c.f(k).is_empty())
                                .count()
                        )
                    }
                    _ => {}
                }
                if let Some(mid) = mid {
                    prop_mat.insert(pid, format!("MAT {mid}"));
                }
                m.sections.push(v);
            }
            "SET1" | "SPC1" | "SPC" | "SPCD" => {
                let Some(sid) = c.int(1) else { continue };
                let key = if name == "SET1" {
                    format!("SET1 {sid}")
                } else {
                    format!("SPC {sid}")
                };
                let ids = node_list(c, name);
                node_sets.entry(key).or_default().extend(ids);
            }
            _ => {}
        }
    }
    // Grids into the basic system.
    let mut bad_cp = 0;
    for (id, cp, x) in grids {
        let xyz = if cp == 0 {
            x
        } else {
            match to_basic(&cords, cp, x, 0) {
                Some(p) => p,
                None => {
                    bad_cp += 1;
                    x
                }
            }
        };
        m.nodes.push(Node { id, part: 0, xyz });
    }
    if bad_cp > 0 {
        m.warn(format!("{bad_cp} GRIDs reference coordinate systems that are not CORD2R/C/S; their coordinates are left local"));
    }
    if !cords.is_empty() {
        m.meta
            .insert("coordinate_systems".into(), json!(cords.len()));
    }
    // Elements.
    let mut pid_sets: BTreeMap<i64, Vec<u64>> = BTreeMap::new();
    for c in &cards {
        let name = c.name.as_str();
        let Some(eid) = c.int(1).filter(|&e| e > 0).map(|e| e as u64) else {
            continue;
        };
        if let Some((shape, first, max, has_pid)) = elem_layout(name) {
            let pid = if has_pid {
                c.int(2).unwrap_or(eid as i64)
            } else {
                0
            };
            let raw_nodes: Vec<Option<u64>> = (first..first + max)
                .map(|k| c.int(k).filter(|&g| g > 0).map(|g| g as u64))
                .collect();
            let present = raw_nodes.iter().filter(|g| g.is_some()).count();
            let (corners, kind) = match shape {
                "tet" => (
                    4,
                    Kind::solid_by_count(shape, if present == 10 { 10 } else { 4 }),
                ),
                "hex" => (
                    8,
                    Kind::solid_by_count(shape, if present == 20 { 20 } else { 8 }),
                ),
                "wedge" => (
                    6,
                    Kind::solid_by_count(shape, if present == 15 { 15 } else { 6 }),
                ),
                "pyr" => (
                    5,
                    Kind::solid_by_count(shape, if present == 13 { 13 } else { 5 }),
                ),
                "quad" => (
                    4,
                    Kind::solid_by_count(shape, if present == 8 { 8 } else { 4 }),
                ),
                "tri" => (
                    3,
                    Kind::solid_by_count(shape, if present == 6 { 6 } else { 3 }),
                ),
                _ => (
                    2,
                    if raw_nodes.get(1).copied().flatten().is_some() {
                        Some(Kind::Line2)
                    } else {
                        Some(Kind::Point1)
                    },
                ),
            };
            let Some(kind) = kind else { continue };
            let n = kind.nodes().unwrap_or(corners);
            let mut nodes: Vec<u64> = raw_nodes.iter().take(n).map(|g| g.unwrap_or(0)).collect();
            if kind == Kind::Point1 {
                nodes.truncate(1);
            }
            let perm = match kind {
                Kind::Hex20 => Some(HEX20),
                Kind::Wedge15 => Some(WEDGE15),
                _ => None,
            };
            if let Some(p) = perm {
                nodes = p.iter().map(|&i| nodes[i]).collect();
            }
            let (group, prop) = if has_pid {
                pid_sets.entry(pid).or_default().push(eid);
                (format!("PID {pid}"), prop_mat.get(&pid).cloned())
            } else {
                (name.to_string(), c.int(4).map(|mid| format!("MAT {mid}")))
            };
            m.elements.push(Element {
                id: eid,
                part: 0,
                kind,
                raw: name.to_string(),
                nodes,
                group,
                prop,
            });
        } else if let Some(nodes) = rigid_nodes(c) {
            m.elements.push(Element {
                id: eid,
                part: 0,
                kind: Kind::Rigid,
                raw: name.to_string(),
                nodes,
                group: name.to_string(),
                prop: None,
            });
        } else if matches!(name, "CONM2" | "CONM1" | "CMASS1")
            && let Some(g) = c.int(if name == "CMASS1" { 3 } else { 2 })
        {
            m.elements.push(Element {
                id: eid,
                part: 0,
                kind: Kind::Point1,
                raw: name.to_string(),
                nodes: vec![g as u64],
                group: name.to_string(),
                prop: None,
            });
        }
    }
    for (pid, ids) in pid_sets {
        m.elem_sets.push(Set {
            name: format!("PID {pid}"),
            part: 0,
            ids,
        });
    }
    for (name, ids) in node_sets {
        m.node_sets.push(Set { name, part: 0, ids });
    }
    m.meta.insert("cards".into(), json!(card_counts));
    Ok(m)
}

/// Grid ids of RBE2 / RBE3 / RBAR / RBE1 cards (independent/reference node first).
fn rigid_nodes(c: &Card) -> Option<Vec<u64>> {
    let g = |k: usize| c.int(k).filter(|&v| v > 0).map(|v| v as u64);
    match c.name.as_str() {
        "RBE2" => {
            let mut v = vec![g(2)?];
            for k in 4..c.fields.len() {
                let f = c.f(k);
                if f.contains('.') || f.chars().any(|ch| ch.is_ascii_alphabetic()) {
                    break; // ALPHA / TREF
                }
                v.extend(g(k));
            }
            Some(v)
        }
        "RBE3" => {
            let mut v = vec![g(3)?];
            let mut k = 5;
            while k < c.fields.len() {
                let f = c.f(k);
                if f.eq_ignore_ascii_case("UM") || f.eq_ignore_ascii_case("ALPHA") {
                    break;
                }
                if f.contains('.') {
                    k += 2; // weight then component
                    continue;
                }
                v.extend(g(k));
                k += 1;
            }
            Some(v)
        }
        "RBAR" | "RROD" => Some(vec![g(2)?, g(3)?]),
        _ => None,
    }
}

/// Grid ids listed by SET1/SPC1 (with THRU) or SPC/SPCD (G1,C1,D1,G2,C2,D2).
fn node_list(c: &Card, name: &str) -> Vec<u64> {
    let mut out = Vec::new();
    match name {
        "SPC" | "SPCD" => {
            for k in [2, 5] {
                if let Some(v) = c.int(k).filter(|&v| v > 0) {
                    out.push(v as u64);
                }
            }
        }
        _ => {
            let start = if name == "SPC1" { 3 } else { 2 };
            let mut k = start;
            while k < c.fields.len() {
                if c.f(k).eq_ignore_ascii_case("THRU") {
                    if let (Some(a), Some(b)) = (c.int(k - 1), c.int(k + 1)) {
                        out.extend(crate::model::generate(a + 1, b, 1));
                    }
                    k += 2;
                    continue;
                }
                if let Some(v) = c.int(k).filter(|&v| v > 0) {
                    out.push(v as u64);
                }
                k += 1;
            }
        }
    }
    out
}

/// Nastran 16-character real.
fn real16(v: f64) -> String {
    if v == 0.0 {
        return "0.0".into();
    }
    let s = format!("{v:.8E}");
    match s.split_once('E') {
        Some((m, e)) => {
            let e: i32 = e.parse().unwrap_or(0);
            format!("{m}E{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
        }
        None => s,
    }
}

/// Format a card: small field when every field fits in 8 characters, else large field.
pub fn format_card(fields: &[String]) -> String {
    let mut f: Vec<&str> = fields.iter().map(|s| s.trim()).collect();
    while f.len() > 1 && f.last() == Some(&"") {
        f.pop();
    }
    let large = f.iter().skip(1).any(|s| s.len() > 8);
    let mut s = String::new();
    if large {
        let _ = write!(s, "{:<8}", format!("{}*", f[0]));
        for (i, v) in f[1..].iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                s.push_str("\n*       ");
            }
            let _ = write!(s, "{v:>16}");
        }
    } else {
        let _ = write!(s, "{:<8}", f[0]);
        for (i, v) in f[1..].iter().enumerate() {
            if i > 0 && i % 8 == 0 {
                s.push_str("\n+       ");
            }
            let _ = write!(s, "{v:>8}");
        }
    }
    s
}

/// Write a flat model as bulk data. Each element group becomes a property id (comment lists the group name).
pub fn write(m: &Model, warnings: &mut Vec<String>) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "$ Converted by theuth formats from {} mesh", m.format);
    let _ = writeln!(
        s,
        "$ Property ids map element groups; property and material cards are not invented."
    );
    let mut pids: BTreeMap<String, i64> = BTreeMap::new();
    for e in &m.elements {
        let next = pids.len() as i64 + 1;
        pids.entry(e.group.clone()).or_insert_with(|| {
            e.group
                .strip_prefix("PID ")
                .and_then(|p| p.parse().ok())
                .unwrap_or(next)
        });
    }
    for (g, p) in &pids {
        let _ = writeln!(s, "$ PID {p}: {g}");
    }
    for n in &m.nodes {
        let f = vec![
            "GRID".to_string(),
            n.id.to_string(),
            String::new(),
            real16(n.xyz[0]),
            real16(n.xyz[1]),
            real16(n.xyz[2]),
        ];
        s.push_str(&format_card(&f));
        s.push('\n');
    }
    let mut skipped = 0;
    for e in &m.elements {
        let name = match e.kind {
            Kind::Tri3 => "CTRIA3",
            Kind::Tri6 => "CTRIA6",
            Kind::Quad4 => "CQUAD4",
            Kind::Quad8 => "CQUAD8",
            Kind::Tet4 | Kind::Tet10 => "CTETRA",
            Kind::Hex8 | Kind::Hex20 => "CHEXA",
            Kind::Wedge6 | Kind::Wedge15 => "CPENTA",
            Kind::Pyr5 | Kind::Pyr13 => "CPYRAM",
            Kind::Line2 => {
                if matches!(e.raw.as_str(), "CBAR" | "CBEAM") {
                    "CBAR"
                } else {
                    "CROD"
                }
            }
            Kind::Rigid if e.raw == "RBE2" && m.format == "nastran" => "RBE2",
            _ => {
                skipped += 1;
                continue;
            }
        };
        let mut nodes = e.nodes.clone();
        let perm = match e.kind {
            Kind::Hex20 => Some(HEX20),
            Kind::Wedge15 => Some(WEDGE15),
            _ => None,
        };
        if let Some(p) = perm {
            let mut out = vec![0; p.len()];
            for (k, &src) in p.iter().enumerate() {
                out[src] = nodes[k];
            }
            nodes = out;
        }
        let mut f = vec![name.to_string(), e.id.to_string()];
        if name == "RBE2" {
            f.push(nodes[0].to_string());
            f.push("123456".into());
            f.extend(nodes[1..].iter().map(u64::to_string));
        } else {
            f.push(pids[&e.group].to_string());
            f.extend(nodes.iter().map(u64::to_string));
            if name == "CBAR" {
                warnings.push(format!("CBAR {} written without orientation vector", e.id));
            }
        }
        s.push_str(&format_card(&f));
        s.push('\n');
    }
    if skipped > 0 {
        warnings.push(format!("{skipped} elements without a Nastran equivalent here (points, quad9, hex27, line3, rigid, unknown) were skipped"));
    }
    if m.format == "nastran" {
        for v in &m.sections {
            if v["card"] == "PSHELL" {
                let f = vec![
                    "PSHELL".into(),
                    v["pid"].to_string(),
                    v["mid"].as_i64().map(|x| x.to_string()).unwrap_or_default(),
                    v["t"].as_f64().map(real16).unwrap_or_default(),
                ];
                s.push_str(&format_card(&f));
                s.push('\n');
            } else if v["card"] == "PSOLID" {
                let f = vec![
                    "PSOLID".into(),
                    v["pid"].to_string(),
                    v["mid"].as_i64().map(|x| x.to_string()).unwrap_or_default(),
                ];
                s.push_str(&format_card(&f));
                s.push('\n');
            }
        }
        for v in m.materials.values() {
            if v["card"] == "MAT1" {
                let r = |k: &str| v[k].as_f64().map(real16).unwrap_or_default();
                let f = vec![
                    "MAT1".into(),
                    v["mid"].to_string(),
                    r("E"),
                    r("G"),
                    r("NU"),
                    r("RHO"),
                    r("A"),
                    r("TREF"),
                    r("GE"),
                ];
                s.push_str(&format_card(&f));
                s.push('\n');
            }
        }
    }
    s.push_str("ENDDATA\n");
    s
}

/// Card-level edits on the include-expanded deck.
pub struct Edit<'a> {
    /// ("PID 1" | "SPC 2" | "SET1 3", new numeric id)
    pub rename: &'a [(String, i64)],
    pub node_offset: i64,
    pub elem_offset: i64,
    /// (property id, new material id)
    pub prop_material: &'a [(i64, i64)],
    /// (old property id, new property id) for element PID fields only
    pub reassign: &'a [(i64, i64)],
}

pub fn edit_lines(lines: &[String], ed: &Edit) -> Result<(Vec<String>, Vec<Value>), FmtError> {
    let (bulk_start, cards) = cards(lines);
    let mut changes = Vec::new();
    let mut hits: HashMap<String, usize> = HashMap::new();
    let mut not_renumbered: BTreeMap<String, usize> = BTreeMap::new();
    let shift = |f: &mut String, off: i64| {
        if off != 0
            && let Ok(v) = f.trim().parse::<i64>()
            && v > 0
        {
            *f = (v + off).to_string();
        }
    };
    let rename_of = |kind: &str, id: i64| -> Option<i64> {
        ed.rename
            .iter()
            .find(|(k, _)| {
                let mut it = k.split_whitespace();
                let (a, b) = (
                    it.next().unwrap_or(""),
                    it.next().and_then(|v| v.parse::<i64>().ok()),
                );
                a.eq_ignore_ascii_case(kind) && b == Some(id)
            })
            .map(|r| r.1)
    };
    // card index by first line
    let mut replace: HashMap<usize, (usize, String)> = HashMap::new();
    for c in &cards {
        if c.fields.len() < 2 {
            continue;
        }
        let mut f = c.fields.clone();
        let name = c.name.as_str();
        let mut changed = false;
        let before = f.clone();
        // renumber
        if ed.node_offset != 0 || ed.elem_offset != 0 {
            match name {
                "GRID" => shift(&mut f[1], ed.node_offset),
                "RBE2" => {
                    shift(&mut f[1], ed.elem_offset);
                    if f.len() > 2 {
                        shift(&mut f[2], ed.node_offset);
                    }
                    for k in 4..f.len() {
                        if f[k].contains('.') {
                            break;
                        }
                        shift(&mut f[k], ed.node_offset);
                    }
                }
                "RBE3" => {
                    shift(&mut f[1], ed.elem_offset);
                    if f.len() > 3 {
                        shift(&mut f[3], ed.node_offset);
                    }
                    let mut k = 5;
                    let mut um = false;
                    while k < f.len() {
                        let t = f[k].trim().to_ascii_uppercase();
                        if t == "ALPHA" {
                            break;
                        }
                        if t == "UM" {
                            um = true;
                            k += 1;
                            continue;
                        }
                        if um {
                            shift(&mut f[k], ed.node_offset);
                            k += 2;
                            continue;
                        }
                        if t.contains('.') {
                            k += 2;
                            continue;
                        }
                        shift(&mut f[k], ed.node_offset);
                        k += 1;
                    }
                }
                "RBAR" | "RROD" => {
                    shift(&mut f[1], ed.elem_offset);
                    for k in 2..4.min(f.len()) {
                        shift(&mut f[k], ed.node_offset);
                    }
                }
                "CONM2" | "CONM1" => {
                    shift(&mut f[1], ed.elem_offset);
                    if f.len() > 2 {
                        shift(&mut f[2], ed.node_offset);
                    }
                }
                "SPC1" | "SET1" => {
                    let start = if name == "SPC1" { 3 } else { 2 };
                    for k in start..f.len() {
                        shift(&mut f[k], ed.node_offset);
                    }
                    if name == "SET1" {
                        *not_renumbered
                            .entry("SET1 (assumed grid ids)".into())
                            .or_insert(0) += 1;
                    }
                }
                "SPC" | "SPCD" => {
                    for k in [2, 5] {
                        if k < f.len() {
                            shift(&mut f[k], ed.node_offset);
                        }
                    }
                }
                "FORCE" | "MOMENT" | "FORCE1" | "MOMENT1" => {
                    if f.len() > 2 {
                        shift(&mut f[2], ed.node_offset);
                    }
                }
                "PLOAD4" | "PLOAD2" => {
                    if f.len() > 2 {
                        shift(&mut f[2], ed.elem_offset);
                    }
                    if name == "PLOAD4"
                        && f.get(7)
                            .is_some_and(|t| t.trim().eq_ignore_ascii_case("THRU"))
                        && f.len() > 8
                    {
                        shift(&mut f[8], ed.elem_offset);
                    } else if name == "PLOAD4" {
                        for k in [7, 8] {
                            if k < f.len() {
                                shift(&mut f[k], ed.node_offset);
                            }
                        }
                    }
                }
                _ => {
                    if let Some((_, first, max, _)) = elem_layout(name) {
                        shift(&mut f[1], ed.elem_offset);
                        for k in first..(first + max).min(f.len()) {
                            shift(&mut f[k], ed.node_offset);
                        }
                    } else if (name.starts_with('C')
                        || name.starts_with('R')
                        || name.starts_with('M')
                        || name.starts_with("PLOAD")
                        || name == "TEMP")
                        && !matches!(
                            name,
                            "CORD2R"
                                | "CORD2C"
                                | "CORD2S"
                                | "CORD1R"
                                | "CORD1C"
                                | "CORD1S"
                                | "MAT1"
                                | "MAT2"
                                | "MAT8"
                                | "MAT9"
                                | "MAT4"
                                | "MAT5"
                                | "MDLPRM"
                        )
                    {
                        *not_renumbered.entry(name.to_string()).or_insert(0) += 1;
                    }
                }
            }
        }
        // property material / element property reassignment / renames
        let is_prop = name.starts_with('P')
            && matches!(
                name,
                "PSHELL"
                    | "PSOLID"
                    | "PBAR"
                    | "PBARL"
                    | "PBEAM"
                    | "PBEAML"
                    | "PROD"
                    | "PTUBE"
                    | "PSHEAR"
                    | "PCOMP"
                    | "PCOMPG"
                    | "PBUSH"
                    | "PELAS"
                    | "PGAP"
            );
        if is_prop {
            let pid = c.int(1).unwrap_or(0);
            if let Some(&(_, mid)) = ed.prop_material.iter().find(|(p, _)| *p == pid) {
                let k = match name {
                    "PCOMP" => 9,
                    "PCOMPG" => 10,
                    _ => 2,
                };
                if matches!(name, "PBUSH" | "PELAS" | "PGAP") {
                    return Err(FmtError::Args(format!(
                        "{name} {pid} has no material field"
                    )));
                }
                while f.len() <= k {
                    f.push(String::new());
                }
                changes.push(json!({"change": "property_material", "card": name, "pid": pid, "from": f[k].trim(), "to": mid}));
                f[k] = mid.to_string();
                *hits.entry(format!("pm{pid}")).or_insert(0) += 1;
            }
            if let Some(new) = rename_of("PID", pid) {
                f[1] = new.to_string();
                *hits.entry(format!("PID {pid}")).or_insert(0) += 1;
            }
        }
        if let Some((_, _, _, true)) = elem_layout(name)
            && let Some(pid) = c.int(2)
        {
            if let Some(&(_, new)) = ed.reassign.iter().find(|(o, _)| *o == pid) {
                f[2] = new.to_string();
                *hits.entry(format!("re{pid}")).or_insert(0) += 1;
            } else if let Some(new) = rename_of("PID", pid) {
                f[2] = new.to_string();
            }
        }
        if matches!(name, "SPC1" | "SPC" | "SPCD" | "SET1")
            && let Some(sid) = c.int(1)
            && let Some(new) = rename_of(if name == "SET1" { "SET1" } else { "SPC" }, sid)
        {
            f[1] = new.to_string();
            *hits
                .entry(format!(
                    "{} {sid}",
                    if name == "SET1" { "SET1" } else { "SPC" }
                ))
                .or_insert(0) += 1;
        }
        if name == "SPCADD" {
            // SPCADD SID S1 S2 ...: the combined set and its members are all SPC set ids.
            for k in 1..f.len() {
                if let Ok(sid) = f[k].trim().parse::<i64>()
                    && let Some(new) = rename_of("SPC", sid)
                {
                    f[k] = new.to_string();
                    *hits.entry(format!("SPC {sid}")).or_insert(0) += 1;
                }
            }
        }
        if f != before {
            changed = true;
        }
        if changed {
            replace.insert(c.lines.start, (c.lines.end, format_card(&f)));
        }
    }
    for &(o, n) in ed.reassign {
        let k = hits.get(&format!("re{o}")).copied().unwrap_or(0);
        if k == 0 {
            return Err(FmtError::Args(format!(
                "no element references property {o}"
            )));
        }
        changes.push(json!({"change": "reassign_property", "from": o, "to": n, "elements": k}));
    }
    for &(p, _) in ed.prop_material {
        if !hits.contains_key(&format!("pm{p}")) {
            return Err(FmtError::Args(format!("property {p} not found")));
        }
    }
    for (k, v) in ed.rename {
        let key = k
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_uppercase();
        let n = hits.get(&key).copied().unwrap_or(0);
        if n == 0 {
            return Err(FmtError::Args(format!(
                "set {k:?} not found (use \"PID n\", \"SPC n\" or \"SET1 n\")"
            )));
        }
        changes.push(json!({"change": "rename_set", "from": k, "to": v, "cards": n}));
    }
    if ed.node_offset != 0 || ed.elem_offset != 0 {
        changes.push(json!({"change": "renumber", "node_offset": ed.node_offset, "element_offset": ed.elem_offset, "cards_not_renumbered": not_renumbered}));
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        if i < bulk_start {
            let mut l = lines[i].clone();
            // Case control references to renamed SPC sets.
            for (k, v) in ed.rename {
                let mut it = k.split_whitespace();
                if it.next().is_some_and(|a| a.eq_ignore_ascii_case("SPC"))
                    && let Some(old) = it.next()
                    && let Some((lhs, rhs)) = l.split_once('=')
                    && lhs.trim().eq_ignore_ascii_case("SPC")
                    && rhs.trim() == old
                {
                    l = format!("{lhs}= {v}");
                }
            }
            out.push(l);
            i += 1;
            continue;
        }
        if let Some((end, text)) = replace.get(&i) {
            out.extend(text.lines().map(String::from));
            i = *end;
            continue;
        }
        out.push(lines[i].clone());
        i += 1;
    }
    Ok((out, changes))
}
