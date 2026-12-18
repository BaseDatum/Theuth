//! N-dimensional array containers (HDF5, NetCDF, MATLAB): one tree model, hyperslab selection, and the shared ops.
//! Selections become a long-format Arrow table (one column per dimension, one per variable) and reuse the table
//! engine for filters, group-by, stats, charts and conversion.

use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array, StringArray, UInt64Array};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Map, Value, json};

use crate::tabular::{self, MemSource};
use crate::util::{Stats, arg_bool, arg_str, arg_strs, arg_usize, num, oerr, short_num};

/// Most elements one selection may materialise.
const MAX_ELEMENTS: u64 = 20_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Readable {
    Num,
    Str,
    /// HDF5 compound: one column per decodable field.
    Compound,
    No,
}

#[derive(Clone, Debug)]
pub(crate) struct Node {
    /// "/group/var" (MATLAB: "/s/field", "/s(2)/field", "/c{3}").
    pub path: String,
    pub group: bool,
    pub dtype: String,
    pub shape: Vec<u64>,
    pub dims: Vec<String>,
    pub attrs: Map<String, Value>,
    pub readable: Readable,
    pub note: Option<String>,
}

impl Node {
    pub fn group(path: String, attrs: Map<String, Value>) -> Self {
        Node {
            path,
            group: true,
            dtype: String::new(),
            shape: vec![],
            dims: vec![],
            attrs,
            readable: Readable::No,
            note: None,
        }
    }
    pub fn len(&self) -> u64 {
        self.shape.iter().product()
    }
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
    fn dim_name(&self, i: usize) -> String {
        self.dims
            .get(i)
            .cloned()
            .unwrap_or_else(|| format!("dim{i}"))
    }
}

/// One dimension of a hyperslab: `count` elements from `start` every `step`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DimSel {
    pub start: u64,
    pub count: u64,
    pub step: u64,
    /// Selected by a single index (dropped from the result's dimensions).
    pub index: bool,
}

impl DimSel {
    pub fn all(n: u64) -> Self {
        DimSel {
            start: 0,
            count: n,
            step: 1,
            index: false,
        }
    }
    pub fn last(&self) -> u64 {
        self.start + self.count.saturating_sub(1) * self.step
    }
}

pub(crate) enum SlabData {
    Num(Vec<f64>),
    Str(Vec<String>),
    /// Compound members, in declaration order.
    Fields(Vec<(String, SlabData)>),
}

pub(crate) trait ArrayStore {
    /// File-level information (format version, global attributes, dimensions).
    fn meta(&self) -> Value;
    fn nodes(&self) -> &[Node];
    /// Read a hyperslab of `node` (row-major, `sel.len() == node.shape.len()`).
    fn read(&self, node: &Node, sel: &[DimSel]) -> Result<SlabData, FmtError>;
    /// Coordinate values for dimension `dim` of `node` (NetCDF coordinate variables).
    fn coord(&self, _node: &Node, _dim: usize) -> Option<Vec<f64>> {
        None
    }
}

/// Gather a strided selection from a dense row-major block of shape `block` whose origin is `origin`.
pub(crate) fn stride_gather<T: Clone>(
    data: &[T],
    block: &[u64],
    origin: &[u64],
    sel: &[DimSel],
) -> Vec<T> {
    let n: u64 = sel.iter().map(|s| s.count).product();
    let mut out = Vec::with_capacity(n as usize);
    if n == 0 {
        return out;
    }
    let nd = sel.len();
    let mut strides = vec![1u64; nd];
    for i in (0..nd.saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * block[i + 1];
    }
    let mut idx = vec![0u64; nd];
    loop {
        let mut off = 0u64;
        for d in 0..nd {
            off += (sel[d].start + idx[d] * sel[d].step - origin[d]) * strides[d];
        }
        out.push(data[off as usize].clone());
        let mut d = nd;
        loop {
            if d == 0 {
                return out;
            }
            d -= 1;
            idx[d] += 1;
            if idx[d] < sel[d].count {
                break;
            }
            idx[d] = 0;
        }
    }
}

