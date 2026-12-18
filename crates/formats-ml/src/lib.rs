//! ML weight and checkpoint formats: safetensors, GGUF, ONNX, NumPy `.npy` / `.npz`, PyTorch `.pt` / `.pth` and
//! Python pickles. Every reader is header- or metadata-only: tensor payloads are skipped by offset and validated
//! against the file size, never loaded. Pickles (plain, inside torch checkpoints, inside object `.npy` arrays) are
//! walked opcode by opcode by an in-house scanner and **never unpickled**: imports are listed and judged
//! `safe` / `suspicious` / `dangerous`, or `unparsed` when the walk could not finish.

mod gguf;
mod npy;
mod num;
mod onnx;
mod pickle;
mod safetensors;
mod torch;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{Map, Value, json};

const FAMILY: &str = "ml";
const TENSOR_OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Convert, Op::Diff];
const TENSOR_CONVERT: &[&str] = &["csv", "json"];

static SAFETENSORS: FormatInfo = FormatInfo {
    id: "safetensors",
    name: "safetensors (Hugging Face)",
    family: FAMILY,
    extensions: &["safetensors"],
    used_for: "model weights: tensor table (name, dtype, shape, bytes), parameter totals by dtype, __metadata__, offset validation; per-tensor stats",
    ops: TENSOR_OPS,
    convert_to: TENSOR_CONVERT,
};
static GGUF: FormatInfo = FormatInfo {
    id: "gguf",
    name: "GGUF (llama.cpp / ggml)",
    family: FAMILY,
    extensions: &["gguf"],
    used_for: "llama.cpp models: architecture, context length, tokenizer and chat template, metadata keys, tensors with quantisation types, parameter count",
    ops: TENSOR_OPS,
    convert_to: TENSOR_CONVERT,
};
static ONNX: FormatInfo = FormatInfo {
    id: "onnx",
    name: "ONNX model",
    family: FAMILY,
    extensions: &["onnx"],
    used_for: "ONNX graphs: opsets, producer, inputs/outputs with shapes, op histogram, nodes, initializers by dtype, external-data references",
    ops: TENSOR_OPS,
    convert_to: TENSOR_CONVERT,
};
static NPY: FormatInfo = FormatInfo {
    id: "npy",
    name: "NumPy array (.npy)",
    family: FAMILY,
    extensions: &["npy"],
    used_for: "NumPy arrays: dtype, shape, order, size check, min/max/mean of a bounded sample; object arrays get a pickle safety scan",
    ops: TENSOR_OPS,
    convert_to: TENSOR_CONVERT,
};
static NPZ: FormatInfo = FormatInfo {
    id: "npz",
    name: "NumPy archive (.npz)",
    family: FAMILY,
    extensions: &["npz"],
    used_for: "NumPy savez archives: every array's dtype, shape and sample stats; object arrays get a pickle safety scan",
    ops: TENSOR_OPS,
    convert_to: TENSOR_CONVERT,
};
static TORCH: FormatInfo = FormatInfo {
    id: "torch",
    name: "PyTorch checkpoint (.pt / .pth)",
    family: FAMILY,
    extensions: &["pt", "pth", "bin", "ckpt"],
    used_for: "torch.save checkpoints (zip and legacy) and TorchScript archives: tensor table from an opcode scan (never unpickled), dtype totals, pickle safety verdict",
    ops: TENSOR_OPS,
    convert_to: TENSOR_CONVERT,
};
static PICKLE: FormatInfo = FormatInfo {
    id: "pickle",
    name: "Python pickle",
    family: FAMILY,
    extensions: &["pkl", "pickle", "joblib"],
    used_for: "Python pickles, scanned and never loaded: imported globals with a safe/suspicious/dangerous verdict, opcode histogram, structure preview, disassembly",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["json", "txt"],
};

