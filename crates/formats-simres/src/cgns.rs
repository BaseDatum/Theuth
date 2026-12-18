//! CGNS over HDF5 (hdf5-pure): bases, structured and unstructured zones, element sections (fixed, MIXED,
//! NGON_n/NFACE_n), ZoneBC, FlowSolution_t (Vertex/CellCenter, rind) and BaseIterativeData time steps.

use std::collections::HashMap;
use std::path::Path;

use formats::{Ctx, FmtError};
use hdf5_pure::{AttrValue, File, Group};
use serde_json::{Value, json};

use crate::model::{Block, Field, Loc, Mesh, Poly, Reader, Set, Shape, Sim, Var};

fn perr(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(format!("cgns: {e}"))
}

/// Text up to the first NUL, trimmed (CGNS fixed-width names are NUL/space padded, sometimes with trailing garbage).
fn cstr(s: &str) -> String {
    s.split('\0').next().unwrap_or("").trim().to_string()
}

fn attr_str(v: &AttrValue) -> Option<String> {
    match v {
        AttrValue::String(s) | AttrValue::AsciiString(s) => Some(cstr(s)),
        AttrValue::StringSized { value, .. } | AttrValue::AsciiStringSized { value, .. } => {
            Some(cstr(value))
        }
        AttrValue::StringArraySized { values, .. }
        | AttrValue::AsciiStringArraySized { values, .. } => values.first().map(|s| cstr(s)),
        AttrValue::StringArray(v)
        | AttrValue::AsciiStringArray(v)
        | AttrValue::VarLenAsciiCharArray(v) => v.first().map(|s| cstr(s)),
        AttrValue::I8Array(b) => Some(cstr(&String::from_utf8_lossy(
            &b.iter().map(|&x| x as u8).collect::<Vec<_>>(),
        ))),
        AttrValue::U8Array(b) => Some(cstr(&String::from_utf8_lossy(b))),
        _ => None,
    }
}

/// A CGNS node: its HDF5 group, path, name and label.
#[derive(Clone)]
struct Node {
    g: Group,
    path: String,
    name: String,
    label: String,
}

fn node_of(g: Group, path: String, name: String) -> Node {
    let label = g
        .attrs()
        .ok()
        .and_then(|a| a.get("label").and_then(attr_str))
        .unwrap_or_default();
    Node {
        g,
        path,
        name,
        label,
    }
}

impl Node {
    fn children(&self) -> Vec<Node> {
        let mut names = self.g.groups().unwrap_or_default();
        // CGNS sets "flags" bit 1 for creation-order tracking; hdf5-pure lists by name. Keep a stable natural order.
        names.sort_by_key(|n| natural(n));
        names
            .into_iter()
            .filter_map(|n| {
                let g = self.g.group(&n).ok()?;
                Some(node_of(g, format!("{}/{}", self.path, n), n))
            })
            .collect()
    }
    fn child(&self, name: &str) -> Option<Node> {
        let g = self.g.group(name).ok()?;
        Some(node_of(
            g,
            format!("{}/{}", self.path, name),
            name.to_string(),
        ))
    }
    fn by_label(&self, label: &str) -> Vec<Node> {
        self.children()
            .into_iter()
            .filter(|c| c.label == label)
            .collect()
    }
    fn data_f64(&self) -> Option<Vec<f64>> {
        self.g.dataset(" data").ok()?.read_f64().ok()
    }
    fn data_str(&self) -> Option<String> {
        let raw = self.g.dataset(" data").ok()?.read_raw().ok()?;
        Some(cstr(&String::from_utf8_lossy(&raw)))
    }
    /// Fixed-width strings of a C1 [n, width] array (Fortran order: HDF5 shape [n][width]).
    fn data_strs(&self) -> Vec<String> {
        let Some(ds) = self.g.dataset(" data").ok() else {
            return vec![];
        };
        let shape = ds.shape().unwrap_or_default();
        let Ok(raw) = ds.read_raw() else {
            return vec![];
        };
        let w = shape.last().copied().unwrap_or(32).max(1) as usize;
        raw.chunks(w)
            .map(|c| cstr(&String::from_utf8_lossy(c)))
            .collect()
    }
}

/// Natural sort key: digit runs compare numerically.
fn natural(s: &str) -> Vec<(u8, u64, String)> {
    let mut out = Vec::new();
    let mut num = String::new();
    let mut txt = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            if !txt.is_empty() {
                out.push((0, 0, std::mem::take(&mut txt)));
            }
            num.push(c);
        } else {
            if !num.is_empty() {
                out.push((1, num.parse().unwrap_or(u64::MAX), std::mem::take(&mut num)));
            }
            txt.push(c);
        }
    }
    if !num.is_empty() {
        out.push((1, num.parse().unwrap_or(u64::MAX), num));
    }
    if !txt.is_empty() {
        out.push((0, 0, txt));
    }
    out
}

