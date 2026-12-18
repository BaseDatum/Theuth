//! Binary serialisations decoded to JSON: BSON (MongoDB, `mongodump` streams of documents), MessagePack and CBOR
//! (one value or a concatenated stream), Avro object container files (schema + records). Summaries cap every
//! string, byte string and container; `convert` writes the whole decode as JSON or JSON Lines.

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{Map, Value, json};

use crate::{arg_usize, clip, hex, read_capped};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Codec {
    Bson,
    MsgPack,
    Cbor,
    Avro,
}

const OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Convert];
const TO: &[&str] = &["json", "jsonl"];

static BSON: FormatInfo = FormatInfo {
    id: "bson",
    name: "BSON (Binary JSON)",
    family: "data",
    extensions: &["bson"],
    used_for: "MongoDB BSON documents and mongodump .bson streams: decode to JSON (ObjectId, dates, binary shown typed)",
    ops: OPS,
    convert_to: TO,
};
static MSGPACK: FormatInfo = FormatInfo {
    id: "msgpack",
    name: "MessagePack",
    family: "data",
    extensions: &["msgpack", "mpk", "msgpck"],
    used_for: "MessagePack values or streams: decode to JSON (binary and ext types shown as hex heads)",
    ops: OPS,
    convert_to: TO,
};
static CBOR: FormatInfo = FormatInfo {
    id: "cbor",
    name: "CBOR (RFC 8949)",
    family: "data",
    extensions: &["cbor"],
    used_for: "CBOR values or sequences (COSE, WebAuthn, IoT payloads): decode to JSON with tags kept",
    ops: OPS,
    convert_to: TO,
};
static AVRO: FormatInfo = FormatInfo {
    id: "avro",
    name: "Apache Avro object container",
    family: "data",
    extensions: &["avro"],
    used_for: "Avro .avro data files: writer schema, record count, records decoded to JSON (null/deflate codecs)",
    ops: OPS,
    convert_to: TO,
};

/// Largest file decoded.
const MAX_FILE: u64 = 256 * 1024 * 1024;
/// Nesting the decoders accept.
const MAX_DEPTH: usize = 128;

pub(crate) fn register(reg: &mut Registry) {
    for c in [Codec::Bson, Codec::MsgPack, Codec::Cbor, Codec::Avro] {
        reg.add(Box::new(Serial(c)));
    }
}

struct Serial(Codec);

/// How much of a decoded value is kept.
struct Caps {
    items: usize,
    text: usize,
    bin: usize,
    cut: bool,
}

impl Caps {
    fn summary() -> Self {
        Self {
            items: 100,
            text: 2048,
            bin: 32,
            cut: false,
        }
    }
    fn full() -> Self {
        Self {
            items: usize::MAX,
            text: usize::MAX,
            bin: 1 << 20,
            cut: false,
        }
    }
    fn text(&mut self, s: &str) -> Value {
        if s.len() > self.text {
            self.cut = true;
        }
        Value::String(clip(s, self.text))
    }
    fn bytes(&mut self, b: &[u8]) -> Value {
        let n = b.len().min(self.bin);
        if n < b.len() {
            self.cut = true;
        }
        json!({"$bytes": b.len(), "hex": hex(&b[..n])})
    }
    fn f64(&self, f: f64) -> Value {
        serde_json::Number::from_f64(f).map_or_else(|| Value::String(f.to_string()), Value::Number)
    }
    fn i128(&self, i: i128) -> Value {
        if let Ok(v) = i64::try_from(i) {
            json!(v)
        } else if let Ok(v) = u64::try_from(i) {
            json!(v)
        } else {
            Value::String(i.to_string())
        }
    }
    /// An array of `n` items built by `each`, capped at `items`.
    fn array<T>(
        &mut self,
        items: impl Iterator<Item = T>,
        n: usize,
        mut each: impl FnMut(&mut Self, T) -> Value,
    ) -> Value {
        let mut out: Vec<Value> = Vec::with_capacity(n.min(self.items));
        for v in items.take(self.items) {
            out.push(each(self, v));
        }
        if n > out.len() {
            self.cut = true;
            out.push(Value::String(format!("…(+{} more)", n - out.len())));
        }
        Value::Array(out)
    }
    fn object<T>(
        &mut self,
        items: impl Iterator<Item = (String, T)>,
        n: usize,
        mut each: impl FnMut(&mut Self, T) -> Value,
    ) -> Value {
        let mut out = Map::new();
        for (k, v) in items.take(self.items) {
            let v = each(self, v);
            out.insert(k, v);
        }
        if n > out.len() {
            self.cut = true;
            out.insert(
                "…".into(),
                Value::String(format!("+{} more keys", n - out.len())),
            );
        }
        Value::Object(out)
    }
}