/// Register the ML formats.
pub fn register(reg: &mut Registry) {
    for kind in [
        Kind::Safetensors,
        Kind::Gguf,
        Kind::Onnx,
        Kind::Npy,
        Kind::Npz,
        Kind::Torch,
        Kind::Pickle,
    ] {
        reg.add(Box::new(Ml(kind)));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Safetensors,
    Gguf,
    Onnx,
    Npy,
    Npz,
    Torch,
    Pickle,
}

struct Ml(Kind);

/// One tensor (or array, or initializer) as listed by a reader.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tensor {
    pub name: String,
    pub dtype: String,
    pub shape: Vec<u64>,
    /// Payload bytes, when the dtype has a known size.
    pub bytes: Option<u64>,
    /// Payload offset in the file (or storage), when meaningful.
    pub offset: Option<u64>,
    /// "parameter", "external: weights.bin", "sparse", "storage 3", …
    pub note: String,
}

impl Tensor {
    pub(crate) fn new(name: impl Into<String>, dtype: impl Into<String>, shape: Vec<u64>) -> Self {
        Self {
            name: name.into(),
            dtype: dtype.into(),
            shape,
            bytes: None,
            offset: None,
            note: String::new(),
        }
    }

    pub(crate) fn numel(&self) -> u128 {
        numel(&self.shape)
    }

    pub(crate) fn row(&self) -> Value {
        let mut v = json!({"name": self.name, "dtype": self.dtype, "shape": self.shape, "params": sat(self.numel())});
        if let Some(b) = self.bytes {
            v["bytes"] = json!(b);
        }
        if let Some(o) = self.offset {
            v["offset"] = json!(o);
        }
        if !self.note.is_empty() {
            v["note"] = json!(self.note);
        }
        v
    }
}

pub(crate) fn numel(shape: &[u64]) -> u128 {
    shape
        .iter()
        .fold(1u128, |a, &d| a.saturating_mul(u128::from(d)))
}

fn sat(v: u128) -> u64 {
    u64::try_from(v).unwrap_or(u64::MAX)
}

/// What a reader returns.
#[derive(Default)]
pub(crate) struct Model {
    /// Format-specific summary fields, already bounded.
    pub meta: Map<String, Value>,
    pub tensors: Vec<Tensor>,
    /// Structural problems found (offsets past EOF, size mismatches, …).
    pub issues: Vec<String>,
}

impl Model {
    pub(crate) fn set(&mut self, k: &str, v: Value) {
        self.meta.insert(k.into(), v);
    }
}

/// Totals by dtype: (tensors, params, bytes).
fn by_dtype(ts: &[Tensor]) -> Vec<Value> {
    let mut m: BTreeMap<&str, (u64, u128, u128)> = BTreeMap::new();
    for t in ts {
        let e = m.entry(t.dtype.as_str()).or_default();
        e.0 += 1;
        e.1 += t.numel();
        e.2 += u128::from(t.bytes.unwrap_or(0));
    }
    let mut v: Vec<(&str, (u64, u128, u128))> = m.into_iter().collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.1.1));
    v.into_iter()
        .map(|(d, (n, p, b))| json!({"dtype": d, "tensors": n, "params": sat(p), "bytes": sat(b)}))
        .collect()
}

pub(crate) fn human_bytes(b: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.2} {}", U[i])
    }
}

pub(crate) fn human_count(n: u128) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.2}B", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.2}M", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.1}K", n / 1e3)
    } else {
        format!("{n}")
    }
}

pub(crate) fn arg_usize(args: &Value, k: &str) -> Option<usize> {
    args.get(k)
        .and_then(Value::as_u64)
        .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
}

/// Tensor filter shared by query and convert.
fn filter<'a>(ts: &'a [Tensor], args: &Value) -> Vec<&'a Tensor> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let dtype = args
        .get("dtype")
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let min = args.get("min_params").and_then(Value::as_u64).unwrap_or(0);
    ts.iter()
        .filter(|t| {
            name.as_deref()
                .is_none_or(|n| t.name.to_lowercase().contains(n))
        })
        .filter(|t| {
            dtype
                .as_deref()
                .is_none_or(|d| t.dtype.eq_ignore_ascii_case(d))
        })
        .filter(|t| sat(t.numel()) >= min)
        .collect()
}

