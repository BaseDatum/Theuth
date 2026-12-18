//! GGUF (llama.cpp): magic, version, tensor and key/value counts, typed metadata key/values, tensor infos, aligned
//! tensor data. The header is streamed (large arrays such as tokenizer vocabularies are skipped past, keeping a
//! preview); tensor extents are computed from the ggml block sizes and checked against the file size.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use formats::{Ctx, FmtError, OpResult};
use serde_json::{Map, Value, json};

use crate::{Model, Tensor, human_count, numel};

pub(crate) fn sniff(head: &[u8]) -> u8 {
    if head.starts_with(b"GGUF") { 100 } else { 0 }
}

/// (name, elements per block, bytes per block) of a ggml tensor type.
fn ggml_type(t: u32) -> Option<(&'static str, u64, u64)> {
    Some(match t {
        0 => ("F32", 1, 4),
        1 => ("F16", 1, 2),
        2 => ("Q4_0", 32, 18),
        3 => ("Q4_1", 32, 20),
        6 => ("Q5_0", 32, 22),
        7 => ("Q5_1", 32, 24),
        8 => ("Q8_0", 32, 34),
        9 => ("Q8_1", 32, 36),
        10 => ("Q2_K", 256, 84),
        11 => ("Q3_K", 256, 110),
        12 => ("Q4_K", 256, 144),
        13 => ("Q5_K", 256, 176),
        14 => ("Q6_K", 256, 210),
        15 => ("Q8_K", 256, 292),
        16 => ("IQ2_XXS", 256, 66),
        17 => ("IQ2_XS", 256, 74),
        18 => ("IQ3_XXS", 256, 98),
        19 => ("IQ1_S", 256, 50),
        20 => ("IQ4_NL", 32, 18),
        21 => ("IQ3_S", 256, 110),
        22 => ("IQ2_S", 256, 82),
        23 => ("IQ4_XS", 256, 136),
        24 => ("I8", 1, 1),
        25 => ("I16", 1, 2),
        26 => ("I32", 1, 4),
        27 => ("I64", 1, 8),
        28 => ("F64", 1, 8),
        29 => ("IQ1_M", 256, 56),
        30 => ("BF16", 1, 2),
        34 => ("TQ1_0", 256, 54),
        35 => ("TQ2_0", 256, 66),
        39 => ("MXFP4", 32, 17),
        _ => return None,
    })
}

/// File-type names of `general.file_type` (llama_ftype).
fn file_type(v: u64) -> Option<&'static str> {
    Some(match v {
        0 => "ALL_F32",
        1 => "MOSTLY_F16",
        2 => "MOSTLY_Q4_0",
        3 => "MOSTLY_Q4_1",
        7 => "MOSTLY_Q8_0",
        8 => "MOSTLY_Q5_0",
        9 => "MOSTLY_Q5_1",
        10 => "MOSTLY_Q2_K",
        11 => "MOSTLY_Q3_K_S",
        12 => "MOSTLY_Q3_K_M",
        13 => "MOSTLY_Q3_K_L",
        14 => "MOSTLY_Q4_K_S",
        15 => "MOSTLY_Q4_K_M",
        16 => "MOSTLY_Q5_K_S",
        17 => "MOSTLY_Q5_K_M",
        18 => "MOSTLY_Q6_K",
        19 => "MOSTLY_IQ2_XXS",
        20 => "MOSTLY_IQ2_XS",
        21 => "MOSTLY_Q2_K_S",
        22 => "MOSTLY_IQ3_XS",
        23 => "MOSTLY_IQ3_XXS",
        24 => "MOSTLY_IQ1_S",
        25 => "MOSTLY_IQ4_NL",
        26 => "MOSTLY_IQ3_S",
        27 => "MOSTLY_IQ3_M",
        28 => "MOSTLY_IQ2_S",
        29 => "MOSTLY_IQ2_M",
        30 => "MOSTLY_IQ4_XS",
        31 => "MOSTLY_IQ1_M",
        32 => "MOSTLY_BF16",
        36 => "MOSTLY_TQ1_0",
        37 => "MOSTLY_TQ2_0",
        38 => "MOSTLY_MXFP4_MOE",
        _ => return None,
    })
}

