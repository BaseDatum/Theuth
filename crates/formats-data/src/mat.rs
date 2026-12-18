//! MATLAB MAT-files (Level 5 v6/v7, and HDF5-based v7.3) through matio-rs 2 (pure Rust). Variables are loaded whole
//! (as MATLAB does) and exposed column-major → row-major, so `shape` reads like MATLAB's `size()` and slices index
//! `[row, col, ...]`. Structs and cells become groups: `/s/field`, `/s(2)/field`, `/c{3}`.

use std::path::Path;

use formats::FmtError;
use matio_rs::pure::{Data, MatFile, Value as MValue};
use serde_json::{Map, Value, json};

use crate::arrays::{ArrayStore, DimSel, Node, Readable, SlabData, slice_mem};
use crate::util::perr;

const MAX_CHILDREN: usize = 1000;
const MAX_DENSE_SPARSE: usize = 4_000_000;

enum Payload {
    Num(Vec<f64>),
    Str(Vec<String>),
    None,
}

pub(crate) struct MatStore {
    nodes: Vec<Node>,
    data: Vec<Payload>,
    header: String,
    version: String,
    size: u64,
}

/// Column-major (MATLAB) to row-major order for `dims`.
fn cm_to_rm<T: Clone>(data: &[T], dims: &[usize]) -> Vec<T> {
    let n: usize = dims.iter().product();
    if dims.len() < 2 || n != data.len() {
        return data.to_vec();
    }
    let nd = dims.len();
    let mut idx = vec![0usize; nd];
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut cm = 0usize;
        for d in (0..nd).rev() {
            cm = cm * dims[d] + idx[d];
        }
        out.push(data[cm].clone());
        for d in (0..nd).rev() {
            idx[d] += 1;
            if idx[d] < dims[d] {
                break;
            }
            idx[d] = 0;
        }
    }
    out
}

fn data_f64(d: &Data) -> Vec<f64> {
    match d {
        Data::Double(v) => v.clone(),
        Data::Single(v) => v.iter().map(|x| *x as f64).collect(),
        Data::Int8(v) => v.iter().map(|x| *x as f64).collect(),
        Data::UInt8(v) => v.iter().map(|x| *x as f64).collect(),
        Data::Int16(v) => v.iter().map(|x| *x as f64).collect(),
        Data::UInt16(v) => v.iter().map(|x| *x as f64).collect(),
        Data::Int32(v) => v.iter().map(|x| *x as f64).collect(),
        Data::UInt32(v) => v.iter().map(|x| *x as f64).collect(),
        Data::Int64(v) => v.iter().map(|x| *x as f64).collect(),
        Data::UInt64(v) => v.iter().map(|x| *x as f64).collect(),
    }
}

fn shape_of(dims: &[usize]) -> Vec<u64> {
    dims.iter().map(|d| *d as u64).collect()
}

fn dim_names(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| match i {
            0 => "row".to_string(),
            1 => "col".to_string(),
            k => format!("dim{}", k + 1),
        })
        .collect()
}

fn leaf(
    path: String,
    dtype: String,
    dims: &[usize],
    readable: Readable,
    attrs: Map<String, Value>,
    note: Option<String>,
) -> Node {
    Node {
        path,
        group: false,
        dtype,
        shape: shape_of(dims),
        dims: dim_names(dims.len()),
        attrs,
        readable,
        note,
    }
}

