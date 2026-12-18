//! NI TDMS reader: segment lead-ins, incremental object lists, raw-data index reuse, contiguous and interleaved
//! chunks, both byte orders, strings and timestamps, DAQmx raw buffers (format-changing and digital-line scalers)
//! with NI scaling, complex values as real/imaginary pairs. Values are read lazily from the file by sample range.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::daqmx::Scaling;
use formats::FmtError;
use serde_json::{json, Map, Value};

const TOC_META: u32 = 1 << 1;
const TOC_NEW_OBJ_LIST: u32 = 1 << 2;
const TOC_RAW: u32 = 1 << 3;
const TOC_INTERLEAVED: u32 = 1 << 5;
const TOC_BIG_ENDIAN: u32 = 1 << 6;
const LEAD_IN: u64 = 28;
/// Seconds between 1904-01-01 (LabVIEW epoch) and 1970-01-01.
pub(crate) const LV_EPOCH_TO_UNIX: f64 = 2_082_844_800.0;

/// A TDMS data type code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DType(pub u32);

impl DType {
    /// Bytes per value; 0 for strings (variable), None when unknown.
    fn size(self) -> Option<u64> {
        Some(match self.0 {
            1 | 5 | 0x21 => 1,
            2 | 6 => 2,
            3 | 7 | 9 | 0x19 => 4,
            4 | 8 | 10 | 0x1A | 0x08_000C => 8,
            // LabVIEW writes extended floats as 80-bit x87 values.
            11 | 0x1B => 10,
            0x44 | 0x10_000D => 16,
            0x20 => 0,
            _ => return None,
        })
    }

    pub(crate) fn name(self) -> &'static str {
        match self.0 {
            1 => "i8",
            2 => "i16",
            3 => "i32",
            4 => "i64",
            5 => "u8",
            6 => "u16",
            7 => "u32",
            8 => "u64",
            9 | 0x19 => "f32",
            10 | 0x1A => "f64",
            11 | 0x1B => "extended",
            0x20 => "string",
            0x21 => "bool",
            0x44 => "timestamp",
            0x08_000C => "complex64",
            0x10_000D => "complex128",
            0xFFFF_FFFF => "daqmx_raw",
            _ => "unknown",
        }
    }

    /// Decodable to one f64 per value.
    pub(crate) fn numeric(self) -> bool {
        matches!(self.0, 1..=11 | 0x19..=0x1B | 0x21 | 0x44)
    }

    /// Complex types read as (real, imaginary) pairs.
    pub(crate) fn complex(self) -> bool {
        matches!(self.0, 0x08_000C | 0x10_000D)
    }
}

/// DAQmx scaler data type codes (they differ from TDMS type codes) as (TDMS type, byte size).
fn daqmx_type(code: u32) -> Option<DType> {
    Some(DType(match code {
        0 => 5,
        1 => 1,
        2 => 6,
        3 => 2,
        4 => 7,
        5 => 3,
        6 => 8,
        7 => 4,
        8 => 9,
        9 => 10,
        0xFFFF_FFFF => 0x44,
        _ => return None,
    }))
}

/// How a run of values is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enc {
    /// The channel's own data type.
    Plain,
    /// A DAQmx format-changing scaler of this TDMS type.
    Scaler(DType),
    /// A DAQmx digital-line scaler: bit `.1` (0-7) of a value of type `.0`.
    Line(DType, u8),
}

/// Which half of a complex value to read (`Whole` for every other type).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Whole,
    Re,
    Im,
}

/// Append a run, merging a contiguous continuation of the previous one.
fn merge_loc(locs: &mut Vec<Loc>, loc: Loc) {
    if let Some(l) = locs.last_mut() {
        if l.stride == loc.stride
            && l.enc == loc.enc
            && l.string_bytes == 0
            && loc.string_bytes == 0
            && l.big_endian == loc.big_endian
            && l.offset + l.count * l.stride == loc.offset
        {
            l.count += loc.count;
            return;
        }
    }
    locs.push(loc);
}

/// Where a run of one channel's values sits in the file.
#[derive(Clone, Debug)]
struct Loc {
    offset: u64,
    count: u64,
    /// Bytes between consecutive values (itemsize when contiguous, the row width when interleaved).
    stride: u64,
    big_endian: bool,
    /// Strings: total bytes of the block (offset table + text).
    string_bytes: u64,
    enc: Enc,
}

/// Values of one DAQmx raw scaler of a channel.
#[derive(Clone, Debug)]
pub(crate) struct ScalerData {
    pub scale_id: u32,
    pub dtype: DType,
    /// Digital-line bit offset in the raw buffer row.
    pub bit: Option<u32>,
    pub len: u64,
    locs: Vec<Loc>,
}

#[derive(Clone, Debug)]
pub(crate) struct Channel {
    pub name: String,
    pub dtype: DType,
    pub len: u64,
    pub props: Vec<(String, Value)>,
    pub daqmx: bool,
    locs: Vec<Loc>,
    /// DAQmx raw scalers by scale id.
    pub scalers: Vec<ScalerData>,
    /// The NI scaling chain applied on read.
    pub scaling: Option<std::sync::Arc<Scaling>>,
    /// Why the defined scaling cannot be applied (values then read unscaled).
    pub scaling_error: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Group {
    pub name: String,
    pub props: Vec<(String, Value)>,
    pub channels: Vec<Channel>,
}

#[derive(Debug)]
pub(crate) struct Tdms {
    pub path: PathBuf,
    pub version: u32,
    pub segments: usize,
    pub interleaved_segments: usize,
    pub daqmx_segments: usize,
    pub big_endian: bool,
    pub incomplete: bool,
    pub props: Vec<(String, Value)>,
    pub groups: Vec<Group>,
}

/// One DAQmx scaler of a raw-data index.
#[derive(Clone, Debug)]
struct ScalerDef {
    dtype: DType,
    buffer: u32,
    /// Byte offset in the buffer row (digital line: bit offset / 8).
    byte: u32,
    bit: Option<u32>,
    scale_id: u32,
}

#[derive(Clone, Debug)]
struct DaqmxIdx {
    scalers: Vec<ScalerDef>,
    widths: Vec<u32>,
}

/// Per-object raw data index as last seen.
#[derive(Clone, Debug)]
struct RawIndex {
    dtype: DType,
    count: u64,
    string_bytes: u64,
    daqmx: Option<std::sync::Arc<DaqmxIdx>>,
}

struct Cur<'a> {
    b: &'a [u8],
    p: usize,
    be: bool,
}