fn msgpack_json(c: &mut Caps, v: &rmpv::Value) -> Value {
    use rmpv::Value as V;
    match v {
        V::Nil => Value::Null,
        V::Boolean(b) => json!(b),
        V::Integer(i) => i
            .as_i64()
            .map(|x| json!(x))
            .or_else(|| i.as_u64().map(|x| json!(x)))
            .unwrap_or(Value::Null),
        V::F32(f) => c.f64(f64::from(*f)),
        V::F64(f) => c.f64(*f),
        V::String(s) => match s.as_str() {
            Some(s) => c.text(s),
            None => c.bytes(s.as_bytes()),
        },
        V::Binary(b) => c.bytes(b),
        V::Array(a) => c.array(a.iter(), a.len(), msgpack_json),
        V::Map(m) => c.object(
            m.iter().map(|(k, v)| (key_text(k), v)),
            m.len(),
            msgpack_json,
        ),
        V::Ext(t, b) => {
            let bytes = c.bytes(b);
            json!({"$ext": t, "data": bytes})
        }
    }
}

fn key_text(k: &rmpv::Value) -> String {
    match k {
        rmpv::Value::String(s) => s.as_str().map_or_else(|| hex(s.as_bytes()), str::to_string),
        other => other.to_string(),
    }
}

fn cbor_json(c: &mut Caps, v: &ciborium::Value) -> Value {
    use ciborium::Value as V;
    match v {
        V::Null => Value::Null,
        V::Bool(b) => json!(b),
        V::Integer(i) => c.i128(i128::from(*i)),
        V::Float(f) => c.f64(*f),
        V::Text(s) => c.text(s),
        V::Bytes(b) => c.bytes(b),
        V::Tag(t, inner) => {
            let inner = cbor_json(c, inner);
            json!({"$tag": t, "value": inner})
        }
        V::Array(a) => c.array(a.iter(), a.len(), cbor_json),
        V::Map(m) => c.object(
            m.iter().map(|(k, v)| {
                (
                    k.as_text().map_or_else(|| format!("{k:?}"), str::to_string),
                    v,
                )
            }),
            m.len(),
            cbor_json,
        ),
        other => Value::String(format!("{other:?}")),
    }
}

fn bson_json(c: &mut Caps, v: bson::RawBsonRef<'_>, depth: usize) -> Value {
    use bson::RawBsonRef as B;
    if depth > MAX_DEPTH {
        c.cut = true;
        return Value::String("…(nested too deep)".into());
    }
    match v {
        B::Double(f) => c.f64(f),
        B::String(s) => c.text(s),
        B::Boolean(b) => json!(b),
        B::Null => Value::Null,
        B::Int32(i) => json!(i),
        B::Int64(i) => json!(i),
        B::ObjectId(o) => json!({"$oid": o.to_hex()}),
        B::DateTime(d) => {
            json!({"$date": d.try_to_rfc3339_string().unwrap_or_else(|_| format!("{d:?}"))})
        }
        B::Binary(b) => {
            let bytes = c.bytes(b.bytes);
            json!({"$binary": bytes, "subtype": format!("{:?}", b.subtype)})
        }
        B::Timestamp(t) => json!({"$timestamp": {"t": t.time, "i": t.increment}}),
        B::RegularExpression(r) => {
            json!({"$regex": r.pattern.as_str(), "$options": r.options.as_str()})
        }
        B::Decimal128(d) => json!({"$numberDecimal": d.to_string()}),
        B::Document(d) => {
            let items: Vec<_> = d.into_iter().collect();
            let n = items.len();
            let mut bad = false;
            let pairs = items.into_iter().filter_map(|r| match r {
                Ok((k, v)) => Some((k.as_str().to_string(), v)),
                Err(_) => {
                    bad = true;
                    None
                }
            });
            let mut out = c.object(pairs, n, |c, v| bson_json(c, v, depth + 1));
            if bad {
                out["$error"] = json!("malformed element");
            }
            out
        }
        B::Array(a) => {
            let items: Vec<_> = a.into_iter().collect();
            let n = items.len();
            c.array(items.into_iter(), n, |c, r| match r {
                Ok(v) => bson_json(c, v, depth + 1),
                Err(e) => json!({"$error": e.to_string()}),
            })
        }
        other => Value::String(format!("{other:?}")),
    }
}

