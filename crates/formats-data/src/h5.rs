//! HDF5 through hdf5-pure (pure Rust): group/dataset tree, attributes, hyperslab reads.

use std::path::Path;

use formats::FmtError;
use hdf5_pure::{AttrValue, DType, Dataset, File, Group};
use serde_json::{Map, Value, json};

use crate::arrays::{ArrayStore, DimSel, Node, Readable, SlabData, bbox, stride_gather};
use crate::util::{num, perr};

pub(crate) struct H5Store {
    file: File,
    nodes: Vec<Node>,
    size: u64,
}

/// Cap on objects listed (pathological files with millions of groups).
const MAX_NODES: usize = 50_000;

pub(crate) fn attr_json(v: &AttrValue) -> Value {
    fn arr<T: Copy + Into<f64>>(v: &[T]) -> Value {
        Value::Array(v.iter().take(64).map(|x| num((*x).into())).collect())
    }
    match v {
        AttrValue::F32(x) => num(*x as f64),
        AttrValue::F64(x) => num(*x),
        AttrValue::I8(x) => (*x).into(),
        AttrValue::I16(x) => (*x).into(),
        AttrValue::I32(x) => (*x).into(),
        AttrValue::I64(x) => (*x).into(),
        AttrValue::U8(x) => (*x).into(),
        AttrValue::U16(x) => (*x).into(),
        AttrValue::U32(x) => (*x).into(),
        AttrValue::U64(x) => (*x).into(),
        AttrValue::F32Array(v) => arr(v),
        AttrValue::F64Array(v) => arr(v),
        AttrValue::I8Array(v) => arr(v),
        AttrValue::I16Array(v) => arr(v),
        AttrValue::I32Array(v) => arr(v),
        AttrValue::I64Array(v) => Value::Array(v.iter().take(64).map(|x| (*x).into()).collect()),
        AttrValue::U8Array(v) => arr(v),
        AttrValue::U16Array(v) => arr(v),
        AttrValue::U32Array(v) => arr(v),
        AttrValue::U64Array(v) => Value::Array(v.iter().take(64).map(|x| (*x).into()).collect()),
        AttrValue::String(s) | AttrValue::AsciiString(s) => clip(s),
        AttrValue::StringArray(v) | AttrValue::AsciiStringArray(v) | AttrValue::VarLenAsciiCharArray(v) => {
            if v.len() == 1 { clip(&v[0]) } else { Value::Array(v.iter().take(64).map(|s| clip(s)).collect()) }
        }
        other => {
            let mut s = format!("{other:?}");
            s.truncate(200);
            Value::String(s)
        }
    }
}

fn clip(s: &str) -> Value {
    let s = s.trim_end_matches('\0');
    if s.len() > 1000 {
        let mut end = 1000;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        Value::String(format!("{}…", &s[..end]))
    } else {
        Value::String(s.to_string())
    }
}

fn attrs_map(r: Result<std::collections::HashMap<String, AttrValue>, hdf5_pure::Error>) -> Map<String, Value> {
    let mut v: Vec<(String, Value)> = match r {
        Ok(m) => m.iter().map(|(k, v)| (k.clone(), attr_json(v))).collect(),
        Err(e) => vec![("_error".into(), Value::String(e.to_string()))],
    };
    // Internal netCDF-4 / dimension-scale bookkeeping is noise to agents.
    v.retain(|(k, _)| !matches!(k.as_str(), "DIMENSION_LIST" | "REFERENCE_LIST" | "_Netcdf4Dimid" | "_Netcdf4Coordinates" | "_NCProperties"));
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.into_iter().collect()
}

fn readable(dt: &DType) -> Readable {
    match dt {
        DType::F32 | DType::F64 | DType::I8 | DType::I16 | DType::I32 | DType::I64 | DType::U8 | DType::U16 | DType::U32 | DType::U64 => {
            Readable::Num
        }
        DType::Enum(_) => Readable::Num,
        DType::String | DType::VariableLengthString => Readable::Str,
        _ => Readable::No,
    }
}

