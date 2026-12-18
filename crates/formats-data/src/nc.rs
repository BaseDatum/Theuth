//! NetCDF classic (CDF-1/2/5) and NetCDF-4 through netcdf-reader (pure Rust). Values are CF-decoded:
//! `_FillValue`/`missing_value` become NaN and `scale_factor`/`add_offset` are applied.

use std::path::Path;

use formats::FmtError;
use netcdf_reader::{
    NcAttrValue, NcAttribute, NcFile, NcGroup, NcSliceInfo, NcSliceInfoElem, NcType, NcVariable,
};
use serde_json::{Map, Value, json};

use crate::arrays::{ArrayStore, DimSel, Node, Readable, SlabData, slice_mem};
use crate::util::{num, perr};

pub(crate) struct NcStore {
    file: NcFile,
    nodes: Vec<Node>,
    size: u64,
}

fn attr_json(v: &NcAttrValue) -> Value {
    fn one<T: Copy + Into<f64>>(v: &[T]) -> Value {
        if v.len() == 1 {
            num(v[0].into())
        } else {
            Value::Array(v.iter().take(64).map(|x| num((*x).into())).collect())
        }
    }
    match v {
        NcAttrValue::Bytes(x) => one(x),
        NcAttrValue::Chars(s) => {
            Value::String(s.trim_end_matches('\0').chars().take(1000).collect())
        }
        NcAttrValue::Shorts(x) => one(x),
        NcAttrValue::Ints(x) => one(x),
        NcAttrValue::Floats(x) => one(x),
        NcAttrValue::Doubles(x) => one(x),
        NcAttrValue::UBytes(x) => one(x),
        NcAttrValue::UShorts(x) => one(x),
        NcAttrValue::UInts(x) => one(x),
        NcAttrValue::Int64s(x) => {
            if x.len() == 1 {
                x[0].into()
            } else {
                Value::Array(x.iter().take(64).map(|v| (*v).into()).collect())
            }
        }
        NcAttrValue::UInt64s(x) => {
            if x.len() == 1 {
                x[0].into()
            } else {
                Value::Array(x.iter().take(64).map(|v| (*v).into()).collect())
            }
        }
        NcAttrValue::Strings(x) => {
            if x.len() == 1 {
                Value::String(x[0].clone())
            } else {
                Value::Array(
                    x.iter()
                        .take(64)
                        .map(|s| Value::String(s.clone()))
                        .collect(),
                )
            }
        }
        other => {
            let mut s = format!("{other:?}");
            s.truncate(200);
            Value::String(s)
        }
    }
}

fn attrs_map(a: &[NcAttribute]) -> Map<String, Value> {
    a.iter()
        .filter(|a| a.name != "_NCProperties")
        .map(|a| (a.name.clone(), attr_json(&a.value)))
        .collect()
}

fn type_name(t: &NcType) -> String {
    match t {
        NcType::Byte => "byte".into(),
        NcType::Char => "char".into(),
        NcType::Short => "short".into(),
        NcType::Int => "int".into(),
        NcType::Float => "float".into(),
        NcType::Double => "double".into(),
        NcType::UByte => "ubyte".into(),
        NcType::UShort => "ushort".into(),
        NcType::UInt => "uint".into(),
        NcType::Int64 => "int64".into(),
        NcType::UInt64 => "uint64".into(),
        NcType::String => "string".into(),
        other => {
            let mut s = format!("{other:?}");
            s.truncate(120);
            s
        }
    }
}

fn var_node(prefix: &str, v: &NcVariable) -> Node {
    let mut shape = v.shape();
    let mut dims: Vec<String> = v.dimensions().iter().map(|d| d.name.clone()).collect();
    let dtype = type_name(v.dtype());
    let readable = match v.dtype() {
        NcType::Char => {
            // The last dimension is the string length.
            shape.pop();
            dims.pop();
            Readable::Str
        }
        NcType::String => Readable::Str,
        NcType::Byte
        | NcType::Short
        | NcType::Int
        | NcType::Float
        | NcType::Double
        | NcType::UByte
        | NcType::UShort
        | NcType::UInt
        | NcType::Int64
        | NcType::UInt64 => Readable::Num,
        _ => Readable::No,
    };
    let mut attrs = attrs_map(v.attributes());
    let unlimited: Vec<&str> = v
        .dimensions()
        .iter()
        .filter(|d| d.is_unlimited)
        .map(|d| d.name.as_str())
        .collect();
    if !unlimited.is_empty() {
        attrs.insert("_unlimited_dims".into(), json!(unlimited));
    }
    let note = (readable == Readable::No)
        .then(|| "user-defined type (compound, enum, vlen or opaque)".to_string());
    Node {
        path: format!("{prefix}/{}", v.name()),
        group: false,
        dtype,
        shape,
        dims,
        attrs,
        readable,
        note,
    }
}