fn avro_json(c: &mut Caps, v: &apache_avro::types::Value) -> Value {
    use apache_avro::types::Value as V;
    match v {
        V::Null => Value::Null,
        V::Boolean(b) => json!(b),
        V::Int(i) | V::Date(i) | V::TimeMillis(i) => json!(i),
        V::Long(i) | V::TimeMicros(i) | V::TimestampMillis(i) | V::TimestampMicros(i) => json!(i),
        V::Float(f) => c.f64(f64::from(*f)),
        V::Double(f) => c.f64(*f),
        V::Bytes(b) | V::Fixed(_, b) => c.bytes(b),
        V::String(s) | V::Enum(_, s) => c.text(s),
        V::Union(_, inner) => avro_json(c, inner),
        V::Array(a) => c.array(a.iter(), a.len(), avro_json),
        V::Map(m) => {
            let mut keys: Vec<_> = m.iter().collect();
            keys.sort_by(|a, b| a.0.cmp(b.0));
            c.object(
                keys.into_iter().map(|(k, v)| (k.clone(), v)),
                m.len(),
                avro_json,
            )
        }
        V::Record(r) => c.object(r.iter().map(|(k, v)| (k.clone(), v)), r.len(), avro_json),
        V::Uuid(u) => json!(u.to_string()),
        other => serde_json::Value::try_from(other.clone())
            .unwrap_or_else(|_| Value::String(format!("{other:?}"))),
    }
}

/// A decoded file: every top-level value (capped), what was cut, and per-codec facts.
struct Decoded {
    values: Vec<Value>,
    total: usize,
    cut: bool,
    error: Option<String>,
    facts: Value,
}

