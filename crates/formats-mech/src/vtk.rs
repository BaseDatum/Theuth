//! VTK datasets: legacy `.vtk` and XML `.vtu` / `.vtp` / `.vts` / `.vtr` / `.vti` (and parallel `.pvt*`), read
//! with vtkio. FEA/CFD meshes and their point/cell fields: inspection, field statistics, surfaces coloured by a
//! field with a viridis colour bar, mesh/field export and field diffs.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use base64::Engine;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{Map, Value, json};
use vtkio::model::{Attribute, Attributes, DataSet, Extent, IOBuffer, Piece, VertexNumbers};

use crate::model::r;

pub struct VtkFormat;

static INFO: FormatInfo = FormatInfo {
    id: "vtk",
    name: "VTK (legacy .vtk, XML .vtu/.vtp/.vts/.vtr/.vti)",
    family: "mech",
    extensions: &[
        "vtk", "vtu", "vtp", "vts", "vtr", "vti", "pvtu", "pvtp", "pvts", "pvtr", "pvti",
    ],
    used_for: "FEA/CFD meshes and results: cells, points, cell types, point/cell fields with ranges, field statistics, surfaces coloured by a field, mesh and field export, result diffs",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["glb", "stl", "csv", "png"],
};

// ---------------- normalised dataset ----------------

#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub ncomp: usize,
    /// Tuples flattened: `values[i * ncomp + c]`.
    pub values: Vec<f64>,
}