impl Cur<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], FmtError> {
        let end = self
            .p
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| perr("metadata ends early"))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, FmtError> {
        let a: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(if self.be {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        })
    }
    fn u64(&mut self) -> Result<u64, FmtError> {
        let a: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(if self.be {
            u64::from_be_bytes(a)
        } else {
            u64::from_le_bytes(a)
        })
    }
    fn string(&mut self) -> Result<String, FmtError> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    fn value(&mut self, t: DType) -> Result<Value, FmtError> {
        if t.0 == 0x20 {
            return Ok(Value::String(self.string()?));
        }
        let size =
            t.size()
                .ok_or_else(|| perr(&format!("property type 0x{:X}", t.0)))? as usize;
        let be = self.be;
        let raw = self.take(size)?;
        Ok(match t.0 {
            0x44 => json!(timestamp_iso(decode_one(raw, t, be))),
            0x08_000C | 0x10_000D => Value::String(format!("<{}>", t.name())),
            _ => {
                let v = decode_one(raw, t, be);
                if t.0 == 0x21 {
                    json!(v != 0.0)
                } else if matches!(t.0, 1..=8) {
                    json!(v as i64)
                } else {
                    json!(v)
                }
            }
        })
    }
}

fn perr(m: &str) -> FmtError {
    FmtError::Parse(format!("tdms: {m}"))
}

/// One value of a fixed-size numeric type as f64 (timestamps: seconds since 1970).
fn decode_one(b: &[u8], t: DType, be: bool) -> f64 {
    macro_rules! n {
        ($ty:ty, $n:expr) => {{
            let a: [u8; $n] = b[..$n].try_into().unwrap();
            (if be {
                <$ty>::from_be_bytes(a)
            } else {
                <$ty>::from_le_bytes(a)
            }) as f64
        }};
    }
    match t.0 {
        1 => b[0] as i8 as f64,
        5 => b[0] as f64,
        0x21 => f64::from(u8::from(b[0] != 0)),
        2 => n!(i16, 2),
        6 => n!(u16, 2),
        3 => n!(i32, 4),
        7 => n!(u32, 4),
        4 => n!(i64, 8),
        8 => n!(u64, 8),
        9 | 0x19 => {
            let a: [u8; 4] = b[..4].try_into().unwrap();
            (if be {
                f32::from_be_bytes(a)
            } else {
                f32::from_le_bytes(a)
            }) as f64
        }
        10 | 0x1A => {
            let a: [u8; 8] = b[..8].try_into().unwrap();
            if be {
                f64::from_be_bytes(a)
            } else {
                f64::from_le_bytes(a)
            }
        }
        0x44 => {
            // LE: u64 fraction then i64 seconds; BE: i64 seconds then u64 fraction.
            let (fr, s) = if be {
                (&b[8..16], &b[0..8])
            } else {
                (&b[0..8], &b[8..16])
            };
            let fr = if be {
                u64::from_be_bytes(fr.try_into().unwrap())
            } else {
                u64::from_le_bytes(fr.try_into().unwrap())
            };
            let s = if be {
                i64::from_be_bytes(s.try_into().unwrap())
            } else {
                i64::from_le_bytes(s.try_into().unwrap())
            };
            s as f64 + fr as f64 / 18_446_744_073_709_551_616.0 - LV_EPOCH_TO_UNIX
        }
        11 | 0x1B => {
            // x87 80-bit: 64-bit mantissa with explicit integer bit, then sign + 15-bit exponent.
            let (m, se) = if be {
                (
                    u64::from_be_bytes(b[2..10].try_into().unwrap()),
                    u16::from_be_bytes([b[0], b[1]]),
                )
            } else {
                (
                    u64::from_le_bytes(b[0..8].try_into().unwrap()),
                    u16::from_le_bytes([b[8], b[9]]),
                )
            };
            let exp = i32::from(se & 0x7FFF);
            let mag = if exp == 0x7FFF {
                if m << 1 == 0 {
                    f64::INFINITY
                } else {
                    f64::NAN
                }
            } else {
                m as f64 * 2f64.powi(exp - 16383 - 63)
            };
            if se & 0x8000 != 0 {
                -mag
            } else {
                mag
            }
        }
        _ => f64::NAN,
    }
}

/// Seconds since 1970 as an ISO-8601 UTC string.
pub(crate) fn timestamp_iso(unix: f64) -> String {
    if !unix.is_finite() {
        return String::new();
    }
    let secs = unix.floor() as i64;
    let frac = unix - secs as f64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let ms = (frac * 1000.0).round().min(999.0) as i64;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        sod / 3600,
        sod % 3600 / 60,
        sod % 60
    )
}

/// Split "/'group'/'channel'" into its parts ('' escapes a quote).
fn split_path(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = p.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            continue;
        }
        let mut s = String::new();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    s.push('\'');
                } else {
                    break;
                }
            } else {
                s.push(c);
            }
        }
        out.push(s);
    }
    out
}

