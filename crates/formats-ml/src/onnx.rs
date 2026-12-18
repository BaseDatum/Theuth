//! ONNX `ModelProto`, read by a streaming protobuf walker: only the fields below are decoded and every tensor
//! payload (`raw_data`, `float_data`, …) is skipped by length, so a 2 GB model costs a few KB of memory. Field
//! numbers follow onnx/onnx.proto (IR 3–11).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use formats::{Ctx, FmtError, OpResult};
use serde_json::{Map, Value, json};

use crate::{Model, Tensor, numel};

pub(crate) fn sniff(head: &[u8]) -> u8 {
    // Field 1 (ir_version, varint 1..=20) then another ModelProto field key.
    if head.len() >= 3
        && head[0] == 0x08
        && (1..=20).contains(&head[1])
        && matches!(
            head[2],
            0x12 | 0x1a | 0x22 | 0x28 | 0x32 | 0x3a | 0x42 | 0x72
        )
    {
        45
    } else {
        0
    }
}

/// (name, bytes per element; 0 = variable) of a TensorProto.DataType.
fn elem_type(t: u64) -> (String, u64) {
    let (n, s) = match t {
        1 => ("float32", 4),
        2 => ("uint8", 1),
        3 => ("int8", 1),
        4 => ("uint16", 2),
        5 => ("int16", 2),
        6 => ("int32", 4),
        7 => ("int64", 8),
        8 => ("string", 0),
        9 => ("bool", 1),
        10 => ("float16", 2),
        11 => ("float64", 8),
        12 => ("uint32", 4),
        13 => ("uint64", 8),
        14 => ("complex64", 8),
        15 => ("complex128", 16),
        16 => ("bfloat16", 2),
        17 => ("float8e4m3fn", 1),
        18 => ("float8e4m3fnuz", 1),
        19 => ("float8e5m2", 1),
        20 => ("float8e5m2fnuz", 1),
        21 => ("uint4", 0),
        22 => ("int4", 0),
        23 => ("float4e2m1", 0),
        24 => ("float8e8m0", 1),
        0 => ("undefined", 0),
        t => return (format!("type{t}"), 0),
    };
    (n.to_string(), s)
}

struct Pb {
    r: BufReader<File>,
    pos: u64,
    len: u64,
}

const VARINT: u8 = 0;
const I64: u8 = 1;
const LEN: u8 = 2;
const I32: u8 = 5;

impl Pb {
    fn byte(&mut self) -> io::Result<u8> {
        let mut b = [0u8];
        self.r.read_exact(&mut b)?;
        self.pos += 1;
        Ok(b[0])
    }
    fn varint(&mut self) -> io::Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "varint longer than 10 bytes",
        ))
    }
    fn key(&mut self) -> io::Result<(u64, u8)> {
        let k = self.varint()?;
        Ok((k >> 3, (k & 7) as u8))
    }
    fn skip(&mut self, n: u64) -> io::Result<()> {
        if self.pos.saturating_add(n) > self.len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "field runs past the end of the file",
            ));
        }
        self.r.seek_relative(n as i64)?;
        self.pos += n;
        Ok(())
    }
    fn skip_field(&mut self, wire: u8) -> io::Result<()> {
        match wire {
            VARINT => self.varint().map(|_| ()),
            I64 => self.skip(8),
            I32 => self.skip(4),
            LEN => {
                let n = self.varint()?;
                self.skip(n)
            }
            w => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported wire type {w}"),
            )),
        }
    }
    /// End offset of a length-delimited field whose length comes next.
    fn sub(&mut self) -> io::Result<u64> {
        let n = self.varint()?;
        let end = self.pos.saturating_add(n);
        if end > self.len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "message runs past the end of the file",
            ));
        }
        Ok(end)
    }
    fn string(&mut self, keep: usize) -> io::Result<String> {
        let n = self.varint()?;
        if self.pos.saturating_add(n) > self.len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "string runs past the end of the file",
            ));
        }
        let k = n.min(keep as u64) as usize;
        let mut v = vec![0u8; k];
        self.r.read_exact(&mut v)?;
        self.pos += k as u64;
        self.skip(n - k as u64)?;
        let mut s = String::from_utf8_lossy(&v).into_owned();
        if (k as u64) < n {
            s.push('…');
        }
        Ok(s)
    }
}