fn walk(path: String, v: &MValue, nodes: &mut Vec<Node>, data: &mut Vec<Payload>) {
    match v {
        MValue::Numeric(n) => {
            let mut attrs = Map::new();
            attrs.insert("class".into(), n.class().to_string().into());
            if n.is_logical() {
                attrs.insert("logical".into(), true.into());
            }
            let note = n
                .is_complex()
                .then(|| "complex: values are the real part".to_string());
            if n.is_complex() {
                attrs.insert("complex".into(), true.into());
            }
            nodes.push(leaf(
                path,
                if n.is_logical() {
                    "logical".into()
                } else {
                    n.class().to_string()
                },
                n.dims(),
                Readable::Num,
                attrs,
                note,
            ));
            data.push(Payload::Num(cm_to_rm(&data_f64(n.real()), n.dims())));
        }
        MValue::Char(c) => {
            let rows = c.rows().unwrap_or_default();
            let dims = [rows.len()];
            nodes.push(leaf(
                path,
                "char".into(),
                &dims,
                Readable::Str,
                Map::new(),
                None,
            ));
            data.push(Payload::Str(rows));
        }
        MValue::String(s) => {
            let strs: Vec<String> = s
                .strings()
                .iter()
                .map(|x| x.clone().unwrap_or_default())
                .collect();
            nodes.push(leaf(
                path,
                "string".into(),
                s.dims(),
                Readable::Str,
                Map::new(),
                None,
            ));
            data.push(Payload::Str(cm_to_rm(&strs, s.dims())));
        }
        MValue::DateTime(t) => {
            nodes.push(leaf(
                path,
                "datetime (ms since 1970-01-01)".into(),
                t.dims(),
                Readable::Num,
                Map::new(),
                None,
            ));
            data.push(Payload::Num(cm_to_rm(t.millis(), t.dims())));
        }
        MValue::Sparse(s) => {
            let mut attrs = Map::new();
            attrs.insert("nnz".into(), s.nnz().into());
            attrs.insert("sparse".into(), true.into());
            let dense_ok = s.nrows() * s.ncols() <= MAX_DENSE_SPARSE;
            let note = (!dense_ok)
                .then(|| format!("sparse {}x{} too large to densify", s.nrows(), s.ncols()));
            nodes.push(leaf(
                path,
                "sparse double".into(),
                s.dims(),
                if dense_ok {
                    Readable::Num
                } else {
                    Readable::No
                },
                attrs,
                note,
            ));
            data.push(if dense_ok {
                Payload::Num(cm_to_rm(&s.to_dense(), s.dims()))
            } else {
                Payload::None
            });
        }
        MValue::Cell(c) => {
            let mut attrs = Map::new();
            attrs.insert("class".into(), "cell".into());
            attrs.insert("size".into(), json!(c.dims()));
            nodes.push(Node::group(path.clone(), attrs));
            data.push(Payload::None);
            for (i, x) in c.cells().iter().enumerate().take(MAX_CHILDREN) {
                walk(format!("{path}{{{}}}", i + 1), x, nodes, data);
            }
        }
        MValue::Struct(s) => {
            let mut attrs = Map::new();
            attrs.insert("class".into(), "struct".into());
            attrs.insert("size".into(), json!(s.dims()));
            attrs.insert("fields".into(), json!(s.fields()));
            nodes.push(Node::group(path.clone(), attrs));
            data.push(Payload::None);
            for i in 0..s.len().min(MAX_CHILDREN) {
                let base = if s.len() == 1 {
                    path.clone()
                } else {
                    format!("{path}({})", i + 1)
                };
                if s.len() > 1 {
                    nodes.push(Node::group(base.clone(), Map::new()));
                    data.push(Payload::None);
                }
                for f in s.fields() {
                    if let Some(x) = s.get(i, f) {
                        walk(format!("{base}/{f}"), x, nodes, data);
                    }
                }
            }
        }
        MValue::Table(t) => {
            let mut attrs = Map::new();
            attrs.insert("class".into(), "table".into());
            attrs.insert("rows".into(), t.nrows().into());
            attrs.insert("columns".into(), json!(t.names()));
            if let Some(d) = t.description().filter(|d| !d.is_empty()) {
                attrs.insert("description".into(), d.into());
            }
            let units = t.units();
            nodes.push(Node::group(path.clone(), attrs));
            data.push(Payload::None);
            for (i, (name, col)) in t.names().iter().zip(t.columns()).enumerate() {
                let start = nodes.len();
                walk(format!("{path}/{name}"), col, nodes, data);
                if let (Some(u), Some(n)) =
                    (units.get(i).filter(|u| !u.is_empty()), nodes.get_mut(start))
                {
                    n.attrs.insert("units".into(), u.clone().into());
                }
            }
        }
        MValue::Unsupported { class, dims } => {
            nodes.push(leaf(
                path,
                class.to_string(),
                dims,
                Readable::No,
                Map::new(),
                Some(format!("MATLAB class {class} is not decoded")),
            ));
            data.push(Payload::None);
        }
    }
}

impl MatStore {
    pub fn open(path: &Path) -> Result<Self, FmtError> {
        let mf = MatFile::load(path).map_err(perr)?;
        let mut nodes = vec![Node::group("/".into(), Map::new())];
        let mut data = vec![Payload::None];
        for (name, v) in mf.iter() {
            walk(format!("/{name}"), v, &mut nodes, &mut data);
        }
        Ok(MatStore {
            nodes,
            data,
            header: mf.header().trim_end().to_string(),
            version: format!("{:?}", mf.file_version()),
            size: crate::util::file_size(path),
        })
    }
}

impl ArrayStore for MatStore {
    fn meta(&self) -> Value {
        json!({"format": "mat", "version": self.version, "header": self.header, "file_bytes": self.size,
            "variables": self.nodes.iter().filter(|n| n.path.matches('/').count() == 1 && n.path != "/").count()})
    }

    fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    fn read(&self, node: &Node, sel: &[DimSel]) -> Result<SlabData, FmtError> {
        let i = self
            .nodes
            .iter()
            .position(|n| n.path == node.path)
            .ok_or_else(|| FmtError::Args(format!("no variable {}", node.path)))?;
        match &self.data[i] {
            Payload::Num(v) => Ok(SlabData::Num(slice_mem(v, &node.shape, sel))),
            Payload::Str(v) => Ok(SlabData::Str(slice_mem(v, &node.shape, sel))),
            Payload::None => Err(FmtError::Unsupported(format!(
                "{} ({}) has no array data",
                node.path, node.dtype
            ))),
        }
    }
}
