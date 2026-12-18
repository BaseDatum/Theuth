//! NumPy `.npy` (magic, version, a Python-literal header dict, raw data) and `.npz` (a zip of `.npy` members).
//! Headers are parsed by a small literal reader; data is only sampled for stats. Object arrays (`|O`) store a
//! pickle after the header: it is scanned, never loaded.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};

use crate::num::Num;
use crate::pickle::{self, Limits, Streamed};
use crate::{Model, Tensor, numel};

const MAGIC: &[u8] = b"\x93NUMPY";
const MAX_HEADER: u64 = 1 << 20;
/// Elements sampled for the stats in `inspect`.
const INSPECT_SAMPLE: u64 = 100_000;
const NPZ_SAMPLE: u64 = 10_000;
/// Bytes of an object member's pickle scanned at most.
const MAX_PICKLE: u64 = 256 << 20;
const MAX_MEMBERS: usize = 100_000;

pub(crate) fn sniff_npy(head: &[u8]) -> u8 {
    if head.starts_with(MAGIC) { 100 } else { 0 }
}

pub(crate) fn sniff_npz(head: &[u8]) -> u8 {
    if head.len() < 30 || !head.starts_with(b"PK\x03\x04") {
        return 0;
    }
    let n = usize::from(u16::from_le_bytes([head[26], head[27]]));
    match head.get(30..30 + n) {
        Some(name) if name.ends_with(b".npy") => 90,
        _ => 0,
    }
}

/// A Python literal (the header dict and its descr).
#[derive(Debug, Clone, PartialEq)]
enum Py {
    Str(String),
    Int(i64),
    Bool(bool),
    None,
    Seq(Vec<Py>),
    Dict(Vec<(Py, Py)>),
}

struct Lit<'a> {
    s: &'a [u8],
    i: usize,
}

impl Lit<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn value(&mut self, depth: u32) -> Result<Py, String> {
        if depth > 32 {
            return Err("header nested too deeply".into());
        }
        self.ws();
        let c = *self.s.get(self.i).ok_or("unexpected end of header")?;
        match c {
            b'\'' | b'"' => {
                self.i += 1;
                let start = self.i;
                while self.i < self.s.len() && self.s[self.i] != c {
                    if self.s[self.i] == b'\\' {
                        self.i += 1;
                    }
                    self.i += 1;
                }
                let v = String::from_utf8_lossy(
                    self.s.get(start..self.i).ok_or("unterminated string")?,
                )
                .into_owned();
                self.i += 1;
                Ok(Py::Str(v))
            }
            b'(' | b'[' => {
                let close = if c == b'(' { b')' } else { b']' };
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    if self.eat(close) {
                        return Ok(Py::Seq(v));
                    }
                    v.push(self.value(depth + 1)?);
                    if !self.eat(b',') {
                        if self.eat(close) {
                            return Ok(Py::Seq(v));
                        }
                        return Err("expected , or a closing bracket".into());
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    if self.eat(b'}') {
                        return Ok(Py::Dict(v));
                    }
                    let k = self.value(depth + 1)?;
                    if !self.eat(b':') {
                        return Err("expected :".into());
                    }
                    let val = self.value(depth + 1)?;
                    v.push((k, val));
                    if !self.eat(b',') {
                        if self.eat(b'}') {
                            return Ok(Py::Dict(v));
                        }
                        return Err("expected , or }".into());
                    }
                }
            }
            _ => {
                let start = self.i;
                while self.i < self.s.len()
                    && (self.s[self.i].is_ascii_alphanumeric()
                        || matches!(self.s[self.i], b'-' | b'_' | b'+'))
                {
                    self.i += 1;
                }
                let w = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
                match w {
                    "True" => Ok(Py::Bool(true)),
                    "False" => Ok(Py::Bool(false)),
                    "None" => Ok(Py::None),
                    _ => w
                        .trim_end_matches('L')
                        .parse()
                        .map(Py::Int)
                        .map_err(|_| format!("unexpected token {w:?}")),
                }
            }
        }
    }
}

/// A parsed dtype.
#[derive(Debug, Clone)]
pub(crate) struct Dtype {
    pub name: String,
    pub itemsize: u64,
    pub num: Option<(Num, bool)>,
    pub object: bool,
}