#[derive(Default)]
pub(crate) struct Node {
    pub name: String,
    pub op_type: String,
    pub domain: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub graph: String,
}

#[derive(Default)]
struct Walk {
    nodes: Vec<Node>,
    ops: BTreeMap<String, u64>,
    inits: Vec<Tensor>,
    external: BTreeMap<String, u64>,
    subgraphs: u64,
    inputs: Vec<Value>,
    outputs: Vec<Value>,
    graph_name: String,
    keep_nodes: usize,
    node_count: u64,
}

const NAME: usize = 1024;

fn io(e: io::Error) -> FmtError {
    FmtError::Parse(format!("protobuf: {e}"))
}

impl Walk {
    fn graph(
        &mut self,
        pb: &mut Pb,
        ctx: &Ctx,
        end: u64,
        path: &str,
        depth: u32,
    ) -> Result<(), FmtError> {
        if depth > 16 {
            return Err(FmtError::Parse("subgraphs nested deeper than 16".into()));
        }
        let mut name = String::new();
        let mut ins = Vec::new();
        let mut outs = Vec::new();
        while pb.pos < end {
            let (f, w) = pb.key().map_err(io)?;
            match (f, w) {
                (1, LEN) => {
                    let e = pb.sub().map_err(io)?;
                    self.node(pb, ctx, e, path, depth)?;
                }
                (2, LEN) => name = pb.string(NAME).map_err(io)?,
                (5, LEN) => {
                    let e = pb.sub().map_err(io)?;
                    let t = tensor(pb, e)?;
                    self.add_init(t, path);
                }
                (15, LEN) => {
                    // SparseTensorProto: 1 values, 2 indices, 3 dims.
                    let e = pb.sub().map_err(io)?;
                    let mut dims = Vec::new();
                    let mut vals: Option<Tensor> = None;
                    while pb.pos < e {
                        let (f, w) = pb.key().map_err(io)?;
                        match (f, w) {
                            (1, LEN) => {
                                let e2 = pb.sub().map_err(io)?;
                                vals = Some(tensor(pb, e2)?);
                            }
                            (3, VARINT) => dims.push(pb.varint().map_err(io)?),
                            (3, LEN) => {
                                let e2 = pb.sub().map_err(io)?;
                                while pb.pos < e2 {
                                    dims.push(pb.varint().map_err(io)?);
                                }
                            }
                            _ => pb.skip_field(w).map_err(io)?,
                        }
                    }
                    if let Some(mut t) = vals {
                        t.note = format!("sparse, {} stored values", numel(&t.shape));
                        t.shape = dims;
                        self.add_init(t, path);
                    }
                }
                (11, LEN) | (12, LEN) if depth == 0 => {
                    let e = pb.sub().map_err(io)?;
                    let v = value_info(pb, e)?;
                    if f == 11 { ins.push(v) } else { outs.push(v) }
                }
                _ => pb.skip_field(w).map_err(io)?,
            }
        }
        if depth == 0 {
            // IR < 4 also lists initializers as inputs; keep only the real ones.
            let init: std::collections::HashSet<&str> =
                self.inits.iter().map(|t| t.name.as_str()).collect();
            self.inputs = ins
                .into_iter()
                .filter(|v| !v["name"].as_str().is_some_and(|n| init.contains(n)))
                .collect();
            self.outputs = outs;
            self.graph_name = name;
        }
        Ok(())
    }

    fn add_init(&mut self, mut t: Tensor, path: &str) {
        if let Some(loc) = t.note.strip_prefix("external: ") {
            *self
                .external
                .entry(loc.split(" @").next().unwrap_or(loc).to_string())
                .or_default() += t.bytes.unwrap_or(0);
        }
        if !path.is_empty() {
            t.name = format!("{path}/{}", t.name);
        }
        self.inits.push(t);
    }