/// Parse `slice`: a string like `"0:10, 5, ::2, :"` or a list whose items are an index, `null` (all),
/// `[start, stop]`/`[start, stop, step]` or a string. Missing trailing dimensions select everything.
pub(crate) fn parse_slice(v: Option<&Value>, shape: &[u64]) -> Result<Vec<DimSel>, FmtError> {
    let items: Vec<Value> = match v {
        None | Some(Value::Null) => vec![],
        Some(Value::String(s)) => s
            .split(',')
            .map(|p| Value::String(p.trim().to_string()))
            .collect(),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => {
            return Err(FmtError::Args(
                "`slice` must be a string like \"0:10,:\" or a list".into(),
            ));
        }
    };
    if items.len() > shape.len() {
        return Err(FmtError::Args(format!(
            "slice has {} parts for a {}-d array {shape:?}",
            items.len(),
            shape.len()
        )));
    }
    let mut out = Vec::with_capacity(shape.len());
    for (d, &n) in shape.iter().enumerate() {
        let norm = |i: i64| -> i64 { if i < 0 { n as i64 + i } else { i } };
        let range = |a: Option<i64>, b: Option<i64>, s: Option<i64>| -> Result<DimSel, FmtError> {
            let step = s.unwrap_or(1);
            if step <= 0 {
                return Err(FmtError::Args("slice step must be positive".into()));
            }
            let start = norm(a.unwrap_or(0)).clamp(0, n as i64);
            let stop = norm(b.unwrap_or(n as i64)).clamp(0, n as i64);
            let count = if stop > start {
                (stop - start + step - 1) / step
            } else {
                0
            };
            Ok(DimSel {
                start: start as u64,
                count: count as u64,
                step: step as u64,
                index: false,
            })
        };
        let sel = match items.get(d) {
            None | Some(Value::Null) => DimSel::all(n),
            Some(Value::Number(x)) => {
                let i = norm(
                    x.as_i64()
                        .ok_or_else(|| FmtError::Args("slice index must be an integer".into()))?,
                );
                if i < 0 || i as u64 >= n {
                    return Err(FmtError::Args(format!(
                        "index {x} out of range for dimension {d} of size {n}"
                    )));
                }
                DimSel {
                    start: i as u64,
                    count: 1,
                    step: 1,
                    index: true,
                }
            }
            Some(Value::Array(p)) => {
                let g = |k: usize| p.get(k).and_then(Value::as_i64);
                range(g(0), g(1), g(2))?
            }
            Some(Value::String(s)) => {
                let s = s.trim();
                if s.is_empty() || s == ":" || s == "..." {
                    DimSel::all(n)
                } else if !s.contains(':') {
                    let i = norm(
                        s.parse::<i64>()
                            .map_err(|_| FmtError::Args(format!("bad slice part {s:?}")))?,
                    );
                    if i < 0 || i as u64 >= n {
                        return Err(FmtError::Args(format!(
                            "index {s} out of range for dimension {d} of size {n}"
                        )));
                    }
                    DimSel {
                        start: i as u64,
                        count: 1,
                        step: 1,
                        index: true,
                    }
                } else {
                    let parts: Vec<&str> = s.split(':').collect();
                    let p = |k: usize| -> Result<Option<i64>, FmtError> {
                        match parts.get(k).map(|x| x.trim()) {
                            None | Some("") => Ok(None),
                            Some(x) => x
                                .parse()
                                .map(Some)
                                .map_err(|_| FmtError::Args(format!("bad slice part {s:?}"))),
                        }
                    };
                    range(p(0)?, p(1)?, p(2)?)?
                }
            }
            Some(_) => return Err(FmtError::Args("bad slice item".into())),
        };
        out.push(sel);
    }
    Ok(out)
}

fn find<'a>(store: &'a dyn ArrayStore, path: &str) -> Result<&'a Node, FmtError> {
    let want = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    store
        .nodes()
        .iter()
        .find(|n| n.path == want)
        .or_else(|| {
            // A bare leaf name matches when it is unique.
            let mut it = store
                .nodes()
                .iter()
                .filter(|n| n.name() == path && !n.group);
            let first = it.next();
            if it.next().is_none() { first } else { None }
        })
        .ok_or_else(|| {
            let names: Vec<&str> = store
                .nodes()
                .iter()
                .filter(|n| !n.group)
                .map(|n| n.path.as_str())
                .take(40)
                .collect();
            FmtError::Args(format!("no array {path:?}; arrays: {}", names.join(", ")))
        })
}

fn sel_len(sel: &[DimSel]) -> u64 {
    sel.iter().map(|s| s.count).product()
}

fn check_size(sel: &[DimSel], what: &str) -> Result<(), FmtError> {
    let n = sel_len(sel);
    if n > MAX_ELEMENTS {
        return Err(FmtError::TooLarge(format!(
            "{what} selects {n} elements (limit {MAX_ELEMENTS}); pass `slice`, e.g. \"0:100, :\""
        )));
    }
    Ok(())
}

/// Default array: the first 2-D numeric array (both dims > 1), else the largest numeric one.
fn default_var(store: &dyn ArrayStore) -> Result<&Node, FmtError> {
    let nums = || {
        store
            .nodes()
            .iter()
            .filter(|n| !n.group && n.readable == Readable::Num && n.len() > 0)
    };
    nums()
        .find(|n| n.shape.iter().filter(|d| **d > 1).count() == 2)
        .or_else(|| nums().max_by_key(|n| n.len()))
        .ok_or_else(|| FmtError::Args("the file has no numeric arrays".into()))
}

// ---------------------------------------------------------------------------------------------------------------
// Inspect

fn node_json(n: &Node) -> Value {
    let mut m = Map::new();
    m.insert("path".into(), n.path.clone().into());
    if n.group {
        m.insert("kind".into(), "group".into());
    } else {
        m.insert("kind".into(), "array".into());
        m.insert("dtype".into(), n.dtype.clone().into());
        m.insert("shape".into(), json!(n.shape));
        if !n.dims.is_empty() {
            m.insert("dims".into(), json!(n.dims));
        }
        if let Some(u) = n
            .attrs
            .get("units")
            .or_else(|| n.attrs.get("unit"))
            .or_else(|| n.attrs.get("Units"))
        {
            m.insert("units".into(), u.clone());
        }
    }
    if !n.attrs.is_empty() {
        m.insert("attrs".into(), Value::Object(n.attrs.clone()));
    }
    if let Some(note) = &n.note {
        m.insert("note".into(), note.clone().into());
    }
    Value::Object(m)
}

