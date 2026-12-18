//! safetensors: an 8-byte little-endian header length, a JSON header (tensor name → dtype, shape, data offsets,
//! plus `__metadata__`), then the packed tensor bytes. Only the header is read; offsets are validated against the
//! file size. (The `safetensors` crate's `read_metadata` wants the whole file in memory, hence this reader.)

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Value, json};

use crate::num::Num;
use crate::{Model, Tensor, numel};

/// The safetensors reference implementation's header limit.
const MAX_HEADER: u64 = 100_000_000;

pub(crate) fn sniff(head: &[u8]) -> u8 {
    if head.len() < 10 {
        return 0;
    }
    let n = u64::from_le_bytes(head[..8].try_into().unwrap_or_default());
    if !(2..=MAX_HEADER).contains(&n) || head[8] != b'{' {
        return 0;
    }
    match head[9..].iter().find(|b| !b.is_ascii_whitespace()) {
        Some(b'"') | Some(b'}') => 90,
        _ => 0,
    }
}

/// Bits per element of a safetensors dtype.
fn dtype_bits(d: &str) -> Option<u64> {
    Some(match d {
        "BOOL" | "U8" | "I8" | "F8_E5M2" | "F8_E4M3" | "F8_E8M0" => 8,
        "U16" | "I16" | "F16" | "BF16" => 16,
        "U32" | "I32" | "F32" => 32,
        "U64" | "I64" | "F64" | "C64" => 64,
        "F4" => 4,
        "F6_E2M3" | "F6_E3M2" => 6,
        _ => return None,
    })
}

fn dtype_num(d: &str) -> Option<Num> {
    Some(match d {
        "BOOL" => Num::Bool,
        "U8" => Num::U8,
        "I8" => Num::I8,
        "U16" => Num::U16,
        "I16" => Num::I16,
        "F16" => Num::F16,
        "BF16" => Num::BF16,
        "U32" => Num::U32,
        "I32" => Num::I32,
        "F32" => Num::F32,
        "U64" => Num::U64,
        "I64" => Num::I64,
        "F64" => Num::F64,
        _ => return None,
    })
}

pub(crate) fn load(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let mut f = File::open(path)?;
    let file_len = f.metadata()?.len();
    let mut nb = [0u8; 8];
    f.read_exact(&mut nb)
        .map_err(|_| FmtError::Parse("file shorter than the 8-byte header length".into()))?;
    let n = u64::from_le_bytes(nb);
    if n > MAX_HEADER {
        return Err(FmtError::TooLarge(format!(
            "header of {n} bytes (limit {MAX_HEADER})"
        )));
    }
    if n + 8 > file_len {
        return Err(FmtError::Parse(format!(
            "header length {n} runs past the end of the {file_len}-byte file"
        )));
    }
    let mut hb = vec![0u8; n as usize];
    f.read_exact(&mut hb)?;
    let header: serde_json::Map<String, Value> =
        serde_json::from_slice(&hb).map_err(|e| FmtError::Parse(format!("header JSON: {e}")))?;
    let data_start = 8 + n;
    let data_len = file_len - data_start;
    let mut m = Model::default();
    m.set("header_bytes", json!(n));
    m.set("file_bytes", json!(file_len));
    let mut spans: Vec<(u64, u64, usize)> = Vec::new();
    for (i, (name, v)) in header.iter().enumerate() {
        if i % 1024 == 0 {
            ctx.check_deadline()?;
        }
        if name == "__metadata__" {
            m.set("metadata", v.clone());
            continue;
        }
        let dtype = v
            .get("dtype")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        let shape: Vec<u64> = v
            .get("shape")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        let offs: Vec<u64> = v
            .get("data_offsets")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        let mut t = Tensor::new(name.clone(), dtype.clone(), shape);
        if let [b, e] = offs[..] {
            if b > e || e > data_len {
                m.issues.push(format!(
                    "{name}: data_offsets [{b}, {e}] outside the {data_len}-byte data section"
                ));
            } else {
                spans.push((b, e, m.tensors.len()));
            }
            t.bytes = Some(e.saturating_sub(b));
            t.offset = Some(data_start + b);
            if let Some(bits) = dtype_bits(&dtype) {
                let want = (t.numel() * u128::from(bits)).div_ceil(8);
                if u128::from(e.saturating_sub(b)) != want {
                    m.issues.push(format!(
                        "{name}: {} bytes for {dtype} {:?} (expected {want})",
                        e.saturating_sub(b),
                        t.shape
                    ));
                }
            } else {
                t.note = format!("unknown dtype {dtype}");
            }
        } else {
            m.issues
                .push(format!("{name}: missing or malformed data_offsets"));
        }
        m.tensors.push(t);
    }
    // File order, and the packing rule: no gaps, no overlaps, the data section fully used.
    spans.sort_unstable();
    let mut end = 0u64;
    for &(b, e, i) in &spans {
        if b != end && m.issues.len() < 100 {
            let what = if b < end {
                "overlaps the previous tensor"
            } else {
                "leaves a gap before it"
            };
            m.issues.push(format!(
                "{}: {what} (begins at {b}, previous ends at {end})",
                m.tensors[i].name
            ));
        }
        end = end.max(e);
    }
    if end != data_len && !spans.is_empty() {
        m.issues.push(format!(
            "data section is {data_len} bytes but tensors cover {end}"
        ));
    }
    let order: Vec<usize> = spans.iter().map(|s| s.2).collect();
    if order.len() == m.tensors.len() {
        let mut ts = std::mem::take(&mut m.tensors);
        let mut sorted = Vec::with_capacity(ts.len());
        for i in order {
            sorted.push(std::mem::replace(&mut ts[i], Tensor::new("", "", vec![])));
        }
        m.tensors = sorted;
    }
    Ok(m)
}

pub(crate) fn stats(path: &Path, t: &Tensor, sample: usize) -> Result<Value, FmtError> {
    let num = dtype_num(&t.dtype)
        .ok_or_else(|| FmtError::Unsupported(format!("stats for dtype {}", t.dtype)))?;
    let off = t
        .offset
        .ok_or_else(|| FmtError::Parse("tensor has no offset".into()))?;
    let total = numel(&t.shape);
    if t.bytes.map(u128::from) != Some(total * num.size() as u128) {
        return Err(FmtError::Parse(
            "tensor byte size does not match its shape".into(),
        ));
    }
    let mut f = BufReader::new(File::open(path)?);
    f.seek(SeekFrom::Start(off))?;
    let count = u64::try_from(total.min(sample as u128)).unwrap_or(0);
    Ok(crate::num::stats(&mut f, num, true, count, total)?)
}