fn dataset_node(path: String, ds: &Dataset) -> Node {
    let shape = ds.shape().unwrap_or_default();
    let (dtype, readable, mut note) = match ds.dtype() {
        Ok(dt) => {
            let r = readable(&dt);
            let note = match &dt {
                DType::Compound(fields) => Some(format!(
                    "compound with fields: {}",
                    fields.iter().map(|(n, t)| format!("{n}:{t}")).collect::<Vec<_>>().join(", ")
                )),
                _ => None,
            };
            (dt.to_string(), r, note)
        }
        Err(e) => ("unknown".into(), Readable::No, Some(e.to_string())),
    };
    let mut attrs = attrs_map(ds.attrs());
    if let Ok(Some(c)) = ds.chunk_shape() {
        attrs.insert("_chunks".into(), json!(c));
    }
    if let Ok(f) = ds.filters()
        && !f.is_empty() {
            attrs.insert("_filters".into(), Value::Array(f.iter().map(|x| Value::String(format!("{x:?}"))).collect()));
        }
    if note.is_none() && readable == Readable::No {
        note = Some("not a numeric or string datatype".into());
    }
    let dims = (0..shape.len()).map(|i| format!("dim{i}")).collect();
    Node { path, group: false, dtype, shape, dims, attrs, readable, note }
}

fn walk(g: &Group, prefix: &str, out: &mut Vec<Node>) -> Result<(), FmtError> {
    let mut ds = g.datasets().map_err(perr)?;
    ds.sort();
    for name in ds {
        if out.len() >= MAX_NODES {
            return Ok(());
        }
        let path = format!("{prefix}/{name}");
        match g.dataset(&name) {
            Ok(d) => out.push(dataset_node(path, &d)),
            Err(e) => {
                let mut n = Node::group(path, Map::new());
                n.group = false;
                n.note = Some(format!("unreadable: {e}"));
                out.push(n);
            }
        }
    }
    let mut gs = g.groups().map_err(perr)?;
    gs.sort();
    for name in gs {
        if out.len() >= MAX_NODES {
            return Ok(());
        }
        let path = format!("{prefix}/{name}");
        let sub = g.group(&name).map_err(perr)?;
        out.push(Node::group(path.clone(), attrs_map(sub.attrs())));
        walk(&sub, &path, out)?;
    }
    Ok(())
}

impl H5Store {
    pub fn open(path: &Path) -> Result<Self, FmtError> {
        let file = File::open_streaming(path).map_err(perr)?;
        let root = file.root();
        let mut nodes = vec![Node::group("/".into(), attrs_map(root.attrs()))];
        walk(&root, "", &mut nodes)?;
        Ok(H5Store { file, nodes, size: crate::util::file_size(path) })
    }

    fn dataset(&self, node: &Node) -> Result<Dataset, FmtError> {
        self.file.dataset(node.path.trim_start_matches('/')).map_err(perr)
    }
}

impl ArrayStore for H5Store {
    fn meta(&self) -> Value {
        json!({
            "format": "hdf5",
            "file_bytes": self.size,
            "libver_bound": format!("{:?}", self.file.libver_bound()),
            "root_attrs": self.nodes[0].attrs,
        })
    }

    fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    fn read(&self, node: &Node, sel: &[DimSel]) -> Result<SlabData, FmtError> {
        let ds = self.dataset(node)?;
        let (start, count) = bbox(sel);
        let unit = sel.iter().all(|s| s.step == 1 || s.count <= 1);
        let scalar = node.shape.is_empty();
        match node.readable {
            Readable::Num => {
                let block = if scalar {
                    ds.read_f64().map_err(perr)?
                } else if count.contains(&0) {
                    vec![]
                } else {
                    ds.read_f64_region(&start, &count).map_err(perr)?
                };
                if unit || scalar {
                    Ok(SlabData::Num(block))
                } else {
                    Ok(SlabData::Num(stride_gather(&block, &count, &start, sel)))
                }
            }
            Readable::Str => {
                let block = if scalar || node.shape.len() == 1 && start == [0] && count == node.shape {
                    ds.read_string().map_err(perr)?
                } else if count.contains(&0) {
                    vec![]
                } else {
                    ds.read_string_region(&start, &count).map_err(perr)?
                };
                if unit || scalar {
                    Ok(SlabData::Str(block))
                } else {
                    Ok(SlabData::Str(stride_gather(&block, &count, &start, sel)))
                }
            }
            Readable::No => Err(FmtError::Unsupported(format!("{} ({}) is not numeric or text", node.path, node.dtype))),
        }
    }
}
