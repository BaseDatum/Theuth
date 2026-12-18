//! The format-neutral result model every reader fills: an unstructured mesh (points + cells in blocks), named
//! sets, time steps, and variables read lazily per step.

use std::collections::HashMap;

use formats::{Ctx, FmtError};
use serde_json::{Value, json};

/// Linear cell shapes (higher-order cells keep their corner nodes only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Vertex,
    Line,
    Tri,
    Quad,
    Polygon,
    Tet,
    Pyramid,
    Wedge,
    Hex,
    Polyhedron,
}

impl Shape {
    pub fn dim(self) -> u8 {
        match self {
            Shape::Vertex => 0,
            Shape::Line => 1,
            Shape::Tri | Shape::Quad | Shape::Polygon => 2,
            _ => 3,
        }
    }
    /// Corner-node count (0 = variable).
    pub fn corners(self) -> usize {
        match self {
            Shape::Vertex => 1,
            Shape::Line => 2,
            Shape::Tri => 3,
            Shape::Quad | Shape::Tet => 4,
            Shape::Pyramid => 5,
            Shape::Wedge => 6,
            Shape::Hex => 8,
            Shape::Polygon | Shape::Polyhedron => 0,
        }
    }
    pub fn vtk(self) -> u8 {
        match self {
            Shape::Vertex => 1,
            Shape::Line => 3,
            Shape::Tri => 5,
            Shape::Polygon => 7,
            Shape::Quad => 9,
            Shape::Tet => 10,
            Shape::Hex => 12,
            Shape::Wedge => 13,
            Shape::Pyramid => 14,
            Shape::Polyhedron => 42,
        }
    }
    /// Faces of a 3D shape as local corner indices.
    fn faces(self) -> &'static [&'static [usize]] {
        match self {
            Shape::Tet => &[&[0, 1, 3], &[1, 2, 3], &[0, 3, 2], &[0, 2, 1]],
            Shape::Pyramid => &[
                &[0, 1, 4],
                &[1, 2, 4],
                &[2, 3, 4],
                &[0, 4, 3],
                &[0, 3, 2, 1],
            ],
            Shape::Wedge => &[
                &[0, 1, 4, 3],
                &[1, 2, 5, 4],
                &[0, 3, 5, 2],
                &[0, 2, 1],
                &[3, 4, 5],
            ],
            Shape::Hex => &[
                &[0, 1, 5, 4],
                &[1, 2, 6, 5],
                &[2, 3, 7, 6],
                &[0, 4, 7, 3],
                &[0, 3, 2, 1],
                &[4, 5, 6, 7],
            ],
            _ => &[],
        }
    }
}

/// A group of cells (Exodus element block, CGNS zone section, OpenFOAM cell set).
#[derive(Clone, Debug)]
pub struct Block {
    pub name: String,
    pub id: i64,
    /// Native element-type label ("HEX8", "TETRA_4", "polyhedra").
    pub etype: String,
    /// Global cell range.
    pub start: usize,
    pub end: usize,
    /// Zone the block belongs to (CGNS) or "".
    pub zone: String,
}

/// A named subset: node set, side set, boundary patch, BC.
#[derive(Clone, Debug, Default)]
pub struct Set {
    pub name: String,
    /// "node_set" | "side_set" | "patch" | "bc" | "family".
    pub kind: String,
    pub id: i64,
    /// Global node indices (deduplicated, sorted).
    pub nodes: Vec<u32>,
    /// Global cell indices (sides: the owning cell of each side).
    pub cells: Vec<u32>,
    /// Number of faces/sides (side sets, patches).
    pub faces: usize,
    /// Native type (patch type, BC type).
    pub stype: String,
    /// Index range of this set's faces in `Mesh::boundary` (OpenFOAM patches).
    pub boundary_range: Option<(usize, usize)>,
    /// Renderable faces of the set: global nodes and the adjacent cell (`u32::MAX` when unknown).
    pub face_list: Vec<(Vec<u32>, u32)>,
}

/// Arbitrary polyhedra given by faces (OpenFOAM, CGNS NFACE_n).
#[derive(Clone, Debug, Default)]
pub struct Poly {
    /// Per polyhedral cell (global cell index), its face indices into `face_off`/`face_nodes`.
    pub cell_faces: HashMap<u32, Vec<u32>>,
    pub face_off: Vec<usize>,
    pub face_nodes: Vec<u32>,
}

impl Poly {
    pub fn face(&self, f: usize) -> &[u32] {
        &self.face_nodes[self.face_off[f]..self.face_off[f + 1]]
    }
}

