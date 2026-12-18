//! The shared finite-element mesh model every reader fills and every writer/op consumes.
//!
//! Connectivity is stored in **canonical (VTK / Abaqus) node order**; readers and writers permute.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Point1,
    Line2,
    Line3,
    Tri3,
    Tri6,
    Quad4,
    Quad8,
    Quad9,
    Tet4,
    Tet10,
    Hex8,
    Hex20,
    Hex27,
    Wedge6,
    Wedge15,
    Pyr5,
    Pyr13,
    /// Multi-point constraint (RBE2/RBE3): first node is the reference/independent node.
    Rigid,
    /// Unknown element type, connectivity as given.
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Point1 => "point1",
            Kind::Line2 => "line2",
            Kind::Line3 => "line3",
            Kind::Tri3 => "tri3",
            Kind::Tri6 => "tri6",
            Kind::Quad4 => "quad4",
            Kind::Quad8 => "quad8",
            Kind::Quad9 => "quad9",
            Kind::Tet4 => "tet4",
            Kind::Tet10 => "tet10",
            Kind::Hex8 => "hex8",
            Kind::Hex20 => "hex20",
            Kind::Hex27 => "hex27",
            Kind::Wedge6 => "wedge6",
            Kind::Wedge15 => "wedge15",
            Kind::Pyr5 => "pyr5",
            Kind::Pyr13 => "pyr13",
            Kind::Rigid => "rigid",
            Kind::Other => "other",
        }
    }

    /// Fixed node count (None for variable-length kinds).
    pub fn nodes(self) -> Option<usize> {
        Some(match self {
            Kind::Point1 => 1,
            Kind::Line2 => 2,
            Kind::Line3 => 3,
            Kind::Tri3 => 3,
            Kind::Tri6 => 6,
            Kind::Quad4 => 4,
            Kind::Quad8 => 8,
            Kind::Quad9 => 9,
            Kind::Tet4 => 4,
            Kind::Tet10 => 10,
            Kind::Hex8 => 8,
            Kind::Hex20 => 20,
            Kind::Hex27 => 27,
            Kind::Wedge6 => 6,
            Kind::Wedge15 => 15,
            Kind::Pyr5 => 5,
            Kind::Pyr13 => 13,
            Kind::Rigid | Kind::Other => return None,
        })
    }

    pub fn dim(self) -> u8 {
        match self {
            Kind::Point1 | Kind::Rigid | Kind::Other => 0,
            Kind::Line2 | Kind::Line3 => 1,
            Kind::Tri3 | Kind::Tri6 | Kind::Quad4 | Kind::Quad8 | Kind::Quad9 => 2,
            _ => 3,
        }
    }

    /// Corner (linear) node count.
    pub fn corners(self) -> usize {
        match self {
            Kind::Point1 => 1,
            Kind::Line2 | Kind::Line3 => 2,
            Kind::Tri3 | Kind::Tri6 => 3,
            Kind::Quad4 | Kind::Quad8 | Kind::Quad9 | Kind::Tet4 | Kind::Tet10 => 4,
            Kind::Hex8 | Kind::Hex20 | Kind::Hex27 => 8,
            Kind::Wedge6 | Kind::Wedge15 => 6,
            Kind::Pyr5 | Kind::Pyr13 => 5,
            Kind::Rigid | Kind::Other => 0,
        }
    }

    /// Outward faces over corner nodes (3D kinds), or the element itself (2D kinds).
    pub fn faces(self) -> &'static [&'static [usize]] {
        match self {
            Kind::Tri3 | Kind::Tri6 => &[&[0, 1, 2]],
            Kind::Quad4 | Kind::Quad8 | Kind::Quad9 => &[&[0, 1, 2, 3]],
            Kind::Tet4 | Kind::Tet10 => &[&[0, 2, 1], &[0, 1, 3], &[1, 2, 3], &[0, 3, 2]],
            Kind::Hex8 | Kind::Hex20 | Kind::Hex27 => &[
                &[0, 3, 2, 1],
                &[4, 5, 6, 7],
                &[0, 1, 5, 4],
                &[1, 2, 6, 5],
                &[2, 3, 7, 6],
                &[3, 0, 4, 7],
            ],
            Kind::Wedge6 | Kind::Wedge15 => &[
                &[0, 1, 2],
                &[3, 5, 4],
                &[0, 3, 4, 1],
                &[1, 4, 5, 2],
                &[2, 5, 3, 0],
            ],
            Kind::Pyr5 | Kind::Pyr13 => &[
                &[0, 3, 2, 1],
                &[0, 1, 4],
                &[1, 2, 4],
                &[2, 3, 4],
                &[3, 0, 4],
            ],
            _ => &[],
        }
    }

    /// Edges over corner nodes.
    pub fn edges(self) -> &'static [[usize; 2]] {
        match self {
            Kind::Line2 | Kind::Line3 => &[[0, 1]],
            Kind::Tri3 | Kind::Tri6 => &[[0, 1], [1, 2], [2, 0]],
            Kind::Quad4 | Kind::Quad8 | Kind::Quad9 => &[[0, 1], [1, 2], [2, 3], [3, 0]],
            Kind::Tet4 | Kind::Tet10 => &[[0, 1], [1, 2], [2, 0], [0, 3], [1, 3], [2, 3]],
            Kind::Hex8 | Kind::Hex20 | Kind::Hex27 => &[
                [0, 1],
                [1, 2],
                [2, 3],
                [3, 0],
                [4, 5],
                [5, 6],
                [6, 7],
                [7, 4],
                [0, 4],
                [1, 5],
                [2, 6],
                [3, 7],
            ],
            Kind::Wedge6 | Kind::Wedge15 => &[
                [0, 1],
                [1, 2],
                [2, 0],
                [3, 4],
                [4, 5],
                [5, 3],
                [0, 3],
                [1, 4],
                [2, 5],
            ],
            Kind::Pyr5 | Kind::Pyr13 => &[
                [0, 1],
                [1, 2],
                [2, 3],
                [3, 0],
                [0, 4],
                [1, 4],
                [2, 4],
                [3, 4],
            ],
            _ => &[],
        }
    }

    /// The kind with `n` nodes in the same shape family (variable-length Nastran cards, Gmsh incomplete orders).
    pub fn solid_by_count(shape: &str, n: usize) -> Option<Kind> {
        Some(match (shape, n) {
            ("tet", 4) => Kind::Tet4,
            ("tet", 10) => Kind::Tet10,
            ("hex", 8) => Kind::Hex8,
            ("hex", 20) => Kind::Hex20,
            ("hex", 27) => Kind::Hex27,
            ("wedge", 6) => Kind::Wedge6,
            ("wedge", 15) => Kind::Wedge15,
            ("pyr", 5) => Kind::Pyr5,
            ("pyr", 13) => Kind::Pyr13,
            ("tri", 3) => Kind::Tri3,
            ("tri", 6) => Kind::Tri6,
            ("quad", 4) => Kind::Quad4,
            ("quad", 8) => Kind::Quad8,
            ("quad", 9) => Kind::Quad9,
            ("line", 2) => Kind::Line2,
            ("line", 3) => Kind::Line3,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub id: u64,
    /// Index into `Model::parts` (0 = top level / assembly).
    pub part: u32,
    pub xyz: [f64; 3],
}

#[derive(Clone, Debug)]
pub struct Element {
    pub id: u64,
    pub part: u32,
    pub kind: Kind,
    /// The source format's type name ("C3D8R", "CHEXA", "gmsh:5").
    pub raw: String,
    /// Node ids (canonical order).
    pub nodes: Vec<u64>,
    /// Display/grouping key: Gmsh physical group, Abaqus element set of the *ELEMENT block, Nastran "PID n".
    pub group: String,
    /// Material/property label when known ("STEEL", "MAT1 3").
    pub prop: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Set {
    pub name: String,
    pub part: u32,
    pub ids: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct Instance {
    pub name: String,
    pub part: u32,
    pub translate: [f64; 3],
    /// Axis point a, axis point b, angle in degrees.
    pub rotate: Option<([f64; 3], [f64; 3], f64)>,
}

#[derive(Clone, Debug, Default)]
pub struct Model {
    /// "gmsh" | "abaqus" | "nastran"
    pub format: &'static str,
    pub version: Option<String>,
    /// Part names; index 0 is the top level ("").
    pub parts: Vec<String>,
    pub instances: Vec<Instance>,
    pub nodes: Vec<Node>,
    pub elements: Vec<Element>,
    pub node_sets: Vec<Set>,
    pub elem_sets: Vec<Set>,
    /// name → properties
    pub materials: BTreeMap<String, Value>,
    /// Sections / properties as JSON objects.
    pub sections: Vec<Value>,
    pub steps: Vec<Value>,
    /// Declared units (only when the file states them, e.g. in Nastran export header comments).
    pub units: Option<Value>,
    pub meta: Map<String, Value>,
    pub includes: Vec<String>,
    pub warnings: Vec<String>,
}

pub type NodeKey = (u32, u64);

impl Model {
    pub fn new(format: &'static str) -> Self {
        Model {
            format,
            parts: vec![String::new()],
            ..Default::default()
        }
    }

    pub fn part_index(&mut self, name: &str) -> u32 {
        if let Some(i) = self.parts.iter().position(|p| p.eq_ignore_ascii_case(name)) {
            return i as u32;
        }
        self.parts.push(name.to_string());
        (self.parts.len() - 1) as u32
    }

    pub fn part_name(&self, p: u32) -> &str {
        self.parts.get(p as usize).map(String::as_str).unwrap_or("")
    }

    pub fn node_index(&self) -> HashMap<NodeKey, u32> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| ((n.part, n.id), i as u32))
            .collect()
    }

    pub fn warn(&mut self, msg: impl Into<String>) {
        if self.warnings.len() < 50 {
            self.warnings.push(msg.into());
        }
    }

    pub fn node_bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for (_, p) in self.placed_nodes() {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        lo[0].is_finite().then_some((lo, hi))
    }

    /// Node positions after instance placement: (node index, position). Nodes of a part with N instances appear N times.
    pub fn placed_nodes(&self) -> Vec<(usize, [f64; 3])> {
        let tf = self.transforms();
        let mut out = Vec::with_capacity(self.nodes.len());
        for (i, n) in self.nodes.iter().enumerate() {
            for t in tf
                .get(&n.part)
                .map(Vec::as_slice)
                .unwrap_or(&[Transform::IDENTITY])
            {
                out.push((i, t.apply(n.xyz)));
            }
        }
        out
    }

    /// Per part, the instance placements (parts without instances are placed once, untransformed).
    pub fn transforms(&self) -> HashMap<u32, Vec<Transform>> {
        let mut m: HashMap<u32, Vec<Transform>> = HashMap::new();
        for inst in &self.instances {
            m.entry(inst.part)
                .or_default()
                .push(Transform::from_instance(inst));
        }
        m
    }

    /// Element ids per kind, sorted by kind.
    pub fn counts_by_kind(&self) -> BTreeMap<Kind, usize> {
        let mut m = BTreeMap::new();
        for e in &self.elements {
            *m.entry(e.kind).or_insert(0) += 1;
        }
        m
    }

    pub fn counts_by_raw(&self) -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for e in &self.elements {
            *m.entry(e.raw.clone()).or_insert(0) += 1;
        }
        m
    }

    pub fn find_elem_set(&self, name: &str) -> Option<&Set> {
        self.elem_sets
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    pub fn find_node_set(&self, name: &str) -> Option<&Set> {
        self.node_sets
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Distinct (group, count) in first-seen order.
    pub fn groups(&self) -> Vec<(String, usize)> {
        let mut order: Vec<(String, usize)> = Vec::new();
        let mut idx: HashMap<&str, usize> = HashMap::new();
        for e in &self.elements {
            match idx.get(e.group.as_str()) {
                Some(&i) => order[i].1 += 1,
                None => {
                    idx.insert(&e.group, order.len());
                    order.push((e.group.clone(), 1));
                }
            }
        }
        order
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Transform {
    /// Row-major rotation.
    pub r: [[f64; 3]; 3],
    pub t: [f64; 3],
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        r: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        t: [0.0; 3],
    };

    /// Abaqus instance placement: translate first, then rotate about the axis a→b.
    pub fn from_instance(inst: &Instance) -> Transform {
        let mut tf = Transform {
            t: inst.translate,
            ..Transform::IDENTITY
        };
        if let Some((a, b, deg)) = inst.rotate {
            let ax = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let l = (ax[0] * ax[0] + ax[1] * ax[1] + ax[2] * ax[2]).sqrt();
            if l > 0.0 {
                let (x, y, z) = (ax[0] / l, ax[1] / l, ax[2] / l);
                let (s, c) = deg.to_radians().sin_cos();
                let cc = 1.0 - c;
                let r = [
                    [c + x * x * cc, x * y * cc - z * s, x * z * cc + y * s],
                    [y * x * cc + z * s, c + y * y * cc, y * z * cc - x * s],
                    [z * x * cc - y * s, z * y * cc + x * s, c + z * z * cc],
                ];
                // p' = R (p + t - a) + a
                let shift = [
                    inst.translate[0] - a[0],
                    inst.translate[1] - a[1],
                    inst.translate[2] - a[2],
                ];
                let rs = mat_vec(&r, shift);
                tf = Transform {
                    r,
                    t: [rs[0] + a[0], rs[1] + a[1], rs[2] + a[2]],
                };
            }
        }
        tf
    }

    pub fn apply(&self, p: [f64; 3]) -> [f64; 3] {
        let q = mat_vec(&self.r, p);
        [q[0] + self.t[0], q[1] + self.t[1], q[2] + self.t[2]]
    }
}

fn mat_vec(r: &[[f64; 3]; 3], p: [f64; 3]) -> [f64; 3] {
    [
        r[0][0] * p[0] + r[0][1] * p[1] + r[0][2] * p[2],
        r[1][0] * p[0] + r[1][1] * p[1] + r[1][2] * p[2],
        r[2][0] * p[0] + r[2][1] * p[1] + r[2][2] * p[2],
    ]
}

pub fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = sub(a, b);
    dot(d, d).sqrt()
}

/// Size (length / area / volume by dimension) and aspect ratio (longest / shortest corner edge) of one element.
pub fn element_quality(kind: Kind, p: &[[f64; 3]]) -> Option<(f64, f64)> {
    if kind.corners() == 0 || p.len() < kind.corners() {
        return None;
    }
    let edges = kind.edges();
    let aspect = if edges.is_empty() {
        1.0
    } else {
        let (mut lo, mut hi) = (f64::INFINITY, 0.0f64);
        for e in edges {
            let l = dist(p[e[0]], p[e[1]]);
            lo = lo.min(l);
            hi = hi.max(l);
        }
        if lo > 0.0 { hi / lo } else { f64::INFINITY }
    };
    let size = match kind.dim() {
        0 => 0.0,
        1 => dist(p[0], p[1]),
        2 => {
            let f = kind.faces()[0];
            polygon_area(f.iter().map(|&i| p[i]))
        }
        _ => {
            // Divergence theorem over fan-triangulated outward faces.
            let mut v = 0.0;
            for f in kind.faces() {
                for k in 1..f.len() - 1 {
                    v += dot(p[f[0]], cross(p[f[k]], p[f[k + 1]]));
                }
            }
            (v / 6.0).abs()
        }
    };
    Some((size, aspect))
}

fn polygon_area(pts: impl Iterator<Item = [f64; 3]>) -> f64 {
    let pts: Vec<[f64; 3]> = pts.collect();
    let mut n = [0.0; 3];
    for k in 1..pts.len() - 1 {
        let c = cross(sub(pts[k], pts[0]), sub(pts[k + 1], pts[0]));
        n = [n[0] + c[0], n[1] + c[1], n[2] + c[2]];
    }
    0.5 * dot(n, n).sqrt()
}

/// Min/max/mean size and aspect per element kind, plus the worst elements by aspect.
pub fn quality_stats(m: &Model) -> Value {
    let idx = m.node_index();
    let mut per: BTreeMap<Kind, (usize, f64, f64, f64, f64, f64, u64, u64, u64)> = BTreeMap::new();
    let mut worst: Vec<(f64, u64, Kind)> = Vec::new();
    let mut pts = Vec::with_capacity(27);
    for e in &m.elements {
        pts.clear();
        let mut ok = true;
        for nid in e.nodes.iter().take(e.kind.corners()) {
            match idx.get(&(e.part, *nid)) {
                Some(&i) => pts.push(m.nodes[i as usize].xyz),
                None => ok = false,
            }
        }
        if !ok {
            continue;
        }
        let Some((size, aspect)) = element_quality(e.kind, &pts) else {
            continue;
        };
        let s =
            per.entry(e.kind)
                .or_insert((0, f64::INFINITY, 0.0, 0.0, f64::INFINITY, 0.0, 0, 0, 0));
        s.0 += 1;
        if size < s.1 {
            s.1 = size;
            s.6 = e.id;
        }
        if size > s.2 {
            s.2 = size;
            s.7 = e.id;
        }
        s.3 += size;
        s.4 = s.4.min(aspect);
        if aspect > s.5 {
            s.5 = aspect;
            s.8 = e.id;
        }
        if e.kind.dim() >= 2 {
            worst.push((aspect, e.id, e.kind));
        }
    }
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    worst.truncate(10);
    let measure = |k: Kind| match k.dim() {
        1 => "length",
        2 => "area",
        _ => "volume",
    };
    let by_kind: Map<String, Value> = per
        .into_iter()
        .filter(|(k, _)| k.dim() > 0)
        .map(|(k, s)| {
            (
                k.name().to_string(),
                json!({
                    "measure": measure(k),
                    "count": s.0,
                    "min": round(s.1), "min_element": s.6,
                    "max": round(s.2), "max_element": s.7,
                    "mean": round(s.3 / s.0 as f64),
                    "aspect_min": round(s.4),
                    "aspect_max": round(s.5), "aspect_max_element": s.8,
                }),
            )
        })
        .collect();
    json!({
        "by_kind": by_kind,
        "aspect_definition": "longest / shortest corner edge",
        "worst_aspect": worst.iter().map(|w| json!({"element": w.1, "kind": w.2.name(), "aspect": round(w.0)})).collect::<Vec<_>>(),
    })
}

/// Round to 6 significant digits for summaries.
pub fn round(v: f64) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    if v == 0.0 {
        return json!(0.0);
    }
    let mag = v.abs().log10().floor() as i32;
    let f = 10f64.powi(5 - mag);
    json!((v * f).round() / f)
}

pub fn round3(p: [f64; 3]) -> Value {
    json!([round(p[0]), round(p[1]), round(p[2])])
}

/// Expand an id list that may contain `a..b` ranges given as (start, end, step) Abaqus GENERATE triples.
pub fn generate(start: i64, end: i64, step: i64) -> Vec<u64> {
    let step = if step == 0 { 1 } else { step };
    let mut v = Vec::new();
    let mut i = start;
    while (step > 0 && i <= end) || (step < 0 && i >= end) {
        if i >= 0 {
            v.push(i as u64);
        }
        i += step;
        if v.len() > 50_000_000 {
            break;
        }
    }
    v
}