struct Rd {
    r: BufReader<File>,
    pos: u64,
    len: u64,
    be: bool,
    /// Version 1 used 32-bit counts and string lengths.
    v1: bool,
}

const ARRAY_PREVIEW: usize = 8;

impl Rd {
    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0u8; N];
        self.r.read_exact(&mut b)?;
        self.pos += N as u64;
        if self.be {
            b.reverse();
        }
        Ok(b)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.bytes::<4>()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.bytes::<8>()?))
    }
    fn count(&mut self) -> io::Result<u64> {
        if self.v1 {
            self.u32().map(u64::from)
        } else {
            self.u64()
        }
    }
    fn skip(&mut self, n: u64) -> io::Result<()> {
        if self.pos.saturating_add(n) > self.len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "length runs past the end of the file",
            ));
        }
        self.r.seek_relative(n as i64)?;
        self.pos += n;
        Ok(())
    }
    /// A string, keeping at most `keep` bytes.
    fn string(&mut self, keep: usize) -> io::Result<String> {
        let n = self.count()?;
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

    /// A typed value. Arrays keep their first `show` items.
    fn value(&mut self, ty: u32, keep: usize, show: usize, depth: u32) -> Result<Value, FmtError> {
        let e = |e: io::Error| FmtError::Parse(format!("metadata value: {e}"));
        Ok(match ty {
            0 => json!(self.bytes::<1>().map_err(e)?[0]),
            1 => json!(self.bytes::<1>().map_err(e)?[0] as i8),
            2 => json!(u16::from_le_bytes(self.bytes::<2>().map_err(e)?)),
            3 => json!(i16::from_le_bytes(self.bytes::<2>().map_err(e)?)),
            4 => json!(self.u32().map_err(e)?),
            5 => json!(i32::from_le_bytes(self.bytes::<4>().map_err(e)?)),
            6 => json!(f32::from_le_bytes(self.bytes::<4>().map_err(e)?)),
            7 => json!(self.bytes::<1>().map_err(e)?[0] != 0),
            8 => json!(self.string(keep).map_err(e)?),
            10 => json!(self.u64().map_err(e)?),
            11 => json!(i64::from_le_bytes(self.bytes::<8>().map_err(e)?)),
            12 => json!(f64::from_le_bytes(self.bytes::<8>().map_err(e)?)),
            9 => {
                if depth > 4 {
                    return Err(FmtError::Parse("arrays nested deeper than 4".into()));
                }
                let et = self.u32().map_err(e)?;
                let n = self.count().map_err(e)?;
                let fixed = match et {
                    0 | 1 | 7 => Some(1),
                    2 | 3 => Some(2),
                    4..=6 => Some(4),
                    10..=12 => Some(8),
                    _ => None,
                };
                let shown = n.min(show as u64);
                let mut items = Vec::with_capacity(shown as usize);
                for _ in 0..shown {
                    items.push(self.value(et, 256, ARRAY_PREVIEW, depth + 1)?);
                }
                let rest = n - shown;
                match fixed {
                    Some(sz) => self.skip(rest.saturating_mul(sz)).map_err(e)?,
                    None => {
                        for _ in 0..rest {
                            self.value(et, 0, 0, depth + 1)?;
                        }
                    }
                }
                if rest == 0 {
                    Value::Array(items)
                } else {
                    json!({"type": type_name(et), "len": n, "first": items})
                }
            }
            t => return Err(FmtError::Parse(format!("unknown metadata value type {t}"))),
        })
    }
}

fn type_name(t: u32) -> &'static str {
    match t {
        0 => "uint8",
        1 => "int8",
        2 => "uint16",
        3 => "int16",
        4 => "uint32",
        5 => "int32",
        6 => "float32",
        7 => "bool",
        8 => "string",
        9 => "array",
        10 => "uint64",
        11 => "int64",
        12 => "float64",
        _ => "unknown",
    }
}