/// Decode `data`, keeping values `skip..skip+keep` (all are counted).
fn decode(
    ctx: &Ctx,
    codec: Codec,
    data: &[u8],
    caps: &mut Caps,
    skip: usize,
    keep: usize,
) -> Result<Decoded, FmtError> {
    let mut d = Decoded {
        values: Vec::new(),
        total: 0,
        cut: false,
        error: None,
        facts: json!({}),
    };
    let push = |d: &mut Decoded, f: &mut dyn FnMut() -> Value| {
        if d.total >= skip && d.values.len() < keep {
            d.values.push(f());
        } else if d.total >= skip {
            d.cut = true;
        }
        d.total += 1;
    };
    match codec {
        Codec::Bson => {
            let mut pos = 0usize;
            while pos < data.len() {
                ctx.check_deadline()?;
                let Some(len) = data
                    .get(pos..pos + 4)
                    .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                else {
                    d.error = Some(format!(
                        "{} trailing bytes at offset {pos}",
                        data.len() - pos
                    ));
                    break;
                };
                let len = usize::try_from(len).unwrap_or(0);
                let Some(doc) = (len >= 5)
                    .then(|| data.get(pos..pos + len))
                    .flatten()
                    .and_then(|b| bson::RawDocument::from_bytes(b).ok())
                else {
                    d.error = Some(format!("bad BSON document at offset {pos}"));
                    break;
                };
                push(&mut d, &mut || {
                    bson_json(caps, bson::RawBsonRef::Document(doc), 0)
                });
                pos += len;
            }
        }
        Codec::MsgPack => {
            let mut rd = data;
            while !rd.is_empty() {
                ctx.check_deadline()?;
                match rmpv::decode::read_value_with_max_depth(&mut rd, MAX_DEPTH) {
                    Ok(v) => push(&mut d, &mut || msgpack_json(caps, &v)),
                    Err(e) => {
                        d.error = Some(format!("at offset {}: {e}", data.len() - rd.len()));
                        break;
                    }
                }
            }
        }
        Codec::Cbor => {
            let mut rd = data;
            // RFC 8742 sequences may carry the self-described CBOR tag only once, up front.
            while !rd.is_empty() {
                ctx.check_deadline()?;
                match ciborium::de::from_reader_with_recursion_limit::<ciborium::Value, _>(
                    &mut rd, MAX_DEPTH,
                ) {
                    Ok(v) => {
                        let v = match v {
                            ciborium::Value::Tag(55799, inner) => *inner,
                            v => v,
                        };
                        push(&mut d, &mut || cbor_json(caps, &v));
                    }
                    Err(e) => {
                        d.error = Some(format!("at offset {}: {e}", data.len() - rd.len()));
                        break;
                    }
                }
            }
        }
        Codec::Avro => {
            let reader = apache_avro::Reader::new(data)
                .map_err(|e| FmtError::Parse(format!("avro: {e}")))?;
            let schema = reader.writer_schema().canonical_form();
            let meta: Map<String, Value> = reader
                .user_metadata()
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        Value::String(clip(&String::from_utf8_lossy(v), 512)),
                    )
                })
                .collect();
            d.facts = json!({
                "schema": serde_json::from_str::<Value>(&schema).unwrap_or(Value::String(schema)),
                "user_metadata": meta,
            });
            for r in reader {
                ctx.check_deadline()?;
                match r {
                    Ok(v) => push(&mut d, &mut || avro_json(caps, &v)),
                    Err(e) => {
                        d.error = Some(e.to_string());
                        break;
                    }
                }
            }
        }
    }
    d.cut |= caps.cut;
    Ok(d)
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Top-level keys of the first object values (a schema hint for streams of documents).
fn keys(values: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values.iter().take(20) {
        if let Value::Object(m) = v {
            for k in m.keys() {
                if !out.contains(k) && out.len() < 100 {
                    out.push(k.clone());
                }
            }
        }
    }
    out
}

/// Keep values while their JSON fits `max_text`.
fn fit(ctx: &Ctx, values: Vec<Value>) -> (Vec<Value>, bool) {
    let mut used = 0;
    let mut out = Vec::new();
    let n = values.len();
    for v in values {
        used += v.to_string().len();
        if used > ctx.max_text && !out.is_empty() {
            break;
        }
        out.push(v);
    }
    let cut = out.len() < n;
    (out, cut)
}