    fn node(
        &mut self,
        pb: &mut Pb,
        ctx: &Ctx,
        end: u64,
        path: &str,
        depth: u32,
    ) -> Result<(), FmtError> {
        self.node_count += 1;
        if self.node_count.is_multiple_of(1024) {
            ctx.check_deadline()?;
        }
        let mut n = Node {
            graph: path.to_string(),
            ..Default::default()
        };
        while pb.pos < end {
            let (f, w) = pb.key().map_err(io)?;
            match (f, w) {
                (1, LEN) => n.inputs.push(pb.string(NAME).map_err(io)?),
                (2, LEN) => n.outputs.push(pb.string(NAME).map_err(io)?),
                (3, LEN) => n.name = pb.string(NAME).map_err(io)?,
                (4, LEN) => n.op_type = pb.string(NAME).map_err(io)?,
                (7, LEN) => n.domain = pb.string(NAME).map_err(io)?,
                (5, LEN) => {
                    // AttributeProto: 1 name, 6 g (GraphProto), 11 graphs.
                    let e = pb.sub().map_err(io)?;
                    let mut an = String::new();
                    while pb.pos < e {
                        let (f, w) = pb.key().map_err(io)?;
                        match (f, w) {
                            (1, LEN) => an = pb.string(NAME).map_err(io)?,
                            (6, LEN) | (11, LEN) => {
                                let ge = pb.sub().map_err(io)?;
                                self.subgraphs += 1;
                                let label = format!(
                                    "{}{}:{}",
                                    if path.is_empty() { "" } else { "/" },
                                    n.name,
                                    an
                                );
                                let sub_path = format!("{path}{label}");
                                self.graph(pb, ctx, ge, &sub_path, depth + 1)?;
                            }
                            _ => pb.skip_field(w).map_err(io)?,
                        }
                    }
                }
                _ => pb.skip_field(w).map_err(io)?,
            }
        }
        let op = if n.domain.is_empty() || n.domain == "ai.onnx" {
            n.op_type.clone()
        } else {
            format!("{}::{}", n.domain, n.op_type)
        };
        *self.ops.entry(op).or_default() += 1;
        if self.nodes.len() < self.keep_nodes {
            self.nodes.push(n);
        }
        Ok(())
    }
}

/// TensorProto header fields; payloads are skipped and only counted.
fn tensor(pb: &mut Pb, end: u64) -> Result<Tensor, FmtError> {
    let mut dims = Vec::new();
    let mut dt = 0u64;
    let mut name = String::new();
    let mut payload = 0u64;
    let mut ext: BTreeMap<String, String> = BTreeMap::new();
    let mut location = 0u64;
    while pb.pos < end {
        let (f, w) = pb.key().map_err(io)?;
        match (f, w) {
            (1, VARINT) => dims.push(pb.varint().map_err(io)?),
            (1, LEN) => {
                let e = pb.sub().map_err(io)?;
                while pb.pos < e {
                    dims.push(pb.varint().map_err(io)?);
                }
            }
            (2, VARINT) => dt = pb.varint().map_err(io)?,
            (8, LEN) => name = pb.string(NAME).map_err(io)?,
            (13, LEN) => {
                let e = pb.sub().map_err(io)?;
                let (mut k, mut v) = (String::new(), String::new());
                while pb.pos < e {
                    let (f, w) = pb.key().map_err(io)?;
                    match (f, w) {
                        (1, LEN) => k = pb.string(256).map_err(io)?,
                        (2, LEN) => v = pb.string(1024).map_err(io)?,
                        _ => pb.skip_field(w).map_err(io)?,
                    }
                }
                ext.insert(k, v);
            }
            (14, VARINT) => location = pb.varint().map_err(io)?,
            (4 | 5 | 6 | 7 | 9 | 10 | 11, LEN) => {
                let n = pb.varint().map_err(io)?;
                payload += n;
                pb.skip(n).map_err(io)?;
            }
            (4 | 5, I32) => {
                payload += 4;
                pb.skip(4).map_err(io)?;
            }
            (10 | 11, I64) => {
                payload += 8;
                pb.skip(8).map_err(io)?;
            }
            (5 | 7 | 11, VARINT) => {
                payload += 8;
                pb.varint().map_err(io)?;
            }
            _ => pb.skip_field(w).map_err(io)?,
        }
    }
    let (dtype, size) = elem_type(dt);
    let mut t = Tensor::new(name, dtype, dims);
    if size > 0 {
        t.bytes = u64::try_from(t.numel() * u128::from(size)).ok();
    } else if payload > 0 {
        t.bytes = Some(payload);
    }
    if location == 1 || ext.contains_key("location") {
        let loc = ext.get("location").cloned().unwrap_or_default();
        t.note = match ext.get("offset") {
            Some(o) => format!("external: {loc} @{o}"),
            None => format!("external: {loc}"),
        };
        if let Some(l) = ext.get("length").and_then(|l| l.parse().ok()) {
            t.bytes = Some(l);
        }
    }
    Ok(t)
}