/// (name, linear shape, nodes per element) of a CGNS ElementType_t value.
fn etype(t: i64) -> (&'static str, Shape, usize) {
    use Shape::*;
    match t {
        2 => ("NODE", Vertex, 1),
        3 => ("BAR_2", Line, 2),
        4 => ("BAR_3", Line, 3),
        5 => ("TRI_3", Tri, 3),
        6 => ("TRI_6", Tri, 6),
        7 => ("QUAD_4", Quad, 4),
        8 => ("QUAD_8", Quad, 8),
        9 => ("QUAD_9", Quad, 9),
        10 => ("TETRA_4", Tet, 4),
        11 => ("TETRA_10", Tet, 10),
        12 => ("PYRA_5", Pyramid, 5),
        13 => ("PYRA_14", Pyramid, 14),
        14 => ("PENTA_6", Wedge, 6),
        15 => ("PENTA_15", Wedge, 15),
        16 => ("PENTA_18", Wedge, 18),
        17 => ("HEXA_8", Hex, 8),
        18 => ("HEXA_20", Hex, 20),
        19 => ("HEXA_27", Hex, 27),
        20 => ("MIXED", Vertex, 0),
        21 => ("PYRA_13", Pyramid, 13),
        22 => ("NGON_n", Polygon, 0),
        23 => ("NFACE_n", Polyhedron, 0),
        24 => ("BAR_4", Line, 4),
        25 => ("TRI_9", Tri, 9),
        26 => ("TRI_10", Tri, 10),
        27 => ("QUAD_12", Quad, 12),
        28 => ("QUAD_16", Quad, 16),
        29 => ("TETRA_16", Tet, 16),
        30 => ("TETRA_20", Tet, 20),
        31 => ("PYRA_21", Pyramid, 21),
        32 => ("PYRA_29", Pyramid, 29),
        33 => ("PYRA_30", Pyramid, 30),
        34 => ("PENTA_24", Wedge, 24),
        35 => ("PENTA_38", Wedge, 38),
        36 => ("PENTA_40", Wedge, 40),
        37 => ("HEXA_32", Hex, 32),
        38 => ("HEXA_56", Hex, 56),
        39 => ("HEXA_64", Hex, 64),
        40 => ("BAR_5", Line, 5),
        41 => ("TRI_12", Tri, 12),
        42 => ("TRI_15", Tri, 15),
        43 => ("QUAD_P4_16", Quad, 16),
        44 => ("QUAD_25", Quad, 25),
        45 => ("TETRA_22", Tet, 22),
        46 => ("TETRA_34", Tet, 34),
        47 => ("TETRA_35", Tet, 35),
        48 => ("PYRA_P4_29", Pyramid, 29),
        49 => ("PYRA_50", Pyramid, 50),
        50 => ("PYRA_55", Pyramid, 55),
        51 => ("PENTA_33", Wedge, 33),
        52 => ("PENTA_66", Wedge, 66),
        53 => ("PENTA_75", Wedge, 75),
        54 => ("HEXA_44", Hex, 44),
        55 => ("HEXA_98", Hex, 98),
        56 => ("HEXA_125", Hex, 125),
        _ => ("UNKNOWN", Vertex, 0),
    }
}

struct Sol {
    name: String,
    path: String,
    loc: Loc,
    /// Rind layers per index dimension (min, max), structured only.
    rind: Vec<(usize, usize)>,
    fields: Vec<String>,
}

struct Zone {
    name: String,
    base: String,
    structured: bool,
    /// Structured vertex sizes (i, j, k).
    vsize: Vec<usize>,
    node_off: usize,
    nnodes: usize,
    /// Zone cell order → global cell index.
    cell_map: Vec<u32>,
    sols: Vec<Sol>,
    pointers: Option<Vec<String>>,
}

struct CgVar {
    field: String,
    /// Fixed solution name (no iterative data).
    sol: Option<String>,
}

pub struct CgReader {
    file: File,
    zones: Vec<Zone>,
    vars: Vec<CgVar>,
}

/// One element of a section: node list (1-based within zone) and type.
struct Elem {
    shape: Shape,
    nodes: Vec<u32>,
}

/// Boundary-section faces (global nodes, element number) waiting for their parent cell, per set index.
type PendingFaces = (usize, Vec<(Vec<u32>, i64)>);

/// (element type, elements, element range, NFACE face lists, first parent element per element).
type Section = (i64, Vec<Elem>, (i64, i64), Vec<i64>, Vec<i64>);