impl Tdms {
    pub(crate) fn open(path: &Path, deadline: std::time::Instant) -> Result<Self, FmtError> {
        let mut f = File::open(path)?;
        let file_len = f.metadata()?.len();
        let mut t = Tdms {
            path: path.to_path_buf(),
            version: 0,
            segments: 0,
            interleaved_segments: 0,
            daqmx_segments: 0,
            big_endian: false,
            incomplete: false,
            props: Vec::new(),
            groups: Vec::new(),
        };
        // (group idx, channel idx) by path; group idx by name.
        let mut group_ix: HashMap<String, usize> = HashMap::new();
        let mut chan_ix: HashMap<(usize, String), usize> = HashMap::new();
        let mut last_index: HashMap<String, RawIndex> = HashMap::new();
        // Ordered object list of the previous segment: (path, index or None when no data).
        let mut list: Vec<(String, Option<RawIndex>)> = Vec::new();
        let mut pos = 0u64;
        while pos + LEAD_IN <= file_len {
            if std::time::Instant::now() >= deadline {
                return Err(FmtError::Timeout);
            }
            let mut lead = [0u8; LEAD_IN as usize];
            f.seek(SeekFrom::Start(pos))?;
            f.read_exact(&mut lead)?;
            if &lead[0..4] != b"TDSm" {
                if t.segments == 0 {
                    return Err(perr("missing TDSm segment tag (not a TDMS data file)"));
                }
                t.incomplete = true;
                break;
            }
            let toc = u32::from_le_bytes(lead[4..8].try_into().unwrap());
            let be = toc & TOC_BIG_ENDIAN != 0;
            let rd = |b: &[u8]| {
                if be {
                    u64::from_be_bytes(b.try_into().unwrap())
                } else {
                    u64::from_le_bytes(b.try_into().unwrap())
                }
            };
            t.version = if be {
                u32::from_be_bytes(lead[8..12].try_into().unwrap())
            } else {
                u32::from_le_bytes(lead[8..12].try_into().unwrap())
            };
            let next = rd(&lead[12..20]);
            let raw_off = rd(&lead[20..28]);
            let seg_end = if next == u64::MAX || pos + LEAD_IN + next > file_len {
                t.incomplete = true;
                file_len
            } else {
                pos + LEAD_IN + next
            };
            let data_start = (pos + LEAD_IN + raw_off).min(seg_end);
            t.segments += 1;
            t.big_endian |= be;
            if toc & TOC_INTERLEAVED != 0 {
                t.interleaved_segments += 1;
            }

            if toc & TOC_META != 0 {
                let meta_len = usize::try_from(raw_off).map_err(|_| perr("metadata too large"))?;
                if meta_len > 256 << 20 {
                    return Err(FmtError::TooLarge(
                        "tdms segment metadata over 256 MiB".into(),
                    ));
                }
                let mut meta = vec![0u8; meta_len];
                f.read_exact(&mut meta)?;
                let mut c = Cur { b: &meta, p: 0, be };
                if toc & TOC_NEW_OBJ_LIST != 0 {
                    list.clear();
                }
                let n = c.u32()?;
                for _ in 0..n {
                    let opath = c.string()?;
                    let idx_len = c.u32()?;
                    let idx = match idx_len {
                        0xFFFF_FFFF => None,
                        0 => Some(last_index.get(&opath).cloned().ok_or_else(|| {
                            perr(&format!("{opath}: reuses a raw index it never had"))
                        })?),
                        // DAQmx raw data: the word is the index marker (format-changing scaler 0x1269, digital
                        // line scaler 0x126A; 0x1369 is documented as digital line but laid out as 0x1269).
                        0x1269 | 0x1369 | 0x126A => {
                            let dtype = DType(c.u32()?);
                            let _dim = c.u32()?;
                            let count = c.u64()?;
                            let n = c.u32()? as usize;
                            if n > 4096 {
                                return Err(perr(&format!("{opath}: {n} DAQmx scalers")));
                            }
                            let mut scalers = Vec::with_capacity(n);
                            for _ in 0..n {
                                let code = c.u32()?;
                                let buffer = c.u32()?;
                                let off = c.u32()?;
                                let line = idx_len == 0x126A;
                                if line {
                                    c.take(1)?;
                                } else {
                                    c.u32()?;
                                }
                                let scale_id = c.u32()?;
                                let dt = daqmx_type(code).ok_or_else(|| {
                                    perr(&format!("{opath}: DAQmx scaler type {code}"))
                                })?;
                                scalers.push(ScalerDef {
                                    dtype: dt,
                                    buffer,
                                    byte: if line { off / 8 } else { off },
                                    bit: line.then_some(off),
                                    scale_id,
                                });
                            }
                            let nw = c.u32()? as usize;
                            if nw > 4096 {
                                return Err(perr(&format!("{opath}: {nw} DAQmx raw buffers")));
                            }
                            let widths = (0..nw).map(|_| c.u32()).collect::<Result<Vec<_>, _>>()?;
                            Some(RawIndex {
                                dtype,
                                count,
                                string_bytes: 0,
                                daqmx: Some(std::sync::Arc::new(DaqmxIdx { scalers, widths })),
                            })
                        }
                        _ => {
                            let dtype = DType(c.u32()?);
                            let _dim = c.u32()?;
                            let count = c.u64()?;
                            let string_bytes = if dtype.0 == 0x20 { c.u64()? } else { 0 };
                            Some(RawIndex {
                                dtype,
                                count,
                                string_bytes,
                                daqmx: None,
                            })
                        }
                    };
                    if let Some(i) = &idx {
                        last_index.insert(opath.clone(), i.clone());
                    }
                    let nprops = c.u32()?;
                    let mut props = Vec::with_capacity(nprops.min(1024) as usize);
                    for _ in 0..nprops {
                        let k = c.string()?;
                        let ty = DType(c.u32()?);
                        props.push((k, c.value(ty)?));
                    }
                    // Register the object and its properties.
                    let parts = split_path(&opath);
                    match parts.len() {
                        0 => merge(&mut t.props, props),
                        1 => {
                            let g = t.group_slot(&mut group_ix, &parts[0]);
                            merge(&mut t.groups[g].props, props);
                        }
                        _ => {
                            let g = t.group_slot(&mut group_ix, &parts[0]);
                            let ci = *chan_ix.entry((g, parts[1].clone())).or_insert_with(|| {
                                t.groups[g].channels.push(Channel {
                                    name: parts[1].clone(),
                                    dtype: DType(10),
                                    len: 0,
                                    props: Vec::new(),
                                    daqmx: false,
                                    locs: Vec::new(),
                                    scalers: Vec::new(),
                                    scaling: None,
                                    scaling_error: None,
                                });
                                t.groups[g].channels.len() - 1
                            });
                            let ch = &mut t.groups[g].channels[ci];
                            merge(&mut ch.props, props);
                            if let Some(i) = &idx {
                                ch.dtype = i.dtype;
                                ch.daqmx |= i.daqmx.is_some();
                            }
                        }
                    }
                    match list.iter_mut().find(|(p, _)| *p == opath) {
                        Some(slot) => slot.1 = idx,
                        None => list.push((opath, idx)),
                    }
                }
            }

            if toc & TOC_RAW != 0 {
                if list
                    .iter()
                    .any(|(_, i)| i.as_ref().is_some_and(|i| i.daqmx.is_some()))
                {
                    t.daqmx_segments += 1;
                    t.place_daqmx(&list, &group_ix, &chan_ix, data_start, seg_end, be)?;
                } else {
                    t.place_raw(
                        &list,
                        &group_ix,
                        &chan_ix,
                        data_start,
                        seg_end,
                        toc & TOC_INTERLEAVED != 0,
                        be,
                    )?;
                }
            }
            if seg_end <= pos {
                break;
            }
            pos = seg_end;
        }
        if t.segments == 0 {
            return Err(perr("no segments"));
        }
        t.resolve_scaling();
        Ok(t)
    }