/// ValueInfoProto → {"name", "type"} with a shape like `float32[batch,3]`.
fn value_info(pb: &mut Pb, end: u64) -> Result<Value, FmtError> {
    let mut name = String::new();
    let mut ty = String::from("?");
    while pb.pos < end {
        let (f, w) = pb.key().map_err(io)?;
        match (f, w) {
            (1, LEN) => name = pb.string(NAME).map_err(io)?,
            (2, LEN) => {
                let e = pb.sub().map_err(io)?;
                ty = type_proto(pb, e, 0)?;
            }
            _ => pb.skip_field(w).map_err(io)?,
        }
    }
    Ok(json!({"name": name, "type": ty}))
}

fn type_proto(pb: &mut Pb, end: u64, depth: u32) -> Result<String, FmtError> {
    if depth > 8 {
        return Err(FmtError::Parse("TypeProto nested deeper than 8".into()));
    }
    let mut out = String::from("?");
    while pb.pos < end {
        let (f, w) = pb.key().map_err(io)?;
        match (f, w) {
            (1 | 9, LEN) => {
                // Tensor / SparseTensor: 1 elem_type, 2 shape { repeated dim { 1 dim_value | 2 dim_param } }.
                let e = pb.sub().map_err(io)?;
                let mut et = String::from("?");
                let mut dims: Option<Vec<String>> = None;
                while pb.pos < e {
                    let (f, w) = pb.key().map_err(io)?;
                    match (f, w) {
                        (1, VARINT) => et = elem_type(pb.varint().map_err(io)?).0,
                        (2, LEN) => {
                            let se = pb.sub().map_err(io)?;
                            let mut ds = Vec::new();
                            while pb.pos < se {
                                let (f, w) = pb.key().map_err(io)?;
                                if (f, w) != (1, LEN) {
                                    pb.skip_field(w).map_err(io)?;
                                    continue;
                                }
                                let de = pb.sub().map_err(io)?;
                                let mut d = String::from("?");
                                while pb.pos < de {
                                    let (f, w) = pb.key().map_err(io)?;
                                    match (f, w) {
                                        (1, VARINT) => {
                                            d = (pb.varint().map_err(io)? as i64).to_string()
                                        }
                                        (2, LEN) => d = pb.string(128).map_err(io)?,
                                        _ => pb.skip_field(w).map_err(io)?,
                                    }
                                }
                                ds.push(d);
                            }
                            dims = Some(ds);
                        }
                        _ => pb.skip_field(w).map_err(io)?,
                    }
                }
                let sparse = if f == 9 { "sparse " } else { "" };
                out = match dims {
                    Some(d) => format!("{sparse}{et}[{}]", d.join(",")),
                    None => format!("{sparse}{et}[?rank]"),
                };
            }
            (4 | 8, LEN) => {
                // Sequence / Optional: 1 elem_type (TypeProto).
                let e = pb.sub().map_err(io)?;
                let mut inner = String::from("?");
                while pb.pos < e {
                    let (g, w) = pb.key().map_err(io)?;
                    if (g, w) == (1, LEN) {
                        let e2 = pb.sub().map_err(io)?;
                        inner = type_proto(pb, e2, depth + 1)?;
                    } else {
                        pb.skip_field(w).map_err(io)?;
                    }
                }
                out = format!("{}<{inner}>", if f == 4 { "seq" } else { "optional" });
            }
            (5, LEN) => {
                // Map: 1 key_type, 2 value_type.
                let e = pb.sub().map_err(io)?;
                let (mut k, mut v) = (String::from("?"), String::from("?"));
                while pb.pos < e {
                    let (g, w) = pb.key().map_err(io)?;
                    match (g, w) {
                        (1, VARINT) => k = elem_type(pb.varint().map_err(io)?).0,
                        (2, LEN) => {
                            let e2 = pb.sub().map_err(io)?;
                            v = type_proto(pb, e2, depth + 1)?;
                        }
                        _ => pb.skip_field(w).map_err(io)?,
                    }
                }
                out = format!("map<{k},{v}>");
            }
            _ => pb.skip_field(w).map_err(io)?,
        }
    }
    Ok(out)
}