fn read_section(sec: &Node) -> Result<Section, FmtError> {
    let hdr = sec.data_f64().unwrap_or_default();
    let et = hdr.first().copied().unwrap_or(0.0) as i64;
    let range = sec
        .child("ElementRange")
        .and_then(|r| r.data_f64())
        .unwrap_or_default();
    let (r0, r1) = (
        range.first().copied().unwrap_or(1.0) as i64,
        range.get(1).copied().unwrap_or(0.0) as i64,
    );
    let conn: Vec<i64> = sec
        .child("ElementConnectivity")
        .and_then(|c| c.data_f64())
        .unwrap_or_default()
        .into_iter()
        .map(|x| x as i64)
        .collect();
    let offs: Option<Vec<usize>> = sec
        .child("ElementStartOffset")
        .and_then(|c| c.data_f64())
        .map(|v| v.into_iter().map(|x| x as usize).collect());
    let n = (r1 - r0 + 1).max(0) as usize;
    let mut elems = Vec::with_capacity(n);
    let mut raw_faces = Vec::new();
    let (_, shape, npe) = etype(et);
    match et {
        20 => {
            // MIXED: [type, nodes...] per element.
            let mut i = 0;
            for e in 0..n {
                let start = offs.as_ref().map_or(i, |o| o[e]);
                let Some(&t) = conn.get(start) else { break };
                let (_, sh, k) = etype(t);
                let k = if k == 0 {
                    offs.as_ref().map_or(0, |o| o[e + 1] - start - 1)
                } else {
                    k
                };
                let nodes: Vec<u32> = conn
                    .get(start + 1..start + 1 + k)
                    .unwrap_or(&[])
                    .iter()
                    .map(|&x| x as u32)
                    .collect();
                elems.push(Elem { shape: sh, nodes });
                i = start + 1 + k;
            }
        }
        22 | 23 => {
            // NGON_n / NFACE_n: counts inline (CGNS 3) or ElementStartOffset (CGNS 4).
            let mut i = 0;
            for e in 0..n {
                let (s, k) = match &offs {
                    Some(o) => (o[e], o.get(e + 1).copied().unwrap_or(conn.len()) - o[e]),
                    None => {
                        let k = conn.get(i).copied().unwrap_or(0) as usize;
                        (i + 1, k)
                    }
                };
                let items = conn.get(s..s + k).unwrap_or(&[]);
                if et == 23 {
                    raw_faces.push(items.len() as i64);
                    raw_faces.extend_from_slice(items);
                    elems.push(Elem {
                        shape: Shape::Polyhedron,
                        nodes: vec![],
                    });
                } else {
                    elems.push(Elem {
                        shape: Shape::Polygon,
                        nodes: items.iter().map(|&x| x as u32).collect(),
                    });
                }
                i = s + k;
            }
        }
        _ if npe > 0 => {
            for c in conn.chunks_exact(npe).take(n) {
                elems.push(Elem {
                    shape,
                    nodes: c.iter().map(|&x| x as u32).collect(),
                });
            }
        }
        _ => {}
    }
    let parents: Vec<i64> = sec
        .child("ParentElements")
        .and_then(|p| p.data_f64())
        .unwrap_or_default()
        .into_iter()
        .take(n)
        .map(|x| x as i64)
        .collect();
    Ok((et, elems, (r0, r1), raw_faces, parents))
}