pub(crate) fn inspect(
    ctx: &Ctx,
    store: &dyn ArrayStore,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let nodes = store.nodes();
    let arrays: Vec<&Node> = nodes.iter().filter(|n| !n.group).collect();
    let groups = nodes.len() - arrays.len();
    let total: u64 = arrays.iter().map(|n| n.len()).sum();
    let tree: Vec<Value> = nodes.iter().take(ctx.max_rows).map(node_json).collect();
    let preview_n = arg_usize(args, "preview")?.unwrap_or(8).min(64) as u64;
    let mut preview = Map::new();
    for n in arrays
        .iter()
        .filter(|n| n.readable != Readable::No)
        .take(40)
    {
        ctx.check_deadline()?;
        let sel: Vec<DimSel> = n
            .shape
            .iter()
            .enumerate()
            .map(|(i, &d)| DimSel {
                start: 0,
                count: if i + 1 == n.shape.len() {
                    d.min(preview_n)
                } else {
                    d.min(1)
                },
                step: 1,
                index: false,
            })
            .collect();
        let v = match store.read(n, &sel) {
            Ok(d) => preview_json(d),
            Err(e) => Value::String(format!("unreadable: {e}")),
        };
        preview.insert(n.path.clone(), v);
    }
    Ok(OpResult {
        summary: json!({
            "file": store.meta(),
            "groups": groups,
            "arrays": arrays.len(),
            "total_elements": total,
            "tree": tree,
            "preview": preview,
        }),
        outputs: vec![],
        truncated: nodes.len() > ctx.max_rows,
    })
}

fn preview_json(d: SlabData) -> Value {
    match d {
        SlabData::Num(v) => Value::Array(v.into_iter().map(num).collect()),
        SlabData::Str(v) => Value::Array(
            v.into_iter()
                .map(|mut s| {
                    if s.len() > 200 {
                        let mut end = 200;
                        while !s.is_char_boundary(end) {
                            end -= 1;
                        }
                        s.truncate(end);
                        s.push('…');
                    }
                    Value::String(s)
                })
                .collect(),
        ),
        SlabData::Fields(fs) => {
            Value::Object(fs.into_iter().map(|(k, v)| (k, preview_json(v))).collect())
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Selections as tables

struct Selection<'a> {
    vars: Vec<&'a Node>,
    sel: Vec<DimSel>,
}

fn selection<'a>(store: &'a dyn ArrayStore, args: &Value) -> Result<Selection<'a>, FmtError> {
    let names = match arg_strs(args, "vars")? {
        Some(v) => v,
        None => match arg_str(args, "var") {
            Some(v) => vec![v.to_string()],
            None => vec![default_var(store)?.path.clone()],
        },
    };
    let vars = names
        .iter()
        .map(|n| find(store, n))
        .collect::<Result<Vec<_>, _>>()?;
    for v in &vars {
        if v.group {
            return Err(FmtError::Args(format!(
                "{} is a group; pick an array inside it",
                v.path
            )));
        }
        if v.readable == Readable::No {
            return Err(FmtError::Unsupported(format!(
                "{} ({}) cannot be read as numbers or text{}",
                v.path,
                v.dtype,
                v.note
                    .as_ref()
                    .map(|n| format!(": {n}"))
                    .unwrap_or_default()
            )));
        }
        if v.shape != vars[0].shape {
            return Err(FmtError::Args(format!(
                "`vars` must share one shape: {} is {:?}, {} is {:?}",
                vars[0].path, vars[0].shape, v.path, v.shape
            )));
        }
    }
    let sel = parse_slice(args.get("slice"), &vars[0].shape)?;
    Ok(Selection { vars, sel })
}

/// Long-format batch: one column per non-index dimension (coordinate values when known, else indices), one per variable.
fn selection_batch(
    ctx: &Ctx,
    store: &dyn ArrayStore,
    s: &Selection<'_>,
) -> Result<RecordBatch, FmtError> {
    check_size(&s.sel, "the selection")?;
    let n = sel_len(&s.sel) as usize;
    let mut fields = Vec::new();
    let mut cols: Vec<ArrayRef> = Vec::new();
    let node = s.vars[0];
    let nd = s.sel.len();
    // Index columns.
    let mut repeat_inner = vec![1usize; nd];
    for d in (0..nd.saturating_sub(1)).rev() {
        repeat_inner[d] = repeat_inner[d + 1] * s.sel[d + 1].count as usize;
    }
    for (d, (&ds, &inner)) in s.sel.iter().zip(&repeat_inner).enumerate() {
        if ds.index {
            continue;
        }
        let name = node.dim_name(d);
        let coord = store
            .coord(node, d)
            .filter(|c| c.len() as u64 == node.shape[d]);
        let pos = |k: usize| ((k / inner) % ds.count as usize) as u64 * ds.step + ds.start;
        match coord {
            Some(c) => {
                fields.push(Field::new(&name, DataType::Float64, true));
                cols.push(Arc::new(Float64Array::from_iter_values(
                    (0..n).map(|k| c[pos(k) as usize]),
                )));
            }
            None => {
                fields.push(Field::new(&name, DataType::UInt64, false));
                cols.push(Arc::new(UInt64Array::from_iter_values((0..n).map(pos))));
            }
        }
    }
    let mut used: Vec<String> = fields.iter().map(|f| f.name().clone()).collect();
    for v in &s.vars {
        ctx.check_deadline()?;
        let mut name = v.name().to_string();
        if used.contains(&name) {
            name = v.path.clone();
        }
        let parts = match store.read(v, &s.sel)? {
            SlabData::Fields(fs) => {
                let multi = s.vars.len() > 1;
                fs.into_iter()
                    .map(|(f, d)| (if multi { format!("{name}.{f}") } else { f }, d))
                    .collect()
            }
            other => vec![(name, other)],
        };
        for (mut name, data) in parts {
            if used.contains(&name) {
                name = format!("{}.{name}", v.path);
            }
            used.push(name.clone());
            match data {
                SlabData::Num(x) => {
                    if x.len() != n {
                        return Err(FmtError::Other(format!(
                            "{} read {} values, expected {n}",
                            v.path,
                            x.len()
                        )));
                    }
                    fields.push(Field::new(&name, DataType::Float64, true));
                    cols.push(Arc::new(Float64Array::from(x)));
                }
                SlabData::Str(x) => {
                    if x.len() != n {
                        return Err(FmtError::Other(format!(
                            "{} read {} strings, expected {n}",
                            v.path,
                            x.len()
                        )));
                    }
                    fields.push(Field::new(&name, DataType::Utf8, true));
                    cols.push(Arc::new(StringArray::from(x)));
                }
                SlabData::Fields(_) => {
                    return Err(FmtError::Other(format!("{}: nested field data", v.path)));
                }
            }
        }
    }
    let opts = arrow::record_batch::RecordBatchOptions::new().with_row_count(Some(n));
    RecordBatch::try_new_with_options(Arc::new(Schema::new(fields)), cols, &opts).map_err(oerr)
}