/// The common inspect summary: meta, totals, by-dtype, first `limit` tensors.
fn summary(ctx: &Ctx, m: &Model, args: &Value) -> (Value, bool) {
    let mut out = Map::new();
    for (k, v) in &m.meta {
        out.insert(k.clone(), v.clone());
    }
    let mut truncated = false;
    if !m.tensors.is_empty() {
        let params: u128 = m.tensors.iter().map(Tensor::numel).sum();
        let bytes: u128 = m
            .tensors
            .iter()
            .map(|t| u128::from(t.bytes.unwrap_or(0)))
            .sum();
        out.insert("tensor_count".into(), json!(m.tensors.len()));
        out.insert("parameters".into(), json!(sat(params)));
        out.insert("parameters_human".into(), json!(human_count(params)));
        out.insert("tensor_bytes".into(), json!(sat(bytes)));
        out.insert("tensor_bytes_human".into(), json!(human_bytes(sat(bytes))));
        out.insert("by_dtype".into(), Value::Array(by_dtype(&m.tensors)));
        let limit = arg_usize(args, "limit").unwrap_or(100).min(ctx.max_rows);
        let rows: Vec<Value> = m.tensors.iter().take(limit).map(Tensor::row).collect();
        if m.tensors.len() > limit {
            truncated = true;
            out.insert(
                "tensors_note".into(),
                json!(format!("first {limit} of {} tensors; use query (name, dtype, offset, limit) or convert csv", m.tensors.len())),
            );
        }
        out.insert("tensors".into(), Value::Array(rows));
    }
    if !m.issues.is_empty() {
        out.insert("issues".into(), json!(m.issues));
    }
    let mut v = Value::Object(out);
    truncated |= cap_value(ctx, &mut v);
    (v, truncated)
}

/// Trim string values longer than `max_text` (chat templates, doc strings).
pub(crate) fn cap_value(ctx: &Ctx, v: &mut Value) -> bool {
    match v {
        Value::String(s) => ctx.cap_text(s),
        Value::Array(a) => a.iter_mut().fold(false, |t, x| cap_value(ctx, x) | t),
        Value::Object(o) => o.values_mut().fold(false, |t, x| cap_value(ctx, x) | t),
        _ => false,
    }
}

fn load(kind: Kind, ctx: &Ctx, path: &Path, args: &Value) -> Result<Model, FmtError> {
    match kind {
        Kind::Safetensors => safetensors::load(ctx, path),
        Kind::Gguf => gguf::load(ctx, path),
        Kind::Onnx => onnx::load(ctx, path),
        Kind::Npy => npy::load_npy(ctx, path),
        Kind::Npz => npy::load_npz(ctx, path),
        Kind::Torch => torch::load(ctx, path, args),
        Kind::Pickle => torch::load_pickle(ctx, path, args),
    }
}

fn schema_filter() -> Value {
    json!({
        "name": {"type": "string", "description": "case-insensitive substring of the tensor name"},
        "dtype": {"type": "string", "description": "exact dtype, e.g. F16, Q4_K, float32"},
        "min_params": {"type": "integer", "description": "only tensors with at least this many elements"},
    })
}