pub fn open(path: &Path, ctx: &Ctx) -> Result<Sim, FmtError> {
    let head = formats::read_head(path)?;
    if !head.starts_with(b"\x89HDF\r\n\x1a\n") {
        if head.len() > 8 && head[..64.min(head.len())].windows(3).any(|w| w == b"ADF") {
            return Err(FmtError::Unsupported(
                "ADF-flavour CGNS (legacy binary). Only CGNS/HDF5 is read; convert with the CGNS tool `adf2hdf file.cgns`".into(),
            ));
        }
        return Err(FmtError::Parse("not an HDF5 file".into()));
    }
    let file = File::open_streaming(path).map_err(perr)?;
    let root = node_of(file.root(), String::new(), "/".into());
    let version = root
        .child("CGNSLibraryVersion")
        .and_then(|v| v.data_f64())
        .and_then(|v| v.first().copied());
    let bases = root.by_label("CGNSBase_t");
    if bases.is_empty() {
        let top: Vec<String> = root
            .children()
            .iter()
            .take(12)
            .map(|c| format!("{}({})", c.name, c.label))
            .collect();
        return Err(FmtError::Parse(format!(
            "HDF5 file without a CGNSBase_t node (not CGNS); top-level groups: {}",
            top.join(", ")
        )));
    }
    let mut mesh = Mesh {
        dim: 3,
        ..Default::default()
    };
    mesh.offs.push(0);
    let mut poly = Poly::default();
    poly.face_off.push(0);
    let mut zones = Vec::new();
    let mut bases_json = Vec::new();
    let mut times: Vec<f64> = Vec::new();
    let mut families = Vec::new();
    let mut multi_grid = Vec::new();
    let mut cell_dim_max = 0usize;
    for base in &bases {
        ctx.check_deadline()?;
        let bd = base.data_f64().unwrap_or_default();
        let (cell_dim, phys_dim) = (
            bd.first().copied().unwrap_or(3.0) as usize,
            bd.get(1).copied().unwrap_or(3.0) as usize,
        );
        cell_dim_max = cell_dim_max.max(cell_dim);
        mesh.dim = phys_dim;
        if let Some(it) = base.by_label("BaseIterativeData_t").first() {
            let tv = it
                .child("TimeValues")
                .and_then(|t| t.data_f64())
                .or_else(|| it.child("IterationValues").and_then(|t| t.data_f64()));
            let n = it
                .data_f64()
                .and_then(|v| v.first().copied())
                .unwrap_or(0.0) as usize;
            times = tv.unwrap_or_else(|| (0..n).map(|i| i as f64).collect());
        }
        for fam in base.by_label("Family_t") {
            let bc = fam
                .by_label("FamilyBC_t")
                .first()
                .and_then(|b| b.data_str())
                .unwrap_or_default();
            families.push(json!({"name": fam.name, "bc": bc}));
        }
        let units = base
            .by_label("DimensionalUnits_t")
            .first()
            .map(|u| u.data_strs());
        let dclass = base
            .by_label("DataClass_t")
            .first()
            .and_then(|d| d.data_str());
        let zone_nodes = base.by_label("Zone_t");
        bases_json.push(json!({"name": base.name, "cell_dim": cell_dim, "phys_dim": phys_dim, "zones": zone_nodes.len(), "units": units, "data_class": dclass}));
        for z in zone_nodes {
            ctx.check_deadline()?;
            let zt = z
                .by_label("ZoneType_t")
                .first()
                .and_then(|t| t.data_str())
                .unwrap_or_else(|| "Unstructured".into());
            let structured = zt.eq_ignore_ascii_case("Structured");
            let sizes: Vec<usize> = z
                .data_f64()
                .unwrap_or_default()
                .into_iter()
                .map(|x| x as usize)
                .collect();
            let idim = if structured {
                (sizes.len() / 3).max(1)
            } else {
                1
            };
            let vsize: Vec<usize> = sizes.iter().take(idim).copied().collect();
            let nnodes = if structured {
                vsize.iter().product()
            } else {
                sizes.first().copied().unwrap_or(0)
            };
            let node_off = mesh.points.len();
            // Coordinates.
            let grids = z.by_label("GridCoordinates_t");
            if grids.len() > 1 {
                multi_grid.push(z.name.clone());
            }
            let grid = grids
                .iter()
                .find(|g| g.name == "GridCoordinates")
                .or(grids.first())
                .cloned();
            let mut pts = vec![[0.0f64; 3]; nnodes];
            if let Some(g) = &grid {
                let get = |n: &str| g.child(n).and_then(|c| c.data_f64());
                let (cx, cy, cz) = (get("CoordinateX"), get("CoordinateY"), get("CoordinateZ"));
                if cx.is_some() || cy.is_some() {
                    for (k, c) in [cx, cy, cz].into_iter().enumerate() {
                        if let Some(c) = c {
                            for (p, v) in pts.iter_mut().zip(c) {
                                p[k] = v;
                            }
                        }
                    }
                } else if let (Some(r), Some(t)) = (get("CoordinateR"), get("CoordinateTheta")) {
                    let zc = get("CoordinateZ").unwrap_or_default();
                    for (i, p) in pts.iter_mut().enumerate() {
                        let (rr, tt) = (
                            r.get(i).copied().unwrap_or(0.0),
                            t.get(i).copied().unwrap_or(0.0),
                        );
                        *p = [
                            rr * tt.cos(),
                            rr * tt.sin(),
                            zc.get(i).copied().unwrap_or(0.0),
                        ];
                    }
                }
            }
            mesh.points.extend(pts);
            let zone_label = if bases.len() > 1 {
                format!("{}/{}", base.name, z.name)
            } else {
                z.name.clone()
            };
            let mut cell_map = Vec::new();
            // Element number → node list (1-based within zone), for BC element lists.
            let mut elem_nodes: HashMap<i64, Vec<u32>> = HashMap::new();
            // Element number → global cell (volume elements); boundary-section faces awaiting their parent cell.
            let mut elem_cell: HashMap<i64, u32> = HashMap::new();
            let mut pending_faces: Vec<PendingFaces> = Vec::new();
            let mut parents_of: HashMap<i64, i64> = HashMap::new();
            let off = node_off as u32;
            if structured {
                let (ni, nj, nk) = (
                    vsize.first().copied().unwrap_or(1),
                    vsize.get(1).copied().unwrap_or(1),
                    vsize.get(2).copied().unwrap_or(1),
                );
                let id = |i: usize, j: usize, k: usize| off + (i + ni * (j + nj * k)) as u32;
                let start = mesh.ncells();
                match idim {
                    3 => {
                        for k in 0..nk.saturating_sub(1) {
                            for j in 0..nj.saturating_sub(1) {
                                for i in 0..ni.saturating_sub(1) {
                                    cell_map.push(mesh.ncells() as u32);
                                    mesh.push_cell(
                                        Shape::Hex,
                                        &[
                                            id(i, j, k),
                                            id(i + 1, j, k),
                                            id(i + 1, j + 1, k),
                                            id(i, j + 1, k),
                                            id(i, j, k + 1),
                                            id(i + 1, j, k + 1),
                                            id(i + 1, j + 1, k + 1),
                                            id(i, j + 1, k + 1),
                                        ],
                                    );
                                }
                            }
                            ctx.check_deadline()?;
                        }
                    }
                    2 => {
                        for j in 0..nj.saturating_sub(1) {
                            for i in 0..ni.saturating_sub(1) {
                                cell_map.push(mesh.ncells() as u32);
                                mesh.push_cell(
                                    Shape::Quad,
                                    &[
                                        id(i, j, 0),
                                        id(i + 1, j, 0),
                                        id(i + 1, j + 1, 0),
                                        id(i, j + 1, 0),
                                    ],
                                );
                            }
                        }
                    }
                    _ => {
                        for i in 0..ni.saturating_sub(1) {
                            cell_map.push(mesh.ncells() as u32);
                            mesh.push_cell(Shape::Line, &[id(i, 0, 0), id(i + 1, 0, 0)]);
                        }
                    }
                }
                mesh.blocks.push(Block {
                    name: zone_label.clone(),
                    id: mesh.blocks.len() as i64 + 1,
                    etype: format!(
                        "structured {}",
                        vsize
                            .iter()
                            .map(|v| v.to_string())
                            .collect::<Vec<_>>()
                            .join("x")
                    ),
                    start,
                    end: mesh.ncells(),
                    zone: zone_label.clone(),
                });
            } else {
                // Sections, in element-number order.
                let mut secs = Vec::new();
                for s in z.by_label("Elements_t") {
                    let (et, elems, range, raw_faces, parents) = read_section(&s)?;
                    secs.push((s.name.clone(), et, elems, range, raw_faces, parents));
                    ctx.check_deadline()?;
                }
                secs.sort_by_key(|s| s.3.0);
                // NGON faces → poly faces (keyed by element number).
                let mut ngon_face: HashMap<i64, u32> = HashMap::new();
                for (_, et, elems, range, _, _) in &secs {
                    if *et == 22 {
                        for (k, e) in elems.iter().enumerate() {
                            ngon_face.insert(range.0 + k as i64, (poly.face_off.len() - 1) as u32);
                            poly.face_nodes.extend(e.nodes.iter().map(|&x| off + x - 1));
                            poly.face_off.push(poly.face_nodes.len());
                        }
                    }
                }
                let has_nface = secs.iter().any(|s| s.1 == 23);
                for (_, _, _, range, _, parents) in &secs {
                    for (k, &p) in parents.iter().enumerate() {
                        if p > 0 {
                            parents_of.insert(range.0 + k as i64, p);
                        }
                    }
                }
                for (sname, et, elems, range, raw_faces, _) in &secs {
                    let (tname, _, _) = etype(*et);
                    let start = mesh.ncells();
                    let is_volume = |sh: Shape| {
                        sh.dim() as usize == cell_dim
                            || (sh == Shape::Polygon && !has_nface && cell_dim == 2)
                    };
                    if *et == 23 {
                        let mut i = 0;
                        for _ in 0..elems.len() {
                            let k = raw_faces.get(i).copied().unwrap_or(0) as usize;
                            let fs: Vec<u32> = raw_faces
                                .get(i + 1..i + 1 + k)
                                .unwrap_or(&[])
                                .iter()
                                .filter_map(|f| ngon_face.get(&f.abs()).copied())
                                .collect();
                            i += 1 + k;
                            let mut nodes: Vec<u32> = fs
                                .iter()
                                .flat_map(|&f| poly.face(f as usize).to_vec())
                                .collect();
                            nodes.sort_unstable();
                            nodes.dedup();
                            let c = mesh.ncells() as u32;
                            poly.cell_faces.insert(c, fs);
                            cell_map.push(c);
                            mesh.push_cell(Shape::Polyhedron, &nodes);
                        }
                    } else {
                        let mut set_nodes = Vec::new();
                        let mut section_faces: Vec<(Vec<u32>, i64)> = Vec::new();
                        for (k, e) in elems.iter().enumerate() {
                            let corners = if e.shape.corners() == 0 {
                                e.nodes.len()
                            } else {
                                e.shape.corners().min(e.nodes.len())
                            };
                            let g: Vec<u32> = e.nodes[..corners]
                                .iter()
                                .map(|&x| off + x.saturating_sub(1))
                                .collect();
                            elem_nodes.insert(range.0 + k as i64, e.nodes[..corners].to_vec());
                            if is_volume(e.shape) {
                                elem_cell.insert(range.0 + k as i64, mesh.ncells() as u32);
                                cell_map.push(mesh.ncells() as u32);
                                mesh.push_cell(e.shape, &g);
                            } else {
                                set_nodes.extend_from_slice(&g);
                                if g.len() >= 3 {
                                    section_faces.push((g, range.0 + k as i64));
                                }
                            }
                        }
                        if !set_nodes.is_empty() {
                            set_nodes.sort_unstable();
                            set_nodes.dedup();
                            pending_faces.push((mesh.sets.len(), section_faces));
                            mesh.sets.push(Set {
                                name: format!("{zone_label}/{sname}"),
                                kind: "element_section".into(),
                                id: mesh.sets.len() as i64,
                                nodes: set_nodes,
                                faces: elems.len(),
                                stype: tname.into(),
                                ..Default::default()
                            });
                        }
                    }
                    if mesh.ncells() > start {
                        mesh.blocks.push(Block {
                            name: format!("{zone_label}/{sname}"),
                            id: mesh.blocks.len() as i64 + 1,
                            etype: tname.into(),
                            start,
                            end: mesh.ncells(),
                            zone: zone_label.clone(),
                        });
                    }
                }
            }
            // Boundary conditions.
            for zbc in z.by_label("ZoneBC_t") {
                for bc in zbc.by_label("BC_t") {
                    let btype = bc.data_str().unwrap_or_default();
                    let loc = bc
                        .by_label("GridLocation_t")
                        .first()
                        .and_then(|l| l.data_str())
                        .unwrap_or_else(|| "Vertex".into());
                    let fam = bc
                        .by_label("FamilyName_t")
                        .first()
                        .and_then(|f| f.data_str());
                    let pr = bc
                        .child("PointRange")
                        .or_else(|| bc.child("ElementRange"))
                        .and_then(|r| r.data_f64());
                    let pl = bc
                        .child("PointList")
                        .or_else(|| bc.child("ElementList"))
                        .and_then(|r| r.data_f64());
                    let mut nodes: Vec<u32> = Vec::new();
                    let mut face_list: Vec<(Vec<u32>, u32)> = Vec::new();
                    let mut count = 0usize;
                    if structured {
                        if let Some(r) = pr {
                            let d = vsize.len();
                            let lo: Vec<usize> = (0..d)
                                .map(|k| r.get(k).copied().unwrap_or(1.0) as usize)
                                .collect();
                            let mut hi: Vec<usize> = (0..d)
                                .map(|k| r.get(d + k).copied().unwrap_or(1.0) as usize)
                                .collect();
                            if loc.ends_with("FaceCenter") {
                                for k in 0..d {
                                    if hi[k] > lo[k] {
                                        hi[k] = (hi[k] + 1).min(vsize[k]);
                                    }
                                }
                            }
                            let get = |k: usize, v: &[usize]| v.get(k).copied().unwrap_or(1);
                            // A constant-index plane of a 3D zone: its quads, with the adjacent cell.
                            if d == 3
                                && let Some(flat) = (0..3).find(|&k| lo[k] == hi[k])
                            {
                                let (a, b) = ((flat + 1) % 3, (flat + 2) % 3);
                                let (ni, nj) = (vsize[0], vsize[1]);
                                let nid = |ijk: [usize; 3]| {
                                    off + ((ijk[0] - 1) + ni * ((ijk[1] - 1) + nj * (ijk[2] - 1)))
                                        as u32
                                };
                                let (ci, cj) =
                                    (ni.saturating_sub(1).max(1), nj.saturating_sub(1).max(1));
                                let zone_cell0 = cell_map.first().copied().unwrap_or(0) as usize;
                                for u in lo[a]..hi[a] {
                                    for w in lo[b]..hi[b] {
                                        let mut p = [0usize; 3];
                                        p[flat] = lo[flat];
                                        let mut q = |du: usize, dw: usize| {
                                            p[a] = u + du;
                                            p[b] = w + dw;
                                            nid(p)
                                        };
                                        let quad = vec![q(0, 0), q(1, 0), q(1, 1), q(0, 1)];
                                        let mut c = [0usize; 3];
                                        c[flat] = lo[flat].min(vsize[flat] - 1).max(1) - 1;
                                        c[a] = u - 1;
                                        c[b] = w - 1;
                                        let cell = zone_cell0 + c[0] + ci * (c[1] + cj * c[2]);
                                        face_list.push((quad, cell as u32));
                                    }
                                }
                            }
                            for kk in get(2, &lo)..=get(2, &hi) {
                                for jj in get(1, &lo)..=get(1, &hi) {
                                    for ii in get(0, &lo)..=get(0, &hi) {
                                        let (ni, nj) = (get(0, &vsize), get(1, &vsize));
                                        nodes.push(
                                            off + ((ii - 1) + ni * ((jj - 1) + nj * (kk - 1)))
                                                as u32,
                                        );
                                    }
                                }
                            }
                            count = nodes.len();
                        }
                    } else {
                        let ids: Vec<i64> = match (&pr, &pl) {
                            (Some(r), _) if r.len() >= 2 => (r[0] as i64..=r[1] as i64).collect(),
                            (_, Some(l)) => l.iter().map(|&x| x as i64).collect(),
                            _ => vec![],
                        };
                        count = ids.len();
                        if loc == "Vertex" {
                            nodes = ids.iter().map(|&i| off + (i.max(1) - 1) as u32).collect();
                        } else {
                            for i in &ids {
                                if let Some(n) = elem_nodes.get(i) {
                                    let g: Vec<u32> =
                                        n.iter().map(|&x| off + x.saturating_sub(1)).collect();
                                    nodes.extend_from_slice(&g);
                                    if g.len() >= 3 {
                                        let cell = parents_of
                                            .get(i)
                                            .and_then(|p| elem_cell.get(p))
                                            .copied()
                                            .unwrap_or(u32::MAX);
                                        face_list.push((g, cell));
                                    }
                                }
                            }
                        }
                    }
                    nodes.sort_unstable();
                    nodes.dedup();
                    let stype = match fam {
                        Some(f) if btype == "FamilySpecified" => format!("FamilySpecified:{f}"),
                        _ => btype,
                    };
                    mesh.sets.push(Set {
                        name: format!("{zone_label}/{}", bc.name),
                        kind: "bc".into(),
                        id: mesh.sets.len() as i64,
                        nodes,
                        faces: count,
                        stype,
                        face_list,
                        ..Default::default()
                    });
                }
            }
            for (si, faces) in pending_faces {
                mesh.sets[si].face_list = faces
                    .into_iter()
                    .map(|(g, e)| {
                        (
                            g,
                            parents_of
                                .get(&e)
                                .and_then(|p| elem_cell.get(p))
                                .copied()
                                .unwrap_or(u32::MAX),
                        )
                    })
                    .collect();
            }
            // Solutions.
            let mut sols = Vec::new();
            for s in z.by_label("FlowSolution_t") {
                let loc = s
                    .by_label("GridLocation_t")
                    .first()
                    .and_then(|l| l.data_str())
                    .unwrap_or_else(|| "Vertex".into());
                let loc = if loc == "CellCenter" {
                    Loc::Cell
                } else {
                    Loc::Node
                };
                let rind_raw: Vec<usize> = s
                    .by_label("Rind_t")
                    .first()
                    .and_then(|r| r.data_f64())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|x| x as usize)
                    .collect();
                let rind = (0..idim)
                    .map(|k| {
                        (
                            rind_raw.get(2 * k).copied().unwrap_or(0),
                            rind_raw.get(2 * k + 1).copied().unwrap_or(0),
                        )
                    })
                    .collect();
                let fields = s
                    .by_label("DataArray_t")
                    .into_iter()
                    .map(|d| d.name)
                    .collect();
                sols.push(Sol {
                    name: s.name.clone(),
                    path: s.path.clone(),
                    loc,
                    rind,
                    fields,
                });
            }
            let pointers = z
                .by_label("ZoneIterativeData_t")
                .first()
                .and_then(|zi| zi.child("FlowSolutionPointers"))
                .map(|p| p.data_strs())
                .filter(|v| !v.is_empty());
            zones.push(Zone {
                name: zone_label,
                base: base.name.clone(),
                structured,
                vsize,
                node_off,
                nnodes,
                cell_map,
                sols,
                pointers,
            });
        }
    }
    if !poly.cell_faces.is_empty() {
        mesh.poly = Some(poly);
    }
    mesh.dim = mesh.dim.max(cell_dim_max);

    // Variables and steps.
    let iterative = zones.iter().any(|z| z.pointers.is_some());
    let mut vars: Vec<Var> = Vec::new();
    let mut cvars: Vec<CgVar> = Vec::new();
    if iterative {
        let n = times.len().max(
            zones
                .iter()
                .filter_map(|z| z.pointers.as_ref().map(Vec::len))
                .max()
                .unwrap_or(0),
        );
        if times.len() < n {
            times = (0..n).map(|i| i as f64).collect();
        }
        for z in &zones {
            for s in &z.sols {
                for f in &s.fields {
                    if !vars.iter().any(|v| v.name == *f && v.loc == s.loc) {
                        vars.push(Var {
                            name: f.clone(),
                            loc: s.loc,
                            ncomp: 1,
                            steps: (0..n).collect(),
                            units: None,
                            class: None,
                        });
                        cvars.push(CgVar {
                            field: f.clone(),
                            sol: None,
                        });
                    }
                }
            }
        }
    } else {
        let mut seen: Vec<(String, Loc, String)> = Vec::new();
        for z in &zones {
            for s in &z.sols {
                for f in &s.fields {
                    if !seen
                        .iter()
                        .any(|(ff, l, sn)| ff == f && *l == s.loc && *sn == s.name)
                    {
                        seen.push((f.clone(), s.loc, s.name.clone()));
                    }
                }
            }
        }
        for (f, loc, sn) in &seen {
            let dup = seen.iter().filter(|(ff, _, _)| ff == f).count() > 1;
            vars.push(Var {
                name: if dup { format!("{sn}/{f}") } else { f.clone() },
                loc: *loc,
                ncomp: 1,
                steps: vec![0],
                units: None,
                class: None,
            });
            cvars.push(CgVar {
                field: f.clone(),
                sol: Some(sn.clone()),
            });
        }
        times = if vars.is_empty() {
            vec![]
        } else {
            vec![times.first().copied().unwrap_or(0.0)]
        };
    }
    let zones_json: Vec<Value> = zones
        .iter()
        .take(ctx.max_rows)
        .map(|z| {
            json!({
                "name": z.name, "base": z.base,
                "type": if z.structured { "Structured" } else { "Unstructured" },
                "vertex_size": if z.structured { json!(z.vsize) } else { json!(z.nnodes) },
                "cells": z.cell_map.len(),
                "solutions": z.sols.iter().map(|s| json!({"name": s.name, "location": s.loc.as_str(), "fields": s.fields, "rind": s.rind.iter().any(|r| r.0 + r.1 > 0)})).collect::<Vec<_>>(),
            })
        })
        .collect();
    let meta = json!({
        "cgns_version": version,
        "bases": bases_json,
        "zones": zones_json,
        "families": families,
        "iterative": iterative,
        "zones_with_extra_grids": multi_grid,
    });
    let step_labels = times
        .iter()
        .enumerate()
        .map(|(i, t)| {
            zones
                .iter()
                .find_map(|z| z.pointers.as_ref().and_then(|p| p.get(i).cloned()))
                .unwrap_or_else(|| format!("t={t}"))
        })
        .collect();
    let reader = CgReader {
        file,
        zones,
        vars: cvars,
    };
    Ok(Sim {
        format: "cgns",
        mesh,
        times,
        step_labels,
        vars,
        globals: vec![],
        set_vars: vec![],
        meta,
        reader: Box::new(reader),
    })
}