    /// Attach the NI scaling chain (channel, else group, else file properties) to every numeric channel.
    fn resolve_scaling(&mut self) {
        let file_props = std::mem::take(&mut self.props);
        for g in &mut self.groups {
            for ch in &mut g.channels {
                if !(ch.daqmx || matches!(ch.dtype.0, 1..=11 | 0x19..=0x1B)) {
                    continue;
                }
                match Scaling::find(&ch.props, &g.props, &file_props) {
                    Ok(s) => ch.scaling = s.map(std::sync::Arc::new),
                    Err(e) => ch.scaling_error = Some(e),
                }
                if ch.daqmx {
                    ch.len = ch.scalers.iter().map(|s| s.len).min().unwrap_or(0);
                }
            }
        }
        self.props = file_props;
    }

    /// Place one DAQmx raw-data segment: chunks of raw buffers laid out one after another; buffer `b` holds rows
    /// of `widths[b]` bytes, and each scaler reads its type at a byte offset of every row of its buffer.
    fn place_daqmx(
        &mut self,
        list: &[(String, Option<RawIndex>)],
        group_ix: &HashMap<String, usize>,
        chan_ix: &HashMap<(usize, String), usize>,
        start: u64,
        end: u64,
        be: bool,
    ) -> Result<(), FmtError> {
        let mut objs: Vec<((usize, usize), std::sync::Arc<DaqmxIdx>, u64)> = Vec::new();
        for (p, idx) in list {
            let Some(idx) = idx else { continue };
            if idx.count == 0 {
                continue;
            }
            let Some(d) = &idx.daqmx else {
                return Err(perr(&format!(
                    "{p}: standard raw data inside a DAQmx segment"
                )));
            };
            let parts = split_path(p);
            if parts.len() < 2 {
                continue;
            }
            let Some(&g) = group_ix.get(&parts[0]) else {
                continue;
            };
            let Some(&c) = chan_ix.get(&(g, parts[1].clone())) else {
                continue;
            };
            objs.push(((g, c), d.clone(), idx.count));
        }
        let Some(first) = objs.first() else {
            return Ok(());
        };
        let widths: Vec<u64> = first.1.widths.iter().map(|w| u64::from(*w)).collect();
        // Rows per buffer: the largest chunk size of any object with a scaler in it.
        let mut rows = vec![0u64; widths.len()];
        for (_, d, count) in &objs {
            for s in &d.scalers {
                let b = s.buffer as usize;
                if b >= widths.len() {
                    return Err(perr(&format!(
                        "DAQmx scaler reads raw buffer {b} of {}",
                        widths.len()
                    )));
                }
                let size = s.dtype.size().unwrap_or(0);
                if u64::from(s.byte) + size > widths[b] {
                    return Err(perr(&format!(
                        "DAQmx scaler at byte {} ({} bytes) overruns a {}-byte row",
                        s.byte, size, widths[b]
                    )));
                }
                rows[b] = rows[b].max(*count);
            }
        }
        let chunk: u64 = rows.iter().zip(&widths).map(|(n, w)| n * w).sum();
        if chunk == 0 {
            return Ok(());
        }
        let mut p = start;
        'chunks: while p < end {
            for (b, (&n_b, &w)) in rows.iter().zip(&widths).enumerate() {
                if n_b == 0 || w == 0 {
                    continue;
                }
                // A short final chunk holds as many whole rows as fit.
                let n = n_b.min((end - p) / w);
                if n > 0 {
                    for ((g, c), d, _) in &objs {
                        for s in d.scalers.iter().filter(|s| s.buffer as usize == b) {
                            let enc = match s.bit {
                                Some(bit) => Enc::Line(s.dtype, (bit % 8) as u8),
                                None => Enc::Scaler(s.dtype),
                            };
                            let loc = Loc {
                                offset: p + u64::from(s.byte),
                                count: n,
                                stride: w,
                                big_endian: be,
                                string_bytes: 0,
                                enc,
                            };
                            self.groups[*g].channels[*c].push_scaler(s, loc);
                        }
                    }
                }
                p += n * w;
                if n < n_b {
                    break 'chunks;
                }
            }
        }
        Ok(())
    }

    fn group_slot(&mut self, ix: &mut HashMap<String, usize>, name: &str) -> usize {
        *ix.entry(name.to_string()).or_insert_with(|| {
            self.groups.push(Group {
                name: name.to_string(),
                props: Vec::new(),
                channels: Vec::new(),
            });
            self.groups.len() - 1
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn place_raw(
        &mut self,
        list: &[(String, Option<RawIndex>)],
        group_ix: &HashMap<String, usize>,
        chan_ix: &HashMap<(usize, String), usize>,
        start: u64,
        end: u64,
        interleaved: bool,
        be: bool,
    ) -> Result<(), FmtError> {
        // Channels with data in this segment, in list order.
        let mut objs: Vec<((usize, usize), RawIndex, u64)> = Vec::new();
        for (p, idx) in list {
            let Some(idx) = idx else { continue };
            if idx.count == 0 {
                continue;
            }
            let parts = split_path(p);
            if parts.len() < 2 {
                continue;
            }
            let Some(&g) = group_ix.get(&parts[0]) else {
                continue;
            };
            let Some(&c) = chan_ix.get(&(g, parts[1].clone())) else {
                continue;
            };
            let size = idx
                .dtype
                .size()
                .ok_or_else(|| perr(&format!("{p}: unknown data type 0x{:X}", idx.dtype.0)))?;
            objs.push(((g, c), idx.clone(), size));
        }
        if objs.is_empty() {
            return Ok(());
        }
        let total = end.saturating_sub(start);
        if interleaved {
            let stride: u64 = objs.iter().map(|o| o.2).sum();
            if stride == 0 || objs.iter().any(|o| o.2 == 0) {
                return Err(perr("interleaved string data is not valid TDMS"));
            }
            let rows = total / stride;
            let mut off = 0;
            for ((g, c), _, size) in &objs {
                self.groups[*g].channels[*c].push_loc(Loc {
                    offset: start + off,
                    count: rows,
                    stride,
                    big_endian: be,
                    string_bytes: 0,
                    enc: Enc::Plain,
                });
                off += size;
            }
            return Ok(());
        }
        let chunk: u64 = objs
            .iter()
            .map(|(_, i, s)| if *s == 0 { i.string_bytes } else { i.count * s })
            .sum();
        if chunk == 0 {
            return Ok(());
        }
        let mut p = start;
        while p < end {
            for ((g, c), idx, size) in &objs {
                if p >= end {
                    break;
                }
                let left = end - p;
                if *size == 0 {
                    if idx.string_bytes > left {
                        p = end;
                        break;
                    }
                    self.groups[*g].channels[*c].push_loc(Loc {
                        offset: p,
                        count: idx.count,
                        stride: 0,
                        big_endian: be,
                        string_bytes: idx.string_bytes,
                        enc: Enc::Plain,
                    });
                    p += idx.string_bytes;
                } else {
                    // A short final chunk holds as many whole values as fit.
                    let n = idx.count.min(left / size);
                    if n > 0 {
                        self.groups[*g].channels[*c].push_loc(Loc {
                            offset: p,
                            count: n,
                            stride: *size,
                            big_endian: be,
                            string_bytes: 0,
                            enc: Enc::Plain,
                        });
                    }
                    p += n * size;
                    if n < idx.count {
                        p = end;
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Numeric values `[start, end)` of a channel, every `step`-th value, scaled through the channel's NI scaling
    /// chain. Timestamps are seconds since 1970.
    pub(crate) fn read(
        &self,
        ch: &Channel,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<Vec<f64>, FmtError> {
        self.read_part(ch, Part::Whole, start, end, step)
    }

    /// Like `read`; `part` picks the real or imaginary half of complex values.
    pub(crate) fn read_part(
        &self,
        ch: &Channel,
        part: Part,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<Vec<f64>, FmtError> {
        let end = end.min(ch.len);
        let scale_err = |e: String| FmtError::Parse(format!("tdms: {}: scaling: {e}", ch.name));
        if ch.daqmx {
            let read_scaler =
                |s: &ScalerData| self.read_locs(&s.locs, s.dtype, start, end, step, Part::Whole);
            let first = ch
                .scalers
                .first()
                .ok_or_else(|| perr(&format!("{}: DAQmx channel without scalers", ch.name)))?;
            let Some(sc) = &ch.scaling else {
                return read_scaler(first);
            };
            let (ids, wants_raw) = sc.inputs();
            let mut m = HashMap::new();
            for id in ids {
                let s = ch
                    .scalers
                    .iter()
                    .find(|s| s.scale_id == id)
                    .ok_or_else(|| scale_err(format!("no raw scaler with id {id}")))?;
                m.insert(id, read_scaler(s)?);
            }
            // A channel typed like its one scaler has that scaler's values as its raw data.
            let raw = if wants_raw && ch.dtype.0 != 0xFFFF_FFFF {
                Some(read_scaler(first)?)
            } else {
                None
            };
            return sc.apply(raw.as_deref(), &m).map_err(scale_err);
        }
        if !(ch.dtype.numeric() || (ch.dtype.complex() && part != Part::Whole)) {
            return Err(FmtError::Unsupported(format!(
                "channel {:?} holds {} values",
                ch.name,
                ch.dtype.name()
            )));
        }
        let v = self.read_locs(&ch.locs, ch.dtype, start, end, step, part)?;
        match &ch.scaling {
            Some(sc) if part == Part::Whole && sc.inputs().0.is_empty() => {
                sc.apply(Some(&v), &HashMap::new()).map_err(scale_err)
            }
            _ => Ok(v),
        }
    }

    /// Values `[start, end)` (in run order), every `step`-th, of runs whose plain encoding is `dtype`.
    fn read_locs(
        &self,
        locs: &[Loc],
        dtype: DType,
        start: u64,
        end: u64,
        step: u64,
        part: Part,
    ) -> Result<Vec<f64>, FmtError> {
        let step = step.max(1);
        let mut out = Vec::with_capacity(((end.saturating_sub(start)) / step) as usize + 1);
        let mut f = File::open(&self.path)?;
        let mut base = 0u64; // channel index of the first value of the current loc
        let mut next = start; // next wanted index
        let mut buf = Vec::new();
        for loc in locs {
            if next >= end {
                break;
            }
            // (type decoded, byte offset inside the value, digital-line bit)
            let (dt, add, bit) = match loc.enc {
                Enc::Plain if dtype.0 == 0x08_000C => {
                    (DType(9), if part == Part::Im { 4 } else { 0 }, None)
                }
                Enc::Plain if dtype.0 == 0x10_000D => {
                    (DType(10), if part == Part::Im { 8 } else { 0 }, None)
                }
                Enc::Plain => (dtype, 0, None),
                Enc::Scaler(d) => (d, 0, None),
                Enc::Line(d, b) => (d, 0, Some(b)),
            };
            let size = dt
                .size()
                .filter(|s| *s > 0)
                .ok_or_else(|| perr(&format!("unreadable data type 0x{:X}", dt.0)))?;
            let loc_end = base + loc.count;
            if next < loc_end {
                let first = next - base;
                let last = end.min(loc_end) - base; // exclusive; > first since next < both bounds
                                                    // Read in windows of at most 8 MiB.
                let mut i = first;
                while i < last {
                    let span_vals = ((8u64 << 20) / loc.stride.max(1)).max(1).min(last - i);
                    let bytes = (span_vals - 1) * loc.stride + add + size;
                    buf.resize(bytes as usize, 0);
                    f.seek(SeekFrom::Start(loc.offset + i * loc.stride))?;
                    f.read_exact(&mut buf)?;
                    let mut k = 0;
                    while k < span_vals {
                        let o = (k * loc.stride + add) as usize;
                        let v = decode_one(&buf[o..o + size as usize], dt, loc.big_endian);
                        out.push(match bit {
                            Some(b) => ((v as u64 >> b) & 1) as f64,
                            None => v,
                        });
                        k += step;
                    }
                    // `k` overshoots the window by the step phase, which carries into the next window/loc.
                    i += k;
                }
                next = base + i;
            }
            base = loc_end;
        }
        Ok(out)
    }

    /// String values `[start, start+limit)` of a string channel.
    pub(crate) fn read_strings(
        &self,
        ch: &Channel,
        start: u64,
        limit: u64,
    ) -> Result<Vec<String>, FmtError> {
        let mut f = File::open(&self.path)?;
        let mut out = Vec::new();
        let mut base = 0u64;
        for loc in &ch.locs {
            if out.len() as u64 >= limit {
                break;
            }
            if loc.string_bytes == 0 || base + loc.count <= start {
                base += loc.count;
                continue;
            }
            if loc.string_bytes > 64 << 20 {
                return Err(FmtError::TooLarge("string block over 64 MiB".into()));
            }
            let mut b = vec![0u8; loc.string_bytes as usize];
            f.seek(SeekFrom::Start(loc.offset))?;
            f.read_exact(&mut b)?;
            let n = loc.count as usize;
            let table = n * 4;
            if table > b.len() {
                return Err(perr("string offset table overruns block"));
            }
            let mut prev = 0usize;
            for i in 0..n {
                let e = &b[i * 4..i * 4 + 4];
                let e = if loc.big_endian {
                    u32::from_be_bytes(e.try_into().unwrap())
                } else {
                    u32::from_le_bytes(e.try_into().unwrap())
                } as usize;
                let (a, z) = (table + prev, (table + e).min(b.len()));
                if base + i as u64 >= start && (out.len() as u64) < limit {
                    out.push(String::from_utf8_lossy(&b[a.min(z)..z]).into_owned());
                }
                prev = e;
            }
            base += loc.count;
        }
        Ok(out)
    }
}

impl Channel {
    fn push_loc(&mut self, loc: Loc) {
        self.len += loc.count;
        merge_loc(&mut self.locs, loc);
    }

    fn push_scaler(&mut self, s: &ScalerDef, loc: Loc) {
        let i = match self.scalers.iter().position(|d| d.scale_id == s.scale_id) {
            Some(i) => i,
            None => {
                self.scalers.push(ScalerData {
                    scale_id: s.scale_id,
                    dtype: s.dtype,
                    bit: s.bit,
                    len: 0,
                    locs: Vec::new(),
                });
                self.scalers.len() - 1
            }
        };
        let d = &mut self.scalers[i];
        d.len += loc.count;
        merge_loc(&mut d.locs, loc);
    }

    pub(crate) fn prop(&self, k: &str) -> Option<&Value> {
        self.props.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }
}

fn merge(into: &mut Vec<(String, Value)>, props: Vec<(String, Value)>) {
    for (k, v) in props {
        match into.iter_mut().find(|(n, _)| *n == k) {
            Some(slot) => slot.1 = v,
            None => into.push((k, v)),
        }
    }
}

/// Properties as a JSON object.
pub(crate) fn props_json(props: &[(String, Value)]) -> Map<String, Value> {
    props.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// How a channel's samples map to time.
enum TimeBase {
    Waveform {
        offset: f64,
        increment: f64,
    },
    /// Relative seconds from a timestamp channel (group index, channel index) of the same length.
    Stamps(usize),
    Index,
}

/// A TDMS file as groups of channels with time bases.
pub(crate) struct TdmsSrc {
    pub file: Tdms,
    meas: crate::model::Meas,
    /// Per model group: (file channel index, part) of each model channel (complex channels map to two).
    map: Vec<Vec<(usize, Part)>>,
}

fn num_prop(ch: &Channel, k: &str) -> Option<f64> {
    ch.prop(k).and_then(Value::as_f64)
}

pub(crate) fn unit_of(ch: &Channel) -> String {
    ch.prop("unit_string")
        .or_else(|| ch.prop("NI_UnitDescription"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

impl TdmsSrc {
    pub(crate) fn open(path: &Path, deadline: std::time::Instant) -> Result<Self, FmtError> {
        let file = Tdms::open(path, deadline)?;
        let mut map = Vec::new();
        let mut groups = Vec::new();
        for (gi, g) in file.groups.iter().enumerate() {
            let stamp = Self::stamp_channel(&file.groups[gi]);
            let mut chans = Vec::new();
            let mut m = Vec::new();
            for (ci, c) in g.channels.iter().enumerate() {
                let mk = |name: String, numeric: bool| crate::model::MChan {
                    name,
                    unit: unit_of(c),
                    samples: c.len,
                    numeric,
                    is_master: stamp == Some(ci),
                };
                if c.dtype.complex() && !c.daqmx {
                    chans.push(mk(format!("{} (re)", c.name), true));
                    chans.push(mk(format!("{} (im)", c.name), true));
                    m.extend([(ci, Part::Re), (ci, Part::Im)]);
                } else {
                    chans.push(mk(c.name.clone(), c.daqmx || c.dtype.numeric()));
                    m.push((ci, Part::Whole));
                }
            }
            groups.push(crate::model::MGroup {
                name: g.name.clone(),
                channels: chans,
            });
            map.push(m);
        }
        Ok(TdmsSrc {
            file,
            meas: crate::model::Meas { groups },
            map,
        })
    }

    /// The group's only timestamp channel, if there is exactly one.
    fn stamp_channel(g: &Group) -> Option<usize> {
        let ts: Vec<usize> = g
            .channels
            .iter()
            .enumerate()
            .filter(|(_, c)| c.dtype.0 == 0x44 && c.len > 0)
            .map(|(i, _)| i)
            .collect();
        if ts.len() == 1 {
            Some(ts[0])
        } else {
            None
        }
    }

    fn time_base(&self, g: usize, c: usize) -> TimeBase {
        let grp = &self.file.groups[g];
        let ch = &grp.channels[c];
        if let Some(inc) = num_prop(ch, "wf_increment").filter(|v| *v > 0.0 && v.is_finite()) {
            return TimeBase::Waveform {
                offset: num_prop(ch, "wf_start_offset").unwrap_or(0.0),
                increment: inc,
            };
        }
        match Self::stamp_channel(grp) {
            Some(s) if s != c && grp.channels[s].len == ch.len => TimeBase::Stamps(s),
            _ => TimeBase::Index,
        }
    }

    pub(crate) fn inspect(&self, ctx: &formats::Ctx) -> (Value, bool) {
        let f = &self.file;
        let mut truncated = false;
        let mut listed = 0usize;
        let mut total_ch = 0usize;
        let mut total_samples = 0u64;
        let groups: Vec<Value> = f
            .groups
            .iter()
            .enumerate()
            .map(|(gi, g)| {
                total_ch += g.channels.len();
                let chans: Vec<Value> = g
                    .channels
                    .iter()
                    .enumerate()
                    .filter_map(|(ci, c)| {
                        total_samples += c.len;
                        listed += 1;
                        if listed > ctx.max_rows {
                            truncated = true;
                            return None;
                        }
                        let mut j = Map::new();
                        j.insert("name".into(), json!(c.name));
                        j.insert("type".into(), json!(c.dtype.name()));
                        j.insert("samples".into(), json!(c.len));
                        let u = unit_of(c);
                        if !u.is_empty() {
                            j.insert("unit".into(), json!(u));
                        }
                        if c.dtype.complex() {
                            j.insert("read_as".into(), json!([format!("{} (re)", c.name), format!("{} (im)", c.name)]));
                        }
                        if c.daqmx {
                            let sc: Vec<Value> = c
                                .scalers
                                .iter()
                                .map(|s| json!({"scale_id": s.scale_id, "raw_type": s.dtype.name(), "samples": s.len, "digital_line_bit": s.bit}))
                                .collect();
                            j.insert("daqmx_scalers".into(), json!(sc));
                        }
                        if let Some(s) = &c.scaling {
                            j.insert("scaling".into(), s.describe());
                        }
                        if let Some(e) = &c.scaling_error {
                            j.insert("scaling_error".into(), json!(format!("{e}; values read unscaled")));
                        }
                        match self.time_base(gi, ci) {
                            TimeBase::Waveform { offset, increment } => {
                                j.insert(
                                    "time".into(),
                                    json!({"kind": "waveform", "start_time": c.prop("wf_start_time"), "start_offset_s": offset,
                                           "increment_s": increment, "rate_hz": crate::model::num(1.0 / increment),
                                           "duration_s": crate::model::num(c.len.saturating_sub(1) as f64 * increment)}),
                                );
                            }
                            TimeBase::Stamps(s) => {
                                j.insert("time".into(), json!({"kind": "timestamp_channel", "channel": g.channels[s].name}));
                            }
                            TimeBase::Index => {
                                if c.dtype.0 == 0x44 {
                                    if let Ok(v) = self.file.read(c, 0, c.len, c.len.max(2) - 1) {
                                        j.insert("first".into(), json!(timestamp_iso(v[0])));
                                        if let Some(l) = v.get(1) {
                                            j.insert("last".into(), json!(timestamp_iso(*l)));
                                        }
                                    }
                                } else {
                                    j.insert("time".into(), json!({"kind": "index"}));
                                }
                            }
                        }
                        if c.dtype.0 == 0x20 {
                            if let Ok(s) = self.file.read_strings(c, 0, 5) {
                                j.insert("preview".into(), json!(s));
                            }
                        }
                        let props: Map<String, Value> = c
                            .props
                            .iter()
                            .filter(|(k, _)| !k.starts_with("wf_") && k != "unit_string" && !k.starts_with("NI_Scale"))
                            .take(40)
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        if !props.is_empty() {
                            j.insert("properties".into(), Value::Object(props));
                        }
                        Some(Value::Object(j))
                    })
                    .collect();
                json!({"name": g.name, "properties": props_json(&g.props), "channel_count": g.channels.len(), "channels": chans})
            })
            .collect();
        let summary = json!({
            "format": "tdms",
            "version": if f.version == 4713 { "2.0 (4713)".to_string() } else { f.version.to_string() },
            "segments": f.segments,
            "interleaved_segments": f.interleaved_segments,
            "big_endian": f.big_endian,
            "daqmx_segments": f.daqmx_segments,
            "incomplete": f.incomplete,
            "properties": props_json(&f.props),
            "counts": {"groups": f.groups.len(), "channels": total_ch, "samples": total_samples},
            "groups": groups,
        });
        (summary, truncated)
    }
}

impl crate::model::Source for TdmsSrc {
    fn meas(&self) -> &crate::model::Meas {
        &self.meas
    }

    fn series(
        &self,
        ctx: &formats::Ctx,
        g: usize,
        c: usize,
        max_points: Option<usize>,
    ) -> Result<crate::model::Series, FmtError> {
        ctx.check_deadline()?;
        let (c, part) = self.map[g][c];
        let ch = &self.file.groups[g].channels[c];
        let step = max_points
            .filter(|m| ch.len as usize > *m)
            .map_or(1, |m| (ch.len as usize).div_ceil(m)) as u64;
        let v = self.file.read_part(ch, part, 0, ch.len, step)?;
        let t: Vec<f64> = match self.time_base(g, c) {
            TimeBase::Waveform { offset, increment } => (0..v.len())
                .map(|i| offset + (i as u64 * step) as f64 * increment)
                .collect(),
            TimeBase::Stamps(s) => {
                let ts = self
                    .file
                    .read(&self.file.groups[g].channels[s], 0, ch.len, step)?;
                let t0 = ts.first().copied().unwrap_or(0.0);
                ts.iter().map(|x| x - t0).collect()
            }
            TimeBase::Index => (0..v.len()).map(|i| (i as u64 * step) as f64).collect(),
        };
        let n = t.len().min(v.len());
        let (mut t, mut v) = (t, v);
        t.truncate(n);
        v.truncate(n);
        Ok(crate::model::Series {
            t: std::sync::Arc::new(t),
            v,
        })
    }

    fn time_label(&self, g: usize, c: usize) -> String {
        match self.time_base(g, self.map[g][c].0) {
            TimeBase::Index => "sample".into(),
            _ => "time (s)".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strided_reads_cross_interleaved_and_contiguous_segments() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/labview_structure.tdms");
        let t = Tdms::open(
            &p,
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .unwrap();
        let g = t.groups.iter().find(|g| g.name == "structure").unwrap();
        let ch2 = g.channels.iter().find(|c| c.name == "ch2").unwrap();
        for (start, end, step) in [
            (0, 10000, 7),
            (995, 2013, 3),
            (1500, 1501, 1),
            (0, 10000, 10000),
        ] {
            let got = t.read(ch2, start, end, step).unwrap();
            let want: Vec<f64> = (start..end)
                .step_by(step as usize)
                .map(|i| 10000.0 + i as f64)
                .collect();
            assert_eq!(got, want, "{start}..{end} step {step}");
        }
    }

    #[test]
    fn timestamps_and_paths() {
        assert_eq!(timestamp_iso(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(timestamp_iso(1_796_117_400.25), "2026-12-01T09:30:00.250Z");
        assert_eq!(
            split_path("/'a''b'/'c/d'"),
            vec!["a'b".to_string(), "c/d".to_string()]
        );
    }

    /// A DAQmx digital-line segment laid out as npTDMS's `test_digital_line_scaler_with_multiple_channels`
    /// builds it (no NI-written digital-line file is public): three line channels at bits 8..10 of a 4-byte row.
    #[test]
    fn daqmx_digital_line_scalers() {
        let le = |v: u32| v.to_le_bytes().to_vec();
        let mut meta = le(3);
        for (i, name) in ["l0", "l1", "l2"].iter().enumerate() {
            let p = format!("/'Group'/'{name}'");
            meta.extend(le(p.len() as u32));
            meta.extend(p.as_bytes());
            meta.extend(le(0x126A));
            meta.extend(le(0xFFFF_FFFF)); // DAQmx raw type
            meta.extend(le(1)); // dimension
            meta.extend(4u64.to_le_bytes()); // values per chunk
            meta.extend(le(1)); // one scaler
            meta.extend(le(0)); // u8
            meta.extend(le(0)); // raw buffer 0
            meta.extend(le(8 + i as u32)); // bit offset
            meta.push(0); // sample format bitmap
            meta.extend(le(0)); // scale id
            meta.extend(le(1)); // one raw buffer
            meta.extend(le(4)); // 4-byte rows
            meta.extend(le(0)); // no properties
        }
        let rows = [0x00u8, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07];
        let mut data = Vec::new();
        for b in &rows[..4] {
            data.extend([0xFF, *b, 0x00, 0xFF]);
        }
        let mut file = b"TDSm".to_vec();
        file.extend(le(0x8E)); // meta, new object list, raw data, DAQmx
        file.extend(le(4713));
        file.extend(((meta.len() + data.len()) as u64).to_le_bytes());
        file.extend((meta.len() as u64).to_le_bytes());
        file.extend(&meta);
        file.extend(&data);
        let p = std::env::temp_dir().join(format!("daqmx-line-{}.tdms", std::process::id()));
        std::fs::write(&p, &file).unwrap();
        let t = Tdms::open(
            &p,
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .unwrap();
        let g = &t.groups[0];
        let bits: Vec<Vec<f64>> = g
            .channels
            .iter()
            .map(|c| t.read(c, 0, c.len, 1).unwrap())
            .collect();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(bits[0], vec![0.0, 1.0, 0.0, 1.0]);
        assert_eq!(bits[1], vec![0.0, 0.0, 1.0, 1.0]);
        assert_eq!(bits[2], vec![0.0, 0.0, 0.0, 0.0]);
    }
}