fn mem(batch: RecordBatch) -> MemSource {
    MemSource {
        schema: batch.schema(),
        batches: vec![batch],
    }
}

fn sel_json(s: &Selection<'_>) -> Value {
    json!({
        "vars": s.vars.iter().map(|v| v.path.clone()).collect::<Vec<_>>(),
        "shape": s.vars[0].shape,
        "slice": s.sel.iter().map(|d| if d.index { json!(d.start) } else { json!([d.start, d.start + d.count * d.step, d.step]) }).collect::<Vec<_>>(),
        "elements": sel_len(&s.sel),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Query

pub(crate) fn query(
    ctx: &Ctx,
    store: &dyn ArrayStore,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let stats_all = args.get("stats").and_then(Value::as_bool) == Some(true)
        && args.get("var").is_none()
        && args.get("vars").is_none();
    if stats_all {
        // Per-array stats over every numeric array (within the element cap).
        let mut m = Map::new();
        let mut skipped = Vec::new();
        for n in store
            .nodes()
            .iter()
            .filter(|n| !n.group && matches!(n.readable, Readable::Num | Readable::Compound))
        {
            ctx.check_deadline()?;
            if n.len() > MAX_ELEMENTS {
                skipped.push(json!({"path": n.path, "elements": n.len()}));
                continue;
            }
            let sel: Vec<DimSel> = n.shape.iter().map(|&d| DimSel::all(d)).collect();
            let mut add = |key: String, v: &[f64]| {
                let mut st = Stats::default();
                v.iter().for_each(|x| st.push(Some(*x)));
                let mut j = st.to_json();
                j["shape"] = json!(n.shape);
                m.insert(key, j);
            };
            match store.read(n, &sel)? {
                SlabData::Num(v) => add(n.path.clone(), &v),
                SlabData::Fields(fs) => {
                    for (f, d) in fs {
                        if let SlabData::Num(v) = d {
                            add(format!("{}.{f}", n.path), &v);
                        }
                    }
                }
                SlabData::Str(_) => {}
            }
            if m.len() >= ctx.max_rows {
                break;
            }
        }
        return Ok(OpResult {
            summary: json!({"mode": "stats", "arrays": m, "skipped_too_large": skipped}),
            outputs: vec![],
            truncated: false,
        });
    }
    let s = selection(store, args)?;
    let batch = selection_batch(ctx, store, &s)?;
    let src = mem(batch);
    let mut targs = args.clone();
    if let Some(o) = targs.as_object_mut() {
        for k in ["var", "vars", "slice"] {
            o.remove(k);
        }
        if o.get("stats").and_then(Value::as_bool) == Some(true) {
            let names: Vec<String> = s.vars.iter().map(|v| v.name().to_string()).collect();
            let present: Vec<String> = src
                .schema
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .filter(|f| names.contains(f) || s.vars.iter().any(|v| v.path == *f))
                .collect();
            o.insert("stats".into(), json!(present));
        }
    }
    let mut r = tabular::query(ctx, &src, &targs, stem)?;
    r.summary["selection"] = sel_json(&s);
    Ok(r)
}

// ---------------------------------------------------------------------------------------------------------------
// Render

pub(crate) fn render(
    ctx: &Ctx,
    store: &dyn ArrayStore,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let mut args = args.clone();
    let var = match arg_str(&args, "var") {
        Some(v) => find(store, v)?.clone(),
        None => match arg_strs(&args, "vars")? {
            Some(v) => find(store, &v[0])?.clone(),
            None => default_var(store)?.clone(),
        },
    };
    if args.get("var").is_none() && args.get("vars").is_none() {
        args["var"] = Value::String(var.path.clone());
    }
    let kind = arg_str(&args, "kind").map(str::to_string);
    let width = arg_usize(&args, "width")?.unwrap_or(1600) as u32;
    // Default selection: leading dims fixed at 0 so at most two dimensions remain, large dims strided to ~2000.
    if args.get("slice").is_none() {
        let big: Vec<usize> = (0..var.shape.len()).filter(|&d| var.shape[d] > 1).collect();
        let keep = if kind.as_deref() == Some("hist") {
            big.len()
        } else {
            big.len().min(2)
        };
        let free: Vec<usize> = big[big.len() - keep..].to_vec();
        let limit = if kind.as_deref() == Some("hist") {
            4_000_000
        } else if free.len() >= 2 {
            2000
        } else {
            200_000
        };
        let parts: Vec<Value> = (0..var.shape.len())
            .map(|d| {
                if free.contains(&d) {
                    let step = var.shape[d].div_ceil(limit).max(1);
                    Value::String(format!("::{step}"))
                } else {
                    json!(0)
                }
            })
            .collect();
        args["slice"] = Value::Array(parts);
    }
    let s = selection(store, &args)?;
    let free: Vec<usize> = (0..s.sel.len())
        .filter(|&d| !s.sel[d].index && s.sel[d].count > 1)
        .collect();
    let title = format!(
        "{}{}",
        var.path,
        var.attrs
            .get("units")
            .and_then(Value::as_str)
            .map(|u| format!(" [{u}]"))
            .unwrap_or_default()
    );
    if free.len() == 2 && kind.as_deref().is_none_or(|k| k == "heatmap") {
        let data = match store.read(s.vars[0], &s.sel)? {
            SlabData::Num(v) => v,
            SlabData::Str(_) | SlabData::Fields(_) => {
                return Err(FmtError::Args("heatmaps need a plain numeric array; pass kind=line or hist for compound fields".into()));
            }
        };
        let (r, c) = (s.sel[free[0]].count as usize, s.sel[free[1]].count as usize);
        let axis = |d: usize| -> Axis {
            let ds = s.sel[d];
            let coord = store.coord(s.vars[0], d);
            let (a, b) = match &coord {
                Some(c) if c.len() as u64 == s.vars[0].shape[d] => {
                    (c[ds.start as usize], c[ds.last() as usize])
                }
                _ => (ds.start as f64, ds.last() as f64),
            };
            Axis {
                name: s.vars[0].dim_name(d),
                first: a,
                last: b,
            }
        };
        let (ya, xa) = (axis(free[0]), axis(free[1]));
        let lower = match arg_str(&args, "origin") {
            Some("lower") => true,
            Some(_) => false,
            None => matches!(
                ya.name.to_ascii_lowercase().as_str(),
                "lat" | "latitude" | "y" | "rlat"
            ),
        };
        let hm = Heatmap {
            data: &data,
            rows: r,
            cols: c,
            title: &title,
            x: xa,
            y: ya,
            lower,
            range: None,
        };
        let (outputs, range) = heatmap(ctx, &hm, stem, width, None)?;
        let mut st = Stats::default();
        data.iter().for_each(|x| st.push(Some(*x)));
        return Ok(OpResult {
            summary: json!({"kind": "heatmap", "selection": sel_json(&s), "image_rows": r, "image_cols": c,
                "color_range": [num(range.0), num(range.1)], "values": st.to_json()}),
            outputs,
            truncated: false,
        });
    }
    // 1-D (or histogram): chart through the table engine.
    let batch = selection_batch(ctx, store, &s)?;
    let x = free.first().map(|&d| s.vars[0].dim_name(d));
    let src = mem(batch);
    let ys: Vec<String> = src
        .schema
        .fields()
        .iter()
        .skip(free.len())
        .filter(|f| f.data_type() == &DataType::Float64)
        .map(|f| f.name().clone())
        .collect();
    let mut targs = json!({"y": ys, "title": title, "width": width});
    for k in ["kind", "bins", "max_points", "where"] {
        if let Some(v) = args.get(k) {
            targs[k] = v.clone();
        }
    }
    if let Some(x) = x
        && kind.as_deref() != Some("hist")
    {
        targs["x"] = Value::String(x);
    }
    if free.len() > 1 && kind.is_none() {
        targs["kind"] = json!("hist");
    }
    let mut r = tabular::render(ctx, &src, &targs, stem, &title)?;
    r.summary["selection"] = sel_json(&s);
    Ok(r)
}

pub(crate) struct Axis {
    pub name: String,
    pub first: f64,
    pub last: f64,
}

pub(crate) struct Heatmap<'a> {
    pub data: &'a [f64],
    pub rows: usize,
    pub cols: usize,
    pub title: &'a str,
    pub x: Axis,
    pub y: Axis,
    /// Row 0 at the bottom (geographic grids).
    pub lower: bool,
    pub range: Option<(f64, f64)>,
}

const VIRIDIS: [[u8; 3]; 9] = [
    [0x44, 0x01, 0x54],
    [0x48, 0x28, 0x78],
    [0x3e, 0x49, 0x89],
    [0x31, 0x68, 0x8e],
    [0x26, 0x82, 0x8e],
    [0x1f, 0x9e, 0x89],
    [0x35, 0xb7, 0x79],
    [0x6e, 0xce, 0x58],
    [0xfd, 0xe7, 0x25],
];

fn viridis(t: f64) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0) * 8.0;
    let i = (t.floor() as usize).min(7);
    let f = t - i as f64;
    let (a, b) = (VIRIDIS[i], VIRIDIS[i + 1]);
    [0, 1, 2].map(|k| (a[k] as f64 + (b[k] as f64 - a[k] as f64) * f).round() as u8)
}

