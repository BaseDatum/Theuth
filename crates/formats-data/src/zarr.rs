//! Zarr v2 and v3 hierarchies through zarrs (pure Rust; Blosc via `crate::blosc`): a directory store or a `.zip` store.
//! Dimension names come from v3 `dimension_names` or the xarray `_ARRAY_DIMENSIONS` attribute; a 1-D array named
//! after a dimension in the same group (or an ancestor) is its coordinate.

use std::path::Path;
use std::sync::Arc;

use formats::FmtError;
use serde_json::{Map, Value, json};
use zarrs::array::{Array, ArraySubset};
use zarrs::filesystem::FilesystemStore;
use zarrs::group::Group;
use zarrs::node::{Node as ZNode, NodeMetadata};
use zarrs::storage::{ReadableListableStorage, StoreKey};
use zarrs_zip::ZipStorageAdapter;

use crate::arrays::{ArrayStore, DimSel, Node, Readable, SlabData, bbox, stride_gather};
use crate::util::perr;

pub(crate) struct ZarrStore {
    store: ReadableListableStorage,
    nodes: Vec<Node>,
    zarr_format: Value,
    layout: &'static str,
    size: u64,
}

/// Arrays above this many nodes are not listed (pathological hierarchies).
const MAX_NODES: usize = 50_000;

fn dtype_name(a: &Array<dyn zarrs::storage::ReadableListableStorageTraits>) -> String {
    // Display is "v3 / v2" when the names differ; the v3 name is canonical.
    a.data_type()
        .to_string()
        .split(" / ")
        .next()
        .unwrap_or_default()
        .to_string()
}

fn readable(dtype: &str) -> Readable {
    match dtype {
        "bool" | "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16" | "uint32"
        | "uint64" | "float32" | "float64" => Readable::Num,
        "string" => Readable::Str,
        _ => Readable::No,
    }
}

fn dir_size(p: &Path) -> u64 {
    if p.is_file() {
        return crate::util::file_size(p);
    }
    let mut total = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                match e.metadata() {
                    Ok(m) if m.is_dir() => stack.push(e.path()),
                    Ok(m) => total += m.len(),
                    Err(_) => {}
                }
            }
        }
    }
    total
}

impl ZarrStore {
    pub fn open(path: &Path) -> Result<Self, FmtError> {
        crate::blosc::register();
        let (store, layout): (ReadableListableStorage, &'static str) = if path.is_dir() {
            (
                Arc::new(FilesystemStore::new(path).map_err(perr)?),
                "directory",
            )
        } else {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| FmtError::Args("bad zip path".into()))?;
            let fs = Arc::new(FilesystemStore::new(parent).map_err(perr)?);
            let key = StoreKey::new(name).map_err(perr)?;
            (
                Arc::new(ZipStorageAdapter::new(fs, key).map_err(perr)?),
                "zip",
            )
        };
        let root = ZNode::open(&store, "/").map_err(perr)?;
        let zarr_format = serde_json::to_value(root.metadata())
            .ok()
            .and_then(|m| m.get("zarr_format").cloned())
            .unwrap_or(Value::Null);
        let mut nodes = Vec::new();
        let mut stack = vec![&root];
        while let Some(n) = stack.pop() {
            if nodes.len() >= MAX_NODES {
                break;
            }
            let path = n.path().as_str().to_string();
            match n.metadata() {
                NodeMetadata::Group(_) => {
                    let attrs = Group::open(store.clone(), &path)
                        .map(|g| g.attributes().clone())
                        .unwrap_or_default();
                    nodes.push(Node::group(path, attrs));
                }
                NodeMetadata::Array(_) => nodes.push(array_node(&store, path)),
            }
            let mut kids: Vec<&ZNode> = n.children().iter().collect();
            kids.sort_by(|a, b| b.path().as_str().cmp(a.path().as_str()));
            stack.extend(kids);
        }
        // Groups first within a parent reads oddly; sort by path like the other stores.
        nodes.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(ZarrStore {
            store,
            nodes,
            zarr_format,
            layout,
            size: dir_size(path),
        })
    }

    fn array(
        &self,
        node: &Node,
    ) -> Result<Array<dyn zarrs::storage::ReadableListableStorageTraits>, FmtError> {
        Array::open(self.store.clone(), &node.path).map_err(perr)
    }
}