fn walk(ctx: &Ctx, path: &Path, keep_nodes: usize) -> Result<(Map<String, Value>, Walk), FmtError> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut pb = Pb {
        r: BufReader::new(f),
        pos: 0,
        len,
    };
    let mut meta = Map::new();
    let mut w = Walk {
        keep_nodes,
        ..Default::default()
    };
    let mut opsets = Vec::new();
    let mut props = Map::new();
    let mut functions = Vec::new();
    let mut saw_graph = false;
    while pb.pos < len {
        let (f, wt) = pb.key().map_err(io)?;
        match (f, wt) {
            (1, VARINT) => {
                meta.insert("ir_version".into(), json!(pb.varint().map_err(io)?));
            }
            (2, LEN) => {
                meta.insert("producer_name".into(), json!(pb.string(NAME).map_err(io)?));
            }
            (3, LEN) => {
                meta.insert(
                    "producer_version".into(),
                    json!(pb.string(NAME).map_err(io)?),
                );
            }
            (4, LEN) => {
                meta.insert("domain".into(), json!(pb.string(NAME).map_err(io)?));
            }
            (5, VARINT) => {
                meta.insert("model_version".into(), json!(pb.varint().map_err(io)?));
            }
            (6, LEN) => {
                meta.insert("doc_string".into(), json!(pb.string(4096).map_err(io)?));
            }
            (7, LEN) => {
                let e = pb.sub().map_err(io)?;
                w.graph(&mut pb, ctx, e, "", 0)?;
                saw_graph = true;
            }
            (8, LEN) => {
                let e = pb.sub().map_err(io)?;
                let (mut d, mut v) = (String::new(), 0u64);
                while pb.pos < e {
                    let (g, w2) = pb.key().map_err(io)?;
                    match (g, w2) {
                        (1, LEN) => d = pb.string(NAME).map_err(io)?,
                        (2, VARINT) => v = pb.varint().map_err(io)?,
                        _ => pb.skip_field(w2).map_err(io)?,
                    }
                }
                opsets.push(json!({"domain": if d.is_empty() { "ai.onnx".to_string() } else { d }, "version": v}));
            }
            (14, LEN) => {
                let e = pb.sub().map_err(io)?;
                let (mut k, mut v) = (String::new(), String::new());
                while pb.pos < e {
                    let (g, w2) = pb.key().map_err(io)?;
                    match (g, w2) {
                        (1, LEN) => k = pb.string(NAME).map_err(io)?,
                        (2, LEN) => v = pb.string(4096).map_err(io)?,
                        _ => pb.skip_field(w2).map_err(io)?,
                    }
                }
                props.insert(k, json!(v));
            }
            (25, LEN) => {
                // FunctionProto: 1 name, 10 domain.
                let e = pb.sub().map_err(io)?;
                let mut n = String::new();
                while pb.pos < e {
                    let (g, w2) = pb.key().map_err(io)?;
                    if (g, w2) == (1, LEN) {
                        n = pb.string(NAME).map_err(io)?;
                    } else {
                        pb.skip_field(w2).map_err(io)?;
                    }
                }
                functions.push(n);
            }
            _ => pb.skip_field(wt).map_err(io)?,
        }
    }
    if !saw_graph {
        return Err(FmtError::Parse(
            "no graph field: not an ONNX ModelProto".into(),
        ));
    }
    meta.insert("opset_import".into(), json!(opsets));
    if !props.is_empty() {
        meta.insert("metadata_props".into(), Value::Object(props));
    }
    if !functions.is_empty() {
        meta.insert("functions".into(), json!(functions));
    }
    Ok((meta, w))
}