/// Heatmap PNG (+ SVG with axes and colour bar). Returns outputs and the colour range used.
pub(crate) fn heatmap(
    ctx: &Ctx,
    h: &Heatmap<'_>,
    stem: &str,
    width: u32,
    role: Option<&str>,
) -> Result<(Vec<Output>, (f64, f64)), FmtError> {
    let (lo, hi) = h.range.unwrap_or_else(|| {
        let mut st = Stats::default();
        h.data.iter().for_each(|x| st.push(Some(*x)));
        if st.count == 0 {
            (0.0, 1.0)
        } else {
            (st.min, st.max)
        }
    });
    let span = if hi > lo { hi - lo } else { 1.0 };
    // Raster: block-average down to <= 1200 px, nearest-neighbour up to >= 400 px on the long edge.
    let long = h.rows.max(h.cols).max(1);
    let (iw, ih) = if long > 1200 {
        let f = long.div_ceil(1200);
        (h.cols.div_ceil(f), h.rows.div_ceil(f))
    } else {
        let f = (400usize.div_ceil(long)).max(1);
        (h.cols * f, h.rows * f)
    };
    let mut px = vec![0u8; iw * ih * 3];
    for py in 0..ih {
        let r0 = py * h.rows / ih;
        let r1 = ((py + 1) * h.rows / ih).max(r0 + 1);
        for pxx in 0..iw {
            let c0 = pxx * h.cols / iw;
            let c1 = ((pxx + 1) * h.cols / iw).max(c0 + 1);
            let (mut sum, mut n) = (0.0, 0u32);
            for r in r0..r1 {
                for c in c0..c1 {
                    let v = h.data[r * h.cols + c];
                    if v.is_finite() {
                        sum += v;
                        n += 1;
                    }
                }
            }
            let rgb = if n == 0 {
                [0xd0, 0xd7, 0xde]
            } else {
                viridis((sum / n as f64 - lo) / span)
            };
            let row = if h.lower { ih - 1 - py } else { py };
            let o = (row * iw + pxx) * 3;
            px[o..o + 3].copy_from_slice(&rgb);
        }
    }
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, iw as u32, ih as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().map_err(oerr)?;
        w.write_image_data(&px).map_err(oerr)?;
    }
    // Layout: plot box keeps the raster's aspect ratio inside 1000x720.
    let (bw, bh) = {
        let a = iw as f64 / ih as f64;
        if a >= 1000.0 / 720.0 {
            (1000.0, 1000.0 / a)
        } else {
            (720.0 * a, 720.0)
        }
    };
    let (left, top) = (90.0, 64.0);
    let total_w = left + bw + 140.0;
    let total_h = top + bh + 70.0;
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_bytes);
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{total_w}\" height=\"{total_h}\" viewBox=\"0 0 {total_w} {total_h}\" font-family=\"Helvetica, Arial, sans-serif\">\
<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>\
<text x=\"{}\" y=\"36\" font-size=\"18\" font-weight=\"600\" fill=\"#1f2328\" text-anchor=\"middle\">{}</text>\
<image x=\"{left}\" y=\"{top}\" width=\"{bw}\" height=\"{bh}\" preserveAspectRatio=\"none\" style=\"image-rendering:pixelated\" href=\"data:image/png;base64,{b64}\"/>\
<rect x=\"{left}\" y=\"{top}\" width=\"{bw}\" height=\"{bh}\" fill=\"none\" stroke=\"#57606a\"/>",
        total_w / 2.0,
        esc(h.title)
    );
    let (y_top, y_bot) = if h.lower {
        (h.y.last, h.y.first)
    } else {
        (h.y.first, h.y.last)
    };
    let t = |x: f64, y: f64, anchor: &str, s: &str| {
        format!(
            "<text x=\"{x:.1}\" y=\"{y:.1}\" font-size=\"12\" fill=\"#424a53\" text-anchor=\"{anchor}\">{}</text>",
            esc(s)
        )
    };
    svg += &t(left, top + bh + 18.0, "start", &short_num(h.x.first));
    svg += &t(left + bw, top + bh + 18.0, "end", &short_num(h.x.last));
    svg += &t(
        left + bw / 2.0,
        top + bh + 40.0,
        "middle",
        &format!("{} ({} cols)", h.x.name, h.cols),
    );
    svg += &t(left - 8.0, top + 12.0, "end", &short_num(y_top));
    svg += &t(left - 8.0, top + bh, "end", &short_num(y_bot));
    svg += &format!(
        "<text transform=\"translate({:.1},{:.1}) rotate(-90)\" font-size=\"12\" fill=\"#424a53\" text-anchor=\"middle\">{} ({} rows)</text>",
        left - 50.0,
        top + bh / 2.0,
        esc(&h.y.name),
        h.rows
    );
    // Colour bar.
    let cx = left + bw + 30.0;
    svg += "<defs><linearGradient id=\"cb\" x1=\"0\" y1=\"1\" x2=\"0\" y2=\"0\">";
    for (i, c) in VIRIDIS.iter().enumerate() {
        svg += &format!(
            "<stop offset=\"{}\" stop-color=\"#{:02x}{:02x}{:02x}\"/>",
            i as f64 / 8.0,
            c[0],
            c[1],
            c[2]
        );
    }
    svg += "</linearGradient></defs>";
    svg += &format!(
        "<rect x=\"{cx}\" y=\"{top}\" width=\"22\" height=\"{bh}\" fill=\"url(#cb)\" stroke=\"#57606a\"/>"
    );
    for k in 0..=4 {
        let f = k as f64 / 4.0;
        let y = top + bh - f * bh;
        svg += &format!(
            "<line x1=\"{}\" x2=\"{}\" y1=\"{y:.1}\" y2=\"{y:.1}\" stroke=\"#57606a\"/>",
            cx + 22.0,
            cx + 27.0
        );
        svg += &t(cx + 30.0, y + 4.0, "start", &short_num(lo + f * (hi - lo)));
    }
    svg += "</svg>";
    let tag = role.map(|r| format!("-{r}")).unwrap_or_default();
    let sp = ctx.out_path(&format!("{stem}-heatmap{tag}"), "svg");
    std::fs::write(&sp, &svg)?;
    let pp = ctx.out_path(&format!("{stem}-heatmap{tag}"), "png");
    formats::render::svg_to_png(&svg, &pp, width)?;
    let mut outs = vec![Output::file(pp), Output::file(sp)];
    if let Some(r) = role {
        outs = outs.into_iter().map(|o| o.with_role(r)).collect();
    }
    Ok((outs, (lo, hi)))
}