impl Format for Ml {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            Kind::Safetensors => &SAFETENSORS,
            Kind::Gguf => &GGUF,
            Kind::Onnx => &ONNX,
            Kind::Npy => &NPY,
            Kind::Npz => &NPZ,
            Kind::Torch => &TORCH,
            Kind::Pickle => &PICKLE,
        }
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        match self.0 {
            Kind::Safetensors => safetensors::sniff(head),
            Kind::Gguf => gguf::sniff(head),
            Kind::Onnx => onnx::sniff(head),
            Kind::Npy => npy::sniff_npy(head),
            Kind::Npz => npy::sniff_npz(head),
            Kind::Torch => torch::sniff(head),
            Kind::Pickle => torch::sniff_pickle(path, head),
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let mut props = Map::new();
        match (self.0, op) {
            (Kind::Pickle, Op::Inspect) => {
                props.insert("preview_depth".into(), json!({"type": "integer", "description": "depth of the structure preview (default 3, max 8)"}));
            }
            (Kind::Pickle, Op::Query) => {
                props.insert("offset".into(), json!({"type": "integer", "description": "first opcode index to disassemble (default 0)"}));
                props.insert("limit".into(), json!({"type": "integer", "description": "opcodes to list (default 200, capped by max_rows)"}));
            }
            (_, Op::Inspect) => {
                props.insert("limit".into(), json!({"type": "integer", "description": "tensors listed in the summary (default 100)"}));
                if self.0 == Kind::Onnx {
                    props.insert("nodes".into(), json!({"type": "integer", "description": "graph nodes listed (default 0; use query what=nodes)"}));
                }
            }
            (_, Op::Query) => {
                if let Value::Object(f) = schema_filter() {
                    props.extend(f);
                }
                props.insert("offset".into(), json!({"type": "integer"}));
                props.insert("limit".into(), json!({"type": "integer", "description": "rows (default 200, capped by max_rows)"}));
                match self.0 {
                    Kind::Onnx => {
                        props.insert(
                            "what".into(),
                            json!({"enum": ["initializers", "nodes", "inputs", "outputs"], "description": "default initializers; nodes filter by name and op_type"}),
                        );
                        props.insert("op_type".into(), json!({"type": "string", "description": "nodes: exact op type, e.g. MatMul"}));
                    }
                    Kind::Gguf => {
                        props.insert("key".into(), json!({"type": "string", "description": "return one metadata value in full (capped by max_text), e.g. tokenizer.chat_template"}));
                    }
                    Kind::Safetensors | Kind::Npy | Kind::Npz => {
                        props.insert("stats".into(), json!({"type": "boolean", "description": "min/max/mean/std/NaN count of the matching tensors (bounded sample)"}));
                        props.insert("sample".into(), json!({"type": "integer", "description": "elements read per tensor for stats (default 1000000)"}));
                    }
                    _ => {}
                }
            }
            (_, Op::Convert) => {
                if self.0 != Kind::Pickle
                    && let Value::Object(f) = schema_filter()
                {
                    props.extend(f);
                }
            }
            _ => {}
        }
        json!({"type": "object", "properties": props})
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let m = load(self.0, ctx, path, args)?;
        let (summary, truncated) = summary(ctx, &m, args);
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        match self.0 {
            Kind::Pickle => return torch::disassemble(ctx, path, args),
            Kind::Onnx
                if args
                    .get("what")
                    .and_then(Value::as_str)
                    .is_some_and(|w| w != "initializers") =>
            {
                return onnx::query(ctx, path, args);
            }
            Kind::Gguf if args.get("key").is_some() => return gguf::query_key(ctx, path, args),
            _ => {}
        }
        let m = load(self.0, ctx, path, args)?;
        let hits = filter(&m.tensors, args);
        let offset = arg_usize(args, "offset").unwrap_or(0);
        let limit = arg_usize(args, "limit").unwrap_or(200).min(ctx.max_rows);
        let page: Vec<&Tensor> = hits.iter().skip(offset).take(limit).copied().collect();
        let want_stats = args.get("stats").and_then(Value::as_bool) == Some(true);
        let sample = arg_usize(args, "sample")
            .unwrap_or(1_000_000)
            .clamp(1, 100_000_000);
        let mut rows = Vec::with_capacity(page.len());
        for t in &page {
            ctx.check_deadline()?;
            let mut r = t.row();
            if want_stats {
                let st = match self.0 {
                    Kind::Safetensors => safetensors::stats(path, t, sample),
                    Kind::Npy => npy::stats_npy(path, sample),
                    Kind::Npz => npy::stats_npz(path, &t.name, sample),
                    _ => Err(FmtError::Unsupported(
                        "stats are available for safetensors, npy and npz".into(),
                    )),
                };
                r["stats"] = st.unwrap_or_else(|e| json!({"error": e.to_string()}));
            }
            rows.push(r);
        }
        let truncated = hits.len() > offset + page.len();
        let mut summary = json!({"matches": hits.len(), "offset": offset, "rows": rows});
        if truncated {
            summary["next_offset"] = json!(offset + page.len());
        }
        let truncated = truncated | cap_value(ctx, &mut summary);
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("model");
        if self.0 == Kind::Pickle {
            return torch::convert_pickle(ctx, path, to, args, stem);
        }
        let m = load(self.0, ctx, path, args)?;
        let hits = filter(&m.tensors, args);
        let out = match to {
            "csv" => {
                let out = ctx.out_path(&format!("{stem}.tensors"), "csv");
                let headers: Vec<String> = [
                    "name", "dtype", "shape", "params", "bytes", "offset", "note",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect();
                let rows: Vec<Vec<String>> = hits
                    .iter()
                    .map(|t| {
                        vec![
                            t.name.clone(),
                            t.dtype.clone(),
                            t.shape
                                .iter()
                                .map(u64::to_string)
                                .collect::<Vec<_>>()
                                .join("x"),
                            sat(t.numel()).to_string(),
                            t.bytes.map(|b| b.to_string()).unwrap_or_default(),
                            t.offset.map(|b| b.to_string()).unwrap_or_default(),
                            t.note.clone(),
                        ]
                    })
                    .collect();
                formats::table::write_csv(&headers, &rows, &out)?;
                out
            }
            "json" => {
                let out = ctx.out_path(stem, "json");
                let mut v = Map::new();
                v.insert("format".into(), json!(self.info().id));
                v.extend(m.meta.clone());
                v.insert(
                    "tensors".into(),
                    Value::Array(hits.iter().map(|t| t.row()).collect()),
                );
                if !m.issues.is_empty() {
                    v.insert("issues".into(), json!(m.issues));
                }
                let s = serde_json::to_vec_pretty(&Value::Object(v))
                    .map_err(|e| FmtError::Other(e.to_string()))?;
                std::fs::write(&out, s)?;
                out
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "convert to {other:?}; supported: csv, json"
                )));
            }
        };
        Ok(OpResult {
            summary: json!({"written": out.display().to_string(), "tensors": hits.len()}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        if self.0 == Kind::Pickle {
            return Err(FmtError::Unsupported("diff".into()));
        }
        let ma = load(self.0, ctx, a, args)?;
        let mb = load(self.0, ctx, b, args)?;
        let (summary, truncated) = diff_tensors(ctx, &ma, &mb);
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }
}

fn diff_tensors(ctx: &Ctx, a: &Model, b: &Model) -> (Value, bool) {
    let ib: HashMap<&str, &Tensor> = b.tensors.iter().map(|t| (t.name.as_str(), t)).collect();
    let ia: HashMap<&str, &Tensor> = a.tensors.iter().map(|t| (t.name.as_str(), t)).collect();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut same = 0usize;
    for t in &a.tensors {
        match ib.get(t.name.as_str()) {
            None => removed.push(t.row()),
            Some(u) if u.dtype != t.dtype || u.shape != t.shape => changed.push(json!({
                "name": t.name, "before": {"dtype": t.dtype, "shape": t.shape}, "after": {"dtype": u.dtype, "shape": u.shape},
            })),
            Some(_) => same += 1,
        }
    }
    let added: Vec<Value> = b
        .tensors
        .iter()
        .filter(|t| !ia.contains_key(t.name.as_str()))
        .map(Tensor::row)
        .collect();
    let pa: u128 = a.tensors.iter().map(Tensor::numel).sum();
    let pb: u128 = b.tensors.iter().map(Tensor::numel).sum();
    let mut meta_changed = Vec::new();
    for (k, v) in &a.meta {
        if b.meta.get(k) != Some(v) {
            meta_changed.push(k.clone());
        }
    }
    for k in b.meta.keys() {
        if !a.meta.contains_key(k) {
            meta_changed.push(k.clone());
        }
    }
    let cap = ctx.max_rows;
    let truncated = added.len() > cap || removed.len() > cap || changed.len() > cap;
    let counts = json!({"added": added.len(), "removed": removed.len(), "changed": changed.len(), "unchanged": same});
    let mut v = json!({
        "identical_tensor_table": added.is_empty() && removed.is_empty() && changed.is_empty(),
        "counts": counts,
        "parameters": {"before": sat(pa), "after": sat(pb)},
        "added": added.into_iter().take(cap).collect::<Vec<_>>(),
        "removed": removed.into_iter().take(cap).collect::<Vec<_>>(),
        "changed": changed.into_iter().take(cap).collect::<Vec<_>>(),
        "metadata_keys_changed": meta_changed,
    });
    let t = cap_value(ctx, &mut v);
    (v, truncated | t)
}