fn walk(g: &NcGroup, prefix: &str, out: &mut Vec<Node>) {
    for v in &g.variables {
        out.push(var_node(prefix, v));
    }
    for sub in &g.groups {
        let path = format!("{prefix}/{}", sub.name);
        out.push(Node::group(path.clone(), attrs_map(&sub.attributes)));
        walk(sub, &path, out);
    }
}

fn dims_json(g: &NcGroup) -> Value {
    Value::Array(
        g.dimensions
            .iter()
            .map(|d| json!({"name": d.name, "size": d.size, "unlimited": d.is_unlimited}))
            .collect(),
    )
}

impl NcStore {
    pub fn open(path: &Path) -> Result<Self, FmtError> {
        let file = NcFile::open(path).map_err(perr)?;
        let root = file.root_group().map_err(perr)?;
        let mut nodes = vec![Node::group("/".into(), attrs_map(&root.attributes))];
        walk(root, "", &mut nodes);
        Ok(NcStore {
            file,
            nodes,
            size: crate::util::file_size(path),
        })
    }

    fn var_name(node: &Node) -> &str {
        node.path.trim_start_matches('/')
    }
}

impl ArrayStore for NcStore {
    fn meta(&self) -> Value {
        let mut groups = Map::new();
        fn gdims(g: &NcGroup, prefix: &str, out: &mut Map<String, Value>) {
            if !g.dimensions.is_empty() {
                out.insert(
                    if prefix.is_empty() {
                        "/".into()
                    } else {
                        prefix.to_string()
                    },
                    dims_json(g),
                );
            }
            for s in &g.groups {
                gdims(s, &format!("{prefix}/{}", s.name), out);
            }
        }
        if let Ok(root) = self.file.root_group() {
            gdims(root, "", &mut groups);
        }
        json!({
            "format": format!("{:?}", self.file.format()).to_lowercase(),
            "file_bytes": self.size,
            "dimensions": groups,
            "global_attrs": self.nodes[0].attrs,
            "conventions": self.nodes[0].attrs.get("Conventions"),
        })
    }

    fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    fn read(&self, node: &Node, sel: &[DimSel]) -> Result<SlabData, FmtError> {
        let name = Self::var_name(node);
        match node.readable {
            Readable::Num => {
                if node.shape.is_empty() {
                    let a = self
                        .file
                        .read_variable_unpacked_masked(name)
                        .map_err(perr)?;
                    return Ok(SlabData::Num(a.iter().copied().collect()));
                }
                if sel.iter().any(|s| s.count == 0) {
                    return Ok(SlabData::Num(vec![]));
                }
                let info = NcSliceInfo {
                    selections: sel
                        .iter()
                        .map(|s| NcSliceInfoElem::Slice {
                            start: s.start,
                            end: s.last() + 1,
                            step: s.step,
                        })
                        .collect(),
                };
                let a = self
                    .file
                    .read_variable_slice_unpacked_masked(name, &info)
                    .map_err(perr)?;
                Ok(SlabData::Num(a.iter().copied().collect()))
            }
            Readable::Str => {
                let all = self.file.read_variable_as_strings(name).map_err(perr)?;
                let all: Vec<String> = all
                    .into_iter()
                    .map(|s| s.trim_end_matches('\0').to_string())
                    .collect();
                if node.shape.is_empty() {
                    return Ok(SlabData::Str(all.into_iter().take(1).collect()));
                }
                Ok(SlabData::Str(slice_mem(&all, &node.shape, sel)))
            }
            Readable::No | Readable::Compound => Err(FmtError::Unsupported(format!(
                "{} has a user-defined type ({})",
                node.path, node.dtype
            ))),
        }
    }

    fn coord(&self, node: &Node, dim: usize) -> Option<Vec<f64>> {
        let dname = node.dims.get(dim)?;
        let parent = node.path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        // Search the variable's group, then its ancestors.
        let mut scope = parent.to_string();
        loop {
            let cand = format!("{scope}/{dname}");
            if let Some(c) = self.nodes.iter().find(|n| {
                n.path == cand && !n.group && n.readable == Readable::Num && n.shape.len() == 1
            }) {
                if c.path == node.path {
                    return None;
                }
                let a = self
                    .file
                    .read_variable_unpacked_masked(Self::var_name(c))
                    .ok()?;
                return Some(a.iter().copied().collect());
            }
            match scope.rsplit_once('/') {
                Some((p, _)) => scope = p.to_string(),
                None => return None,
            }
        }
    }
}