// ---------------------------------------------------------------------------------------------------------------
// Convert

pub(crate) fn convert(
    ctx: &Ctx,
    store: &dyn ArrayStore,
    to: &str,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let s = selection(store, args)?;
    let batch = selection_batch(ctx, store, &s)?;
    let src = mem(batch);
    let mut targs = args.clone();
    if let Some(o) = targs.as_object_mut() {
        for k in ["var", "vars", "slice"] {
            o.remove(k);
        }
    }
    let leaf = s.vars[0].name().replace(['/', '{', '}', '(', ')'], "_");
    let mut r = tabular::convert(ctx, &src, to, &targs, &format!("{stem}-{leaf}"))?;
    r.summary["selection"] = sel_json(&s);
    Ok(r)
}

// ---------------------------------------------------------------------------------------------------------------
// Diff

pub(crate) fn diff(
    ctx: &Ctx,
    a: &dyn ArrayStore,
    b: &dyn ArrayStore,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut data_changed = Vec::new();
    let mut unchanged = 0u64;
    let compare_data = !arg_bool(args, "metadata_only");
    for x in a.nodes() {
        ctx.check_deadline()?;
        let Some(y) = b.nodes().iter().find(|y| y.path == x.path) else {
            removed.push(json!({"path": x.path, "kind": if x.group { "group" } else { "array" }, "shape": x.shape}));
            continue;
        };
        let mut c = Map::new();
        if x.group != y.group {
            c.insert("kind".into(), json!({"before": if x.group { "group" } else { "array" }, "after": if y.group { "group" } else { "array" }}));
        }
        if x.dtype != y.dtype {
            c.insert("dtype".into(), json!({"before": x.dtype, "after": y.dtype}));
        }
        if x.shape != y.shape {
            c.insert("shape".into(), json!({"before": x.shape, "after": y.shape}));
        }
        if x.dims != y.dims {
            c.insert("dims".into(), json!({"before": x.dims, "after": y.dims}));
        }
        let mut attrs = Map::new();
        for (k, v) in &x.attrs {
            match y.attrs.get(k) {
                None => {
                    attrs.insert(k.clone(), json!({"removed": v}));
                }
                Some(w) if w != v => {
                    attrs.insert(k.clone(), json!({"before": v, "after": w}));
                }
                _ => {}
            }
        }
        for (k, w) in &y.attrs {
            if !x.attrs.contains_key(k) {
                attrs.insert(k.clone(), json!({"added": w}));
            }
        }
        if !attrs.is_empty() {
            c.insert("attrs".into(), Value::Object(attrs));
        }
        // Data: compare numeric (and compound) arrays of equal shape within the element cap.
        let comparable = |n: &Node| matches!(n.readable, Readable::Num | Readable::Compound);
        if compare_data
            && !x.group
            && x.shape == y.shape
            && comparable(x)
            && comparable(y)
            && x.len() <= MAX_ELEMENTS
        {
            let sel: Vec<DimSel> = x.shape.iter().map(|&d| DimSel::all(d)).collect();
            match (a.read(x, &sel)?, b.read(y, &sel)?) {
                (SlabData::Num(p), SlabData::Num(q)) => {
                    data_changed.extend(compare_values(&x.path, &x.shape, &p, &q))
                }
                (SlabData::Fields(p), SlabData::Fields(q)) => {
                    for (name, pf) in &p {
                        let path = format!("{}.{name}", x.path);
                        match (pf, q.iter().find(|(n, _)| n == name).map(|f| &f.1)) {
                            (SlabData::Num(u), Some(SlabData::Num(v))) => {
                                data_changed.extend(compare_values(&path, &x.shape, u, v))
                            }
                            (SlabData::Str(u), Some(SlabData::Str(v))) => {
                                let n_diff = u.iter().zip(v).filter(|(s, t)| s != t).count();
                                if n_diff > 0 {
                                    let first = u
                                        .iter()
                                        .zip(v)
                                        .position(|(s, t)| s != t)
                                        .map(|i| unravel(i as u64, &x.shape));
                                    data_changed.push(json!({"path": path, "elements_changed": n_diff, "of": u.len(), "first_changed_index": first}));
                                }
                            }
                            (_, None) => {
                                c.insert(format!("field {name}"), json!("removed"));
                            }
                            _ => {
                                c.insert(format!("field {name}"), json!("type changed"));
                            }
                        }
                    }
                    for (name, _) in &q {
                        if !p.iter().any(|(n, _)| n == name) {
                            c.insert(format!("field {name}"), json!("added"));
                        }
                    }
                }
                _ => {}
            }
        }
        if c.is_empty() {
            unchanged += 1;
        } else {
            c.insert("path".into(), x.path.clone().into());
            changed.push(Value::Object(c));
        }
    }
    for y in b.nodes() {
        if !a.nodes().iter().any(|x| x.path == y.path) {
            added.push(json!({"path": y.path, "kind": if y.group { "group" } else { "array" }, "shape": y.shape, "dtype": y.dtype}));
        }
    }
    let ma = a.meta();
    let mb = b.meta();
    let mut summary = json!({
        "added": added, "removed": removed, "metadata_changed": changed, "data_changed": data_changed,
        "unchanged_metadata": unchanged,
        "identical": added.is_empty() && removed.is_empty() && changed.is_empty() && data_changed.is_empty() && ma == mb,
    });
    if ma != mb {
        summary["file_metadata"] = json!({"before": ma, "after": mb});
    }
    // Visual compare of one 2-D array with a shared colour scale.
    let mut outputs = Vec::new();
    if let Some(v) = arg_str(args, "var") {
        let (x, y) = (find(a, v)?, find(b, v)?);
        let rargs = json!({"var": v, "slice": args.get("slice").cloned().unwrap_or(Value::Null)});
        let (sx, sy) = (selection(a, &rargs)?, selection(b, &rargs)?);
        let freex: Vec<usize> = (0..sx.sel.len())
            .filter(|&d| !sx.sel[d].index && sx.sel[d].count > 1)
            .collect();
        let freey: Vec<usize> = (0..sy.sel.len())
            .filter(|&d| !sy.sel[d].index && sy.sel[d].count > 1)
            .collect();
        if freex.len() == 2 && freey.len() == 2 {
            check_size(&sx.sel, "the diff view")?;
            check_size(&sy.sel, "the diff view")?;
            let (SlabData::Num(p), SlabData::Num(q)) = (a.read(x, &sx.sel)?, b.read(y, &sy.sel)?)
            else {
                return Err(FmtError::Args(format!("{v} is not numeric")));
            };
            let mut st = Stats::default();
            p.iter().chain(&q).for_each(|v| st.push(Some(*v)));
            let range = if st.count > 0 {
                (st.min, st.max)
            } else {
                (0.0, 1.0)
            };
            for (role, sel, data, node, free) in [
                ("before", &sx, &p, x, &freex),
                ("after", &sy, &q, y, &freey),
            ] {
                let ax = |d: usize| Axis {
                    name: node.dim_name(d),
                    first: sel.sel[d].start as f64,
                    last: sel.sel[d].last() as f64,
                };
                let h = Heatmap {
                    data,
                    rows: sel.sel[free[0]].count as usize,
                    cols: sel.sel[free[1]].count as usize,
                    title: &format!("{} ({role})", node.path),
                    x: ax(free[1]),
                    y: ax(free[0]),
                    lower: false,
                    range: Some(range),
                };
                let (o, _) = heatmap(ctx, &h, stem, 1600, Some(role))?;
                outputs.extend(
                    o.into_iter()
                        .filter(|o| o.path.extension().is_some_and(|e| e == "png")),
                );
            }
        } else if freex.len() == 1 && freey.len() == 1 {
            // 1-D: one chart with both series.
            let (SlabData::Num(p), SlabData::Num(q)) = (a.read(x, &sx.sel)?, b.read(y, &sy.sel)?)
            else {
                return Err(FmtError::Args(format!("{v} is not numeric")));
            };
            let n = p.len().max(q.len());
            let step = n.div_ceil(4000).max(1);
            let pick = |v: &Vec<f64>| {
                v.iter()
                    .step_by(step)
                    .map(|x| if x.is_finite() { num(*x) } else { Value::Null })
                    .collect::<Vec<_>>()
            };
            let spec = json!({"kind": "line", "title": format!("{v}: before vs after"), "x_label": "index", "x": (0..n).step_by(step).collect::<Vec<_>>(),
                "series": [{"name": "before", "values": pick(&p)}, {"name": "after", "values": pick(&q)}]});
            outputs.extend(tabular::chart_outputs(
                ctx,
                &spec,
                &format!("{stem}-diff"),
                1600,
            )?);
        }
    }
    let truncated = added.len() + removed.len() + changed.len() > ctx.max_rows;
    if truncated {
        for k in ["added", "removed", "metadata_changed", "data_changed"] {
            if let Some(a) = summary[k].as_array_mut() {
                a.truncate(ctx.max_rows);
            }
        }
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

/// Value-level comparison of two equal-shape arrays; None when identical.
fn compare_values(path: &str, shape: &[u64], p: &[f64], q: &[f64]) -> Option<Value> {
    let mut n_diff = 0u64;
    let mut max_abs = 0f64;
    let mut first = None;
    for (i, (u, v)) in p.iter().zip(q).enumerate() {
        if !(u == v || (u.is_nan() && v.is_nan())) {
            n_diff += 1;
            let d = (u - v).abs();
            if d.is_finite() {
                max_abs = max_abs.max(d);
            }
            first.get_or_insert(i);
        }
    }
    if n_diff == 0 {
        return None;
    }
    let (mut sa, mut sb) = (Stats::default(), Stats::default());
    p.iter().for_each(|v| sa.push(Some(*v)));
    q.iter().for_each(|v| sb.push(Some(*v)));
    let idx = first.map(|i| unravel(i as u64, shape));
    Some(
        json!({"path": path, "elements_changed": n_diff, "of": p.len(), "max_abs_diff": num(max_abs),
        "first_changed_index": idx, "mean": {"before": sa.mean().map(num), "after": sb.mean().map(num)},
        "min": {"before": num(sa.min), "after": num(sb.min)}, "max": {"before": num(sa.max), "after": num(sb.max)}}),
    )
}

fn unravel(mut i: u64, shape: &[u64]) -> Vec<u64> {
    let mut out = vec![0; shape.len()];
    for d in (0..shape.len()).rev() {
        let n = shape[d].max(1);
        out[d] = i % n;
        i /= n;
    }
    out
}

/// Strided slice of a fully in-memory row-major array.
pub(crate) fn slice_mem<T: Clone>(data: &[T], shape: &[u64], sel: &[DimSel]) -> Vec<T> {
    let origin = vec![0u64; shape.len()];
    if shape.is_empty() {
        return data.iter().take(1).cloned().collect();
    }
    stride_gather(data, shape, &origin, sel)
}

/// Bounding box of a strided selection: (start, count) per dimension.
pub(crate) fn bbox(sel: &[DimSel]) -> (Vec<u64>, Vec<u64>) {
    (
        sel.iter().map(|s| s.start).collect(),
        sel.iter()
            .map(|s| {
                if s.count == 0 {
                    0
                } else {
                    s.last() - s.start + 1
                }
            })
            .collect(),
    )
}
