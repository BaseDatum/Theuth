//! Exodus II (netCDF classic, 64-bit offset and netCDF-4/HDF5) through netcdf-reader.

use std::path::Path;

use formats::{Ctx, FmtError};
use netcdf_reader::{NcAttrValue, NcFile, NcFormat, NcSliceInfo, NcSliceInfoElem};
use serde_json::{Value, json};

use crate::model::{Block, Field, Loc, Mesh, Reader, Set, SetVar, Shape, Sim, Var};

fn perr(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(format!("exodus: {e}"))
}

/// Map an Exodus element type (+ nodes per element, spatial dim) to a linear shape.
pub fn exo_shape(etype: &str, npe: usize, dim: usize) -> Shape {
    let t = etype.trim().to_ascii_uppercase();
    if t.starts_with("TET") {
        Shape::Tet
    } else if t.starts_with("HEX") {
        Shape::Hex
    } else if t.starts_with("WEDGE") || t.starts_with("PENTA") {
        Shape::Wedge
    } else if t.starts_with("PYR") {
        Shape::Pyramid
    } else if t.starts_with("TRI") || t == "SHELL3" || t == "SHELL6" {
        Shape::Tri
    } else if t.starts_with("QUAD") || t.starts_with("SHELL") {
        Shape::Quad
    } else if t.starts_with("BAR")
        || t.starts_with("BEAM")
        || t.starts_with("TRUSS")
        || t.starts_with("EDGE")
        || t.starts_with("ROD")
    {
        Shape::Line
    } else if t.starts_with("SPHERE")
        || t.starts_with("CIRCLE")
        || t.starts_with("POINT")
        || t == "NODE"
    {
        Shape::Vertex
    } else if t.starts_with("NSIDED") {
        Shape::Polygon
    } else {
        match (npe, dim) {
            (1, _) => Shape::Vertex,
            (2, _) => Shape::Line,
            (3, _) => Shape::Tri,
            (4, 2) => Shape::Quad,
            (4, _) => Shape::Tet,
            (5, _) => Shape::Pyramid,
            (6, _) => Shape::Wedge,
            (8, 2) | (9, 2) => Shape::Quad,
            _ => Shape::Hex,
        }
    }
}

/// Exodus side numbering → local corner indices of the side.
fn side_nodes(shape: Shape, side: usize) -> Option<&'static [usize]> {
    let s: &[&[usize]] = match shape {
        Shape::Hex => &[
            &[0, 1, 5, 4],
            &[1, 2, 6, 5],
            &[2, 3, 7, 6],
            &[0, 4, 7, 3],
            &[0, 3, 2, 1],
            &[4, 5, 6, 7],
        ],
        Shape::Tet => &[&[0, 1, 3], &[1, 2, 3], &[0, 3, 2], &[0, 2, 1]],
        Shape::Wedge => &[
            &[0, 1, 4, 3],
            &[1, 2, 5, 4],
            &[0, 3, 5, 2],
            &[0, 2, 1],
            &[3, 4, 5],
        ],
        Shape::Pyramid => &[
            &[0, 1, 4],
            &[1, 2, 4],
            &[2, 3, 4],
            &[3, 0, 4],
            &[0, 3, 2, 1],
        ],
        Shape::Quad => &[&[0, 1], &[1, 2], &[2, 3], &[3, 0]],
        Shape::Tri => &[&[0, 1], &[1, 2], &[2, 0]],
        _ => return None,
    };
    s.get(side.checked_sub(1)?).copied()
}

pub struct ExoReader {
    file: NcFile,
    /// Per block: (1-based exodus block index, element count, global start).
    blocks: Vec<(usize, usize, usize)>,
    /// Per var: the exodus variable index (1-based) and kind.
    var_src: Vec<(usize, Loc)>,
    old_nodal: bool,
    /// Per set variable: netCDF variable names aligned with `SetVar::sets`.
    set_src: Vec<Vec<String>>,
}

fn dim_size(f: &NcFile, name: &str) -> usize {
    f.dimension(name).map(|d| d.size as usize).unwrap_or(0)
}

fn has_var(f: &NcFile, name: &str) -> bool {
    f.variable(name).is_ok()
}