impl Format for Serial {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            Codec::Bson => &BSON,
            Codec::MsgPack => &MSGPACK,
            Codec::Cbor => &CBOR,
            Codec::Avro => &AVRO,
        }
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match self.0 {
            Codec::Avro => {
                if head.starts_with(b"Obj\x01") {
                    98
                } else {
                    0
                }
            }
            Codec::Bson => sniff_bson(head),
            Codec::Cbor => match head {
                [0xd9, 0xd9, 0xf7, ..] => 95,
                // A map with a text-string first key.
                [0xa1..=0xbb | 0xbf, 0x60..=0x7b, ..] => 20,
                _ => 0,
            },
            Codec::MsgPack => match head {
                // A map with a string first key, or an array.
                [0x81..=0x8f, 0xa0..=0xbf | 0xd9, ..] => 20,
                [0xde, _, _, 0xa0..=0xbf | 0xd9, ..]
                | [0xdf, _, _, _, _, 0xa0..=0xbf | 0xd9, ..] => 20,
                [0x91..=0x9f | 0xdc | 0xdd, ..] => 10,
                _ => 0,
            },
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "sample": {"type": "integer", "description": "Top-level values shown (default 5, capped by max_rows)."}
            }}),
            Op::Query => json!({"type": "object", "properties": {
                "index": {"type": "integer", "description": "First top-level value (document/record) to return, 0-based (default 0)."},
                "limit": {"type": "integer", "description": "Values returned (default 20, capped by max_rows)."},
                "pointer": {"type": "string", "description": "JSON Pointer applied to each value, e.g. /user/name or /items/0."},
                "full": {"type": "boolean", "description": "Lift the per-value caps (strings 2 KiB, 100 items per container, 32-byte binary heads). Default false."}
            }}),
            Op::Convert => {
                json!({"type": "object", "properties": {}, "description": "json: one array of every value; jsonl: one value per line. Binary is hex (heads past 1 MiB)."})
            }
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let data = read_capped(path, MAX_FILE)?;
        let sample = arg_usize(args, "sample", 5, ctx.max_rows);
        let mut caps = Caps::summary();
        let d = decode(ctx, self.0, &data, &mut caps, 0, sample.max(20))?;
        let mut types = Map::new();
        for v in &d.values {
            let e = types.entry(type_name(v)).or_insert(json!(0));
            *e = json!(e.as_u64().unwrap_or(0) + 1);
        }
        let keys = keys(&d.values);
        let (shown, cut) = fit(ctx, d.values.into_iter().take(sample).collect());
        let mut summary = json!({
            "format": self.0.as_id(),
            "file_bytes": data.len(),
            "values": d.total,
            "top_level_types_in_first_20": types,
            "keys": keys,
            "sample": shown,
        });
        if let Value::Object(f) = d.facts {
            for (k, v) in f {
                summary[k] = v;
            }
        }
        if let Some(e) = d.error {
            summary["decode_error"] = json!(e);
        }
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated: cut || caps.cut,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let data = read_capped(path, MAX_FILE)?;
        let index = arg_usize(args, "index", 0, usize::MAX);
        let limit = arg_usize(args, "limit", 20, ctx.max_rows);
        let mut caps = if args.get("full").and_then(Value::as_bool) == Some(true) {
            Caps::full()
        } else {
            Caps::summary()
        };
        let d = decode(ctx, self.0, &data, &mut caps, index, limit)?;
        let pointer = args
            .get("pointer")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty());
        let values: Vec<Value> = match pointer {
            Some(p) => d
                .values
                .iter()
                .map(|v| v.pointer(p).cloned().unwrap_or(Value::Null))
                .collect(),
            None => d.values,
        };
        let (shown, cut) = fit(ctx, values);
        let mut summary = json!({"index": index, "returned": shown.len(), "values_total": d.total, "values": shown});
        if let Some(e) = d.error {
            summary["decode_error"] = json!(e);
        }
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated: cut || d.cut,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        let data = read_capped(path, MAX_FILE)?;
        let mut caps = Caps::full();
        let d = decode(ctx, self.0, &data, &mut caps, 0, usize::MAX)?;
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("data");
        let out = ctx.out_path(stem, to);
        let err = |e: serde_json::Error| FmtError::Other(e.to_string());
        match to {
            "json" => std::fs::write(&out, serde_json::to_vec_pretty(&d.values).map_err(err)?)?,
            "jsonl" => {
                let mut buf = Vec::new();
                for v in &d.values {
                    serde_json::to_writer(&mut buf, v).map_err(err)?;
                    buf.push(b'\n');
                }
                std::fs::write(&out, buf)?;
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "{} convert to {other}",
                    self.0.as_id()
                )));
            }
        }
        let mut summary = json!({"values": d.total, "path": out});
        if let Some(e) = d.error {
            summary["decode_error"] = json!(e);
        }
        Ok(OpResult {
            summary,
            outputs: vec![Output::file(out)],
            truncated: caps.cut,
        })
    }
}

impl Codec {
    fn as_id(self) -> &'static str {
        match self {
            Codec::Bson => "bson",
            Codec::MsgPack => "msgpack",
            Codec::Cbor => "cbor",
            Codec::Avro => "avro",
        }
    }
}