impl Field {
    fn tuples(&self) -> usize {
        self.values.len() / self.ncomp.max(1)
    }
    /// Scalar of tuple `i`: the component, or the magnitude when `comp` is None and there are several.
    fn scalar(&self, i: usize, comp: Option<usize>) -> f64 {
        let t = &self.values[i * self.ncomp..(i + 1) * self.ncomp];
        match comp {
            Some(c) => t.get(c).copied().unwrap_or(f64::NAN),
            None if self.ncomp == 1 => t[0],
            None => t.iter().map(|v| v * v).sum::<f64>().sqrt(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Grid {
    pub kind: &'static str,
    pub version: String,
    pub title: String,
    pub pieces: usize,
    pub points: Vec<[f64; 3]>,
    /// Explicit cells (unstructured / poly data): VTK type id and point ids.
    pub cells: Vec<(u8, Vec<u32>)>,
    /// Structured point dimensions (image, rectilinear, structured grids).
    pub dims: Option<[usize; 3]>,
    pub point_fields: Vec<Field>,
    pub cell_fields: Vec<Field>,
}

fn buf_f64(b: IOBuffer, what: &str) -> Result<Vec<f64>, FmtError> {
    b.cast_into::<f64>()
        .ok_or_else(|| FmtError::Parse(format!("{what}: unsupported (bit) array")))
}

fn fields(
    attrs: Attributes,
    point_out: &mut Vec<Field>,
    cell_out: &mut Vec<Field>,
) -> Result<(), FmtError> {
    for (list, out) in [(attrs.point, point_out), (attrs.cell, cell_out)] {
        for a in list {
            match a {
                Attribute::DataArray(d) => {
                    let ncomp = d.elem.num_comp() as usize;
                    let values = buf_f64(d.data, &d.name)?;
                    push_field(out, d.name, ncomp.max(1), values);
                }
                Attribute::Field { name, data_array } => {
                    for d in data_array {
                        let values = buf_f64(d.data, &d.name)?;
                        push_field(
                            out,
                            format!("{name}/{}", d.name),
                            (d.elem as usize).max(1),
                            values,
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

/// Appends piece data to an existing field of the same name, else adds the field.
fn push_field(out: &mut Vec<Field>, name: String, ncomp: usize, values: Vec<f64>) {
    match out.iter_mut().find(|f| f.name == name && f.ncomp == ncomp) {
        Some(f) => f.values.extend(values),
        None => out.push(Field {
            name,
            ncomp,
            values,
        }),
    }
}

fn points3(v: Vec<f64>) -> Vec<[f64; 3]> {
    v.as_chunks::<3>().0.to_vec()
}

fn cell_lists(v: VertexNumbers) -> Vec<Vec<u32>> {
    match v {
        VertexNumbers::Legacy { vertices, .. } => {
            let mut out = Vec::new();
            let mut i = 0;
            while i < vertices.len() {
                let n = vertices[i] as usize;
                let end = (i + 1 + n).min(vertices.len());
                out.push(vertices[i + 1..end].to_vec());
                i = end;
            }
            out
        }
        VertexNumbers::XML {
            connectivity,
            offsets,
        } => {
            let mut start = 0usize;
            offsets
                .iter()
                .map(|&o| {
                    let end = (o as usize).min(connectivity.len());
                    let c = connectivity[start.min(end)..end]
                        .iter()
                        .map(|&v| v as u32)
                        .collect();
                    start = end;
                    c
                })
                .collect()
        }
    }
}

fn pieces<P>(ps: Vec<Piece<P>>) -> Result<Vec<P>, FmtError> {
    ps.into_iter()
        .map(|p| match p {
            Piece::Inline(b) => Ok(*b),
            _ => Err(FmtError::Parse("piece data could not be loaded".into())),
        })
        .collect()
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<Grid, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > crate::meshio::MAX_MESH_FILE {
        return Err(FmtError::TooLarge(format!("{len} bytes")));
    }
    let mut vtk = import(path)?;
    vtk.load_all_pieces()
        .map_err(|e| FmtError::Parse(format!("VTK pieces: {e:?}")))?;
    ctx.check_deadline()?;
    let mut g = Grid {
        version: format!("{}.{}", vtk.version.major, vtk.version.minor),
        title: vtk.title.clone(),
        ..Default::default()
    };
    match vtk.data {
        DataSet::UnstructuredGrid { pieces: ps, .. } => {
            g.kind = "unstructured_grid";
            let ps = pieces(ps)?;
            g.pieces = ps.len();
            for p in ps {
                let base = g.points.len() as u32;
                g.points.extend(points3(buf_f64(p.points, "points")?));
                let lists = cell_lists(p.cells.cell_verts);
                for (t, l) in p.cells.types.iter().zip(lists) {
                    g.cells
                        .push((*t as u8, l.into_iter().map(|v| v + base).collect()));
                }
                fields(p.data, &mut g.point_fields, &mut g.cell_fields)?;
            }
        }
        DataSet::PolyData { pieces: ps, .. } => {
            g.kind = "poly_data";
            let ps = pieces(ps)?;
            g.pieces = ps.len();
            for p in ps {
                let base = g.points.len() as u32;
                g.points.extend(points3(buf_f64(p.points, "points")?));
                // Cell data order: verts, lines, polys, strips.
                for (vn, t) in [(p.verts, 2u8), (p.lines, 4), (p.polys, 7), (p.strips, 6)] {
                    if let Some(vn) = vn {
                        for l in cell_lists(vn) {
                            let t = match (t, l.len()) {
                                (2, 1) => 1,
                                (4, 2) => 3,
                                (7, 3) => 5,
                                (7, 4) => 9,
                                _ => t,
                            };
                            g.cells.push((t, l.into_iter().map(|v| v + base).collect()));
                        }
                    }
                }
                fields(p.data, &mut g.point_fields, &mut g.cell_fields)?;
            }
        }
        DataSet::ImageData {
            extent,
            origin,
            spacing,
            pieces: ps,
            ..
        } => {
            g.kind = "image_data";
            let ps = pieces(ps)?;
            g.pieces = ps.len();
            let piece_extent = ps.first().map(|p| p.extent.clone()).unwrap_or(extent);
            let ranges = piece_extent.into_ranges();
            let dims = ranges
                .clone()
                .map(|r| (r.end() - r.start() + 1).max(1) as usize);
            check_points(&dims)?;
            g.dims = Some(dims);
            for k in ranges[2].clone() {
                for j in ranges[1].clone() {
                    for i in ranges[0].clone() {
                        g.points.push([
                            origin[0] as f64 + i as f64 * spacing[0] as f64,
                            origin[1] as f64 + j as f64 * spacing[1] as f64,
                            origin[2] as f64 + k as f64 * spacing[2] as f64,
                        ]);
                    }
                }
            }
            for p in ps.into_iter().take(1) {
                fields(p.data, &mut g.point_fields, &mut g.cell_fields)?;
            }
        }
        DataSet::StructuredGrid { pieces: ps, .. } => {
            g.kind = "structured_grid";
            let ps = pieces(ps)?;
            g.pieces = ps.len();
            if let Some(p) = ps.into_iter().next() {
                let dims = extent_dims(&p.extent);
                check_points(&dims)?;
                g.dims = Some(dims);
                g.points = points3(buf_f64(p.points, "points")?);
                fields(p.data, &mut g.point_fields, &mut g.cell_fields)?;
            }
        }
        DataSet::RectilinearGrid { pieces: ps, .. } => {
            g.kind = "rectilinear_grid";
            let ps = pieces(ps)?;
            g.pieces = ps.len();
            if let Some(p) = ps.into_iter().next() {
                let dims = extent_dims(&p.extent);
                check_points(&dims)?;
                g.dims = Some(dims);
                let (x, y, z) = (
                    buf_f64(p.coords.x, "x")?,
                    buf_f64(p.coords.y, "y")?,
                    buf_f64(p.coords.z, "z")?,
                );
                for &zk in &z {
                    for &yj in &y {
                        for &xi in &x {
                            g.points.push([xi, yj, zk]);
                        }
                    }
                }
                fields(p.data, &mut g.point_fields, &mut g.cell_fields)?;
            }
        }
        DataSet::Field { name, data_array } => {
            g.kind = "field";
            for d in data_array {
                let values = buf_f64(d.data, &d.name)?;
                push_field(
                    &mut g.point_fields,
                    format!("{name}/{}", d.name),
                    (d.elem as usize).max(1),
                    values,
                );
            }
        }
    }
    if g.pieces > 1 && g.dims.is_some() {
        g.pieces = 1; // structured multi-piece files: the first piece is read
    }
    Ok(g)
}

fn temp_copy(ext: &str, bytes: &[u8]) -> Result<std::path::PathBuf, FmtError> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("formats-vtk-{}-{n}.{ext}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    Ok(tmp)
}

fn import(path: &Path) -> Result<vtkio::Vtk, FmtError> {
    // vtkio picks the reader from the (lowercase) extension; zlib XML is rewritten uncompressed first.
    let ext = formats::ext_of(path);
    let mut tmp = None;
    if ext != "vtk" && !ext.starts_with('p') {
        let bytes = std::fs::read(path)?;
        if let Some(plain) = crate::vtkzlib::decompress(&bytes)? {
            tmp = Some(temp_copy(&ext, &plain)?);
        }
    }
    if tmp.is_none() && path.extension().and_then(|e| e.to_str()) != Some(ext.as_str()) {
        tmp = Some(temp_copy(&ext, &std::fs::read(path)?)?);
    }
    let res = vtkio::Vtk::import(tmp.as_deref().unwrap_or(path));
    if let Some(t) = &tmp {
        let _ = std::fs::remove_file(t);
    }
    res.map_err(|e| {
        let msg = format!("{e:?}");
        if msg.contains("ompress") {
            FmtError::Unsupported(format!(
                "compressed VTK XML in a parallel/piece file is not read; save uncompressed ({msg})"
            ))
        } else {
            FmtError::Parse(format!("VTK: {msg}"))
        }
    })
}

fn extent_dims(e: &Extent) -> [usize; 3] {
    e.clone().into_dims().map(|d| d.max(1) as usize)
}

fn check_points(d: &[usize; 3]) -> Result<(), FmtError> {
    let n = d[0] as u64 * d[1] as u64 * d[2] as u64;
    if n > 50_000_000 {
        return Err(FmtError::TooLarge(format!("{n} grid points")));
    }
    Ok(())
}

impl Grid {
    fn num_cells(&self) -> usize {
        match self.dims {
            Some(d) => {
                d.iter()
                    .map(|&n| n.saturating_sub(1).max(1))
                    .product::<usize>()
                    * usize::from(d.iter().any(|&n| n > 1))
            }
            None => self.cells.len(),
        }
    }

    fn cell_types(&self) -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        match self.dims {
            Some(d) => {
                let n = d.iter().filter(|&&x| x > 1).count();
                let name = match (self.kind, n) {
                    ("image_data", 3) => "Voxel",
                    ("image_data", 2) => "Pixel",
                    (_, 3) => "Hexahedron",
                    (_, 2) => "Quad",
                    (_, 1) => "Line",
                    _ => "Vertex",
                };
                m.insert(name.to_string(), self.num_cells());
            }
            None => {
                for (t, _) in &self.cells {
                    *m.entry(type_name(*t)).or_insert(0) += 1;
                }
            }
        }
        m
    }

    fn bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        crate::model::bbox_of(
            self.points
                .iter()
                .filter(|p| p.iter().all(|v| v.is_finite())),
        )
    }

    fn field(&self, name: &str) -> Option<(&Field, Assoc)> {
        self.point_fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| (f, Assoc::Point))
            .or_else(|| {
                self.cell_fields
                    .iter()
                    .find(|f| f.name == name)
                    .map(|f| (f, Assoc::Cell))
            })
    }

    fn default_field(&self) -> Option<(&Field, Assoc)> {
        let n = self.points.len();
        let c = self.num_cells();
        self.point_fields
            .iter()
            .find(|f| f.tuples() == n)
            .map(|f| (f, Assoc::Point))
            .or_else(|| {
                self.cell_fields
                    .iter()
                    .find(|f| f.tuples() == c)
                    .map(|f| (f, Assoc::Cell))
            })
    }

    /// Boundary surface as polygons (point ids) with the cell each came from.
    fn surface(&self, ctx: &Ctx) -> Result<Vec<(Vec<u32>, usize)>, FmtError> {
        if let Some(d) = self.dims {
            return Ok(structured_surface(d));
        }
        let mut faces: Vec<(Vec<u32>, usize)> = Vec::new();
        let mut volume_faces: HashMap<Vec<u32>, (usize, Vec<u32>, usize)> = HashMap::new();
        for (ci, (t, ids)) in self.cells.iter().enumerate() {
            if ci % 100_000 == 0 {
                ctx.check_deadline()?;
            }
            let tbl: Option<&[&[usize]]> = match t {
                10 | 24 => Some(&[&[0, 1, 3], &[1, 2, 3], &[2, 0, 3], &[0, 2, 1]]),
                12 | 25 | 29 | 33 => Some(&[
                    &[0, 4, 7, 3],
                    &[1, 2, 6, 5],
                    &[0, 1, 5, 4],
                    &[3, 7, 6, 2],
                    &[0, 3, 2, 1],
                    &[4, 5, 6, 7],
                ]),
                11 => Some(&[
                    &[0, 4, 6, 2],
                    &[1, 3, 7, 5],
                    &[0, 1, 5, 4],
                    &[2, 6, 7, 3],
                    &[0, 2, 3, 1],
                    &[4, 5, 7, 6],
                ]),
                13 | 26 | 31 | 32 => Some(&[
                    &[0, 1, 2],
                    &[3, 5, 4],
                    &[0, 3, 4, 1],
                    &[1, 4, 5, 2],
                    &[2, 5, 3, 0],
                ]),
                14 | 27 => Some(&[
                    &[0, 3, 2, 1],
                    &[0, 1, 4],
                    &[1, 2, 4],
                    &[2, 3, 4],
                    &[3, 0, 4],
                ]),
                _ => None,
            };
            if let Some(tbl) = tbl {
                for f in tbl {
                    if f.iter().any(|&k| k >= ids.len()) {
                        continue;
                    }
                    let poly: Vec<u32> = f.iter().map(|&k| ids[k]).collect();
                    let mut key = poly.clone();
                    key.sort_unstable();
                    volume_faces
                        .entry(key)
                        .and_modify(|e| e.0 += 1)
                        .or_insert((1, poly, ci));
                }
                continue;
            }
            let poly: Option<Vec<u32>> = match t {
                5 | 22 | 34 | 69 => ids.get(..3).map(<[u32]>::to_vec),
                9 | 23 | 28 | 30 | 70 => ids.get(..4).map(<[u32]>::to_vec),
                8 => (ids.len() >= 4).then(|| vec![ids[0], ids[1], ids[3], ids[2]]),
                7 => (ids.len() >= 3).then(|| ids.clone()),
                6 => {
                    for i in 2..ids.len() {
                        let tri = if i % 2 == 0 {
                            vec![ids[i - 2], ids[i - 1], ids[i]]
                        } else {
                            vec![ids[i - 1], ids[i - 2], ids[i]]
                        };
                        faces.push((tri, ci));
                    }
                    None
                }
                _ => None,
            };
            if let Some(p) = poly {
                faces.push((p, ci));
            }
        }
        let mut boundary: Vec<(Vec<u32>, usize)> = volume_faces
            .into_values()
            .filter(|(n, _, _)| *n == 1)
            .map(|(_, p, c)| (p, c))
            .collect();
        boundary.sort_by_key(|(_, c)| *c);
        faces.extend(boundary);
        let n = self.points.len() as u32;
        faces.retain(|(p, _)| p.iter().all(|&i| i < n));
        Ok(faces)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Assoc {
    Point,
    Cell,
}

impl Assoc {
    fn as_str(self) -> &'static str {
        match self {
            Assoc::Point => "point",
            Assoc::Cell => "cell",
        }
    }
}

/// Outer faces of a structured block (quads; the whole sheet when the block is 2D), with cell indices.
fn structured_surface(d: [usize; 3]) -> Vec<(Vec<u32>, usize)> {
    let [nx, ny, nz] = d;
    let pid = |i: usize, j: usize, k: usize| (i + nx * (j + ny * k)) as u32;
    let (cx, cy, cz) = (
        nx.saturating_sub(1).max(1),
        ny.saturating_sub(1).max(1),
        nz.saturating_sub(1).max(1),
    );
    let cid =
        |i: usize, j: usize, k: usize| i.min(cx - 1) + cx * (j.min(cy - 1) + cy * k.min(cz - 1));
    let mut out = Vec::new();
    let flat: Vec<usize> = (0..3).filter(|&a| d[a] == 1).collect();
    if flat.len() >= 2 {
        return out;
    }
    if flat.len() == 1 {
        // A sheet: every cell is a face.
        let (a, b) = match flat[0] {
            0 => (1, 2),
            1 => (0, 2),
            _ => (0, 1),
        };
        for v in 0..d[b] - 1 {
            for u in 0..d[a] - 1 {
                let at = |du: usize, dv: usize| {
                    let mut ijk = [0usize; 3];
                    ijk[a] = u + du;
                    ijk[b] = v + dv;
                    pid(ijk[0], ijk[1], ijk[2])
                };
                out.push((
                    vec![at(0, 0), at(1, 0), at(1, 1), at(0, 1)],
                    u + (d[a] - 1) * v,
                ));
            }
        }
        return out;
    }
    for k in 0..nz - 1 {
        for j in 0..ny - 1 {
            out.push((
                vec![
                    pid(0, j, k),
                    pid(0, j, k + 1),
                    pid(0, j + 1, k + 1),
                    pid(0, j + 1, k),
                ],
                cid(0, j, k),
            ));
            let i = nx - 1;
            out.push((
                vec![
                    pid(i, j, k),
                    pid(i, j + 1, k),
                    pid(i, j + 1, k + 1),
                    pid(i, j, k + 1),
                ],
                cid(i, j, k),
            ));
        }
    }
    for k in 0..nz - 1 {
        for i in 0..nx - 1 {
            out.push((
                vec![
                    pid(i, 0, k),
                    pid(i + 1, 0, k),
                    pid(i + 1, 0, k + 1),
                    pid(i, 0, k + 1),
                ],
                cid(i, 0, k),
            ));
            let j = ny - 1;
            out.push((
                vec![
                    pid(i, j, k),
                    pid(i, j, k + 1),
                    pid(i + 1, j, k + 1),
                    pid(i + 1, j, k),
                ],
                cid(i, j, k),
            ));
        }
    }
    for j in 0..ny - 1 {
        for i in 0..nx - 1 {
            out.push((
                vec![
                    pid(i, j, 0),
                    pid(i, j + 1, 0),
                    pid(i + 1, j + 1, 0),
                    pid(i + 1, j, 0),
                ],
                cid(i, j, 0),
            ));
            let k = nz - 1;
            out.push((
                vec![
                    pid(i, j, k),
                    pid(i + 1, j, k),
                    pid(i + 1, j + 1, k),
                    pid(i, j + 1, k),
                ],
                cid(i, j, k),
            ));
        }
    }
    out
}

fn type_name(t: u8) -> String {
    let n = match t {
        1 => "Vertex",
        2 => "PolyVertex",
        3 => "Line",
        4 => "PolyLine",
        5 => "Triangle",
        6 => "TriangleStrip",
        7 => "Polygon",
        8 => "Pixel",
        9 => "Quad",
        10 => "Tetra",
        11 => "Voxel",
        12 => "Hexahedron",
        13 => "Wedge",
        14 => "Pyramid",
        21 => "QuadraticEdge",
        22 => "QuadraticTriangle",
        23 => "QuadraticQuad",
        24 => "QuadraticTetra",
        25 => "QuadraticHexahedron",
        26 => "QuadraticWedge",
        27 => "QuadraticPyramid",
        28 => "BiquadraticQuad",
        29 => "TriquadraticHexahedron",
        30 => "QuadraticLinearQuad",
        31 => "QuadraticLinearWedge",
        32 => "BiquadraticQuadraticWedge",
        33 => "BiquadraticQuadraticHexahedron",
        34 => "BiquadraticTriangle",
        42 => "Polyhedron",
        other => return format!("type {other}"),
    };
    n.to_string()
}

// ---------------- statistics ----------------

#[derive(Debug, Clone, Copy)]
struct Stat {
    min: f64,
    max: f64,
    mean: f64,
    std: f64,
    nan: usize,
    n: usize,
}

fn stat(vals: impl Iterator<Item = f64>) -> Stat {
    let (mut min, mut max, mut sum, mut sq, mut n, mut nan) =
        (f64::INFINITY, f64::NEG_INFINITY, 0.0, 0.0, 0usize, 0usize);
    for v in vals {
        if !v.is_finite() {
            nan += 1;
            continue;
        }
        min = min.min(v);
        max = max.max(v);
        sum += v;
        sq += v * v;
        n += 1;
    }
    let mean = if n > 0 { sum / n as f64 } else { f64::NAN };
    let std = if n > 0 {
        (sq / n as f64 - mean * mean).max(0.0).sqrt()
    } else {
        f64::NAN
    };
    Stat {
        min,
        max,
        mean,
        std,
        nan,
        n,
    }
}

fn num(v: f64) -> Value {
    if v.is_finite() {
        json!(r(v))
    } else {
        Value::Null
    }
}

impl Stat {
    fn json(&self) -> Value {
        json!({"min": num(self.min), "max": num(self.max), "mean": num(self.mean), "std": num(self.std), "count": self.n, "non_finite": self.nan})
    }
}

fn field_summary(f: &Field, assoc: Assoc, expected: usize, full: bool) -> Value {
    let t = f.tuples();
    let mag = stat((0..t).map(|i| f.scalar(i, None)));
    let mut o = json!({"name": f.name, "association": assoc.as_str(), "components": f.ncomp, "tuples": t,
        "min": num(mag.min), "max": num(mag.max)});
    if f.ncomp > 1 {
        o["range_of"] = json!("magnitude");
    }
    if t != expected {
        o["note"] = json!(format!("{t} tuples for {expected} {}s", assoc.as_str()));
    }
    if full {
        o["stats"] = mag.json();
        if f.ncomp > 1 {
            o["components_stats"] = Value::Array(
                (0..f.ncomp)
                    .map(|c| stat((0..t).map(|i| f.scalar(i, Some(c)))).json())
                    .collect(),
            );
        }
    }
    o
}

// ---------------- colour ----------------

const VIRIDIS: [[f32; 3]; 9] = [
    [0.267, 0.005, 0.329],
    [0.278, 0.175, 0.483],
    [0.231, 0.322, 0.546],
    [0.173, 0.449, 0.558],
    [0.128, 0.567, 0.551],
    [0.153, 0.680, 0.506],
    [0.362, 0.786, 0.388],
    [0.678, 0.864, 0.190],
    [0.993, 0.906, 0.144],
];

fn viridis(t: f64) -> [f32; 3] {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    } as f32
        * 8.0;
    let i = (t.floor() as usize).min(7);
    let f = t - i as f32;
    let (a, b) = (VIRIDIS[i], VIRIDIS[i + 1]);
    [
        a[0] + (b[0] - a[0]) * f,
        a[1] + (b[1] - a[1]) * f,
        a[2] + (b[2] - a[2]) * f,
    ]
}

fn hex3(c: [f32; 3]) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
}

const BANDS: usize = 64;

struct Colouring<'a> {
    field: &'a Field,
    assoc: Assoc,
    comp: Option<usize>,
    range: (f64, f64),
}

/// Surface meshes for `formats::mesh`: one mesh per colour band (or one grey mesh without a field).
fn surface_meshes(
    g: &Grid,
    faces: &[(Vec<u32>, usize)],
    col: Option<&Colouring>,
) -> Vec<formats::mesh::Mesh> {
    let mut bands: Vec<Vec<u32>> = vec![Vec::new(); BANDS + 1];
    for (poly, cell) in faces {
        let band = match col {
            None => 0,
            Some(c) => {
                let v = match c.assoc {
                    Assoc::Cell => {
                        if *cell < c.field.tuples() {
                            c.field.scalar(*cell, c.comp)
                        } else {
                            f64::NAN
                        }
                    }
                    Assoc::Point => {
                        let s: f64 = poly
                            .iter()
                            .map(|&p| {
                                if (p as usize) < c.field.tuples() {
                                    c.field.scalar(p as usize, c.comp)
                                } else {
                                    f64::NAN
                                }
                            })
                            .sum();
                        s / poly.len() as f64
                    }
                };
                if !v.is_finite() {
                    BANDS
                } else {
                    let span = (c.range.1 - c.range.0).max(f64::MIN_POSITIVE);
                    (((v - c.range.0) / span).clamp(0.0, 1.0) * (BANDS - 1) as f64).round() as usize
                }
            }
        };
        for i in 1..poly.len().saturating_sub(1) {
            bands[band].extend([poly[0], poly[i], poly[i + 1]]);
        }
    }
    let positions: Vec<[f32; 3]> = g.points.iter().map(|p| p.map(|v| v as f32)).collect();
    bands
        .into_iter()
        .enumerate()
        .filter(|(_, idx)| !idx.is_empty())
        .map(|(b, idx)| {
            let color = match (col, b) {
                (None, _) => [0.72, 0.75, 0.80, 1.0],
                (Some(_), b) if b == BANDS => [0.6, 0.6, 0.6, 1.0],
                (Some(_), b) => {
                    let c = viridis(b as f64 / (BANDS - 1) as f64);
                    [c[0], c[1], c[2], 1.0]
                }
            };
            // Compact the vertex set per band.
            let mut remap: HashMap<u32, u32> = HashMap::new();
            let mut pos = Vec::new();
            let indices = idx
                .into_iter()
                .map(|i| {
                    *remap.entry(i).or_insert_with(|| {
                        pos.push(positions[i as usize]);
                        pos.len() as u32 - 1
                    })
                })
                .collect();
            formats::mesh::Mesh {
                name: format!("band {b}"),
                positions: pos,
                normals: None,
                indices,
                color: Some(color),
            }
        })
        .collect()
}

fn fmt_num(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if !(1e-3..1e5).contains(&a) {
        format!("{v:.3e}")
    } else {
        // Four significant digits.
        let digits = (3 - a.log10().floor() as i32).max(0) as usize;
        format!("{v:.digits$}")
    }
}

/// Draws a mesh render with a viridis colour bar beside it into one PNG.
fn with_colour_bar(
    mesh_png: &Path,
    out: &Path,
    label: &str,
    range: (f64, f64),
    width: u32,
) -> Result<(), FmtError> {
    let bytes = std::fs::read(mesh_png)?;
    let (w, h) = png_dims(&bytes)?;
    let bar_w = 340u32;
    let total_w = w + bar_w;
    let total_h = h.max(500);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let mut stops = String::new();
    for i in 0..=16 {
        let t = i as f64 / 16.0;
        // Offsets must increase: top of the bar (offset 0) is the maximum.
        stops.push_str(&format!(
            r#"<stop offset="{t}" stop-color="{}"/>"#,
            hex3(viridis(1.0 - t))
        ));
    }
    let (bx, by, bh) = (w + 40, total_h / 2 - total_h * 3 / 10, total_h * 3 / 5);
    let mut ticks = String::new();
    for i in 0..=4 {
        let t = i as f64 / 4.0;
        let y = by as f64 + bh as f64 * (1.0 - t);
        let v = range.0 + (range.1 - range.0) * t;
        ticks.push_str(&format!(
            r##"<line x1="{x0}" y1="{y}" x2="{x1}" y2="{y}" stroke="#333" stroke-width="2"/><text x="{tx}" y="{ty}" font-size="26" font-family="Helvetica, Arial, sans-serif" fill="#222">{v}</text>"##,
            x0 = bx + 40,
            x1 = bx + 50,
            tx = bx + 58,
            ty = y + 9.0,
            v = xml_escape(&fmt_num(v))
        ));
    }
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{total_w}" height="{total_h}" viewBox="0 0 {total_w} {total_h}">
<rect width="100%" height="100%" fill="#ffffff"/>
<image x="0" y="{iy}" width="{w}" height="{h}" xlink:href="data:image/png;base64,{b64}"/>
<defs><linearGradient id="vir" x1="0" y1="0" x2="0" y2="1">{stops}</linearGradient></defs>
<text x="{bx}" y="{ly}" font-size="24" font-weight="bold" font-family="Helvetica, Arial, sans-serif" fill="#222">{label}</text>
<rect x="{bx}" y="{by}" width="40" height="{bh}" fill="url(#vir)" stroke="#333" stroke-width="2"/>
{ticks}
</svg>"##,
        iy = (total_h - h) / 2,
        ly = by.saturating_sub(24),
        label = xml_escape(&label.chars().take(28).collect::<String>()),
    );
    formats::render::svg_to_png(&svg, out, width)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn png_dims(b: &[u8]) -> Result<(u32, u32), FmtError> {
    if b.len() < 24 || &b[1..4] != b"PNG" {
        return Err(FmtError::Other("render did not produce a PNG".into()));
    }
    Ok((
        u32::from_be_bytes([b[16], b[17], b[18], b[19]]),
        u32::from_be_bytes([b[20], b[21], b[22], b[23]]),
    ))
}

// ---------------- op helpers ----------------

fn width(args: &Value) -> u32 {
    args.get("width")
        .and_then(Value::as_u64)
        .map(|w| w.clamp(400, 4096) as u32)
        .unwrap_or(1600)
}

fn view(args: &Value) -> Result<String, FmtError> {
    let v = args.get("view").and_then(Value::as_str).unwrap_or("iso");
    if !["iso", "top", "front", "right"].contains(&v) {
        return Err(FmtError::Args(format!(
            "unknown view {v:?}; use iso, top, front or right"
        )));
    }
    Ok(v.to_string())
}

fn component(args: &Value, f: &Field) -> Result<Option<usize>, FmtError> {
    match args.get("component") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s == "magnitude" => Ok(None),
        Some(v) => {
            let c = v.as_u64().ok_or_else(|| {
                FmtError::Args("component must be an integer or \"magnitude\"".into())
            })? as usize;
            if c >= f.ncomp {
                return Err(FmtError::Args(format!(
                    "{} has {} components; component {c} is out of range",
                    f.name, f.ncomp
                )));
            }
            Ok(Some(c))
        }
    }
}

fn pick_field<'a>(g: &'a Grid, args: &Value) -> Result<Option<(&'a Field, Assoc)>, FmtError> {
    match args.get("field").and_then(Value::as_str) {
        Some(n) => g.field(n).map(Some).ok_or_else(|| {
            let names: Vec<&str> = g
                .point_fields
                .iter()
                .chain(&g.cell_fields)
                .map(|f| f.name.as_str())
                .collect();
            FmtError::Args(format!("no field {n:?}; fields: {names:?}"))
        }),
        None => Ok(g.default_field()),
    }
}

fn field_range(f: &Field, comp: Option<usize>) -> (f64, f64) {
    let s = stat((0..f.tuples()).map(|i| f.scalar(i, comp)));
    if s.n == 0 { (0.0, 1.0) } else { (s.min, s.max) }
}

fn explicit_range(args: &Value) -> Result<Option<(f64, f64)>, FmtError> {
    match args.get("range") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.len() == 2 => {
            let (lo, hi) = (a[0].as_f64(), a[1].as_f64());
            match (lo, hi) {
                (Some(lo), Some(hi)) if lo < hi => Ok(Some((lo, hi))),
                _ => Err(FmtError::Args(
                    "range must be [min, max] with min < max".into(),
                )),
            }
        }
        _ => Err(FmtError::Args("range must be [min, max]".into())),
    }
}

/// Renders `g` coloured by the chosen field; returns (png path, field label, range, mesh triangles).
fn render_one(
    ctx: &Ctx,
    g: &Grid,
    args: &Value,
    stem: &str,
    frame: Option<([f32; 3], [f32; 3])>,
    range_override: Option<(f64, f64)>,
) -> Result<(std::path::PathBuf, Option<Value>), FmtError> {
    let faces = g.surface(ctx)?;
    if faces.is_empty() {
        return Err(FmtError::Unsupported(format!(
            "{} has no surface cells to render (points/lines only)",
            g.kind
        )));
    }
    let picked = pick_field(g, args)?;
    let colouring = match picked {
        Some((f, assoc)) => {
            let comp = component(args, f)?;
            let range = range_override
                .or(explicit_range(args)?)
                .unwrap_or_else(|| field_range(f, comp));
            Some(Colouring {
                field: f,
                assoc,
                comp,
                range,
            })
        }
        None => None,
    };
    let meshes = surface_meshes(g, &faces, colouring.as_ref());
    let w = width(args);
    let v = view(args)?;
    let out = ctx.out_path(stem, "png");
    let mut info = None;
    match &colouring {
        Some(c) => {
            let tmp = ctx.out_path(&format!("{stem}-mesh"), "png");
            formats::mesh::render_png_framed(
                &meshes,
                &tmp,
                &v,
                w.saturating_sub(300).max(300),
                frame,
            )?;
            let label = match c.comp {
                Some(k) => format!("{}[{k}]", c.field.name),
                None if c.field.ncomp > 1 => format!("{} (magnitude)", c.field.name),
                None => c.field.name.clone(),
            };
            let res = with_colour_bar(&tmp, &out, &label, c.range, w);
            let _ = std::fs::remove_file(&tmp);
            res?;
            info = Some(
                json!({"field": c.field.name, "association": c.assoc.as_str(),
                "component": c.comp.map(|k| json!(k)).unwrap_or(json!("magnitude")), "range": [num(c.range.0), num(c.range.1)],
                "colormap": "viridis", "bands": BANDS}),
            );
        }
        None => formats::mesh::render_png_framed(&meshes, &out, &v, w, frame)?,
    }
    Ok((out, info))
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("vtk")
        .to_string()
}

fn surface_triangles(g: &Grid, ctx: &Ctx) -> Result<Vec<[u32; 3]>, FmtError> {
    let mut tris = Vec::new();
    for (poly, _) in g.surface(ctx)? {
        for i in 1..poly.len().saturating_sub(1) {
            tris.push([poly[0], poly[i], poly[i + 1]]);
        }
    }
    Ok(tris)
}

fn bounds_json(b: Option<([f64; 3], [f64; 3])>) -> Value {
    match b {
        Some((lo, hi)) => json!({"min": lo.map(r), "max": hi.map(r)}),
        None => Value::Null,
    }
}

fn field_list(g: &Grid, full: bool, filter: Option<&str>) -> Vec<Value> {
    let n = g.points.len();
    let c = g.num_cells();
    g.point_fields
        .iter()
        .map(|f| (f, Assoc::Point, n))
        .chain(g.cell_fields.iter().map(|f| (f, Assoc::Cell, c)))
        .filter(|(f, _, _)| filter.is_none_or(|n| f.name == n))
        .map(|(f, a, e)| field_summary(f, a, e, full))
        .collect()
}

fn field_props() -> Value {
    json!({
        "field": {"type": "string", "description": "Point or cell data array to colour by / report (point data wins on a name clash). Default: the first point array, else the first cell array."},
        "component": {"description": "Component index of a multi-component field, or \"magnitude\" (default for vectors).",
            "oneOf": [{"type": "integer", "minimum": 0}, {"type": "string", "enum": ["magnitude"]}]},
    })
}

fn render_props() -> Value {
    json!({
        "view": {"type": "string", "enum": ["iso", "top", "front", "right"], "default": "iso", "description": "Camera (Z-up): top looks down -Z, front along +Y, right along -X."},
        "width": {"type": "integer", "minimum": 400, "maximum": 4096, "default": 1600, "description": "PNG width in pixels, colour bar included."},
        "range": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2,
            "description": "Colour scale [min, max]; default the field's own range (diff: the union of both files' ranges)."},
    })
}

fn obj(m: Value) -> Map<String, Value> {
    match m {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn schema(props: Vec<Value>) -> Value {
    let mut p = Map::new();
    for x in props {
        p.extend(obj(x));
    }
    json!({"type": "object", "additionalProperties": false, "properties": p})
}

impl Format for VtkFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        let t = String::from_utf8_lossy(&head[..head.len().min(1024)]);
        if t.trim_start().starts_with("# vtk DataFile") {
            return 100;
        }
        if t.contains("<VTKFile") {
            return 100;
        }
        if INFO.extensions.contains(&ext.as_str()) {
            30
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => schema(vec![
                json!({"stats": {"type": "boolean", "default": false, "description": "Add mean/std and per-component statistics to every field."}}),
            ]),
            Op::Query => schema(vec![json!({
                "field": {"type": "string", "description": "Only this field (default: all fields)."},
                "point_id": {"type": "integer", "minimum": 0, "description": "Return every point field's value at this point id (and its coordinates)."},
                "cell_id": {"type": "integer", "minimum": 0, "description": "Return every cell field's value at this cell id (and its type and point ids)."},
            })]),
            Op::Render => schema(vec![
                field_props(),
                render_props(),
                json!({"glb": {"type": "boolean", "default": true, "description": "Also write the coloured surface as GLB."}}),
            ]),
            Op::Convert => schema(vec![
                field_props(),
                render_props(),
                json!({"to_note": {"type": "string", "description": "Targets: glb (surface coloured by the field), stl (boundary surface), csv (point fields, plus a second CSV of cell fields), png (render)."}}),
            ]),
            Op::Diff => schema(vec![
                field_props(),
                render_props(),
                json!({"images": {"type": "boolean", "default": true, "description": "Write before/after PNGs with one camera extent and one colour scale."}}),
            ]),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let g = load(path, ctx)?;
        let full = args.get("stats").and_then(Value::as_bool).unwrap_or(false);
        let mut fields = field_list(&g, full, None);
        let truncated = fields.len() > ctx.max_rows;
        fields.truncate(ctx.max_rows);
        let mut s = json!({
            "format": "vtk",
            "file": path.display().to_string(),
            "file_bytes": std::fs::metadata(path)?.len(),
            "dataset": g.kind,
            "version": g.version,
            "title": g.title,
            "pieces": g.pieces,
            "points": g.points.len(),
            "cells": g.num_cells(),
            "cell_types": g.cell_types(),
            "bounds": bounds_json(g.bounds()),
            "point_data": g.point_fields.len(),
            "cell_data": g.cell_fields.len(),
            "fields": fields,
            "units": "as stored (VTK has no unit metadata)",
        });
        if let Some(d) = g.dims {
            s["dimensions"] = json!(d);
        }
        Ok(OpResult {
            summary: s,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let g = load(path, ctx)?;
        let filter = args.get("field").and_then(Value::as_str);
        if let Some(n) = filter
            && g.field(n).is_none()
        {
            return Err(FmtError::Args(format!("no field {n:?}")));
        }
        let mut s = Map::new();
        s.insert("fields".into(), Value::Array(field_list(&g, true, filter)));
        if let Some(pid) = args.get("point_id").and_then(Value::as_u64) {
            let i = pid as usize;
            let p = g.points.get(i).ok_or_else(|| {
                FmtError::Args(format!("point_id {i} out of range (0..{})", g.points.len()))
            })?;
            let vals: Map<String, Value> = g
                .point_fields
                .iter()
                .filter(|f| filter.is_none_or(|n| f.name == n) && i < f.tuples())
                .map(|f| {
                    (
                        f.name.clone(),
                        json!(
                            f.values[i * f.ncomp..(i + 1) * f.ncomp]
                                .iter()
                                .map(|v| num(*v))
                                .collect::<Vec<_>>()
                        ),
                    )
                })
                .collect();
            s.insert(
                "point".into(),
                json!({"id": i, "position": p.map(r), "values": vals}),
            );
        }
        if let Some(cid) = args.get("cell_id").and_then(Value::as_u64) {
            let i = cid as usize;
            if i >= g.num_cells() {
                return Err(FmtError::Args(format!(
                    "cell_id {i} out of range (0..{})",
                    g.num_cells()
                )));
            }
            let vals: Map<String, Value> = g
                .cell_fields
                .iter()
                .filter(|f| filter.is_none_or(|n| f.name == n) && i < f.tuples())
                .map(|f| {
                    (
                        f.name.clone(),
                        json!(
                            f.values[i * f.ncomp..(i + 1) * f.ncomp]
                                .iter()
                                .map(|v| num(*v))
                                .collect::<Vec<_>>()
                        ),
                    )
                })
                .collect();
            let mut c = json!({"id": i, "values": vals});
            if let Some((t, ids)) = g.cells.get(i) {
                c["type"] = json!(type_name(*t));
                c["point_ids"] = json!(ids);
            }
            s.insert("cell".into(), c);
        }
        Ok(OpResult {
            summary: Value::Object(s),
            outputs: Vec::new(),
            truncated: false,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let g = load(path, ctx)?;
        let base = stem(path);
        let (png, info) = render_one(
            ctx,
            &g,
            args,
            &format!("{base}-{}", view(args)?),
            None,
            None,
        )?;
        let mut outputs = vec![Output::file(png).with_role(view(args)?)];
        if args.get("glb").and_then(Value::as_bool).unwrap_or(true) {
            outputs.push(Output::file(write_glb(ctx, &g, args, &base)?));
        }
        Ok(OpResult {
            summary: json!({"dataset": g.kind, "points": g.points.len(), "cells": g.num_cells(), "colouring": info,
                "bounds": bounds_json(g.bounds())}),
            outputs,
            truncated: false,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let to = to.trim_start_matches('.').to_ascii_lowercase();
        if to == "png" {
            let mut a = args.clone();
            if let Value::Object(m) = &mut a {
                m.insert("glb".into(), json!(false));
            }
            return self.render(ctx, path, &a);
        }
        let g = load(path, ctx)?;
        let base = stem(path);
        let outputs = match to.as_str() {
            "glb" => vec![Output::file(write_glb(ctx, &g, args, &base)?)],
            "stl" => {
                let tris = surface_triangles(&g, ctx)?;
                if tris.is_empty() {
                    return Err(FmtError::Unsupported("no surface cells to export".into()));
                }
                let part = crate::model::Part {
                    name: base.clone(),
                    positions: g.points.clone(),
                    triangles: tris,
                    ..Default::default()
                };
                let out = ctx.out_path(&base, "stl");
                crate::meshio::write_stl(
                    &crate::model::Scene {
                        parts: vec![part],
                        units: "unitless",
                    },
                    &out,
                )?;
                vec![Output::file(out)]
            }
            "csv" => {
                let mut outs = Vec::new();
                let pts = ctx.out_path(&format!("{base}-points"), "csv");
                write_fields_csv(
                    &pts,
                    "point_id",
                    g.points.len(),
                    Some(&g.points),
                    &g.point_fields,
                )?;
                outs.push(Output::file(pts).with_role("point-data"));
                if !g.cell_fields.is_empty() {
                    let cells = ctx.out_path(&format!("{base}-cells"), "csv");
                    write_fields_csv(&cells, "cell_id", g.num_cells(), None, &g.cell_fields)?;
                    outs.push(Output::file(cells).with_role("cell-data"));
                }
                outs
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "convert to {other}; targets: {:?}",
                    INFO.convert_to
                )));
            }
        };
        Ok(OpResult {
            summary: json!({"to": to, "paths": outputs.iter().map(|o| o.path.display().to_string()).collect::<Vec<_>>(),
                "points": g.points.len(), "cells": g.num_cells()}),
            outputs,
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let ga = load(a, ctx)?;
        let gb = load(b, ctx)?;
        let mut s = Map::new();
        s.insert(
            "dataset".into(),
            json!({"before": ga.kind, "after": gb.kind}),
        );
        s.insert("points".into(), json!({"before": ga.points.len(), "after": gb.points.len(), "delta": gb.points.len() as i64 - ga.points.len() as i64}));
        s.insert("cells".into(), json!({"before": ga.num_cells(), "after": gb.num_cells(), "delta": gb.num_cells() as i64 - ga.num_cells() as i64}));
        let (ta, tb) = (ga.cell_types(), gb.cell_types());
        let mut type_changes = Map::new();
        for k in ta.keys().chain(tb.keys()) {
            let (x, y) = (
                ta.get(k).copied().unwrap_or(0),
                tb.get(k).copied().unwrap_or(0),
            );
            if x != y {
                type_changes.insert(k.clone(), json!({"before": x, "after": y}));
            }
        }
        s.insert("cell_type_changes".into(), Value::Object(type_changes));
        s.insert(
            "bounds".into(),
            json!({"before": bounds_json(ga.bounds()), "after": bounds_json(gb.bounds())}),
        );
        let key = |g: &Grid| -> BTreeMap<(String, &'static str), Field> {
            g.point_fields
                .iter()
                .map(|f| ((f.name.clone(), "point"), f.clone()))
                .chain(
                    g.cell_fields
                        .iter()
                        .map(|f| ((f.name.clone(), "cell"), f.clone())),
                )
                .collect()
        };
        let (fa, fb) = (key(&ga), key(&gb));
        let added: Vec<String> = fb
            .keys()
            .filter(|k| !fa.contains_key(*k))
            .map(|(n, a)| format!("{a}:{n}"))
            .collect();
        let removed: Vec<String> = fa
            .keys()
            .filter(|k| !fb.contains_key(*k))
            .map(|(n, a)| format!("{a}:{n}"))
            .collect();
        let mut changed = Vec::new();
        for (k, x) in &fa {
            let Some(y) = fb.get(k) else { continue };
            let (sx, sy) = (
                stat((0..x.tuples()).map(|i| x.scalar(i, None))),
                stat((0..y.tuples()).map(|i| y.scalar(i, None))),
            );
            let d = |p: f64, q: f64| {
                if p.is_finite() && q.is_finite() {
                    num(q - p)
                } else {
                    Value::Null
                }
            };
            let mut o = json!({"field": k.0, "association": k.1, "components": {"before": x.ncomp, "after": y.ncomp},
                "before": sx.json(), "after": sy.json(),
                "delta": {"min": d(sx.min, sy.min), "max": d(sx.max, sy.max), "mean": d(sx.mean, sy.mean), "std": d(sx.std, sy.std)}});
            // Same topology: largest per-tuple change.
            if x.values.len() == y.values.len() && x.ncomp == y.ncomp {
                let n = x.tuples();
                let (mut worst, mut at) = (0.0f64, None);
                for i in 0..n {
                    let dv = (y.scalar(i, None) - x.scalar(i, None)).abs();
                    if dv > worst {
                        worst = dv;
                        at = Some(i);
                    }
                }
                o["max_abs_change"] = json!({"value": num(worst), "at_id": at});
                o["identical"] = json!(x.values == y.values);
            }
            changed.push(o);
        }
        s.insert("fields_added".into(), json!(added));
        s.insert("fields_removed".into(), json!(removed));
        s.insert("fields".into(), Value::Array(changed));

        let mut outputs = Vec::new();
        if args.get("images").and_then(Value::as_bool).unwrap_or(true) {
            let (la, ha) = ga.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
            let (lb, hb) = gb.bounds().unwrap_or((la, ha));
            let lo = [0, 1, 2].map(|i| la[i].min(lb[i]) as f32);
            let hi = [0, 1, 2].map(|i| ha[i].max(hb[i]) as f32);
            // One colour scale: the union of both files' ranges of the chosen field.
            let name = match args.get("field").and_then(Value::as_str) {
                Some(n) => Some(n.to_string()),
                None => ga
                    .default_field()
                    .map(|(f, _)| f.name.clone())
                    .filter(|n| gb.field(n).is_some()),
            };
            let mut a2 = args.clone();
            let mut range = explicit_range(args)?;
            if let Some(n) = &name {
                if let Value::Object(m) = &mut a2 {
                    m.insert("field".into(), json!(n));
                }
                if range.is_none()
                    && let (Some((x, _)), Some((y, _))) = (ga.field(n), gb.field(n))
                {
                    let (cx, cy) = (component(args, x)?, component(args, y)?);
                    let (rx, ry) = (field_range(x, cx), field_range(y, cy));
                    range = Some((rx.0.min(ry.0), rx.1.max(ry.1)));
                }
            }
            for (role, g, p) in [("before", &ga, a), ("after", &gb, b)] {
                let (png, info) = render_one(
                    ctx,
                    g,
                    &a2,
                    &format!("{}-{role}", stem(p)),
                    Some((lo, hi)),
                    range,
                )?;
                outputs.push(Output::file(png).with_role(role));
                if role == "before" {
                    s.insert("colouring".into(), info.unwrap_or(Value::Null));
                }
            }
        }
        Ok(OpResult {
            summary: Value::Object(s),
            outputs,
            truncated: false,
        })
    }
}

fn write_glb(
    ctx: &Ctx,
    g: &Grid,
    args: &Value,
    base: &str,
) -> Result<std::path::PathBuf, FmtError> {
    let faces = g.surface(ctx)?;
    if faces.is_empty() {
        return Err(FmtError::Unsupported("no surface cells to export".into()));
    }
    let picked = pick_field(g, args)?;
    let colouring = match picked {
        Some((f, assoc)) => {
            let comp = component(args, f)?;
            let range = explicit_range(args)?.unwrap_or_else(|| field_range(f, comp));
            Some(Colouring {
                field: f,
                assoc,
                comp,
                range,
            })
        }
        None => None,
    };
    let meshes = surface_meshes(g, &faces, colouring.as_ref());
    let out = ctx.out_path(base, "glb");
    formats::mesh::write_glb(&meshes, &out)?;
    Ok(out)
}

fn write_fields_csv(
    out: &Path,
    id: &str,
    n: usize,
    points: Option<&[[f64; 3]]>,
    fields: &[Field],
) -> Result<(), FmtError> {
    let mut headers = vec![id.to_string()];
    if points.is_some() {
        headers.extend(["x", "y", "z"].map(String::from));
    }
    for f in fields {
        if f.ncomp == 1 {
            headers.push(f.name.clone());
        } else {
            headers.extend((0..f.ncomp).map(|c| format!("{}[{c}]", f.name)));
        }
    }
    let rows: Vec<Vec<String>> = (0..n)
        .map(|i| {
            let mut row = vec![i.to_string()];
            if let Some(p) = points {
                row.extend(p[i].iter().map(|v| v.to_string()));
            }
            for f in fields {
                for c in 0..f.ncomp {
                    row.push(
                        f.values
                            .get(i * f.ncomp + c)
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                    );
                }
            }
            row
        })
        .collect();
    formats::table::write_csv(&headers, &rows, out)
}