fn open(path: &Path) -> Result<(Rd, u32, u64, u64), FmtError> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut rd = Rd {
        r: BufReader::new(f),
        pos: 0,
        len,
        be: false,
        v1: false,
    };
    let magic = rd
        .bytes::<4>()
        .map_err(|_| FmtError::Parse("not a GGUF file".into()))?;
    if &magic != b"GGUF" {
        return Err(FmtError::Parse("missing GGUF magic".into()));
    }
    let raw = rd.bytes::<4>()?;
    let mut version = u32::from_le_bytes(raw);
    if version > 0xffff {
        rd.be = true;
        version = u32::from_be_bytes(raw);
    }
    if !(1..=3).contains(&version) {
        return Err(FmtError::Unsupported(format!("GGUF version {version}")));
    }
    rd.v1 = version == 1;
    let tensors = rd.count()?;
    let kvs = rd.count()?;
    Ok((rd, version, tensors, kvs))
}

pub(crate) fn load(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let (mut rd, version, n_tensors, n_kv) = open(path)?;
    // Every KV needs at least 12 bytes and every tensor info 24: reject counts the file cannot hold.
    if n_kv.saturating_mul(12) > rd.len || n_tensors.saturating_mul(24) > rd.len {
        return Err(FmtError::Parse(format!(
            "{n_kv} keys / {n_tensors} tensors cannot fit in {} bytes",
            rd.len
        )));
    }
    let mut m = Model::default();
    m.set("version", json!(version));
    if rd.be {
        m.set("byte_order", json!("big-endian"));
    }
    let mut meta = Map::new();
    let mut alignment = 32u64;
    for i in 0..n_kv {
        if i % 256 == 0 {
            ctx.check_deadline()?;
        }
        let key = rd
            .string(4096)
            .map_err(|e| FmtError::Parse(format!("key {i}: {e}")))?;
        let ty = rd.u32()?;
        let v = rd.value(ty, 2048, ARRAY_PREVIEW, 0)?;
        if key == "general.alignment" {
            alignment = v
                .as_u64()
                .filter(|a| *a > 0 && a.is_power_of_two())
                .unwrap_or(32);
        }
        meta.insert(key, v);
    }
    let arch = meta
        .get("general.architecture")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let get = |k: &str| meta.get(&format!("{arch}.{k}")).cloned();
    let mut model = Map::new();
    model.insert("architecture".into(), json!(arch));
    for k in [
        "general.name",
        "general.basename",
        "general.size_label",
        "general.license",
        "general.quantized_by",
    ] {
        if let Some(v) = meta.get(k) {
            model.insert(k.trim_start_matches("general.").into(), v.clone());
        }
    }
    if let Some(ft) = meta.get("general.file_type").and_then(Value::as_u64) {
        model.insert(
            "file_type".into(),
            json!(file_type(ft).map_or_else(|| ft.to_string(), str::to_string)),
        );
    }
    for k in [
        "context_length",
        "embedding_length",
        "block_count",
        "feed_forward_length",
        "attention.head_count",
        "attention.head_count_kv",
        "expert_count",
        "expert_used_count",
        "rope.freq_base",
    ] {
        if let Some(v) = get(k) {
            model.insert(k.replace('.', "_"), v);
        }
    }
    let mut tok = Map::new();
    if let Some(v) = meta.get("tokenizer.ggml.model") {
        tok.insert("model".into(), v.clone());
    }
    let vocab = meta.get("tokenizer.ggml.tokens").and_then(|v| {
        v.get("len")
            .cloned()
            .or_else(|| v.as_array().map(|a| json!(a.len())))
    });
    if let Some(n) = vocab {
        tok.insert("vocab_size".into(), n);
    }
    tok.insert(
        "chat_template".into(),
        json!(meta.contains_key("tokenizer.chat_template")),
    );
    model.insert("tokenizer".into(), Value::Object(tok));
    m.set("model", Value::Object(model));
    m.set("metadata_count", json!(n_kv));
    m.set("metadata", Value::Object(meta));
    m.set("alignment", json!(alignment));

    let mut infos = Vec::with_capacity(n_tensors.min(1 << 20) as usize);
    for i in 0..n_tensors {
        if i % 1024 == 0 {
            ctx.check_deadline()?;
        }
        let name = rd
            .string(1024)
            .map_err(|e| FmtError::Parse(format!("tensor {i} name: {e}")))?;
        let nd = rd.u32()?;
        if nd > 8 {
            return Err(FmtError::Parse(format!("tensor {name}: {nd} dimensions")));
        }
        let mut dims = Vec::with_capacity(nd as usize);
        for _ in 0..nd {
            dims.push(rd.count()?);
        }
        let ty = rd.u32()?;
        let off = rd.u64()?;
        infos.push((name, dims, ty, off));
    }
    let data_start = rd.pos.div_ceil(alignment) * alignment;
    m.set("data_offset", json!(data_start));
    let mut quant: std::collections::BTreeMap<String, u64> = Default::default();
    for (name, dims, ty, off) in infos {
        // GGUF lists dimensions fastest-first (ne[0] = row length); show them as written.
        let (dtype, bytes) = match ggml_type(ty) {
            Some((n, blk, bsz)) => {
                let ne = numel(&dims);
                if !ne.is_multiple_of(u128::from(blk)) {
                    m.issues.push(format!(
                        "{name}: {ne} elements is not a multiple of the {n} block size {blk}"
                    ));
                }
                (
                    n.to_string(),
                    u64::try_from(ne.div_ceil(u128::from(blk)) * u128::from(bsz)).ok(),
                )
            }
            None => (format!("type{ty}"), None),
        };
        *quant.entry(dtype.clone()).or_default() += 1;
        let mut t = Tensor::new(name, dtype, dims);
        t.offset = Some(data_start.saturating_add(off));
        t.bytes = bytes;
        if off % alignment != 0 {
            m.issues.push(format!(
                "{}: offset {off} is not {alignment}-aligned",
                t.name
            ));
        }
        if let Some(b) = bytes
            && data_start.saturating_add(off).saturating_add(b) > rd.len
        {
            m.issues.push(format!(
                "{}: data [{}+{b}] runs past the end of the {}-byte file",
                t.name,
                data_start + off,
                rd.len
            ));
        }
        m.tensors.push(t);
    }
    let params: u128 = m.tensors.iter().map(Tensor::numel).sum();
    m.set("size_label_computed", json!(human_count(params)));
    m.set("quantisation", json!(quant));
    Ok(m)
}

/// One metadata value in full (`tokenizer.chat_template`, the token list).
pub(crate) fn query_key(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let want = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args("key must be a string".into()))?;
    let (mut rd, _, _, n_kv) = open(path)?;
    let mut keys = Vec::new();
    for _ in 0..n_kv {
        ctx.check_deadline()?;
        let key = rd.string(4096)?;
        let ty = rd.u32()?;
        if key == want {
            let mut v = rd.value(ty, ctx.max_text.saturating_add(1), ctx.max_rows, 0)?;
            let truncated = crate::cap_value(ctx, &mut v);
            return Ok(OpResult {
                summary: json!({"key": key, "type": type_name(ty), "value": v}),
                outputs: vec![],
                truncated,
            });
        }
        rd.value(ty, 0, 0, 0)?;
        keys.push(key);
    }
    Err(FmtError::Args(format!(
        "no metadata key {want:?}; keys: {}",
        keys.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    #[test]
    fn block_sizes() {
        assert_eq!(super::ggml_type(12), Some(("Q4_K", 256, 144)));
        assert_eq!(super::ggml_type(8), Some(("Q8_0", 32, 34)));
        assert_eq!(super::ggml_type(4), None);
    }
}