/// A plausible first BSON document: length ≥ 5, a known element type, and a NUL-terminated first key (or an
/// empty document).
fn sniff_bson(head: &[u8]) -> u8 {
    let Some(len) = head
        .get(..4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    else {
        return 0;
    };
    if !(5..=16 * 1024 * 1024).contains(&len) {
        return 0;
    }
    let len = len as usize;
    if len == 5 {
        return if head.get(4) == Some(&0) { 50 } else { 0 };
    }
    let known = head
        .get(4)
        .is_some_and(|t| matches!(t, 0x01..=0x13 | 0x7f | 0xff));
    let key_end = head.iter().skip(5).take(len.min(256)).position(|&b| b == 0);
    let key_ok =
        key_end.is_some_and(|n| n > 0 && head[5..5 + n].iter().all(|b| b.is_ascii_graphic()));
    let tail_ok = head.get(len - 1).is_none_or(|&b| b == 0);
    if known && key_ok && tail_ok { 60 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ctx(d: &Path) -> Ctx {
        Ctx::new(d.join("out"), Duration::from_secs(20)).unwrap()
    }

    fn write(d: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = d.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn reg() -> Registry {
        let mut r = Registry::new();
        register(&mut r);
        r
    }

    #[test]
    fn bson_stream_decodes_typed() {
        let d = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        for i in 0..3 {
            let doc = bson::doc! {"_id": bson::oid::ObjectId::from_bytes([i; 12]), "n": i32::from(i), "tags": ["a", "b"],
            "when": bson::DateTime::from_millis(0), "blob": bson::Binary{subtype: bson::spec::BinarySubtype::Generic, bytes: vec![1, 2, 3]}};
            bytes.extend(doc.to_vec().unwrap());
        }
        // Extension-less: the content sniff alone finds it.
        let p = write(d.path(), "dump", &bytes);
        let reg = reg();
        let f = reg.detect(&p).unwrap();
        assert_eq!(f.info().id, "bson");
        let r = f.inspect(&ctx(d.path()), &p, &json!({})).unwrap();
        assert_eq!(r.summary["values"], 3);
        let first = &r.summary["sample"][0];
        assert_eq!(first["_id"]["$oid"], "000000000000000000000000");
        assert_eq!(first["when"]["$date"], "1970-01-01T00:00:00Z");
        assert_eq!(first["blob"]["$binary"]["hex"], "010203");
        let q = f
            .query(&ctx(d.path()), &p, &json!({"index": 2, "pointer": "/n"}))
            .unwrap();
        assert_eq!(q.summary["values"], json!([2]));
    }

    #[test]
    fn msgpack_and_cbor_streams_decode_and_cap() {
        let d = tempfile::tempdir().unwrap();
        let long = "x".repeat(5000);
        let v = rmpv::Value::Map(vec![
            ("name".into(), "pump".into()),
            ("raw".into(), rmpv::Value::Binary(vec![0xab; 100])),
            ("long".into(), long.as_str().into()),
            (
                "list".into(),
                rmpv::Value::Array((0..300).map(rmpv::Value::from).collect()),
            ),
        ]);
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &v).unwrap();
        rmpv::encode::write_value(&mut bytes, &v).unwrap();
        let p = write(d.path(), "a.msgpack", &bytes);
        let reg = reg();
        let f = reg.detect(&p).unwrap();
        assert_eq!(f.info().id, "msgpack");
        let r = f.inspect(&ctx(d.path()), &p, &json!({})).unwrap();
        assert_eq!(r.summary["values"], 2);
        assert!(r.truncated);
        let s = &r.summary["sample"][0];
        assert_eq!(s["name"], "pump");
        assert_eq!(s["raw"]["$bytes"], 100);
        assert_eq!(s["list"].as_array().unwrap().len(), 101);
        let c = f.convert(&ctx(d.path()), &p, "jsonl", &json!({})).unwrap();
        let text = std::fs::read_to_string(&c.outputs[0].path).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains(&long));

        let cv = ciborium::Value::Map(vec![
            (
                ciborium::Value::Text("temp".into()),
                ciborium::Value::Float(21.5),
            ),
            (
                ciborium::Value::Text("at".into()),
                ciborium::Value::Tag(1, Box::new(ciborium::Value::Integer(1_700_000_000.into()))),
            ),
        ]);
        let mut cb = vec![0xd9, 0xd9, 0xf7];
        ciborium::ser::into_writer(&cv, &mut cb).unwrap();
        ciborium::ser::into_writer(&cv, &mut cb).unwrap();
        let p = write(d.path(), "reading", &cb);
        let f = reg.detect(&p).unwrap();
        assert_eq!(f.info().id, "cbor");
        let r = f.query(&ctx(d.path()), &p, &json!({})).unwrap();
        assert_eq!(r.summary["values_total"], 2);
        assert_eq!(r.summary["values"][0]["temp"], 21.5);
        assert_eq!(r.summary["values"][0]["at"]["$tag"], 1);
    }

    #[test]
    fn avro_container_reads_schema_and_records() {
        use apache_avro::types::Record;
        let raw = r#"{"type":"record","name":"Reading","fields":[{"name":"id","type":"long"},{"name":"sensor","type":"string"},{"name":"v","type":["null","double"]}]}"#;
        let schema = apache_avro::Schema::parse_str(raw).unwrap();
        let mut w = apache_avro::Writer::new(&schema, Vec::new()).unwrap();
        for i in 0..10i64 {
            let mut r = Record::new(&schema).unwrap();
            r.put("id", i);
            r.put("sensor", format!("s{i}"));
            r.put(
                "v",
                apache_avro::types::Value::Union(
                    1,
                    Box::new(apache_avro::types::Value::Double(i as f64 / 2.0)),
                ),
            );
            w.append_value(r).unwrap();
        }
        let bytes = w.into_inner().unwrap();
        let d = tempfile::tempdir().unwrap();
        let p = write(d.path(), "r.avro", &bytes);
        let reg = reg();
        let f = reg.detect(&p).unwrap();
        assert_eq!(f.info().id, "avro");
        let r = f
            .inspect(&ctx(d.path()), &p, &json!({"sample": 2}))
            .unwrap();
        assert_eq!(r.summary["values"], 10);
        assert_eq!(r.summary["schema"]["name"], "Reading");
        assert_eq!(r.summary["sample"][1]["sensor"], "s1");
        assert_eq!(r.summary["sample"][1]["v"], 0.5);
        let c = f.convert(&ctx(d.path()), &p, "json", &json!({})).unwrap();
        let all: Vec<Value> =
            serde_json::from_slice(&std::fs::read(&c.outputs[0].path).unwrap()).unwrap();
        assert_eq!(all.len(), 10);
    }

    #[test]
    fn hostile_inputs_error_or_stop_cleanly() {
        let d = tempfile::tempdir().unwrap();
        let c = ctx(d.path());
        // msgpack: array32 claiming 4 billion entries, then nothing.
        let p = write(d.path(), "a.msgpack", &[0xdd, 0xff, 0xff, 0xff, 0xff, 0x01]);
        let r = Serial(Codec::MsgPack).inspect(&c, &p, &json!({})).unwrap();
        assert!(r.summary["decode_error"].is_string());
        // msgpack: nesting past the depth limit.
        let p = write(d.path(), "deep.msgpack", &vec![0x91; 100_000]);
        let r = Serial(Codec::MsgPack).inspect(&c, &p, &json!({})).unwrap();
        assert!(r.summary["decode_error"].is_string());
        // cbor: deep nesting.
        let p = write(d.path(), "deep.cbor", &vec![0x81; 100_000]);
        let r = Serial(Codec::Cbor).inspect(&c, &p, &json!({})).unwrap();
        assert!(r.summary["decode_error"].is_string());
        // bson: length past the end.
        let p = write(
            d.path(),
            "x.bson",
            &[0xff, 0, 0, 0, 0x10, b'a', 0, 1, 0, 0, 0],
        );
        let r = Serial(Codec::Bson).inspect(&c, &p, &json!({})).unwrap();
        assert_eq!(r.summary["values"], 0);
        assert!(r.summary["decode_error"].is_string());
        // avro: bad magic.
        let p = write(d.path(), "x.avro", b"Obj\x01garbage");
        assert!(Serial(Codec::Avro).inspect(&c, &p, &json!({})).is_err());
        // plain text is none of these.
        let p = write(d.path(), "notes.txt", b"hello world, plain text\n");
        assert!(reg().detect(&p).is_err());
    }
}