/// An explicit boundary face (OpenFOAM): nodes, owner cell, patch set index.
#[derive(Clone, Debug)]
pub struct BFace {
    pub nodes: Vec<u32>,
    pub cell: u32,
    pub patch: u32,
}

/// A surface polygon: global nodes, adjacent cell, and (explicit boundaries) its index in `Mesh::boundary`.
pub type SurfFace = (Vec<u32>, u32, Option<u32>);

#[derive(Default)]
pub struct Mesh {
    pub points: Vec<[f64; 3]>,
    /// Spatial dimension reported by the file (2 or 3).
    pub dim: usize,
    pub shapes: Vec<Shape>,
    /// CSR offsets into `conn` (len = cells + 1).
    pub offs: Vec<usize>,
    /// Corner nodes per cell (polyhedra: their unique nodes).
    pub conn: Vec<u32>,
    pub blocks: Vec<Block>,
    pub sets: Vec<Set>,
    pub poly: Option<Poly>,
    pub boundary: Option<Vec<BFace>>,
}

impl Mesh {
    pub fn ncells(&self) -> usize {
        self.shapes.len()
    }
    pub fn cell(&self, c: usize) -> &[u32] {
        &self.conn[self.offs[c]..self.offs[c + 1]]
    }
    pub fn push_cell(&mut self, shape: Shape, nodes: &[u32]) {
        if self.offs.is_empty() {
            self.offs.push(0);
        }
        self.shapes.push(shape);
        self.conn.extend_from_slice(nodes);
        self.offs.push(self.conn.len());
    }
    pub fn centroid(&self, c: usize) -> [f64; 3] {
        let n = self.cell(c);
        let mut s = [0.0; 3];
        for &i in n {
            let p = self.points[i as usize];
            s = [s[0] + p[0], s[1] + p[1], s[2] + p[2]];
        }
        let k = n.len().max(1) as f64;
        [s[0] / k, s[1] / k, s[2] / k]
    }
    pub fn bounds(&self) -> ([f64; 3], [f64; 3]) {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in &self.points {
            for k in 0..3 {
                if p[k].is_finite() {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
        if !lo[0].is_finite() {
            ([0.0; 3], [0.0; 3])
        } else {
            (lo, hi)
        }
    }
    pub fn block_of(&self, c: usize) -> usize {
        self.blocks
            .iter()
            .position(|b| c >= b.start && c < b.end)
            .unwrap_or(0)
    }
    /// Cell-type histogram.
    pub fn shape_counts(&self) -> Value {
        let mut m: Vec<(String, usize)> = Vec::new();
        for s in &self.shapes {
            let k = format!("{s:?}").to_lowercase();
            match m.iter_mut().find(|(n, _)| *n == k) {
                Some(e) => e.1 += 1,
                None => m.push((k, 1)),
            }
        }
        Value::Object(m.into_iter().map(|(k, v)| (k, json!(v))).collect())
    }

    /// Boundary surface: polygons (global node lists) with the owning cell and, for explicit boundaries (OpenFOAM),
    /// the index into `boundary`.
    /// 3D cells contribute faces seen by exactly one cell; 2D cells contribute themselves; 1D/0D nothing.
    pub fn surface(
        &self,
        ctx: &Ctx,
        keep_block: &dyn Fn(usize) -> bool,
        only_sets: Option<&[usize]>,
    ) -> Result<Vec<SurfFace>, FmtError> {
        if let Some(sets) = only_sets {
            let mut out = Vec::new();
            for &si in sets {
                let s = &self.sets[si];
                match (s.boundary_range, &self.boundary) {
                    (Some((a, z)), Some(b)) => {
                        out.extend((a..z).map(|k| (b[k].nodes.clone(), b[k].cell, Some(k as u32))))
                    }
                    _ => out.extend(s.face_list.iter().map(|(n, c)| (n.clone(), *c, None))),
                }
            }
            return Ok(out);
        }
        if let Some(b) = &self.boundary {
            return Ok(b
                .iter()
                .enumerate()
                .filter(|(_, f)| keep_block(self.block_of(f.cell as usize)))
                .map(|(k, f)| (f.nodes.clone(), f.cell, Some(k as u32)))
                .collect());
        }
        let mut out = Vec::new();
        let mut seen: HashMap<Vec<u32>, (u32, Vec<u32>, u32)> = HashMap::new();
        for (bi, b) in self.blocks.iter().enumerate() {
            if !keep_block(bi) {
                continue;
            }
            for c in b.start..b.end {
                if c % 65536 == 0 {
                    ctx.check_deadline()?;
                }
                let nodes = self.cell(c);
                let shape = self.shapes[c];
                let mut add = |f: Vec<u32>| {
                    let mut k = f.clone();
                    k.sort_unstable();
                    seen.entry(k)
                        .and_modify(|e| e.0 += 1)
                        .or_insert((1, f, c as u32));
                };
                match shape.dim() {
                    2 => out.push((nodes.to_vec(), c as u32, None)),
                    3 if shape == Shape::Polyhedron => {
                        if let Some(p) = &self.poly
                            && let Some(fs) = p.cell_faces.get(&(c as u32))
                        {
                            for &f in fs {
                                add(p.face(f as usize).to_vec());
                            }
                        }
                    }
                    3 => {
                        for f in shape.faces() {
                            if f.iter().all(|&i| i < nodes.len()) {
                                add(f.iter().map(|&i| nodes[i]).collect());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut faces: Vec<_> = seen
            .into_values()
            .filter(|e| e.0 == 1)
            .map(|e| (e.1, e.2, None))
            .collect();
        faces.sort_by_key(|f| f.1);
        out.extend(faces);
        Ok(out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    Node,
    Cell,
}

impl Loc {
    pub fn as_str(self) -> &'static str {
        match self {
            Loc::Node => "node",
            Loc::Cell => "cell",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub loc: Loc,
    pub ncomp: usize,
    /// Steps where the variable exists (indices into `Sim::times`).
    pub steps: Vec<usize>,
    pub units: Option<String>,
    /// Native class/type (OpenFOAM "volVectorField").
    pub class: Option<String>,
}

/// Values of one variable at one step: `data.len() == n * ncomp` (NaN where a block/zone lacks it).
pub struct Field {
    pub ncomp: usize,
    pub data: Vec<f64>,
    /// Per patch-set index: per-face boundary values (OpenFOAM `boundaryField ... value`).
    pub patches: HashMap<u32, Vec<f64>>,
}

pub trait Reader {
    fn read(&self, sim: &Sim, var: usize, step: usize, ctx: &Ctx) -> Result<Field, FmtError>;
    /// Values of set variable `var` (index into `Sim::set_vars`) on set `set` at `step`: one per set entry.
    fn read_set(
        &self,
        _sim: &Sim,
        _var: usize,
        _set: usize,
        _step: usize,
    ) -> Result<Vec<f64>, FmtError> {
        Err(FmtError::Unsupported("set variables".into()))
    }
}

/// A variable defined on node sets or side sets (Exodus `vals_nset_var` / `vals_sset_var`).
#[derive(Clone, Debug)]
pub struct SetVar {
    pub name: String,
    /// "node_set" | "side_set".
    pub kind: String,
    /// Set indices (into `Mesh::sets`) where the variable is stored.
    pub sets: Vec<usize>,
}

pub struct Sim {
    pub format: &'static str,
    pub mesh: Mesh,
    pub times: Vec<f64>,
    /// Display label per step (time directory name, solution name).
    pub step_labels: Vec<String>,
    pub vars: Vec<Var>,
    /// Scalar global variables over time (Exodus).
    pub globals: Vec<(String, Vec<f64>)>,
    pub set_vars: Vec<SetVar>,
    pub meta: Value,
    pub reader: Box<dyn Reader>,
}

impl Sim {
    pub fn var_index(&self, name: &str) -> Result<usize, FmtError> {
        self.vars
            .iter()
            .position(|v| v.name == name)
            .or_else(|| {
                self.vars
                    .iter()
                    .position(|v| v.name.eq_ignore_ascii_case(name))
            })
            .ok_or_else(|| {
                FmtError::Args(format!(
                    "no variable {name:?}; available: {}",
                    self.vars
                        .iter()
                        .map(|v| v.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })
    }

    /// Resolve `step` (index, negative from the end) or `time` (nearest) args; default the last step where `var`
    /// exists.
    pub fn step_arg(&self, args: &Value, var: Option<usize>) -> Result<usize, FmtError> {
        let n = self.times.len();
        if n == 0 {
            return Ok(0);
        }
        if let Some(s) = args.get("step").filter(|v| !v.is_null()) {
            let s = s
                .as_i64()
                .ok_or_else(|| FmtError::Args("step must be an integer".into()))?;
            let i = if s < 0 { n as i64 + s } else { s };
            if i < 0 || i as usize >= n {
                return Err(FmtError::Args(format!(
                    "step {s} out of range: {n} step(s), 0..{}",
                    n - 1
                )));
            }
            return Ok(i as usize);
        }
        if let Some(t) = args.get("time").and_then(Value::as_f64) {
            let mut best = 0;
            for (i, &x) in self.times.iter().enumerate() {
                if (x - t).abs() < (self.times[best] - t).abs() {
                    best = i;
                }
            }
            return Ok(best);
        }
        if let Some(v) = var
            && let Some(&last) = self.vars[v].steps.last()
        {
            return Ok(last);
        }
        Ok(n - 1)
    }

    pub fn read(&self, var: usize, step: usize, ctx: &Ctx) -> Result<Field, FmtError> {
        if !self.vars[var].steps.is_empty() && !self.vars[var].steps.contains(&step) {
            return Err(FmtError::Args(format!(
                "variable {} is not written at step {step} ({}); it exists at steps {:?}",
                self.vars[var].name,
                self.step_labels.get(step).cloned().unwrap_or_default(),
                self.vars[var].steps
            )));
        }
        self.reader.read(self, var, step, ctx)
    }

    pub fn loc_count(&self, loc: Loc) -> usize {
        match loc {
            Loc::Node => self.mesh.points.len(),
            Loc::Cell => self.mesh.ncells(),
        }
    }
}

/// Reduce a field to scalars: `component` = "magnitude" (default for vectors), "x"/"y"/"z", or an index.
pub fn scalarize(f: &Field, component: Option<&Value>) -> Result<(Vec<f64>, String), FmtError> {
    let nc = f.ncomp.max(1);
    if nc == 1 {
        return Ok((f.data.clone(), String::new()));
    }
    let comp = match component {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.to_ascii_lowercase().as_str() {
            "magnitude" | "mag" => None,
            "x" | "xx" => Some(0),
            "y" | "xy" => Some(1),
            "z" | "xz" => Some(2),
            other => Some(other.parse::<usize>().map_err(|_| {
                FmtError::Args(format!(
                    "component {other:?}: use magnitude, x, y, z or an index"
                ))
            })?),
        },
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| FmtError::Args("component must be a string or index".into()))?
                as usize,
        ),
    };
    match comp {
        Some(c) if c >= nc => Err(FmtError::Args(format!(
            "component {c} out of range (field has {nc})"
        ))),
        Some(c) => Ok((f.data.chunks(nc).map(|v| v[c]).collect(), format!("[{c}]"))),
        None => Ok((
            f.data
                .chunks(nc)
                .map(|v| v.iter().map(|x| x * x).sum::<f64>().sqrt())
                .collect(),
            " magnitude".into(),
        )),
    }
}

/// Patch values scalarized like the main field.
pub fn scalarize_raw(data: &[f64], nc: usize, component: Option<&Value>) -> Vec<f64> {
    let f = Field {
        ncomp: nc,
        data: data.to_vec(),
        patches: HashMap::new(),
    };
    scalarize(&f, component).map(|v| v.0).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub count: usize,
    pub nan: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub std: f64,
    pub argmin: usize,
    pub argmax: usize,
}

impl Stats {
    pub fn of<'a>(vals: impl Iterator<Item = (usize, &'a f64)>) -> Stats {
        let mut s = Stats {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            ..Default::default()
        };
        let (mut sum, mut sq) = (0.0, 0.0);
        for (i, &v) in vals {
            if !v.is_finite() {
                s.nan += 1;
                continue;
            }
            s.count += 1;
            sum += v;
            sq += v * v;
            if v < s.min {
                s.min = v;
                s.argmin = i;
            }
            if v > s.max {
                s.max = v;
                s.argmax = i;
            }
        }
        if s.count > 0 {
            s.mean = sum / s.count as f64;
            s.std = (sq / s.count as f64 - s.mean * s.mean).max(0.0).sqrt();
        } else {
            s.min = f64::NAN;
            s.max = f64::NAN;
            s.mean = f64::NAN;
        }
        s
    }
    pub fn json(&self) -> Value {
        json!({
            "count": self.count, "non_finite": self.nan,
            "min": num(self.min), "max": num(self.max), "mean": num(self.mean), "std": num(self.std),
            "argmin": if self.count > 0 { json!(self.argmin) } else { Value::Null },
            "argmax": if self.count > 0 { json!(self.argmax) } else { Value::Null },
        })
    }
}

/// Finite numbers as JSON numbers, others as null.
pub fn num(v: f64) -> Value {
    if v.is_finite() { json!(v) } else { Value::Null }
}

/// Compact number for labels and CSV (6 significant digits).
pub fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if !(1e-4..1e6).contains(&a) {
        return format!("{v:.4e}");
    }
    let digits = 6i32 - (a.log10().floor() as i32 + 1);
    let s = if digits > 0 {
        format!("{v:.*}", digits as usize)
    } else {
        format!("{v:.0}")
    };
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}