fn simple(descr: &str) -> Result<Dtype, String> {
    let (order, rest) = match descr.as_bytes().first() {
        Some(b'<' | b'>' | b'|' | b'=') => (descr.as_bytes()[0], &descr[1..]),
        _ => (b'=', descr),
    };
    let le = order != b'>';
    let kind = rest.chars().next().ok_or("empty dtype")?;
    let digits: String = rest[1..].chars().take_while(char::is_ascii_digit).collect();
    let unit = &rest[1 + digits.len()..];
    let n: u64 = if digits.is_empty() {
        0
    } else {
        digits.parse().map_err(|_| "bad dtype size")?
    };
    let (name, itemsize, num) = match (kind, n) {
        ('b', 1) => ("bool".to_string(), 1, Some(Num::Bool)),
        ('i', 1) => ("int8".into(), 1, Some(Num::I8)),
        ('i', 2) => ("int16".into(), 2, Some(Num::I16)),
        ('i', 4) => ("int32".into(), 4, Some(Num::I32)),
        ('i', 8) => ("int64".into(), 8, Some(Num::I64)),
        ('u', 1) => ("uint8".into(), 1, Some(Num::U8)),
        ('u', 2) => ("uint16".into(), 2, Some(Num::U16)),
        ('u', 4) => ("uint32".into(), 4, Some(Num::U32)),
        ('u', 8) => ("uint64".into(), 8, Some(Num::U64)),
        ('f', 2) => ("float16".into(), 2, Some(Num::F16)),
        ('f', 4) => ("float32".into(), 4, Some(Num::F32)),
        ('f', 8) => ("float64".into(), 8, Some(Num::F64)),
        ('f', n) => (format!("float{}", n * 8), n, None),
        ('c', n) => (format!("complex{}", n * 8), n, None),
        ('S', n) => (format!("bytes{n}"), n, None),
        ('U', n) => (format!("str{n}"), n * 4, None),
        ('V', n) => (format!("void{n}"), n, None),
        ('O', _) => ("object".into(), 8, None),
        ('M', n) => (format!("datetime64{unit}"), n, None),
        ('m', n) => (format!("timedelta64{unit}"), n, None),
        (k, n) => (format!("{k}{n}"), n, None),
    };
    let name = if itemsize > 1 && !le && num.is_some() {
        format!("{name} (big-endian)")
    } else {
        name
    };
    Ok(Dtype {
        name,
        itemsize,
        num: num.map(|x| (x, le)),
        object: kind == 'O',
    })
}

/// numpy's name for a dtype code (`f4` → float32), or the code itself.
pub(crate) fn dtype_name(code: &str) -> String {
    simple(code).map_or_else(|_| code.to_string(), |d| d.name)
}

fn dtype(descr: &Py, depth: u32) -> Result<Dtype, String> {
    if depth > 8 {
        return Err("structured dtype nested too deeply".into());
    }
    match descr {
        Py::Str(s) => simple(s),
        Py::Seq(fields) => {
            let mut size = 0u64;
            let mut names = Vec::new();
            let mut object = false;
            for f in fields {
                let Py::Seq(parts) = f else {
                    return Err("structured field is not a tuple".into());
                };
                let fname = match parts.first() {
                    Some(Py::Str(s)) => s.clone(),
                    Some(Py::Seq(t)) => match t.get(1) {
                        Some(Py::Str(s)) => s.clone(),
                        _ => "?".into(),
                    },
                    _ => "?".into(),
                };
                let d = dtype(
                    parts.get(1).ok_or("structured field without a dtype")?,
                    depth + 1,
                )?;
                let count: u64 = match parts.get(2) {
                    Some(Py::Seq(dims)) => dims
                        .iter()
                        .map(|x| {
                            if let Py::Int(i) = x {
                                (*i).max(0) as u64
                            } else {
                                1
                            }
                        })
                        .product(),
                    Some(Py::Int(i)) => (*i).max(0) as u64,
                    _ => 1,
                };
                object |= d.object;
                size += d.itemsize * count;
                if !fname.is_empty() {
                    names.push(format!("{fname}:{}", d.name));
                }
            }
            Ok(Dtype {
                name: format!("struct{{{}}}", names.join(", ")),
                itemsize: size,
                num: None,
                object,
            })
        }
        _ => Err("descr is neither a string nor a field list".into()),
    }
}

/// The header of one `.npy` stream.
pub(crate) struct Header {
    pub version: (u8, u8),
    pub descr: String,
    pub dtype: Dtype,
    pub fortran: bool,
    pub shape: Vec<u64>,
    /// Offset of the data from the start of the stream.
    pub data_start: u64,
}

impl Header {
    pub(crate) fn data_bytes(&self) -> u128 {
        numel(&self.shape) * u128::from(self.dtype.itemsize)
    }
}

