//! PyTorch checkpoints and plain pickles. `torch.save` writes either a zip (`<prefix>/data.pkl` plus one
//! `<prefix>/data/<key>` member per storage; TorchScript adds `code/` and `constants.pkl`) or, before 1.6, five
//! chained pickles followed by raw storages. Tensors are recovered from the opcode scan's inert tree
//! (`torch._utils._rebuild_tensor_v2(storage, offset, size, stride, …)` call records); nothing is unpickled.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Value, json};

use crate::pickle::{self, Id, Limits, Node, Scan, Streamed};
use crate::{Model, Tensor};

const LEGACY_MAGIC: &[u8] = &[
    0x80, 0x02, 0x8a, 0x0a, 0x6c, 0xfc, 0x9c, 0x46, 0xf9, 0x20, 0x6a, 0xa8, 0x50, 0x19,
];
/// Bytes of one pickle member scanned at most.
const MAX_PICKLE: u64 = 1 << 30;
const MAX_MEMBERS: usize = 200_000;
const MAX_PKL_MEMBERS: usize = 32;

fn zip_first_name(head: &[u8]) -> Option<&[u8]> {
    if head.len() < 30 || !head.starts_with(b"PK\x03\x04") {
        return None;
    }
    let n = usize::from(u16::from_le_bytes([head[26], head[27]]));
    head.get(30..30 + n)
}

pub(crate) fn sniff(head: &[u8]) -> u8 {
    if head.starts_with(LEGACY_MAGIC) {
        return 95;
    }
    match zip_first_name(head) {
        Some(n) if n.ends_with(b"data.pkl") => 90,
        Some(n)
            if n.ends_with(b".pkl")
                || n.windows(6).any(|w| w == b"/code/")
                || n.ends_with(b"/version") =>
        {
            80
        }
        _ => 0,
    }
}

pub(crate) fn sniff_pickle(path: &Path, head: &[u8]) -> u8 {
    if pickle::has_proto_header(head) {
        return 40;
    }
    let ext = formats::ext_of(path);
    // Protocol 0/1 pickles have no header: trust the extension plus a plausible first opcode.
    if matches!(ext.as_str(), "pkl" | "pickle" | "joblib")
        && head.first().is_some_and(|b| b"(cdl]}SVIFLNX".contains(b))
    {
        return 25;
    }
    0
}

/// (dtype, bytes per element) of a torch storage class or dtype name.
fn torch_dtype(name: &str) -> Option<(&'static str, u64)> {
    let base = name
        .trim_start_matches("torch.")
        .trim_end_matches("Storage");
    Some(match base {
        "Float" | "float32" | "float" => ("float32", 4),
        "Double" | "float64" | "double" => ("float64", 8),
        "Half" | "float16" | "half" => ("float16", 2),
        "BFloat16" | "bfloat16" => ("bfloat16", 2),
        "Long" | "int64" | "long" => ("int64", 8),
        "Int" | "int32" | "int" => ("int32", 4),
        "Short" | "int16" | "short" => ("int16", 2),
        "Char" | "int8" => ("int8", 1),
        "Byte" | "uint8" | "Untyped" => ("uint8", 1),
        "Bool" | "bool" => ("bool", 1),
        "ComplexFloat" | "complex64" | "cfloat" => ("complex64", 8),
        "ComplexDouble" | "complex128" | "cdouble" => ("complex128", 16),
        "QInt8" | "qint8" => ("qint8", 1),
        "QUInt8" | "quint8" => ("quint8", 1),
        "QInt32" | "qint32" => ("qint32", 4),
        "QUInt4x2" | "quint4x2" => ("quint4x2", 1),
        "UInt16" | "uint16" => ("uint16", 2),
        "UInt32" | "uint32" => ("uint32", 4),
        "UInt64" | "uint64" => ("uint64", 8),
        "Float8_e4m3fn" | "float8_e4m3fn" => ("float8_e4m3fn", 1),
        "Float8_e5m2" | "float8_e5m2" => ("float8_e5m2", 1),
        "Float8_e4m3fnuz" | "float8_e4m3fnuz" => ("float8_e4m3fnuz", 1),
        "Float8_e5m2fnuz" | "float8_e5m2fnuz" => ("float8_e5m2fnuz", 1),
        "float8_e8m0fnu" => ("float8_e8m0fnu", 1),
        _ => return None,
    })
}