fn array_node(store: &ReadableListableStorage, path: String) -> Node {
    let a = match Array::open(store.clone(), &path) {
        Ok(a) => a,
        Err(e) => {
            let mut n = Node::group(path, Map::new());
            n.group = false;
            n.note = Some(format!("unreadable: {e}"));
            return n;
        }
    };
    let dtype = dtype_name(&a);
    let shape = a.shape().to_vec();
    let mut attrs = a.attributes().clone();
    let v2_dims: Option<Vec<String>> = attrs.remove("_ARRAY_DIMENSIONS").and_then(|v| {
        v.as_array().map(|d| {
            d.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
    });
    let dims: Vec<String> = match a.dimension_names() {
        Some(names) => names
            .iter()
            .enumerate()
            .map(|(i, n)| n.clone().unwrap_or_else(|| format!("dim{i}")))
            .collect(),
        None => v2_dims
            .filter(|d| d.len() == shape.len())
            .unwrap_or_else(|| (0..shape.len()).map(|i| format!("dim{i}")).collect()),
    };
    if let Ok(c) = a.chunk_shape(&vec![0; shape.len()]) {
        attrs.insert(
            "_chunks".into(),
            json!(c.iter().map(|x| x.get()).collect::<Vec<_>>()),
        );
    }
    if let Ok(meta) = serde_json::to_value(a.metadata()) {
        for k in ["codecs", "compressor", "filters"] {
            if let Some(v) = meta.get(k).filter(|v| !v.is_null()) {
                attrs.insert(format!("_{k}"), v.clone());
            }
        }
        if let Some(f) = meta.get("fill_value") {
            attrs.insert("_fill_value".into(), f.clone());
        }
    }
    let r = readable(&dtype);
    let note = (r == Readable::No).then(|| format!("data type {dtype} is not decoded"));
    Node {
        path,
        group: false,
        dtype,
        shape,
        dims,
        attrs,
        readable: r,
        note,
    }
}

macro_rules! read_as_f64 {
    ($a:expr, $sub:expr, $($name:literal => $t:ty),+) => {
        match dtype_name($a).as_str() {
            $($name => $a.retrieve_array_subset::<Vec<$t>>($sub).map_err(perr)?.into_iter().map(|v| v as f64).collect::<Vec<f64>>(),)+
            "bool" => $a.retrieve_array_subset::<Vec<bool>>($sub).map_err(perr)?.into_iter().map(|v| f64::from(u8::from(v))).collect(),
            other => return Err(FmtError::Unsupported(format!("zarr data type {other}"))),
        }
    };
}

impl ArrayStore for ZarrStore {
    fn meta(&self) -> Value {
        let root = self.nodes.iter().find(|n| n.path == "/");
        json!({
            "format": "zarr",
            "zarr_format": self.zarr_format,
            "store": self.layout,
            "bytes": self.size,
            "root_attrs": root.map(|r| Value::Object(r.attrs.clone())).unwrap_or(Value::Null),
        })
    }

    fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    fn read(&self, node: &Node, sel: &[DimSel]) -> Result<SlabData, FmtError> {
        let a = self.array(node)?;
        let (start, count) = bbox(sel);
        let ranges: Vec<std::ops::Range<u64>> =
            start.iter().zip(&count).map(|(s, c)| *s..s + c).collect();
        let sub = ArraySubset::new_with_ranges(&ranges);
        let unit = sel.iter().all(|s| s.step == 1 || s.count <= 1);
        match node.readable {
            Readable::Num => {
                let v: Vec<f64> = read_as_f64!(&a, &sub,
                    "int8" => i8, "int16" => i16, "int32" => i32, "int64" => i64,
                    "uint8" => u8, "uint16" => u16, "uint32" => u32, "uint64" => u64,
                    "float32" => f32, "float64" => f64);
                Ok(SlabData::Num(if unit {
                    v
                } else {
                    stride_gather(&v, &count, &start, sel)
                }))
            }
            Readable::Str => {
                let v = a.retrieve_array_subset::<Vec<String>>(&sub).map_err(perr)?;
                Ok(SlabData::Str(if unit {
                    v
                } else {
                    stride_gather(&v, &count, &start, sel)
                }))
            }
            _ => Err(FmtError::Unsupported(format!(
                "{} ({}) is not numeric or text",
                node.path, node.dtype
            ))),
        }
    }

    fn coord(&self, node: &Node, dim: usize) -> Option<Vec<f64>> {
        let dname = node.dims.get(dim)?;
        let mut scope = node
            .path
            .rsplit_once('/')
            .map(|(p, _)| p.to_string())
            .unwrap_or_default();
        loop {
            let cand = format!("{scope}/{dname}");
            if let Some(c) = self.nodes.iter().find(|n| {
                n.path == cand && !n.group && n.readable == Readable::Num && n.shape.len() == 1
            }) {
                if c.path == node.path {
                    return None;
                }
                let sel = [DimSel::all(c.shape[0])];
                return match self.read(c, &sel).ok()? {
                    SlabData::Num(v) => Some(v),
                    _ => None,
                };
            }
            match scope.rsplit_once('/') {
                Some((p, _)) => scope = p.to_string(),
                None => return None,
            }
        }
    }
}