pub(crate) fn read_header(r: &mut impl Read) -> Result<Header, FmtError> {
    let mut m = [0u8; 8];
    r.read_exact(&mut m)
        .map_err(|_| FmtError::Parse("shorter than the .npy magic".into()))?;
    if &m[..6] != MAGIC {
        return Err(FmtError::Parse("missing \\x93NUMPY magic".into()));
    }
    let version = (m[6], m[7]);
    let (hlen, pre) = match version.0 {
        1 => {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            (u64::from(u16::from_le_bytes(b)), 10)
        }
        2 | 3 => {
            let mut b = [0u8; 4];
            r.read_exact(&mut b)?;
            (u64::from(u32::from_le_bytes(b)), 12)
        }
        v => return Err(FmtError::Unsupported(format!(".npy format version {v}"))),
    };
    if hlen > MAX_HEADER {
        return Err(FmtError::TooLarge(format!("{hlen}-byte .npy header")));
    }
    let mut h = vec![0u8; hlen as usize];
    r.read_exact(&mut h)
        .map_err(|_| FmtError::Parse("truncated .npy header".into()))?;
    let lit = Lit { s: &h, i: 0 }
        .value(0)
        .map_err(|e| FmtError::Parse(format!(".npy header: {e}")))?;
    let Py::Dict(d) = lit else {
        return Err(FmtError::Parse(".npy header is not a dict".into()));
    };
    let get = |k: &str| {
        d.iter()
            .find(|(kk, _)| *kk == Py::Str(k.into()))
            .map(|(_, v)| v)
    };
    let descr_py =
        get("descr").ok_or_else(|| FmtError::Parse(".npy header has no descr".into()))?;
    let dt = dtype(descr_py, 0).map_err(FmtError::Parse)?;
    let descr = match descr_py {
        Py::Str(s) => s.clone(),
        _ => "structured".into(),
    };
    let fortran = matches!(get("fortran_order"), Some(Py::Bool(true)));
    let shape = match get("shape") {
        Some(Py::Seq(v)) => v
            .iter()
            .map(|x| match x {
                Py::Int(i) if *i >= 0 => Ok(*i as u64),
                _ => Err(FmtError::Parse(".npy shape has a non-integer".into())),
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(FmtError::Parse(".npy header has no shape tuple".into())),
    };
    Ok(Header {
        version,
        descr,
        dtype: dt,
        fortran,
        shape,
        data_start: pre + hlen,
    })
}

fn header_meta(h: &Header) -> Value {
    json!({
        "version": format!("{}.{}", h.version.0, h.version.1),
        "descr": h.descr,
        "dtype": h.dtype.name,
        "itemsize": h.dtype.itemsize,
        "shape": h.shape,
        "fortran_order": h.fortran,
        "data_offset": h.data_start,
    })
}

fn scan_deadline(ctx: &Ctx) -> Limits {
    Limits::new(ctx.deadline)
}

pub(crate) fn load_npy(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let f = File::open(path)?;
    let file_len = f.metadata()?.len();
    let mut r = BufReader::new(f);
    let h = read_header(&mut r)?;
    let mut m = Model::default();
    for (k, v) in header_meta(&h).as_object().into_iter().flatten() {
        m.set(k, v.clone());
    }
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("array")
        .to_string();
    let mut t = Tensor::new(name, h.dtype.name.clone(), h.shape.clone());
    t.offset = Some(h.data_start);
    let have = file_len.saturating_sub(h.data_start);
    if h.dtype.object {
        t.note = "object array: elements are pickled".into();
        let s = pickle::scan(&mut r, h.data_start, 1, scan_deadline(ctx));
        let mut p = pickle::verdict(&[("", &s)]);
        p["facts"] = pickle::facts(&s);
        m.set("pickle", p);
        t.bytes = Some(have);
    } else {
        let want = h.data_bytes();
        t.bytes = u64::try_from(want).ok();
        if u128::from(have) < want {
            m.issues.push(format!(
                "data is {have} bytes but {} {:?} needs {want}",
                h.dtype.name, h.shape
            ));
        } else if u128::from(have) > want {
            m.issues.push(format!(
                "{} trailing bytes after the array data",
                u128::from(have) - want
            ));
        }
        if let Some((num, le)) = h.dtype.num
            && u128::from(have) >= want
        {
            let total = numel(&h.shape);
            let count = u64::try_from(total.min(u128::from(INSPECT_SAMPLE))).unwrap_or(0);
            m.set("stats", crate::num::stats(&mut r, num, le, count, total)?);
        }
    }
    m.tensors.push(t);
    Ok(m)
}

pub(crate) fn stats_npy(path: &Path, sample: usize) -> Result<Value, FmtError> {
    let mut r = BufReader::new(File::open(path)?);
    let h = read_header(&mut r)?;
    let (num, le) = h
        .dtype
        .num
        .ok_or_else(|| FmtError::Unsupported(format!("stats for dtype {}", h.dtype.name)))?;
    r.seek(SeekFrom::Start(h.data_start))?;
    let total = numel(&h.shape);
    let count = u64::try_from(total.min(sample as u128)).unwrap_or(0);
    Ok(crate::num::stats(&mut r, num, le, count, total)?)
}

fn zip_err(e: zip::result::ZipError) -> FmtError {
    FmtError::Parse(format!("zip: {e}"))
}

pub(crate) fn load_npz(ctx: &Ctx, path: &Path) -> Result<Model, FmtError> {
    let mut z = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(zip_err)?;
    let mut m = Model::default();
    m.set("members", json!(z.len()));
    if z.len() > MAX_MEMBERS {
        return Err(FmtError::TooLarge(format!(
            "{} zip members (limit {MAX_MEMBERS})",
            z.len()
        )));
    }
    let mut stats = Map::new();
    let mut scans = Vec::new();
    let mut other = Vec::new();
    let mut compressed = false;
    for i in 0..z.len() {
        ctx.check_deadline()?;
        let mut f = z.by_index(i).map_err(zip_err)?;
        let member = String::from_utf8_lossy(f.name_raw()).into_owned();
        if f.is_dir() {
            continue;
        }
        if !member.ends_with(".npy") {
            other.push(member);
            continue;
        }
        if f.encrypted() {
            m.issues.push(format!("{member}: encrypted"));
            continue;
        }
        compressed |= f.compression() != zip::CompressionMethod::Stored;
        let size = f.size();
        let name = member.trim_end_matches(".npy").to_string();
        let h = match read_header(&mut f) {
            Ok(h) => h,
            Err(e) => {
                m.issues.push(format!("{member}: {e}"));
                continue;
            }
        };
        let mut t = Tensor::new(name.clone(), h.dtype.name.clone(), h.shape.clone());
        if h.dtype.object {
            t.note = "object array: elements are pickled".into();
            let mut lim = scan_deadline(ctx);
            lim.deadline = lim
                .deadline
                .min(std::time::Instant::now() + Duration::from_secs(30));
            let s = pickle::scan(
                &mut Streamed((&mut f).take(MAX_PICKLE)),
                h.data_start,
                1,
                lim,
            );
            scans.push((name.clone(), s));
        } else {
            let want = h.data_bytes();
            t.bytes = u64::try_from(want).ok();
            if u128::from(size) != u128::from(h.data_start) + want {
                m.issues.push(format!(
                    "{member}: member is {size} bytes, header + data should be {}",
                    u128::from(h.data_start) + want
                ));
            } else if let Some((num, le)) = h.dtype.num
                && stats.len() < 50
            {
                let total = numel(&h.shape);
                let count = u64::try_from(total.min(u128::from(NPZ_SAMPLE))).unwrap_or(0);
                match crate::num::stats(&mut f, num, le, count, total) {
                    Ok(v) => {
                        stats.insert(name.clone(), v);
                    }
                    Err(e) => m.issues.push(format!("{member}: {e}")),
                }
            }
        }
        m.tensors.push(t);
    }
    m.set("compressed", json!(compressed));
    if !other.is_empty() {
        m.set("other_members", json!(other));
    }
    if !stats.is_empty() {
        m.set("stats", Value::Object(stats));
    }
    if !scans.is_empty() {
        let refs: Vec<(&str, &pickle::Scan)> = scans.iter().map(|(n, s)| (n.as_str(), s)).collect();
        m.set("pickle", pickle::verdict(&refs));
    }
    Ok(m)
}

pub(crate) fn stats_npz(path: &Path, name: &str, sample: usize) -> Result<Value, FmtError> {
    let mut z = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(zip_err)?;
    let idx = z
        .index_for_name(&format!("{name}.npy"))
        .or_else(|| z.index_for_name(name))
        .ok_or_else(|| FmtError::Args(format!("no member {name}.npy")))?;
    let mut f = z.by_index(idx).map_err(zip_err)?;
    let h = read_header(&mut f)?;
    let (num, le) = h
        .dtype
        .num
        .ok_or_else(|| FmtError::Unsupported(format!("stats for dtype {}", h.dtype.name)))?;
    let total = numel(&h.shape);
    let count = u64::try_from(total.min(sample as u128)).unwrap_or(0);
    Ok(crate::num::stats(&mut f, num, le, count, total)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_header() {
        let h = b"{'descr': [('x', '<f4'), ('y', '>i2', (2, 3))], 'fortran_order': True, 'shape': (4,), }";
        let v = Lit { s: h, i: 0 }.value(0).unwrap();
        let Py::Dict(d) = v else { panic!() };
        let dt = dtype(&d[0].1, 0).unwrap();
        assert_eq!(dt.itemsize, 4 + 12);
        assert_eq!(dt.name, "struct{x:float32, y:int16 (big-endian)}");
        assert_eq!(d[2].1, Py::Seq(vec![Py::Int(4)]));
    }

    #[test]
    fn simple_dtypes() {
        assert_eq!(simple("<U5").unwrap().itemsize, 20);
        assert_eq!(simple("<M8[ns]").unwrap().name, "datetime64[ns]");
        assert!(simple("|O").unwrap().object);
        assert_eq!(simple(">f8").unwrap().num, Some((Num::F64, false)));
    }
}