fn names(f: &NcFile, var: &str) -> Vec<String> {
    f.read_variable_as_strings(var)
        .map(|v| {
            v.into_iter()
                .map(|s| s.trim_end_matches('\0').trim().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn ints(f: &NcFile, var: &str) -> Vec<i64> {
    f.read_variable_as_f64(var)
        .map(|a| a.iter().map(|&x| x as i64).collect())
        .unwrap_or_default()
}

fn f64s(f: &NcFile, var: &str) -> Result<Vec<f64>, FmtError> {
    Ok(f.read_variable_as_f64(var)
        .map_err(perr)?
        .iter()
        .copied()
        .collect())
}

fn attr_text(a: &NcAttrValue) -> Value {
    match a {
        NcAttrValue::Chars(s) => json!(s.trim_end_matches('\0')),
        NcAttrValue::Strings(s) => json!(s),
        NcAttrValue::Floats(v) if v.len() == 1 => json!(v[0]),
        NcAttrValue::Doubles(v) if v.len() == 1 => json!(v[0]),
        NcAttrValue::Ints(v) if v.len() == 1 => json!(v[0]),
        NcAttrValue::Shorts(v) if v.len() == 1 => json!(v[0]),
        other => {
            let mut s = format!("{other:?}");
            s.truncate(120);
            json!(s)
        }
    }
}

fn slice_step(step: usize, ndim: usize) -> NcSliceInfo {
    let mut sel = vec![NcSliceInfoElem::Index(step as u64)];
    for _ in 1..ndim {
        sel.push(NcSliceInfoElem::Slice {
            start: 0,
            end: u64::MAX,
            step: 1,
        });
    }
    NcSliceInfo { selections: sel }
}

pub fn open(path: &Path, ctx: &Ctx) -> Result<Sim, FmtError> {
    let f = NcFile::open(path).map_err(perr)?;
    let flavour = match f.format() {
        NcFormat::Classic => "netcdf-classic",
        NcFormat::Offset64 => "netcdf-64bit-offset",
        NcFormat::Cdf5 => "netcdf-cdf5",
        NcFormat::Nc4 => "netcdf4-hdf5",
        NcFormat::Nc4Classic => "netcdf4-classic-hdf5",
    };
    let dim = dim_size(&f, "num_dim").max(1);
    let nnodes = dim_size(&f, "num_nodes");
    if !has_var(&f, "coordx") && !has_var(&f, "coord") && nnodes > 0 {
        return Err(FmtError::Parse(
            "not an Exodus II file: netCDF without coordx/coord".into(),
        ));
    }
    let mut mesh = Mesh {
        dim,
        ..Default::default()
    };
    // Coordinates.
    let mut pts = vec![[0.0f64; 3]; nnodes];
    if has_var(&f, "coordx") {
        for (k, n) in ["coordx", "coordy", "coordz"]
            .iter()
            .enumerate()
            .take(dim.min(3))
        {
            if has_var(&f, n) {
                for (p, v) in pts.iter_mut().zip(f64s(&f, n)?) {
                    p[k] = v;
                }
            }
        }
    } else if nnodes > 0 {
        let c = f64s(&f, "coord")?;
        for k in 0..dim.min(3) {
            for (i, p) in pts.iter_mut().enumerate() {
                p[k] = c.get(k * nnodes + i).copied().unwrap_or(0.0);
            }
        }
    }
    mesh.points = pts;
    ctx.check_deadline()?;

    // Element blocks.
    let nblk = dim_size(&f, "num_el_blk");
    let blk_ids = ints(&f, "eb_prop1");
    let blk_names = names(&f, "eb_names");
    let mut blocks = Vec::new();
    mesh.offs.push(0);
    for b in 1..=nblk {
        let n = dim_size(&f, &format!("num_el_in_blk{b}"));
        let npe = dim_size(&f, &format!("num_nod_per_el{b}"));
        let cname = format!("connect{b}");
        let etype = f
            .variable(&cname)
            .ok()
            .and_then(|v| {
                v.attributes
                    .iter()
                    .find(|a| a.name == "elem_type")
                    .map(|a| attr_text(&a.value))
            })
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "NULL".into());
        let shape = exo_shape(&etype, npe, dim);
        let start = mesh.ncells();
        if n > 0 && npe > 0 && has_var(&f, &cname) {
            let conn = f.read_variable_as_f64(&cname).map_err(perr)?;
            let conn: Vec<f64> = conn.iter().copied().collect();
            let corners = if shape.corners() == 0 {
                npe
            } else {
                shape.corners().min(npe)
            };
            let mut tmp = Vec::with_capacity(corners);
            for e in 0..n {
                tmp.clear();
                for i in 0..corners {
                    tmp.push((conn[e * npe + i] as i64 - 1).max(0) as u32);
                }
                mesh.push_cell(shape, &tmp);
            }
        }
        let id = blk_ids.get(b - 1).copied().unwrap_or(b as i64);
        let name = blk_names
            .get(b - 1)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("block_{id}"));
        mesh.blocks.push(Block {
            name,
            id,
            etype,
            start,
            end: mesh.ncells(),
            zone: String::new(),
        });
        blocks.push((b, n, start));
        ctx.check_deadline()?;
    }

    // Node sets.
    let ns_ids = ints(&f, "ns_prop1");
    let ns_names = names(&f, "ns_names");
    for s in 1..=dim_size(&f, "num_node_sets") {
        let v = format!("node_ns{s}");
        let mut nodes: Vec<u32> = ints(&f, &v)
            .into_iter()
            .map(|x| (x - 1).max(0) as u32)
            .collect();
        nodes.sort_unstable();
        nodes.dedup();
        let id = ns_ids.get(s - 1).copied().unwrap_or(s as i64);
        let name = ns_names
            .get(s - 1)
            .filter(|n| !n.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("nodeset_{id}"));
        mesh.sets.push(Set {
            name,
            kind: "node_set".into(),
            id,
            nodes,
            ..Default::default()
        });
    }
    // Side sets.
    let ss_ids = ints(&f, "ss_prop1");
    let ss_names = names(&f, "ss_names");
    for s in 1..=dim_size(&f, "num_side_sets") {
        let elems = ints(&f, &format!("elem_ss{s}"));
        let sides = ints(&f, &format!("side_ss{s}"));
        let mut nodes = Vec::new();
        let mut cells = Vec::with_capacity(elems.len());
        let mut face_list = Vec::new();
        for (i, &e) in elems.iter().enumerate() {
            let c = (e - 1).max(0) as usize;
            if c >= mesh.ncells() {
                continue;
            }
            cells.push(c as u32);
            let cn = mesh.cell(c);
            if let Some(loc) = sides
                .get(i)
                .and_then(|&sd| side_nodes(mesh.shapes[c], sd as usize))
            {
                let f: Vec<u32> = loc.iter().filter_map(|&k| cn.get(k).copied()).collect();
                nodes.extend_from_slice(&f);
                if f.len() >= 3 {
                    face_list.push((f, c as u32));
                }
            }
        }
        nodes.sort_unstable();
        nodes.dedup();
        let id = ss_ids.get(s - 1).copied().unwrap_or(s as i64);
        let name = ss_names
            .get(s - 1)
            .filter(|n| !n.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("sideset_{id}"));
        mesh.sets.push(Set {
            name,
            kind: "side_set".into(),
            id,
            nodes,
            faces: elems.len(),
            cells,
            face_list,
            ..Default::default()
        });
    }

    // Time and variables.
    let nsteps = dim_size(&f, "time_step");
    let times = if nsteps > 0 && has_var(&f, "time_whole") {
        f64s(&f, "time_whole")?
    } else {
        (0..nsteps).map(|i| i as f64).collect()
    };
    let all_steps: Vec<usize> = (0..times.len()).collect();
    let mut vars = Vec::new();
    let mut var_src = Vec::new();
    for (j, n) in names(&f, "name_nod_var").into_iter().enumerate() {
        vars.push(Var {
            name: n,
            loc: Loc::Node,
            ncomp: 1,
            steps: all_steps.clone(),
            units: None,
            class: None,
        });
        var_src.push((j + 1, Loc::Node));
    }
    for (j, n) in names(&f, "name_elem_var").into_iter().enumerate() {
        vars.push(Var {
            name: n,
            loc: Loc::Cell,
            ncomp: 1,
            steps: all_steps.clone(),
            units: None,
            class: None,
        });
        var_src.push((j + 1, Loc::Cell));
    }
    let old_nodal = !has_var(&f, "vals_nod_var1") && has_var(&f, "vals_nod_var");
    let mut globals = Vec::new();
    let gnames = names(&f, "name_glo_var");
    if !gnames.is_empty() && has_var(&f, "vals_glo_var") {
        let g = f64s(&f, "vals_glo_var")?;
        let ng = gnames.len();
        for (k, n) in gnames.into_iter().enumerate() {
            globals.push((
                n,
                (0..times.len())
                    .map(|t| g.get(t * ng + k).copied().unwrap_or(f64::NAN))
                    .collect(),
            ));
        }
    }

    let mut attrs = serde_json::Map::new();
    for a in f.global_attributes().map_err(perr)? {
        attrs.insert(a.name.clone(), attr_text(&a.value));
    }
    let info_lines = names(&f, "info_records");
    let qa = names(&f, "qa_records");
    let meta = json!({
        "flavour": flavour,
        "title": attrs.get("title").cloned().unwrap_or(Value::Null),
        "global_attributes": attrs,
        "qa_records": qa.chunks(4).take(10).map(|c| c.join(" ")).collect::<Vec<_>>(),
        "info_records": info_lines.iter().take(20).collect::<Vec<_>>(),
        "node_set_vars": dim_size(&f, "num_nset_var"),
        "side_set_vars": dim_size(&f, "num_sset_var"),
        "has_node_num_map": has_var(&f, "node_num_map"),
        "has_elem_num_map": has_var(&f, "elem_num_map"),
    });
    // Node-set and side-set variables: (name, kind, sets where stored) and their netCDF names.
    let mut set_vars = Vec::new();
    let mut set_src = Vec::new();
    let nns = dim_size(&f, "num_node_sets");
    for (kind, names_v, prefix, short, set_base) in [
        ("node_set", "name_nset_var", "vals_nset_var", "ns", 0usize),
        ("side_set", "name_sset_var", "vals_sset_var", "ss", nns),
    ] {
        for (j, n) in names(&f, names_v).into_iter().enumerate() {
            let mut sets = Vec::new();
            let mut src = Vec::new();
            let count = if kind == "node_set" {
                nns
            } else {
                dim_size(&f, "num_side_sets")
            };
            for i in 1..=count {
                let v = format!("{prefix}{}{short}{i}", j + 1);
                if has_var(&f, &v) {
                    sets.push(set_base + i - 1);
                    src.push(v);
                }
            }
            set_vars.push(SetVar {
                name: n,
                kind: kind.into(),
                sets,
            });
            set_src.push(src);
        }
    }
    let reader = ExoReader {
        file: f,
        blocks,
        var_src,
        old_nodal,
        set_src,
    };
    Ok(Sim {
        format: "exodus",
        mesh,
        step_labels: times.iter().map(|t| format!("t={t}")).collect(),
        times,
        vars,
        globals,
        set_vars,
        meta,
        reader: Box::new(reader),
    })
}

impl Reader for ExoReader {
    fn read_set(
        &self,
        sim: &Sim,
        var: usize,
        set: usize,
        step: usize,
    ) -> Result<Vec<f64>, FmtError> {
        let sv = &sim.set_vars[var];
        let k = sv.sets.iter().position(|&s| s == set).ok_or_else(|| {
            FmtError::Args(format!(
                "set variable {} is not stored on set {}",
                sv.name,
                sim.mesh
                    .sets
                    .get(set)
                    .map(|s| s.name.as_str())
                    .unwrap_or("?")
            ))
        })?;
        let name = &self.set_src[var][k];
        Ok(self
            .file
            .read_variable_slice_as_f64(name, &slice_step(step, 2))
            .map_err(perr)?
            .iter()
            .copied()
            .collect())
    }

    fn read(&self, sim: &Sim, var: usize, step: usize, ctx: &Ctx) -> Result<Field, FmtError> {
        let (j, loc) = self.var_src[var];
        let f = &self.file;
        let data = match loc {
            Loc::Node => {
                let n = sim.mesh.points.len();
                if self.old_nodal {
                    let all = f
                        .read_variable_slice_as_f64(
                            "vals_nod_var",
                            &NcSliceInfo {
                                selections: vec![
                                    NcSliceInfoElem::Index(step as u64),
                                    NcSliceInfoElem::Index(j as u64 - 1),
                                    NcSliceInfoElem::Slice {
                                        start: 0,
                                        end: u64::MAX,
                                        step: 1,
                                    },
                                ],
                            },
                        )
                        .map_err(perr)?;
                    all.iter().copied().collect()
                } else {
                    let name = format!("vals_nod_var{j}");
                    let mut v: Vec<f64> = f
                        .read_variable_slice_as_f64(&name, &slice_step(step, 2))
                        .map_err(perr)?
                        .iter()
                        .copied()
                        .collect();
                    v.resize(n, f64::NAN);
                    v
                }
            }
            Loc::Cell => {
                let mut out = vec![f64::NAN; sim.mesh.ncells()];
                for &(b, n, start) in &self.blocks {
                    ctx.check_deadline()?;
                    let name = format!("vals_elem_var{j}eb{b}");
                    if n == 0 || f.variable(&name).is_err() {
                        continue;
                    }
                    let v = f
                        .read_variable_slice_as_f64(&name, &slice_step(step, 2))
                        .map_err(perr)?;
                    for (k, x) in v.iter().take(n).enumerate() {
                        if start + k < out.len() {
                            out[start + k] = *x;
                        }
                    }
                }
                out
            }
        };
        Ok(Field {
            ncomp: 1,
            data,
            patches: Default::default(),
        })
    }
}