/// A tensor recovered from the scan.
struct Found {
    name: String,
    dtype: String,
    elsize: Option<u64>,
    shape: Vec<u64>,
    stride: Vec<u64>,
    key: String,
    offset: u64,
    location: String,
    param: bool,
    numpy: bool,
}

fn int(s: &Scan, id: Id) -> Option<i64> {
    match s.node(id) {
        Node::Int(i) => Some(*i),
        Node::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn ints(s: &Scan, id: Id) -> Option<Vec<u64>> {
    match s.node(id) {
        Node::Tuple(v) | Node::List(v) => v
            .iter()
            .map(|&x| int(s, x).and_then(|i| u64::try_from(i).ok()))
            .collect(),
        _ => None,
    }
}

fn tuple(s: &Scan, id: Id) -> &[Id] {
    match s.node(id) {
        Node::Tuple(v) | Node::List(v) => v,
        _ => &[],
    }
}

fn text(s: &Scan, id: Id) -> Option<String> {
    match s.node(id) {
        Node::Str(t) => Some(t.clone()),
        Node::Int(i) => Some(i.to_string()),
        _ => None,
    }
}

struct Walker<'a> {
    s: &'a Scan,
    out: Vec<Found>,
    seen: HashSet<Id>,
    limit: usize,
}

impl Walker<'_> {
    fn walk(&mut self, id: Id, path: &str, depth: u32) {
        if depth > 64 || self.out.len() >= self.limit || !self.seen.insert(id) {
            return;
        }
        let s = self.s;
        let join = |k: &str| {
            if path.is_empty() {
                k.to_string()
            } else {
                format!("{path}.{k}")
            }
        };
        match s.node(id) {
            Node::Dict(items) => self.items(items, path, depth),
            Node::Tuple(v) | Node::List(v) => {
                for (i, &x) in v.iter().enumerate() {
                    self.walk(x, &join(&i.to_string()), depth + 1);
                }
            }
            Node::Call {
                callee,
                args,
                items,
                list,
                state,
            } => {
                if self.call(*callee, *args, path, false, depth) {
                    return;
                }
                self.items(items, path, depth);
                for (i, &x) in list.iter().enumerate() {
                    self.walk(x, &join(&i.to_string()), depth + 1);
                }
                if let Some(st) = state {
                    self.walk(*st, path, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn items(&mut self, items: &[(Id, Id)], path: &str, depth: u32) {
        for &(k, v) in items {
            let Some(key) = text(self.s, k) else { continue };
            // nn.Module state: parameters/buffers/submodules are attribute dicts; keep state_dict-style names.
            let p = if matches!(key.as_str(), "_parameters" | "_buffers" | "_modules") {
                path.to_string()
            } else if path.is_empty() {
                key
            } else {
                format!("{path}.{key}")
            };
            self.walk(v, &p, depth + 1);
        }
    }

    /// A call record that rebuilds a tensor; true when handled.
    fn call(&mut self, callee: Id, args: Id, path: &str, param: bool, depth: u32) -> bool {
        let s = self.s;
        let Some(name) = s.global_name(callee) else {
            return false;
        };
        let a = tuple(s, args);
        match name.as_str() {
            "torch._utils._rebuild_tensor"
            | "torch._utils._rebuild_tensor_v2"
            | "torch._utils._rebuild_tensor_v3"
            | "torch._utils._rebuild_qtensor" => {
                if let Some(mut f) = self.tensor(a, path) {
                    f.param = param;
                    if name.ends_with("_v3")
                        && let Some(d) = a
                            .get(6)
                            .and_then(|&d| s.global_name(d))
                            .and_then(|d| torch_dtype(&d))
                    {
                        f.dtype = d.0.into();
                        f.elsize = Some(d.1);
                    }
                    self.out.push(f);
                }
                true
            }
            "torch._utils._rebuild_parameter" | "torch._utils._rebuild_parameter_with_state" => {
                if let Some(&data) = a.first() {
                    match s.node(data) {
                        Node::Call { callee, args, .. } => {
                            if !self.call(*callee, *args, path, true, depth + 1) {
                                self.walk(data, path, depth + 1);
                            }
                        }
                        _ => self.walk(data, path, depth + 1),
                    }
                }
                true
            }
            "torch._tensor._rebuild_from_type_v2" => {
                // (func, type, args, state): the tensor is func(*args).
                if let (Some(&func), Some(&inner)) = (a.first(), a.get(2)) {
                    let p = a
                        .get(1)
                        .and_then(|&t| s.global_name(t))
                        .is_some_and(|t| t.ends_with("Parameter"));
                    return self.call(func, inner, path, param || p, depth + 1);
                }
                true
            }
            // numpy arrays are listed by `numpy_arrays` from their BUILD state.
            _ => false,
        }
    }

    fn tensor(&self, a: &[Id], path: &str) -> Option<Found> {
        let s = self.s;
        let storage = *a.first()?;
        let Node::PersId(pid) = s.node(storage) else {
            return None;
        };
        let p = tuple(s, *pid);
        // ('storage', storage_type, key, location, numel[, view_metadata])
        let cls = p.get(1).and_then(|&c| s.global_name(c)).unwrap_or_default();
        let key = p.get(2).and_then(|&k| text(s, k)).unwrap_or_default();
        let location = p.get(3).and_then(|&k| text(s, k)).unwrap_or_default();
        let (dtype, elsize) = match torch_dtype(cls.rsplit('.').next().unwrap_or("")) {
            Some((d, e)) => (d.to_string(), Some(e)),
            None => (if cls.is_empty() { "?".into() } else { cls }, None),
        };
        let offset = a
            .get(1)
            .and_then(|&o| int(s, o))
            .and_then(|i| u64::try_from(i).ok())
            .unwrap_or(0);
        let shape = a.get(2).and_then(|&x| ints(s, x)).unwrap_or_default();
        let stride = a.get(3).and_then(|&x| ints(s, x)).unwrap_or_default();
        Some(Found {
            name: path.to_string(),
            dtype,
            elsize,
            shape,
            stride,
            key,
            offset,
            location,
            param: false,
            numpy: false,
        })
    }
}

/// numpy arrays pickled inside the stream (`_reconstruct` + BUILD state).
fn numpy_arrays(s: &Scan, limit: usize) -> Vec<Found> {
    let mut out = Vec::new();
    for n in &s.nodes {
        if out.len() >= limit {
            break;
        }
        let Node::Call {
            callee,
            state: Some(st),
            ..
        } = n
        else {
            continue;
        };
        let Some(name) = s.global_name(*callee) else {
            continue;
        };
        if !name.ends_with("multiarray._reconstruct") {
            continue;
        }
        let st = tuple(s, *st);
        let shape = st.get(1).and_then(|&x| ints(s, x)).unwrap_or_default();
        let dtype = st
            .get(2)
            .and_then(|&d| match s.node(d) {
                Node::Call { args, .. } => tuple(s, *args).first().and_then(|&c| text(s, c)),
                _ => None,
            })
            .map(|code| crate::npy::dtype_name(&code))
            .unwrap_or_else(|| "?".into());
        out.push(Found {
            name: format!("ndarray#{}", out.len()),
            dtype,
            elsize: None,
            shape,
            stride: vec![],
            key: String::new(),
            offset: 0,
            location: String::new(),
            param: false,
            numpy: true,
        });
    }
    out
}

fn found_tensors(s: &Scan, root: Id, limit: usize) -> Vec<Found> {
    let mut w = Walker {
        s,
        out: Vec::new(),
        seen: HashSet::new(),
        limit,
    };
    w.walk(root, "", 0);
    w.out
}

/// Elements the view touches: offset + 1 + Σ (size−1)·stride (0 for an empty tensor).
fn extent(f: &Found) -> u128 {
    if f.shape.contains(&0) {
        return 0;
    }
    if f.stride.len() != f.shape.len() {
        return u128::from(f.offset) + crate::numel(&f.shape);
    }
    let span: u128 = f
        .shape
        .iter()
        .zip(&f.stride)
        .map(|(&n, &st)| u128::from(n - 1) * u128::from(st))
        .sum();
    u128::from(f.offset) + span + 1
}

fn to_tensor(f: &Found) -> Tensor {
    let mut t = Tensor::new(f.name.clone(), f.dtype.clone(), f.shape.clone());
    if let Some(e) = f.elsize {
        t.bytes = u64::try_from(t.numel() * u128::from(e)).ok();
    }
    let mut note = Vec::new();
    if f.numpy {
        note.push("numpy array".to_string());
    } else {
        note.push(format!("storage {}", f.key));
        if f.offset > 0 {
            note.push(format!("offset {}", f.offset));
        }
    }
    if f.param {
        note.push("parameter".into());
    }
    if !f.location.is_empty() && f.location != "cpu" {
        note.push(f.location.clone());
    }
    t.note = note.join(", ");
    t
}

fn limits(ctx: &Ctx) -> Limits {
    Limits::new(ctx.deadline)
}

fn zip_err(e: zip::result::ZipError) -> FmtError {
    FmtError::Parse(format!("zip: {e}"))
}

pub(crate) fn load(ctx: &Ctx, path: &Path, args: &Value) -> Result<Model, FmtError> {
    let mut head = [0u8; 64];
    let n = File::open(path)?.read(&mut head)?;
    let head = &head[..n];
    if head.starts_with(b"PK\x03\x04") {
        load_zip(ctx, path)
    } else if head.starts_with(LEGACY_MAGIC) {
        load_legacy(ctx, path)
    } else {
        let mut m = load_pickle(ctx, path, args)?;
        m.set("container", json!("plain pickle"));
        Ok(m)
    }
}

fn load_zip(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let mut z = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(zip_err)?;
    if z.len() > MAX_MEMBERS {
        return Err(FmtError::TooLarge(format!(
            "{} zip members (limit {MAX_MEMBERS})",
            z.len()
        )));
    }
    let mut names = Vec::with_capacity(z.len());
    for i in 0..z.len() {
        let f = z.by_index_raw(i).map_err(zip_err)?;
        names.push((
            String::from_utf8_lossy(f.name_raw()).into_owned(),
            f.size(),
            f.encrypted(),
        ));
    }
    let data_pkl = names
        .iter()
        .filter(|(n, _, _)| n == "data.pkl" || n.ends_with("/data.pkl"))
        .min_by_key(|(n, _, _)| n.len())
        .map(|(n, _, _)| n.clone())
        .ok_or_else(|| FmtError::Parse("zip has no data.pkl: not a torch.save archive".into()))?;
    let prefix = data_pkl.trim_end_matches("data.pkl").to_string();
    let storages: HashMap<String, u64> = names
        .iter()
        .filter_map(|(n, sz, _)| {
            n.strip_prefix(&format!("{prefix}data/"))
                .map(|k| (k.to_string(), *sz))
        })
        .collect();
    let torchscript = names
        .iter()
        .any(|(n, _, _)| n.starts_with(&format!("{prefix}code/")) || n.ends_with("constants.pkl"));
    let mut m = Model::default();
    m.set(
        "container",
        json!(if torchscript {
            "TorchScript archive (zip)"
        } else {
            "torch.save zip"
        }),
    );
    m.set("archive_prefix", json!(prefix.trim_end_matches('/')));
    m.set("members", json!(names.len()));
    m.set("storages", json!(storages.len()));
    for small in [
        "version",
        ".format_version",
        "byteorder",
        ".storage_alignment",
    ] {
        if let Some(i) = z.index_for_name(&format!("{prefix}{small}")) {
            let mut f = z.by_index(i).map_err(zip_err)?;
            let mut s = String::new();
            if (&mut f).take(64).read_to_string(&mut s).is_ok() {
                m.set(small.trim_start_matches('.'), json!(s.trim()));
            }
        }
    }
    if torchscript {
        let code = names
            .iter()
            .filter(|(n, _, _)| n.contains("/code/") && n.ends_with(".py"))
            .count();
        m.set("torchscript_code_files", json!(code));
        m.issues.push("TorchScript archives carry Python-like code (code/*.py) that torch.jit.load compiles and runs".into());
    }
    let mut scans: Vec<(String, Scan)> = Vec::new();
    for (n, _, enc) in names
        .iter()
        .filter(|(n, _, _)| n.ends_with(".pkl"))
        .take(MAX_PKL_MEMBERS)
    {
        ctx.check_deadline()?;
        if *enc {
            m.issues.push(format!("{n}: encrypted member not scanned"));
            continue;
        }
        let i = z
            .index_for_name(n)
            .ok_or_else(|| FmtError::Parse(format!("{n} vanished")))?;
        let f = z.by_index(i).map_err(zip_err)?;
        let s = pickle::scan(&mut Streamed(f.take(MAX_PICKLE)), 0, 1, limits(ctx));
        scans.push((n.clone(), s));
    }
    let refs: Vec<(&str, &Scan)> = scans.iter().map(|(n, s)| (n.as_str(), s)).collect();
    m.set("pickle", pickle::verdict(&refs));
    if let Some((_, s)) = scans.iter().find(|(n, _)| *n == data_pkl) {
        m.set("pickle_facts", pickle::facts(s));
        if let Some(&root) = s.roots.first() {
            let found = found_tensors(s, root, 1_000_000);
            let mut missing = 0usize;
            for f in &found {
                match storages.get(&f.key) {
                    None if !f.key.is_empty() => missing += 1,
                    Some(&sz) => {
                        if let Some(e) = f.elsize
                            && extent(f) * u128::from(e) > u128::from(sz)
                            && m.issues.len() < 100
                        {
                            m.issues.push(format!(
                                "{}: view needs {} bytes of storage {} ({sz} bytes)",
                                f.name,
                                extent(f) * u128::from(e),
                                f.key
                            ));
                        }
                    }
                    None => {}
                }
            }
            if missing > 0 {
                m.issues.push(format!(
                    "{missing} tensors reference storages missing from {prefix}data/"
                ));
            }
            m.tensors = found.iter().map(to_tensor).collect();
        }
    }
    Ok(m)
}

fn load_legacy(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut r = BufReader::new(f);
    let s = pickle::scan(&mut r, 0, 5, limits(ctx));
    let mut m = Model::default();
    m.set(
        "container",
        json!("torch.save legacy (pre-1.6 pickle chain)"),
    );
    m.set("pickle", pickle::verdict(&[("", &s)]));
    m.set("pickle_facts", pickle::facts(&s));
    if let Some(&sys) = s.roots.get(2) {
        m.set("sys_info", s.preview(sys, 2, &mut 50));
    }
    let Some(&main) = s.roots.get(3) else {
        m.issues.push(format!(
            "expected 5 chained pickles, found {}",
            s.roots.len()
        ));
        return Ok(m);
    };
    let found = found_tensors(&s, main, 1_000_000);
    // Storages follow the key list in its order: u64 element count, then the bytes.
    let keys: Vec<String> = s
        .roots
        .get(4)
        .map(|&k| tuple(&s, k).iter().filter_map(|&x| text(&s, x)).collect())
        .unwrap_or_default();
    let elsize: HashMap<&str, u64> = found
        .iter()
        .filter_map(|f| f.elsize.map(|e| (f.key.as_str(), e)))
        .collect();
    let mut pos = s.end;
    let mut sizes: HashMap<String, u64> = HashMap::new();
    let mut ok = s.error.is_none();
    for k in &keys {
        let Some(&e) = elsize.get(k.as_str()) else {
            ok = false;
            break;
        };
        r.seek(SeekFrom::Start(pos))?;
        let mut b = [0u8; 8];
        if r.read_exact(&mut b).is_err() {
            m.issues
                .push(format!("storage {k}: truncated before its size"));
            ok = false;
            break;
        }
        let n = u64::from_le_bytes(b);
        let bytes = n.saturating_mul(e);
        pos = pos.saturating_add(8).saturating_add(bytes);
        if pos > len {
            m.issues.push(format!(
                "storage {k}: {bytes} bytes run past the end of the file"
            ));
            ok = false;
            break;
        }
        sizes.insert(k.clone(), bytes);
    }
    if ok && pos != len {
        m.issues
            .push(format!("{} bytes after the last storage", len - pos));
    }
    m.set("storages", json!(keys.len()));
    m.set("storages_validated", json!(ok));
    for f in &found {
        if let (Some(&sz), Some(e)) = (sizes.get(&f.key), f.elsize)
            && extent(f) * u128::from(e) > u128::from(sz)
            && m.issues.len() < 100
        {
            m.issues.push(format!(
                "{}: view needs {} bytes of storage {} ({sz} bytes)",
                f.name,
                extent(f) * u128::from(e),
                f.key
            ));
        }
    }
    m.tensors = found.iter().map(to_tensor).collect();
    Ok(m)
}

fn scan_file(path: &Path, lim: Limits) -> Result<Scan, FmtError> {
    let mut r = BufReader::new(File::open(path)?);
    Ok(pickle::scan(&mut r, 0, 8, lim))
}

pub(crate) fn load_pickle(ctx: &Ctx, path: &Path, args: &Value) -> Result<Model, FmtError> {
    let s = scan_file(path, limits(ctx))?;
    if s.opcount == 0 {
        return Err(FmtError::Parse("empty file".into()));
    }
    let depth = crate::arg_usize(args, "preview_depth").unwrap_or(3).min(8);
    let mut m = Model::default();
    m.set("pickle", pickle::verdict(&[("", &s)]));
    m.set("pickle_facts", pickle::facts(&s));
    if let Some(&root) = s.roots.first() {
        m.set("preview", s.preview(root, depth, &mut 400));
        let mut found = found_tensors(&s, root, 100_000);
        found.extend(numpy_arrays(&s, 10_000));
        m.tensors = found.iter().map(to_tensor).collect();
    }
    if s.end < std::fs::metadata(path)?.len() && s.error.is_none() {
        m.set(
            "trailing_bytes",
            json!(std::fs::metadata(path)?.len() - s.end),
        );
    }
    Ok(m)
}

pub(crate) fn disassemble(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let limit = crate::arg_usize(args, "limit")
        .unwrap_or(200)
        .min(ctx.max_rows);
    let mut lim = limits(ctx);
    lim.disasm = Some((offset, limit));
    let s = scan_file(path, lim)?;
    let shown = s.disasm.len() as u64;
    let mut summary = json!({"opcodes": s.opcount, "offset": offset, "rows": s.disasm});
    let truncated = offset + shown < s.opcount;
    if truncated {
        summary["next_offset"] = json!(offset + shown);
    }
    if let Some(e) = &s.error {
        summary["error"] = json!(e);
    }
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

pub(crate) fn convert_pickle(
    ctx: &Ctx,
    path: &Path,
    to: &str,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let out = match to {
        "json" => {
            let m = load_pickle(ctx, path, &json!({"preview_depth": 8}))?;
            let mut v = serde_json::Map::new();
            v.insert("format".into(), json!("pickle"));
            v.extend(m.meta);
            v.insert(
                "tensors".into(),
                Value::Array(m.tensors.iter().map(|t| t.row()).collect()),
            );
            let out = ctx.out_path(stem, "json");
            std::fs::write(
                &out,
                serde_json::to_vec_pretty(&Value::Object(v))
                    .map_err(|e| FmtError::Other(e.to_string()))?,
            )?;
            out
        }
        "txt" => {
            let limit = crate::arg_usize(args, "limit").unwrap_or(1_000_000);
            let mut lim = limits(ctx);
            lim.disasm = Some((0, limit));
            let s = scan_file(path, lim)?;
            let out = ctx.out_path(&format!("{stem}.dis"), "txt");
            let mut w = std::io::BufWriter::new(File::create(&out)?);
            for r in &s.disasm {
                writeln!(w, "{:>10}: {:<18} {}", r.offset, r.op, r.arg)?;
            }
            if let Some(e) = &s.error {
                writeln!(w, "# stopped: {e}")?;
            }
            w.flush()?;
            out
        }
        other => {
            return Err(FmtError::Unsupported(format!(
                "convert to {other:?}; supported: json, txt"
            )));
        }
    };
    Ok(OpResult {
        summary: json!({"written": out.display().to_string()}),
        outputs: vec![Output::file(out)],
        truncated: false,
    })
}