impl Reader for CgReader {
    fn read(&self, sim: &Sim, var: usize, step: usize, ctx: &Ctx) -> Result<Field, FmtError> {
        let v = &sim.vars[var];
        let cv = &self.vars[var];
        let mut out = vec![f64::NAN; sim.loc_count(v.loc)];
        for z in &self.zones {
            ctx.check_deadline()?;
            let sol = match (&cv.sol, &z.pointers) {
                (Some(name), _) => z.sols.iter().find(|s| s.name == *name && s.loc == v.loc),
                (None, Some(p)) => p
                    .get(step)
                    .and_then(|n| z.sols.iter().find(|s| s.name == *n)),
                (None, None) => z
                    .sols
                    .iter()
                    .find(|s| s.loc == v.loc && s.fields.contains(&cv.field)),
            };
            let Some(sol) = sol.filter(|s| s.loc == v.loc && s.fields.contains(&cv.field)) else {
                continue;
            };
            let dpath = format!("{}/{}/ data", sol.path.trim_start_matches('/'), cv.field);
            let ds = self
                .file
                .dataset(&dpath)
                .map_err(|e| perr(format!("{dpath}: {e}")))?;
            let data = ds.read_f64().map_err(|e| perr(format!("{dpath}: {e}")))?;
            // Structured: strip rind layers ([k][j][i] HDF5 order, i fastest).
            let data = if z.structured && sol.rind.iter().any(|r| r.0 + r.1 > 0) {
                let core: Vec<usize> = z
                    .vsize
                    .iter()
                    .map(|&n| {
                        if v.loc == Loc::Cell {
                            n.saturating_sub(1)
                        } else {
                            n
                        }
                    })
                    .collect();
                let full: Vec<usize> = core
                    .iter()
                    .zip(&sol.rind)
                    .map(|(n, r)| n + r.0 + r.1)
                    .collect();
                let g = |k: usize, v: &[usize]| v.get(k).copied().unwrap_or(1);
                let mut o = Vec::with_capacity(core.iter().product());
                for k in 0..g(2, &core) {
                    for j in 0..g(1, &core) {
                        for i in 0..g(0, &core) {
                            let (ri, rj, rk) = (
                                sol.rind.first().map_or(0, |r| r.0),
                                sol.rind.get(1).map_or(0, |r| r.0),
                                sol.rind.get(2).map_or(0, |r| r.0),
                            );
                            let idx = (i + ri) + g(0, &full) * ((j + rj) + g(1, &full) * (k + rk));
                            o.push(data.get(idx).copied().unwrap_or(f64::NAN));
                        }
                    }
                }
                o
            } else {
                data
            };
            match v.loc {
                Loc::Node => {
                    for (i, x) in data.iter().take(z.nnodes).enumerate() {
                        out[z.node_off + i] = *x;
                    }
                }
                Loc::Cell => {
                    for (i, x) in data.iter().enumerate() {
                        if let Some(&c) = z.cell_map.get(i) {
                            out[c as usize] = *x;
                        }
                    }
                }
            }
        }
        Ok(Field {
            ncomp: 1,
            data: out,
            patches: Default::default(),
        })
    }
}