fn node_row(n: &Node) -> Value {
    let mut v =
        json!({"name": n.name, "op_type": n.op_type, "inputs": n.inputs, "outputs": n.outputs});
    if !n.domain.is_empty() {
        v["domain"] = json!(n.domain);
    }
    if !n.graph.is_empty() {
        v["graph"] = json!(n.graph);
    }
    v
}

pub(crate) fn load(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let (meta, w) = walk(ctx, path, ctx.max_rows)?;
    let mut m = Model {
        meta,
        ..Default::default()
    };
    m.set("graph_name", json!(w.graph_name));
    m.set("inputs", json!(w.inputs));
    m.set("outputs", json!(w.outputs));
    m.set("node_count", json!(w.node_count));
    m.set("subgraphs", json!(w.subgraphs));
    let mut hist: Vec<(String, u64)> = w.ops.into_iter().collect();
    hist.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let hist: Map<String, Value> = hist.into_iter().map(|(k, v)| (k, json!(v))).collect();
    m.set("op_histogram", Value::Object(hist));
    if !w.external.is_empty() {
        let dir = path.parent().unwrap_or(Path::new("."));
        let ext: Vec<Value> = w
            .external
            .iter()
            .map(|(loc, bytes)| {
                // Display only: the location is not opened. Report whether a sibling of that name exists.
                let safe = !loc.contains("..") && !Path::new(loc).is_absolute();
                let present = safe && dir.join(loc).is_file();
                json!({"location": loc, "bytes": bytes, "present": present})
            })
            .collect();
        m.set("external_data", json!(ext));
    }
    m.tensors = w.inits;
    Ok(m)
}

/// `what` = nodes / inputs / outputs.
pub(crate) fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let what = args.get("what").and_then(Value::as_str).unwrap_or("nodes");
    let (_, w) = walk(ctx, path, usize::MAX)?;
    let offset = crate::arg_usize(args, "offset").unwrap_or(0);
    let limit = crate::arg_usize(args, "limit")
        .unwrap_or(200)
        .min(ctx.max_rows);
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let op = args.get("op_type").and_then(Value::as_str);
    let rows: Vec<Value> = match what {
        "nodes" => w
            .nodes
            .iter()
            .filter(|n| op.is_none_or(|o| n.op_type.eq_ignore_ascii_case(o)))
            .filter(|n| {
                name.as_deref()
                    .is_none_or(|s| n.name.to_lowercase().contains(s))
            })
            .map(node_row)
            .collect(),
        "inputs" => w.inputs,
        "outputs" => w.outputs,
        other => {
            return Err(FmtError::Args(format!(
                "what={other:?}; use initializers, nodes, inputs or outputs"
            )));
        }
    };
    let total = rows.len();
    let page: Vec<Value> = rows.into_iter().skip(offset).take(limit).collect();
    let truncated = total > offset + page.len();
    let mut summary = json!({"what": what, "matches": total, "offset": offset, "rows": page});
    if truncated {
        summary["next_offset"] = json!(offset + limit);
    }
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}
