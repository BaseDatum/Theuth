//! CAN bus logs: Vector BLF (binary, via `blf_asc`), Vector ASC (text) and Linux `candump -l` logs (text). Frames
//! stream through one callback; a DBC (`args.dbc`) turns them into physical signal values.

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::path::Path;

use crate::db::{decode, Db};
use crate::{
    arg_f64, arg_list, arg_str, arg_usize, file_stem, fnum, id_hex, json_num, write_svg_png,
    xml_esc, RowSink,
};

/// Which log flavour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogKind {
    /// Vector Binary Logging Format.
    Blf,
    /// Vector ASCII log.
    Asc,
    /// Linux SocketCAN `candump -l` log.
    Candump,
}

/// A CAN log format.
pub struct LogFormat(pub LogKind);

const LOG_OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];

static BLF: FormatInfo = FormatInfo {
    id: "blf",
    name: "Vector BLF (Binary Logging Format)",
    family: "vehicle",
    extensions: &["blf"],
    used_for: "CAN / CAN FD bus recordings from Vector CANoe/CANalyzer and python-can; decode with a DBC into signal time series",
    ops: LOG_OPS,
    convert_to: &["csv", "asc", "log", "blf"],
};
static ASC: FormatInfo = FormatInfo {
    id: "asc",
    name: "Vector ASC (ASCII CAN log)",
    family: "vehicle",
    extensions: &["asc"],
    used_for: "Text CAN / CAN FD bus recordings from Vector tools; decode with a DBC into signal time series",
    ops: LOG_OPS,
    convert_to: &["csv", "asc", "log", "blf"],
};
static CANDUMP: FormatInfo = FormatInfo {
    id: "candump",
    name: "Linux candump log (SocketCAN can-utils)",
    family: "vehicle",
    extensions: &["log", "candump"],
    used_for: "CAN / CAN FD bus recordings from Linux `candump -l`; decode with a DBC into signal time series",
    ops: LOG_OPS,
    convert_to: &["csv", "asc", "log", "blf"],
};

/// One CAN frame.
#[derive(Clone, Debug, Default)]
pub(crate) struct Frame {
    pub t: f64,
    pub id: u32,
    pub ext: bool,
    pub rtr: bool,
    pub err: bool,
    pub fd: bool,
    pub brs: bool,
    pub esi: bool,
    pub rx: bool,
    pub ch: u16,
    pub data: Vec<u8>,
    /// Payload length in bytes (for remote frames the requested length).
    pub len: u8,
}

/// What a scan learned besides frames.
#[derive(Debug, Default)]
pub(crate) struct ScanInfo {
    pub chans: Vec<String>,
    pub header: Option<String>,
    pub other_events: usize,
    pub warning: Option<String>,
}

fn chan_idx(chans: &mut Vec<String>, name: &str) -> u16 {
    match chans.iter().position(|c| c == name) {
        Some(i) => i as u16,
        None => {
            chans.push(name.to_string());
            (chans.len() - 1) as u16
        }
    }
}

const FD_LENS: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 12, 16, 20, 24, 32, 48, 64];

fn len_to_dlc(len: usize) -> u8 {
    FD_LENS
        .iter()
        .position(|&l| l as usize >= len)
        .unwrap_or(15) as u8
}

/// Per-frame callback of [`scan`]: frame and channel names; returns `false` to stop early.
pub(crate) type FrameFn<'a> = dyn FnMut(&Frame, &[String]) -> Result<bool, FmtError> + 'a;

/// Stream every frame of `path` through `f`.
pub(crate) fn scan(
    path: &Path,
    kind: LogKind,
    ctx: &Ctx,
    f: &mut FrameFn<'_>,
) -> Result<ScanInfo, FmtError> {
    let mut info = ScanInfo::default();
    let mut n: u64 = 0;
    match kind {
        LogKind::Blf => {
            let mut r =
                blf_asc::BlfReader::open(path).map_err(|e| FmtError::Parse(format!("blf: {e}")))?;
            loop {
                let m = match r.next_message() {
                    Ok(Some(m)) => m,
                    Ok(None) => break,
                    Err(e) if n > 0 => {
                        info.warning = Some(format!("stopped after {n} frames: {e}"));
                        break;
                    }
                    Err(e) => return Err(FmtError::Parse(format!("blf: {e}"))),
                };
                n += 1;
                if n.is_multiple_of(4096) {
                    ctx.check_deadline()?;
                }
                let ch = chan_idx(&mut info.chans, &(u32::from(m.channel) + 1).to_string());
                let fr = Frame {
                    t: m.timestamp,
                    id: m.arbitration_id.0 & 0x1FFF_FFFF,
                    ext: m.is_extended_id,
                    rtr: m.is_remote_frame,
                    err: m.is_error_frame,
                    fd: m.is_fd,
                    brs: m.bitrate_switch,
                    esi: m.error_state_indicator,
                    rx: m.is_rx,
                    ch,
                    len: if m.is_remote_frame {
                        m.dlc
                    } else {
                        m.data.0.len() as u8
                    },
                    data: m.data.0,
                };
                if !f(&fr, &info.chans)? {
                    break;
                }
            }
        }
        LogKind::Asc => {
            let rd = BufReader::new(std::fs::File::open(path)?);
            let mut hex = true;
            let mut relative = false;
            let mut last_t = 0.0f64;
            let mut line = Vec::new();
            let mut rd = rd;
            loop {
                line.clear();
                if rd.read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                let l = String::from_utf8_lossy(&line);
                let toks: Vec<&str> = l.split_whitespace().collect();
                if toks.is_empty() {
                    continue;
                }
                if l.contains("Start of measurement") {
                    continue;
                }
                let Ok(ts) = toks[0].parse::<f64>() else {
                    let low = l.trim().to_ascii_lowercase();
                    if low.starts_with("date ") && info.header.is_none() {
                        info.header = Some(l.trim()[5..].trim().to_string());
                    } else if low.starts_with("base ") {
                        hex = !low.contains("base dec");
                        relative = low.contains("timestamps relative");
                    }
                    continue;
                };
                let t = if relative { last_t + ts } else { ts };
                last_t = t;
                match parse_asc_event(&toks, hex) {
                    Some((chname, mut fr)) => {
                        n += 1;
                        if n.is_multiple_of(4096) {
                            ctx.check_deadline()?;
                        }
                        fr.t = t;
                        fr.ch = chan_idx(&mut info.chans, chname);
                        if !f(&fr, &info.chans)? {
                            break;
                        }
                    }
                    None => info.other_events += 1,
                }
            }
        }
        LogKind::Candump => {
            let mut rd = BufReader::new(std::fs::File::open(path)?);
            let mut line = Vec::new();
            let mut lineno = 0usize;
            loop {
                line.clear();
                if rd.read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                lineno += 1;
                let l = String::from_utf8_lossy(&line);
                if l.trim().is_empty() {
                    continue;
                }
                match parse_candump_line(&l) {
                    Some((chname, fr)) => {
                        n += 1;
                        if n.is_multiple_of(4096) {
                            ctx.check_deadline()?;
                        }
                        let mut fr = fr;
                        fr.ch = chan_idx(&mut info.chans, chname);
                        if !f(&fr, &info.chans)? {
                            break;
                        }
                    }
                    None => {
                        info.other_events += 1;
                        if n == 0 && lineno >= 200 {
                            return Err(FmtError::Parse(
                                "no candump frames in the first 200 lines".into(),
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(info)
}

fn parse_id_tok(tok: &str, hex: bool) -> Option<(u32, bool)> {
    let (body, ext) = match tok.strip_suffix(['x', 'X']) {
        Some(b) => (b, true),
        None => (tok, false),
    };
    let v = u32::from_str_radix(body, if hex { 16 } else { 10 }).ok()?;
    if v > 0x1FFF_FFFF || (!ext && v > 0x7FF) {
        return None;
    }
    Some((v, ext))
}

fn parse_byte(tok: &str, hex: bool) -> Option<u8> {
    if tok.len() > 3 {
        return None;
    }
    u8::from_str_radix(tok, if hex { 16 } else { 10 }).ok()
}

/// One ASC event line (tokens after the timestamp) as a frame; `None` for status, statistic, J1939TP and other lines.
fn parse_asc_event<'a>(toks: &[&'a str], hex: bool) -> Option<(&'a str, Frame)> {
    let kw = *toks.get(1)?;
    if kw.eq_ignore_ascii_case("CANFD") {
        let ch = *toks.get(2)?;
        let dir = *toks.get(3)?;
        let rx = !dir.eq_ignore_ascii_case("Tx");
        let t4 = *toks.get(4)?;
        if t4.eq_ignore_ascii_case("ErrorFrame") {
            return Some((
                ch,
                Frame {
                    err: true,
                    fd: true,
                    rx,
                    ..Default::default()
                },
            ));
        }
        let (id, ext) = parse_id_tok(t4, true)?;
        let flag = |s: &str| s == "0" || s == "1";
        let mut i = 5;
        if !(toks.get(5).is_some_and(|s| flag(s)) && toks.get(6).is_some_and(|s| flag(s))) {
            i = 6; // symbolic message name
        }
        let brs = *toks.get(i)? == "1";
        let esi = *toks.get(i + 1)? == "1";
        let _dlc = u8::from_str_radix(toks.get(i + 2)?, 16).ok()?;
        let len: usize = toks.get(i + 3)?.parse().ok()?;
        if len > 64 {
            return None;
        }
        let data: Vec<u8> = toks
            .get(i + 4..i + 4 + len)?
            .iter()
            .map(|b| parse_byte(b, true))
            .collect::<Option<_>>()?;
        return Some((
            ch,
            Frame {
                id,
                ext,
                fd: true,
                brs,
                esi,
                rx,
                len: len as u8,
                data,
                ..Default::default()
            },
        ));
    }
    if !kw.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let t2 = *toks.get(2)?;
    if t2.eq_ignore_ascii_case("ErrorFrame") {
        return Some((
            kw,
            Frame {
                err: true,
                rx: true,
                ..Default::default()
            },
        ));
    }
    let (id, ext) = parse_id_tok(t2, hex)?;
    let dir = *toks.get(3)?;
    if !dir.eq_ignore_ascii_case("Rx") && !dir.eq_ignore_ascii_case("Tx") {
        return None;
    }
    let rx = dir.eq_ignore_ascii_case("Rx");
    let ty = *toks.get(4)?;
    if ty.eq_ignore_ascii_case("r") {
        let len = toks
            .get(5)
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .filter(|&d| d <= 8)
            .unwrap_or(0);
        return Some((
            kw,
            Frame {
                id,
                ext,
                rtr: true,
                rx,
                len,
                ..Default::default()
            },
        ));
    }
    if !ty.eq_ignore_ascii_case("d") {
        return None;
    }
    let dlc = u8::from_str_radix(toks.get(5)?, if hex { 16 } else { 10 }).ok()?;
    let len = FD_LENS[(dlc as usize).min(15)].min(8) as usize;
    let mut data = Vec::with_capacity(len);
    for tok in toks.iter().skip(6).take(len) {
        match parse_byte(tok, hex) {
            Some(b) => data.push(b),
            None => break,
        }
    }
    Some((
        kw,
        Frame {
            id,
            ext,
            rx,
            len: data.len() as u8,
            data,
            ..Default::default()
        },
    ))
}

/// One candump line: `(1436509052.249713) vcan0 044#2A366C2BBA [R|T]`, FD `123##1DEADBEEF`, remote `123#R`, or the
/// screen format `(1436509052.249713)  can0  123   [4]  01 02 03 04`.
fn parse_candump_line(l: &str) -> Option<(&str, Frame)> {
    let l = l.trim();
    let (t, rest) = if let Some(r) = l.strip_prefix('(') {
        let (ts, rest) = r.split_once(')')?;
        (ts.trim().parse::<f64>().ok()?, rest.trim_start())
    } else {
        (0.0, l)
    };
    let mut it = rest.split_whitespace();
    let iface = it.next()?;
    let frame = it.next()?;
    if let Some((idp, payload)) = frame.split_once('#') {
        let raw = u32::from_str_radix(idp, 16).ok()?;
        let ext = idp.len() > 3;
        let err = raw & 0x2000_0000 != 0;
        let id = if ext { raw & 0x1FFF_FFFF } else { raw & 0x7FF };
        let dir = it.next();
        let rx = dir != Some("T");
        let mut fr = Frame {
            t,
            id: if err { id & 0x1FFF_FFFF } else { id },
            ext: ext && !err,
            err,
            rx,
            ..Default::default()
        };
        if let Some(fd) = payload.strip_prefix('#') {
            let flags = u8::from_str_radix(fd.get(..1)?, 16).ok()?;
            fr.fd = true;
            fr.brs = flags & 1 != 0;
            fr.esi = flags & 2 != 0;
            fr.data = hex_bytes(fd.get(1..)?)?;
        } else if let Some(r) = payload.strip_prefix(['R', 'r']) {
            fr.rtr = true;
            fr.len = r.chars().next().and_then(|c| c.to_digit(16)).unwrap_or(0) as u8;
            return Some((iface, fr));
        } else {
            // Optional `_<dlc>` suffix for len8_dlc; payload bytes may be separated by '.'.
            let body = payload.split('_').next().unwrap_or("");
            fr.data = hex_bytes(&body.replace('.', ""))?;
        }
        fr.len = fr.data.len() as u8;
        return Some((iface, fr));
    }
    // Screen format: id, [len], bytes.
    let raw = u32::from_str_radix(frame, 16).ok()?;
    let lenp = it.next()?;
    let len: usize = lenp.strip_prefix('[')?.strip_suffix(']')?.parse().ok()?;
    let mut data = Vec::with_capacity(len);
    for b in it.by_ref().take(len) {
        if b.eq_ignore_ascii_case("remote") {
            break;
        }
        data.push(u8::from_str_radix(b, 16).ok()?);
    }
    let ext = frame.len() > 3;
    let fd = lenp.len() == 4; // "[08]" / "[64]" marks CAN FD in candump's screen format
    Some((
        iface,
        Frame {
            t,
            id: raw & 0x1FFF_FFFF,
            ext,
            fd,
            rx: true,
            len: data.len() as u8,
            data,
            ..Default::default()
        },
    ))
}

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() > 128 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Frame filters shared by query, render, convert.
struct Filter {
    t_from: Option<f64>,
    t_to: Option<f64>,
    ids: Option<HashSet<u32>>,
    channel: Option<String>,
    skip_errors: bool,
}

impl Filter {
    fn from_args(args: &Value, db: Option<&Db>) -> Result<Self, FmtError> {
        let mut ids = HashSet::new();
        let mut list = arg_list(args, "ids");
        list.extend(arg_list(args, "messages"));
        for k in &list {
            let id = match db.and_then(|d| d.find_message(k)) {
                Some(m) => m.id,
                None => {
                    let n = crate::parse_num_str(k.trim_end_matches(['x', 'X']))
                        .or_else(|| {
                            u64::from_str_radix(k.trim_start_matches("0x"), 16)
                                .ok()
                                .filter(|_| k.chars().any(|c| c.is_ascii_alphabetic()))
                        })
                        .ok_or_else(|| {
                            FmtError::Args(format!(
                                "id {k:?} is not a number, 0x-hex id or DBC message name"
                            ))
                        })?;
                    (n & 0x1FFF_FFFF) as u32
                }
            };
            ids.insert(id);
        }
        Ok(Self {
            t_from: arg_f64(args, "t_from")?,
            t_to: arg_f64(args, "t_to")?,
            ids: if ids.is_empty() { None } else { Some(ids) },
            channel: arg_str(args, "channel").map(str::to_string),
            skip_errors: args.get("include_errors").and_then(Value::as_bool) == Some(false),
        })
    }

    fn pass(&self, f: &Frame, rel_t: f64, chans: &[String]) -> bool {
        if self.t_from.is_some_and(|a| rel_t < a) || self.t_to.is_some_and(|b| rel_t > b) {
            return false;
        }
        if let Some(ids) = &self.ids {
            if f.err || !ids.contains(&f.id) {
                return false;
            }
        }
        if let Some(c) = &self.channel {
            let name = chans.get(f.ch as usize).map(String::as_str).unwrap_or("");
            if name != c
                && !(name.trim_start_matches(|ch: char| ch.is_ascii_alphabetic()) == c.as_str())
            {
                return false;
            }
        }
        !(self.skip_errors && f.err)
    }
}

fn load_dbc(args: &Value) -> Result<Option<Db>, FmtError> {
    match arg_str(args, "dbc") {
        Some(p) => Ok(Some(
            Db::load(Path::new(p)).map_err(|e| FmtError::Args(format!("dbc {p}: {e}")))?,
        )),
        None => Ok(None),
    }
}

#[derive(Debug, Default, Clone)]
struct IdStat {
    count: u64,
    first: f64,
    last: f64,
    min_len: u8,
    max_len: u8,
    chans: u64,
    fd: u64,
    rtr: u64,
}

impl IdStat {
    fn rate(&self) -> f64 {
        if self.count > 1 && self.last > self.first {
            (self.count - 1) as f64 / (self.last - self.first)
        } else {
            0.0
        }
    }
}

#[derive(Debug, Default, Clone)]
struct SigStat {
    unit: String,
    count: u64,
    min: f64,
    max: f64,
    sum: f64,
    sumsq: f64,
    first: f64,
    last: f64,
}

impl SigStat {
    fn add(&mut self, v: f64) {
        if self.count == 0 {
            self.min = v;
            self.max = v;
            self.first = v;
        }
        self.count += 1;
        self.min = self.min.min(v);
        self.max = self.max.max(v);
        self.sum += v;
        self.sumsq += v * v;
        self.last = v;
    }
    fn mean(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum / self.count as f64
        }
    }
    fn std(&self) -> f64 {
        if self.count < 2 {
            return 0.0;
        }
        let m = self.mean();
        (self.sumsq / self.count as f64 - m * m).max(0.0).sqrt()
    }
    fn json(&self) -> Value {
        json!({"unit": self.unit, "count": self.count, "min": json_num(self.min), "max": json_num(self.max),
               "mean": json_num(round6(self.mean())), "std": json_num(round6(self.std())), "first": json_num(self.first), "last": json_num(self.last)})
    }
}

fn round6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

#[derive(Debug, Default)]
struct LogStats {
    frames: u64,
    data: u64,
    rtr: u64,
    err: u64,
    fd: u64,
    brs: u64,
    ext: u64,
    tx: u64,
    t0: Option<f64>,
    t1: f64,
    per_chan: Vec<u64>,
    ids: BTreeMap<(u32, bool), IdStat>,
    /// (message name, signal name) → stats.
    sigs: BTreeMap<(String, String), SigStat>,
    unknown_ids: HashSet<(u32, bool)>,
    info: ScanInfo,
}

impl LogStats {
    fn duration(&self) -> f64 {
        self.t0.map(|a| self.t1 - a).unwrap_or(0.0)
    }
}

fn collect_stats(
    path: &Path,
    kind: LogKind,
    ctx: &Ctx,
    db: Option<&Db>,
) -> Result<LogStats, FmtError> {
    let mut st = LogStats::default();
    let info = scan(path, kind, ctx, &mut |f, _| {
        st.frames += 1;
        if st.t0.is_none() {
            st.t0 = Some(f.t);
        }
        st.t1 = st.t1.max(f.t);
        if (f.ch as usize) >= st.per_chan.len() {
            st.per_chan.resize(f.ch as usize + 1, 0);
        }
        st.per_chan[f.ch as usize] += 1;
        if !f.rx {
            st.tx += 1;
        }
        if f.err {
            st.err += 1;
            return Ok(true);
        }
        if f.rtr {
            st.rtr += 1;
        } else {
            st.data += 1;
        }
        st.fd += u64::from(f.fd);
        st.brs += u64::from(f.brs);
        st.ext += u64::from(f.ext);
        let e = st.ids.entry((f.id, f.ext)).or_insert_with(|| IdStat {
            first: f.t,
            min_len: f.len,
            max_len: f.len,
            ..Default::default()
        });
        e.count += 1;
        e.last = f.t;
        e.min_len = e.min_len.min(f.len);
        e.max_len = e.max_len.max(f.len);
        e.chans |= 1u64 << (f.ch.min(63));
        e.fd += u64::from(f.fd);
        e.rtr += u64::from(f.rtr);
        if let Some(db) = db {
            if f.rtr {
                return Ok(true);
            }
            match db.message(f.id, f.ext) {
                Some(m) => {
                    for d in decode(m, &f.data) {
                        let s = st
                            .sigs
                            .entry((m.name.clone(), d.sig.name.clone()))
                            .or_insert_with(|| SigStat {
                                unit: d.sig.unit.clone(),
                                ..Default::default()
                            });
                        s.add(d.value);
                    }
                }
                None => {
                    st.unknown_ids.insert((f.id, f.ext));
                }
            }
        }
        Ok(true)
    })?;
    if st.t0.is_none() {
        st.t1 = 0.0;
    }
    st.info = info;
    Ok(st)
}

fn chan_names(mask: u64, chans: &[String]) -> Vec<String> {
    (0..64)
        .filter(|i| mask & (1u64 << i) != 0)
        .filter_map(|i| chans.get(i).cloned())
        .collect()
}

fn epoch_str(t: f64) -> Option<String> {
    if t < 1e8 {
        return None;
    }
    chrono::DateTime::from_timestamp_micros((t * 1e6).round() as i64)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string())
}

fn frame_flags(f: &Frame) -> String {
    let mut s = Vec::new();
    if f.err {
        s.push("error");
    }
    if f.rtr {
        s.push("remote");
    }
    if f.fd {
        s.push("fd");
    }
    if f.brs {
        s.push("brs");
    }
    if f.esi {
        s.push("esi");
    }
    s.join("|")
}

fn data_hex(d: &[u8]) -> String {
    let mut s = String::with_capacity(d.len() * 3);
    for (i, b) in d.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        let _ = write!(s, "{b:02X}");
    }
    s
}

const FRAME_HEADERS: [&str; 10] = [
    "t", "channel", "id", "extended", "dir", "len", "flags", "data", "message", "t_abs",
];
const SIGNAL_HEADERS: [&str; 9] = [
    "t", "channel", "id", "message", "signal", "raw", "value", "unit", "label",
];

fn frame_row(f: &Frame, rel: f64, chans: &[String], db: Option<&Db>) -> Vec<String> {
    vec![
        format!("{rel:.6}"),
        chans.get(f.ch as usize).cloned().unwrap_or_default(),
        if f.err {
            String::new()
        } else {
            id_hex(f.id, f.ext)
        },
        f.ext.to_string(),
        if f.rx { "Rx" } else { "Tx" }.into(),
        f.len.to_string(),
        frame_flags(f),
        data_hex(&f.data),
        db.and_then(|d| d.message(f.id, f.ext))
            .map(|m| m.name.clone())
            .unwrap_or_default(),
        format!("{:.6}", f.t),
    ]
}

/// Chosen signals for charts: explicit `signals` (names or `Message.Signal`), else up to `n` varying signals.
fn pick_signals(
    db: &Db,
    args: &Value,
    stats: Option<&LogStats>,
    n: usize,
) -> Result<Vec<(usize, String)>, FmtError> {
    let want = arg_list(args, "signals");
    let mut out = Vec::new();
    if !want.is_empty() {
        for w in &want {
            let (m, s) = db
                .find_signal(w)
                .ok_or_else(|| FmtError::Args(format!("no signal {w:?} in the DBC")))?;
            let idx = db.message_index(m.id, m.ext).unwrap_or(0);
            out.push((idx, s.name.clone()));
        }
        return Ok(out);
    }
    let Some(st) = stats else { return Ok(out) };
    let skip = regex::Regex::new("(?i)counter|checksum|crc|alive|_cnt|chksum")
        .map_err(|e| FmtError::Other(e.to_string()))?;
    let mut cands: Vec<(&(String, String), &SigStat)> = st
        .sigs
        .iter()
        .filter(|((_, s), v)| v.max > v.min && !skip.is_match(s))
        .collect();
    // Prefer signals with many distinct-looking values (wide relative spread) and many samples.
    cands.sort_by(|a, b| {
        let ka = (a.1.std() / (a.1.max - a.1.min).abs().max(1e-12)) * (a.1.count as f64).ln();
        let kb = (b.1.std() / (b.1.max - b.1.min).abs().max(1e-12)) * (b.1.count as f64).ln();
        kb.partial_cmp(&ka).unwrap_or(std::cmp::Ordering::Equal)
    });
    for ((mname, sname), _) in cands.into_iter().take(n) {
        if let Some(m) = db.find_message(mname) {
            out.push((db.message_index(m.id, m.ext).unwrap_or(0), sname.clone()));
        }
    }
    Ok(out)
}

fn ramp(v: f64) -> String {
    // White → light blue → deep blue.
    let stops = [
        (0.0, [239.0, 246.0, 255.0]),
        (0.35, [158.0, 202.0, 225.0]),
        (0.7, [49.0, 130.0, 189.0]),
        (1.0, [8.0, 48.0, 107.0]),
    ];
    let v = v.clamp(0.0, 1.0);
    let mut i = 0;
    while i + 2 < stops.len() && v > stops[i + 1].0 {
        i += 1;
    }
    let (a, ca) = stops[i];
    let (b, cb) = stops[i + 1];
    let k = ((v - a) / (b - a)).clamp(0.0, 1.0);
    let c: Vec<u8> = (0..3)
        .map(|j| (ca[j] + (cb[j] - ca[j]) * k).round() as u8)
        .collect();
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// Heatmap SVG: rows = ids, columns = time bins, colour = frames per second.
fn heatmap_svg(
    title: &str,
    rows: &[(u32, bool, String)],
    bins: &HashMap<(u32, bool), Vec<u32>>,
    nbins: usize,
    span: f64,
    vmax: f64,
) -> String {
    let left = 250.0;
    let top = 80.0;
    let gw = 1060.0;
    let rh = 18.0;
    let cw = gw / nbins as f64;
    let gh = rh * rows.len() as f64;
    let width = left + gw + 110.0;
    let height = top + gh + 70.0;
    let bin_dt = (span / nbins as f64).max(1e-9);
    let mut o = String::with_capacity(64 * 1024);
    let _ = write!(
        o,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" font-family=\"-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif\">\
<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>\
<text x=\"{left}\" y=\"34\" font-size=\"20\" font-weight=\"600\" fill=\"#1F2328\">{}</text>\
<text x=\"{left}\" y=\"56\" font-size=\"13\" fill=\"#57606A\">frames per second per CAN id · {} ids · {} bins of {} s</text>",
        xml_esc(title),
        rows.len(),
        nbins,
        fnum((bin_dt * 1e4).round() / 1e4)
    );
    let lv = (vmax.max(1.0)).ln_1p();
    for (r, (id, ext, name)) in rows.iter().enumerate() {
        let y = top + r as f64 * rh;
        if r % 2 == 0 {
            let _ = write!(
                o,
                "<rect x=\"8\" y=\"{y}\" width=\"{}\" height=\"{rh}\" fill=\"#F6F8FA\"/>",
                left - 12.0
            );
        }
        let label = if name.is_empty() {
            id_hex(*id, *ext)
        } else {
            format!("{} {}", id_hex(*id, *ext), name)
        };
        let label: String = if label.chars().count() > 34 {
            label.chars().take(33).chain(['…']).collect()
        } else {
            label
        };
        let _ = write!(
            o,
            "<text x=\"{}\" y=\"{}\" font-size=\"12\" fill=\"#1F2328\" text-anchor=\"end\" font-family=\"Menlo, Consolas, monospace\">{}</text>",
            left - 8.0,
            y + rh - 5.0,
            xml_esc(&label)
        );
        if let Some(b) = bins.get(&(*id, *ext)) {
            for (i, &c) in b.iter().enumerate() {
                if c == 0 {
                    continue;
                }
                let rate = c as f64 / bin_dt;
                let _ = write!(
                    o,
                    "<rect x=\"{:.2}\" y=\"{y}\" width=\"{:.2}\" height=\"{}\" fill=\"{}\"/>",
                    left + i as f64 * cw,
                    cw + 0.3,
                    rh - 1.0,
                    ramp(rate.ln_1p() / lv)
                );
            }
        }
    }
    let _ = write!(o, "<rect x=\"{left}\" y=\"{top}\" width=\"{gw}\" height=\"{gh}\" fill=\"none\" stroke=\"#D0D7DE\"/>");
    // Time axis.
    for k in 0..=5 {
        let x = left + gw * k as f64 / 5.0;
        let t = span * k as f64 / 5.0;
        let _ = write!(
            o,
            "<line x1=\"{x}\" y1=\"{}\" x2=\"{x}\" y2=\"{}\" stroke=\"#8C959F\"/><text x=\"{x}\" y=\"{}\" font-size=\"12\" fill=\"#57606A\" text-anchor=\"middle\">{} s</text>",
            top + gh,
            top + gh + 5.0,
            top + gh + 20.0,
            fnum((t * 1000.0).round() / 1000.0)
        );
    }
    let _ = write!(o, "<text x=\"{}\" y=\"{}\" font-size=\"13\" fill=\"#57606A\" text-anchor=\"middle\">time since log start</text>", left + gw / 2.0, top + gh + 44.0);
    // Colour bar.
    let bx = left + gw + 30.0;
    let bh = gh.clamp(60.0, 240.0);
    for k in 0..40 {
        let v = 1.0 - k as f64 / 40.0;
        let _ = write!(
            o,
            "<rect x=\"{bx}\" y=\"{:.2}\" width=\"16\" height=\"{:.2}\" fill=\"{}\"/>",
            top + bh * k as f64 / 40.0,
            bh / 40.0 + 0.3,
            ramp(v)
        );
    }
    let _ = write!(
        o,
        "<text x=\"{}\" y=\"{}\" font-size=\"11\" fill=\"#57606A\">{} Hz</text><text x=\"{}\" y=\"{}\" font-size=\"11\" fill=\"#57606A\">0</text>",
        bx + 20.0,
        top + 10.0,
        fnum(vmax.round()),
        bx + 20.0,
        top + bh
    );
    o.push_str("</svg>");
    o
}

/// Top 40 ids by frame count, sorted by id.
fn top_ids(st: &LogStats) -> Vec<(u32, bool)> {
    let mut v: Vec<(&(u32, bool), &IdStat)> = st.ids.iter().collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.1.count));
    let mut ids: Vec<(u32, bool)> = v.into_iter().take(40).map(|(k, _)| *k).collect();
    ids.sort_unstable();
    ids
}

/// Frame counts per id and time bin.
struct Heat {
    rows: Vec<(u32, bool)>,
    bins: HashMap<(u32, bool), Vec<u32>>,
    nbins: usize,
    span: f64,
    /// Highest bin rate in Hz.
    vmax: f64,
}

fn heat_bins(
    ctx: &Ctx,
    path: &Path,
    kind: LogKind,
    st: &LogStats,
    rows: Vec<(u32, bool)>,
) -> Result<Heat, FmtError> {
    let nbins = 120usize;
    let t0 = st.t0.unwrap_or(0.0);
    let span = st.duration().max(1e-6);
    let mut bins: HashMap<(u32, bool), Vec<u32>> =
        rows.iter().map(|k| (*k, vec![0; nbins])).collect();
    scan(path, kind, ctx, &mut |f, _| {
        if f.err {
            return Ok(true);
        }
        if let Some(b) = bins.get_mut(&(f.id, f.ext)) {
            let i = (((f.t - t0) / span) * nbins as f64)
                .floor()
                .clamp(0.0, (nbins - 1) as f64) as usize;
            b[i] += 1;
        }
        Ok(true)
    })?;
    let bin_dt = span / nbins as f64;
    let vmax = bins
        .values()
        .flat_map(|b| b.iter())
        .copied()
        .max()
        .unwrap_or(0) as f64
        / bin_dt;
    Ok(Heat {
        rows,
        bins,
        nbins,
        span,
        vmax,
    })
}

/// Write the id × time rate heatmap; `vmax` (Hz) fixes the colour scale (shared by diff pairs).
#[allow(clippy::too_many_arguments)]
fn heatmap(
    ctx: &Ctx,
    path: &Path,
    st: &LogStats,
    db: Option<&Db>,
    heat: &Heat,
    vmax: f64,
    (stem, role): (&str, &str),
    width: u32,
) -> Result<Vec<Output>, FmtError> {
    let named: Vec<(u32, bool, String)> = heat
        .rows
        .iter()
        .map(|(id, ext)| {
            (
                *id,
                *ext,
                db.and_then(|d| d.message(*id, *ext))
                    .map(|m| m.name.clone())
                    .unwrap_or_default(),
            )
        })
        .collect();
    let title = format!(
        "{} · {} frames · {} s",
        path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
        st.frames,
        fnum((st.duration() * 1000.0).round() / 1000.0)
    );
    let svg = heatmap_svg(&title, &named, &heat.bins, heat.nbins, heat.span, vmax);
    write_svg_png(ctx, stem, &svg, width, Some(role))
}

/// Stacked line charts of selected signals (grouped per message and unit).
fn signal_charts(
    ctx: &Ctx,
    path: &Path,
    kind: LogKind,
    db: &Db,
    picks: &[(usize, String)],
    filter: &Filter,
    width: u32,
) -> Result<(Vec<Output>, Value), FmtError> {
    // Group key: (message index, unit) → signal names.
    let mut groups: Vec<((usize, String), Vec<String>)> = Vec::new();
    for (mi, s) in picks {
        let unit = db.msgs[*mi]
            .signal(s)
            .map(|x| x.unit.clone())
            .unwrap_or_default();
        match groups.iter_mut().find(|(k, _)| k.0 == *mi && k.1 == unit) {
            Some(g) => g.1.push(s.clone()),
            None => groups.push(((*mi, unit), vec![s.clone()])),
        }
    }
    let want: HashMap<usize, Vec<usize>> = {
        let mut m: HashMap<usize, Vec<usize>> = HashMap::new();
        for (gi, ((mi, _), _)) in groups.iter().enumerate() {
            m.entry(*mi).or_default().push(gi);
        }
        m
    };
    // Per group: x values and per-signal series.
    let mut xs: Vec<Vec<f64>> = vec![Vec::new(); groups.len()];
    let mut ys: Vec<Vec<Vec<Option<f64>>>> = groups
        .iter()
        .map(|(_, s)| vec![Vec::new(); s.len()])
        .collect();
    let mut t0: Option<f64> = None;
    scan(path, kind, ctx, &mut |f, chans| {
        let base = *t0.get_or_insert(f.t);
        let rel = f.t - base;
        if f.err || f.rtr || !filter.pass(f, rel, chans) {
            return Ok(true);
        }
        let Some(mi) = db.message_index(f.id, f.ext) else {
            return Ok(true);
        };
        let Some(gis) = want.get(&mi) else {
            return Ok(true);
        };
        let dec = decode(&db.msgs[mi], &f.data);
        for &gi in gis {
            let names = &groups[gi].1;
            let vals: Vec<Option<f64>> = names
                .iter()
                .map(|n| dec.iter().find(|d| d.sig.name == *n).map(|d| d.value))
                .collect();
            if vals.iter().all(Option::is_none) {
                continue;
            }
            xs[gi].push(rel);
            for (k, v) in vals.into_iter().enumerate() {
                ys[gi][k].push(v);
            }
        }
        Ok(true)
    })?;
    let mut charts = Vec::new();
    let mut meta = Vec::new();
    for (gi, ((mi, unit), names)) in groups.iter().enumerate() {
        let n = xs[gi].len();
        meta.push(
            json!({"message": db.msgs[*mi].name, "signals": names, "unit": unit, "points": n}),
        );
        if n == 0 {
            continue;
        }
        let stride = n.div_ceil(2000).max(1);
        let x: Vec<Value> = xs[gi]
            .iter()
            .step_by(stride)
            .map(|v| json_num((v * 1e6).round() / 1e6))
            .collect();
        let series: Vec<Value> = names
            .iter()
            .enumerate()
            .map(|(k, nm)| json!({"name": nm, "values": ys[gi][k].iter().step_by(stride).map(|v| v.map(json_num).unwrap_or(Value::Null)).collect::<Vec<_>>()}))
            .collect();
        let m = &db.msgs[*mi];
        let title = if names.len() == 1 {
            format!("{}.{}", m.name, names[0])
        } else {
            format!("{} ({})", m.name, names.join(", "))
        };
        let spec = json!({"kind": "line", "title": title, "x_label": "time (s)", "y_label": if unit.is_empty() { "value".to_string() } else { unit.clone() }, "x": x, "series": series});
        charts.push(formats::render::chart_svg(&spec)?);
    }
    if charts.is_empty() {
        return Err(FmtError::Args(
            "none of the chosen signals occur in the log (check `dbc`, `signals` and filters)"
                .into(),
        ));
    }
    // Stack the charts vertically.
    let (cw, chh) = (860.0, 500.0);
    let mut o = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{cw}\" height=\"{}\" viewBox=\"0 0 {cw} {}\"><rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>",
        chh * charts.len() as f64,
        chh * charts.len() as f64
    );
    for (i, c) in charts.iter().enumerate() {
        let inner = c.strip_prefix("<svg").unwrap_or(c);
        let _ = write!(o, "<svg x=\"0\" y=\"{}\"{inner}", chh * i as f64);
    }
    o.push_str("</svg>");
    let outs = write_svg_png(
        ctx,
        &format!("{}-signals", file_stem(path)),
        &o,
        width,
        Some("signals"),
    )?;
    Ok((outs, Value::Array(meta)))
}

/// Output writers for convert.
enum Sink {
    Asc {
        w: std::io::BufWriter<std::fs::File>,
        t0: Option<f64>,
        header_done: bool,
    },
    Candump {
        w: std::io::BufWriter<std::fs::File>,
    },
    Blf {
        w: Box<blf_asc::BlfWriter>,
    },
}

/// 1-based channel number for Vector formats from a channel name (`1`, `can0` → 1, `vcan2` → 3).
fn vector_chan(name: &str, idx: u16) -> u16 {
    if let Ok(n) = name.parse::<u16>() {
        return n.max(1);
    }
    let digits: String = name
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse::<u16>().map(|d| d + 1).unwrap_or(idx + 1)
}

fn candump_iface(name: &str) -> String {
    match name.parse::<u16>() {
        Ok(n) => format!("can{}", n.saturating_sub(1)),
        Err(_) => name.to_string(),
    }
}

impl Sink {
    fn write(&mut self, f: &Frame, chans: &[String]) -> Result<(), FmtError> {
        let cname = chans.get(f.ch as usize).map(String::as_str).unwrap_or("1");
        match self {
            Sink::Asc { w, t0, header_done } => {
                let base = *t0.get_or_insert(f.t);
                if !*header_done {
                    *header_done = true;
                    let d = if base > 1e8 {
                        chrono::DateTime::from_timestamp(
                            base.floor() as i64,
                            (base.fract() * 1e9) as u32,
                        )
                    } else {
                        chrono::DateTime::from_timestamp(0, 0)
                    };
                    let ds = d
                        .map(|d| d.format("%a %b %d %I:%M:%S%.3f %P %Y").to_string())
                        .unwrap_or_default();
                    write!(w, "date {ds}\nbase hex  timestamps absolute\ninternal events logged\n// version 9.0.0\nBegin Triggerblock {ds}\n   0.000000 Start of measurement\n")?;
                }
                let t = f.t - base;
                let ch = vector_chan(cname, f.ch);
                let idt = if f.ext {
                    format!("{:X}x", f.id)
                } else {
                    format!("{:X}", f.id)
                };
                let dir = if f.rx { "Rx" } else { "Tx" };
                if f.err {
                    if f.fd {
                        writeln!(w, "{t:>11.6} CANFD {ch:>3} {dir:<4} ErrorFrame")?;
                    } else {
                        writeln!(w, "{t:>11.6} {ch}  ErrorFrame")?;
                    }
                } else if f.fd {
                    let flags = (1u32 << 12)
                        | if f.brs { 1 << 13 } else { 0 }
                        | if f.esi { 1 << 14 } else { 0 };
                    writeln!(
                        w,
                        "{t:>11.6} CANFD {ch:>3} {dir:<4} {idt:>8}  {:>32} {} {} {:x} {:>2} {} {:>8} {:>4} {flags:>8X} {:>8} {:>8} {:>8} {:>8} {:>8}",
                        "",
                        u8::from(f.brs),
                        u8::from(f.esi),
                        len_to_dlc(f.data.len()),
                        f.data.len(),
                        data_hex(&f.data),
                        0, 0, 0, 0, 0, 0, 0
                    )?;
                } else if f.rtr {
                    writeln!(w, "{t:>11.6} {ch}  {idt:<15} {dir:<4} r {:x}", f.len)?;
                } else {
                    writeln!(
                        w,
                        "{t:>11.6} {ch}  {idt:<15} {dir:<4} d {:x} {}",
                        f.data.len(),
                        data_hex(&f.data)
                    )?;
                }
            }
            Sink::Candump { w } => {
                let iface = candump_iface(cname);
                let dir = "";
                let idt = if f.err {
                    format!("{:08X}", (f.id & 0x1FFF_FFFF) | 0x2000_0000)
                } else if f.ext {
                    format!("{:08X}", f.id)
                } else {
                    format!("{:03X}", f.id)
                };
                let payload: String = f.data.iter().map(|b| format!("{b:02X}")).collect();
                if f.err {
                    let mut d = f.data.clone();
                    d.resize(8, 0);
                    writeln!(
                        w,
                        "({:.6}) {iface} {idt}#{}{dir}",
                        f.t,
                        d.iter().map(|b| format!("{b:02X}")).collect::<String>()
                    )?;
                } else if f.fd {
                    let flags = u8::from(f.brs) | (u8::from(f.esi) << 1);
                    writeln!(w, "({:.6}) {iface} {idt}##{flags:X}{payload}", f.t)?;
                } else if f.rtr {
                    if f.len > 0 {
                        writeln!(w, "({:.6}) {iface} {idt}#R{:X}", f.t, f.len)?;
                    } else {
                        writeln!(w, "({:.6}) {iface} {idt}#R", f.t)?;
                    }
                } else {
                    writeln!(w, "({:.6}) {iface} {idt}#{payload}", f.t)?;
                }
            }
            Sink::Blf { w } => {
                let m = blf_asc::Message {
                    timestamp: f.t,
                    arbitration_id: blf_asc::ArbitrationId(f.id),
                    is_extended_id: f.ext,
                    is_remote_frame: f.rtr,
                    is_rx: f.rx,
                    is_error_frame: f.err,
                    is_fd: f.fd,
                    bitrate_switch: f.brs,
                    error_state_indicator: f.esi,
                    dlc: if f.rtr { f.len } else { f.data.len() as u8 },
                    data: blf_asc::DataBytes(f.data.clone()),
                    channel: vector_chan(cname, f.ch) - 1,
                };
                w.on_message_received(&m)
                    .map_err(|e| FmtError::Other(format!("blf write: {e}")))?;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<(), FmtError> {
        match self {
            Sink::Asc {
                mut w, header_done, ..
            } => {
                if !header_done {
                    writeln!(w, "date Thu Jan 01 12:00:00.000 am 1970\nbase hex  timestamps absolute\ninternal events logged\nBegin Triggerblock")?;
                }
                writeln!(w, "End TriggerBlock")?;
                w.flush()?;
            }
            Sink::Candump { mut w } => w.flush()?,
            Sink::Blf { mut w } => w
                .finish()
                .map_err(|e| FmtError::Other(format!("blf write: {e}")))?,
        }
        Ok(())
    }
}

impl LogFormat {
    fn stats_summary(&self, st: &LogStats, ctx: &Ctx, db: Option<&Db>) -> (Value, bool) {
        let dur = st.duration();
        let mut ids: Vec<Value> = Vec::new();
        let mut truncated = false;
        for ((id, ext), s) in &st.ids {
            if ids.len() >= ctx.max_rows {
                truncated = true;
                break;
            }
            let mut v = json!({
                "id": id_hex(*id, *ext), "extended": ext, "count": s.count, "rate_hz": json_num((s.rate() * 1000.0).round() / 1000.0),
                "period_ms": if s.rate() > 0.0 { json_num(((1000.0 / s.rate()) * 1000.0).round() / 1000.0) } else { Value::Null },
                "len": if s.min_len == s.max_len { json!(s.min_len) } else { json!([s.min_len, s.max_len]) },
                "channels": chan_names(s.chans, &st.info.chans),
            });
            if s.fd > 0 {
                v["fd_frames"] = json!(s.fd);
            }
            if s.rtr > 0 {
                v["remote_frames"] = json!(s.rtr);
            }
            if let Some(m) = db.and_then(|d| d.message(*id, *ext)) {
                v["message"] = json!(m.name);
                if let Some(c) = m.cycle_ms() {
                    v["dbc_cycle_ms"] = json_num(c);
                }
            }
            ids.push(v);
        }
        let chans: Vec<Value> = st
            .info
            .chans
            .iter()
            .enumerate()
            .map(|(i, c)| json!({"channel": c, "frames": st.per_chan.get(i).copied().unwrap_or(0)}))
            .collect();
        let mut s = json!({
            "format": self.info().id,
            "frames": st.frames,
            "data_frames": st.data,
            "remote_frames": st.rtr,
            "error_frames": st.err,
            "can_fd_frames": st.fd,
            "brs_frames": st.brs,
            "extended_id_frames": st.ext,
            "tx_frames": st.tx,
            "start": st.t0.map(json_num),
            "start_utc": st.t0.and_then(epoch_str),
            "end": json_num(st.t1),
            "duration_s": json_num((dur * 1e6).round() / 1e6),
            "mean_rate_hz": if dur > 0.0 { json_num(((st.frames as f64 / dur) * 1000.0).round() / 1000.0) } else { Value::Null },
            "channels": chans,
            "unique_ids": st.ids.len(),
            "ids": ids,
            "other_events": st.info.other_events,
        });
        if let Some(h) = &st.info.header {
            s["header_date"] = json!(h);
        }
        if let Some(w) = &st.info.warning {
            s["warning"] = json!(w);
        }
        if db.is_some() {
            s["dbc"] = json!({
                "decoded_ids": st.ids.len() - st.unknown_ids.len().min(st.ids.len()),
                "unknown_ids": st.unknown_ids.iter().map(|(i, e)| id_hex(*i, *e)).collect::<std::collections::BTreeSet<_>>(),
                "signals_seen": st.sigs.len(),
            });
        }
        (s, truncated)
    }
}

impl Format for LogFormat {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            LogKind::Blf => &BLF,
            LogKind::Asc => &ASC,
            LogKind::Candump => &CANDUMP,
        }
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match self.0 {
            LogKind::Blf => {
                if head.starts_with(b"LOGG") {
                    100
                } else {
                    0
                }
            }
            LogKind::Asc => {
                let t = String::from_utf8_lossy(head).to_ascii_lowercase();
                let hits = [
                    "date ",
                    "base hex",
                    "base dec",
                    "begin triggerblock",
                    "timestamps absolute",
                    "timestamps relative",
                    "internal events logged",
                ]
                .iter()
                .filter(|k| t.contains(*k))
                .count();
                match hits {
                    0 => 0,
                    1 => 40,
                    2 => 80,
                    _ => 95,
                }
            }
            LogKind::Candump => {
                let t = String::from_utf8_lossy(head);
                let lines: Vec<&str> = t
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .take(20)
                    .collect();
                if lines.is_empty() {
                    return 0;
                }
                let ok = lines
                    .iter()
                    .filter(|l| parse_candump_line(l).is_some() && l.trim_start().starts_with('('))
                    .count();
                if ok * 2 >= lines.len() && ok > 0 {
                    95
                } else {
                    0
                }
            }
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let dbc = json!({"type": "string", "description": "Path to a DBC file used to decode frames into physical signal values."});
        let filters = json!({
            "t_from": {"type": "number", "description": "Start time in seconds since the first frame of the log."},
            "t_to": {"type": "number", "description": "End time in seconds since the first frame."},
            "ids": {"type": "array", "items": {"type": ["string", "integer"]}, "description": "CAN ids (`0x1F0`, `496`, extended `0x18FEF100`) or DBC message names; error frames are dropped when set."},
            "channel": {"type": "string", "description": "Channel name as shown by inspect (`1`, `2` for Vector logs; `can0`, `vcan0` for candump)."},
            "include_errors": {"type": "boolean", "default": true, "description": "Keep error frames."}
        });
        let with = |extra: Value| {
            let mut p = filters.as_object().cloned().unwrap_or_default();
            p.insert("dbc".into(), dbc.clone());
            if let Some(o) = extra.as_object() {
                p.extend(o.clone());
            }
            Value::Object(p)
        };
        match op {
            Op::Inspect => {
                json!({"type": "object", "properties": {"dbc": dbc}, "description": "Time span, frame counts (data/remote/error/FD/BRS), channels, per-id counts, rates and lengths; with `dbc`, message names, unknown ids and how many signals decode."})
            }
            Op::Query => json!({"type": "object", "properties": with(json!({
                "mode": {"type": "string", "enum": ["frames", "signals", "stats"], "description": "frames: raw frames; signals: one row per decoded signal value (needs dbc); stats: per-signal count/min/max/mean/std/first/last (needs dbc). Default: signals with a dbc, else frames."},
                "signals": {"type": "array", "items": {"type": "string"}, "description": "Signal names (`Speed` or `Message.Speed`) to keep in signals/stats mode."}
            }))}),
            Op::Render => json!({"type": "object", "properties": with(json!({
                "signals": {"type": "array", "items": {"type": "string"}, "description": "With dbc: signals to chart (`Signal` or `Message.Signal`); default up to 4 varying signals (counters/checksums skipped). Signals of one message sharing a unit share a chart."},
                "max_signals": {"type": "integer", "default": 4},
                "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
            })), "description": "With dbc: stacked line charts of signals over time (unit on the y-axis). Always: an id × time frame-rate heatmap (top 40 ids)."}),
            Op::Convert => {
                json!({"type": "object", "properties": with(json!({})), "description": "to=csv: decoded signal rows with dbc, else raw frames. to=asc / log (candump) / blf: re-encode the frames (filters apply)."})
            }
            Op::Diff => json!({"type": "object", "properties": {
                "dbc": dbc,
                "rate_tolerance_pct": {"type": "number", "default": 5, "description": "Rate change (percent) above which an id is reported as changed."},
                "width": {"type": "integer", "default": 1600}
            }, "description": "Compares id sets, counts and rates; with dbc also per-signal min/max/mean deltas. Images: before/after heatmaps with the same id rows."}),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let db = load_dbc(args)?;
        let st = collect_stats(path, self.0, ctx, db.as_ref())?;
        let (mut summary, truncated) = self.stats_summary(&st, ctx, db.as_ref());
        summary["file_bytes"] = json!(std::fs::metadata(path)?.len());
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let db = load_dbc(args)?;
        let filter = Filter::from_args(args, db.as_ref())?;
        let mode = arg_str(args, "mode").unwrap_or(if db.is_some() { "signals" } else { "frames" });
        let want: Vec<String> = arg_list(args, "signals");
        let sig_ok = |m: &str, s: &str| {
            want.is_empty() || want.iter().any(|w| w == s || *w == format!("{m}.{s}"))
        };
        let stem = format!("{}-{mode}", file_stem(path));
        let mut t0: Option<f64> = None;
        match mode {
            "frames" => {
                let mut sink = RowSink::new(ctx, &stem, &FRAME_HEADERS)?;
                let mut err: Option<FmtError> = None;
                scan(path, self.0, ctx, &mut |f, chans| {
                    let rel = f.t - *t0.get_or_insert(f.t);
                    if filter.pass(f, rel, chans) {
                        if let Err(e) = sink.push(frame_row(f, rel, chans, db.as_ref())) {
                            err = Some(e);
                            return Ok(false);
                        }
                    }
                    Ok(true)
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
                let total = sink.total;
                let (rows, outputs, truncated) = sink.finish(50, false)?;
                Ok(OpResult {
                    summary: json!({"mode": "frames", "matched": total, "rows": rows}),
                    outputs,
                    truncated,
                })
            }
            "signals" => {
                let db = db
                    .as_ref()
                    .ok_or_else(|| FmtError::Args("mode=signals needs `dbc`".into()))?;
                let mut sink = RowSink::new(ctx, &stem, &SIGNAL_HEADERS)?;
                let mut err: Option<FmtError> = None;
                scan(path, self.0, ctx, &mut |f, chans| {
                    let rel = f.t - *t0.get_or_insert(f.t);
                    if f.err || f.rtr || !filter.pass(f, rel, chans) {
                        return Ok(true);
                    }
                    let Some(m) = db.message(f.id, f.ext) else {
                        return Ok(true);
                    };
                    for d in decode(m, &f.data) {
                        if !sig_ok(&m.name, &d.sig.name) {
                            continue;
                        }
                        let row = vec![
                            format!("{rel:.6}"),
                            chans.get(f.ch as usize).cloned().unwrap_or_default(),
                            m.id_hex(),
                            m.name.clone(),
                            d.sig.name.clone(),
                            fnum(d.raw),
                            fnum(d.value),
                            d.sig.unit.clone(),
                            d.label.unwrap_or("").to_string(),
                        ];
                        if let Err(e) = sink.push(row) {
                            err = Some(e);
                            return Ok(false);
                        }
                    }
                    Ok(true)
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
                let total = sink.total;
                let (rows, outputs, truncated) = sink.finish(50, false)?;
                Ok(OpResult {
                    summary: json!({"mode": "signals", "matched": total, "rows": rows}),
                    outputs,
                    truncated,
                })
            }
            "stats" => {
                let db = db
                    .as_ref()
                    .ok_or_else(|| FmtError::Args("mode=stats needs `dbc`".into()))?;
                let mut stats: BTreeMap<(String, String), SigStat> = BTreeMap::new();
                let mut first_t: BTreeMap<(String, String), (f64, f64)> = BTreeMap::new();
                scan(path, self.0, ctx, &mut |f, chans| {
                    let rel = f.t - *t0.get_or_insert(f.t);
                    if f.err || f.rtr || !filter.pass(f, rel, chans) {
                        return Ok(true);
                    }
                    let Some(m) = db.message(f.id, f.ext) else {
                        return Ok(true);
                    };
                    for d in decode(m, &f.data) {
                        if !sig_ok(&m.name, &d.sig.name) {
                            continue;
                        }
                        let k = (m.name.clone(), d.sig.name.clone());
                        first_t.entry(k.clone()).or_insert((rel, rel)).1 = rel;
                        stats
                            .entry(k)
                            .or_insert_with(|| SigStat {
                                unit: d.sig.unit.clone(),
                                ..Default::default()
                            })
                            .add(d.value);
                    }
                    Ok(true)
                })?;
                let mut sink = RowSink::new(
                    ctx,
                    &stem,
                    &[
                        "message", "signal", "unit", "count", "min", "max", "mean", "std", "first",
                        "last", "t_first", "t_last",
                    ],
                )?;
                for ((m, s), v) in &stats {
                    let (a, b) = first_t
                        .get(&(m.clone(), s.clone()))
                        .copied()
                        .unwrap_or((0.0, 0.0));
                    sink.push(vec![
                        m.clone(),
                        s.clone(),
                        v.unit.clone(),
                        v.count.to_string(),
                        fnum(v.min),
                        fnum(v.max),
                        fnum(round6(v.mean())),
                        fnum(round6(v.std())),
                        fnum(v.first),
                        fnum(v.last),
                        format!("{a:.6}"),
                        format!("{b:.6}"),
                    ])?;
                }
                let total = sink.total;
                let (rows, outputs, truncated) = sink.finish(50, false)?;
                Ok(OpResult {
                    summary: json!({"mode": "stats", "signals": total, "rows": rows}),
                    outputs,
                    truncated,
                })
            }
            m => Err(FmtError::Args(format!(
                "mode {m:?}: expected frames, signals or stats"
            ))),
        }
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let db = load_dbc(args)?;
        let width = arg_usize(args, "width", 1600)? as u32;
        let filter = Filter::from_args(args, db.as_ref())?;
        let st = collect_stats(path, self.0, ctx, db.as_ref())?;
        if st.frames == 0 {
            return Err(FmtError::Parse("the log has no frames".into()));
        }
        let mut outputs = Vec::new();
        let mut summary =
            json!({"frames": st.frames, "duration_s": json_num(round6(st.duration()))});
        if let Some(db) = &db {
            let picks = pick_signals(db, args, Some(&st), arg_usize(args, "max_signals", 4)?)?;
            if !picks.is_empty() {
                let (outs, meta) = signal_charts(ctx, path, self.0, db, &picks, &filter, width)?;
                outputs.extend(outs);
                summary["charts"] = meta;
            } else {
                summary["charts"] = json!([]);
                summary["note"] = json!(
                    "no varying DBC signals decoded from this log; only the rate heatmap was drawn"
                );
            }
        }
        let rows = match filter.ids.as_ref() {
            Some(ids) => st
                .ids
                .keys()
                .filter(|(i, _)| ids.contains(i))
                .copied()
                .collect(),
            None => top_ids(&st),
        };
        let heat = heat_bins(ctx, path, self.0, &st, rows)?;
        outputs.extend(heatmap(
            ctx,
            path,
            &st,
            db.as_ref(),
            &heat,
            heat.vmax,
            (&format!("{}-rates", file_stem(path)), "heatmap"),
            width,
        )?);
        Ok(OpResult {
            summary,
            outputs,
            truncated: false,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let db = load_dbc(args)?;
        let filter = Filter::from_args(args, db.as_ref())?;
        let stem = file_stem(path);
        let mut t0: Option<f64> = None;
        match to {
            "csv" => {
                let decoded = db.is_some();
                let headers: &[&'static str] = if decoded {
                    &SIGNAL_HEADERS
                } else {
                    &FRAME_HEADERS
                };
                let mut sink = RowSink::new(
                    ctx,
                    &format!("{stem}-{}", if decoded { "signals" } else { "frames" }),
                    headers,
                )?;
                let mut err = None;
                scan(path, self.0, ctx, &mut |f, chans| {
                    let rel = f.t - *t0.get_or_insert(f.t);
                    if !filter.pass(f, rel, chans) {
                        return Ok(true);
                    }
                    let res = match &db {
                        Some(db) => {
                            if f.err || f.rtr {
                                return Ok(true);
                            }
                            let Some(m) = db.message(f.id, f.ext) else {
                                return Ok(true);
                            };
                            decode(m, &f.data).into_iter().try_for_each(|d| {
                                sink.push(vec![
                                    format!("{rel:.6}"),
                                    chans.get(f.ch as usize).cloned().unwrap_or_default(),
                                    m.id_hex(),
                                    m.name.clone(),
                                    d.sig.name.clone(),
                                    fnum(d.raw),
                                    fnum(d.value),
                                    d.sig.unit.clone(),
                                    d.label.unwrap_or("").to_string(),
                                ])
                            })
                        }
                        None => sink.push(frame_row(f, rel, chans, None)),
                    };
                    if let Err(e) = res {
                        err = Some(e);
                        return Ok(false);
                    }
                    Ok(true)
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
                let total = sink.total;
                let (_, outputs, _) = sink.finish(0, true)?;
                Ok(OpResult {
                    summary: json!({"to": "csv", "decoded": decoded, "rows": total, "columns": headers}),
                    outputs,
                    truncated: false,
                })
            }
            "asc" | "log" | "candump" | "blf" => {
                let (ext, sink) = match to {
                    "asc" => {
                        let p = ctx.out_path(&stem, "asc");
                        (
                            p.clone(),
                            Sink::Asc {
                                w: std::io::BufWriter::new(std::fs::File::create(&p)?),
                                t0: None,
                                header_done: false,
                            },
                        )
                    }
                    "blf" => {
                        let p = ctx.out_path(&stem, "blf");
                        (
                            p.clone(),
                            Sink::Blf {
                                w: Box::new(
                                    blf_asc::BlfWriter::create(&p)
                                        .map_err(|e| FmtError::Other(format!("blf: {e}")))?,
                                ),
                            },
                        )
                    }
                    _ => {
                        let p = ctx.out_path(&stem, "log");
                        (
                            p.clone(),
                            Sink::Candump {
                                w: std::io::BufWriter::new(std::fs::File::create(&p)?),
                            },
                        )
                    }
                };
                let mut sink = sink;
                let mut n = 0u64;
                let mut err = None;
                scan(path, self.0, ctx, &mut |f, chans| {
                    let rel = f.t - *t0.get_or_insert(f.t);
                    if !filter.pass(f, rel, chans) {
                        return Ok(true);
                    }
                    if let Err(e) = sink.write(f, chans) {
                        err = Some(e);
                        return Ok(false);
                    }
                    n += 1;
                    Ok(true)
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
                sink.finish()?;
                let mut out = Output::file(&ext);
                if to != "blf" {
                    out.kind = formats::OutputKind::Text;
                    out.mime = "text/plain".into();
                }
                Ok(OpResult {
                    summary: json!({"to": to, "frames": n, "path": ext}),
                    outputs: vec![out],
                    truncated: false,
                })
            }
            t => Err(FmtError::Unsupported(format!(
                "{} → {t}: expected csv, asc, log (candump) or blf",
                self.info().id
            ))),
        }
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let db = load_dbc(args)?;
        let tol = arg_f64(args, "rate_tolerance_pct")?.unwrap_or(5.0);
        let width = arg_usize(args, "width", 1600)? as u32;
        // `b` may be another log flavour (e.g. ASC vs candump): detect by content.
        let kind_b = detect_kind(b).unwrap_or(self.0);
        let sa = collect_stats(a, self.0, ctx, db.as_ref())?;
        let sb = collect_stats(b, kind_b, ctx, db.as_ref())?;
        let name = |id: u32, ext: bool| {
            db.as_ref()
                .and_then(|d| d.message(id, ext))
                .map(|m| m.name.clone())
        };
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        let mut same = 0usize;
        let keys: std::collections::BTreeSet<(u32, bool)> =
            sa.ids.keys().chain(sb.ids.keys()).copied().collect();
        for k in &keys {
            let entry = |s: &IdStat| json!({"count": s.count, "rate_hz": json_num((s.rate() * 1000.0).round() / 1000.0), "len": s.max_len});
            match (sa.ids.get(k), sb.ids.get(k)) {
                (None, Some(y)) => added.push(
                    json!({"id": id_hex(k.0, k.1), "message": name(k.0, k.1), "after": entry(y)}),
                ),
                (Some(x), None) => removed.push(
                    json!({"id": id_hex(k.0, k.1), "message": name(k.0, k.1), "before": entry(x)}),
                ),
                (Some(x), Some(y)) => {
                    let (ra, rb) = (x.rate(), y.rate());
                    let pct = if ra > 0.0 {
                        (rb - ra) / ra * 100.0
                    } else if rb > 0.0 {
                        100.0
                    } else {
                        0.0
                    };
                    if pct.abs() > tol || x.max_len != y.max_len {
                        changed.push(json!({"id": id_hex(k.0, k.1), "message": name(k.0, k.1), "before": entry(x), "after": entry(y), "rate_change_pct": json_num((pct * 10.0).round() / 10.0)}));
                    } else {
                        same += 1;
                    }
                }
                (None, None) => {}
            }
        }
        let mut summary = json!({
            "a": {"frames": sa.frames, "duration_s": json_num(round6(sa.duration())), "error_frames": sa.err, "ids": sa.ids.len()},
            "b": {"frames": sb.frames, "duration_s": json_num(round6(sb.duration())), "error_frames": sb.err, "ids": sb.ids.len()},
            "ids_added": added,
            "ids_removed": removed,
            "ids_rate_changed": changed,
            "ids_unchanged": same,
            "rate_tolerance_pct": tol,
        });
        let mut truncated = false;
        if db.is_some() {
            let mut deltas = Vec::new();
            let sk: std::collections::BTreeSet<&(String, String)> =
                sa.sigs.keys().chain(sb.sigs.keys()).collect();
            let mut only_a = Vec::new();
            let mut only_b = Vec::new();
            for k in sk {
                match (sa.sigs.get(k), sb.sigs.get(k)) {
                    (Some(x), Some(y)) => {
                        let range = (x.max - x.min).abs().max((y.max - y.min).abs()).max(1e-12);
                        let dm = y.mean() - x.mean();
                        let score = dm.abs() / range
                            + ((y.min - x.min).abs() + (y.max - x.max).abs()) / range;
                        if score > 1e-9 {
                            deltas.push((score, json!({"signal": format!("{}.{}", k.0, k.1), "unit": x.unit, "before": x.json(), "after": y.json(),
                                "delta_mean": json_num(round6(dm)), "delta_min": json_num(round6(y.min - x.min)), "delta_max": json_num(round6(y.max - x.max))})));
                        }
                    }
                    (Some(_), None) => only_a.push(format!("{}.{}", k.0, k.1)),
                    (None, Some(_)) => only_b.push(format!("{}.{}", k.0, k.1)),
                    (None, None) => {}
                }
            }
            deltas.sort_by(|p, q| q.0.partial_cmp(&p.0).unwrap_or(std::cmp::Ordering::Equal));
            truncated = deltas.len() > ctx.max_rows;
            summary["signals_changed"] = Value::Array(
                deltas
                    .into_iter()
                    .take(ctx.max_rows)
                    .map(|(_, v)| v)
                    .collect(),
            );
            summary["signals_only_in_a"] = json!(only_a);
            summary["signals_only_in_b"] = json!(only_b);
        }
        // Shared heatmap rows: top 40 ids across both logs.
        let mut tot: Vec<((u32, bool), u64)> = keys
            .iter()
            .map(|k| {
                (
                    *k,
                    sa.ids.get(k).map_or(0, |s| s.count) + sb.ids.get(k).map_or(0, |s| s.count),
                )
            })
            .collect();
        tot.sort_by_key(|e| std::cmp::Reverse(e.1));
        let mut rows: Vec<(u32, bool)> = tot.into_iter().take(40).map(|(k, _)| k).collect();
        rows.sort_unstable();
        let mut outputs = Vec::new();
        let ha = if sa.frames > 0 {
            Some(heat_bins(ctx, a, self.0, &sa, rows.clone())?)
        } else {
            None
        };
        let hb = if sb.frames > 0 {
            Some(heat_bins(ctx, b, kind_b, &sb, rows)?)
        } else {
            None
        };
        let vmax = ha
            .iter()
            .chain(hb.iter())
            .map(|h| h.vmax)
            .fold(0.0, f64::max);
        if let Some(h) = &ha {
            outputs.extend(heatmap(
                ctx,
                a,
                &sa,
                db.as_ref(),
                h,
                vmax,
                (&format!("{}-before", file_stem(a)), "before"),
                width,
            )?);
        }
        if let Some(h) = &hb {
            outputs.extend(heatmap(
                ctx,
                b,
                &sb,
                db.as_ref(),
                h,
                vmax,
                (&format!("{}-after", file_stem(b)), "after"),
                width,
            )?);
        }
        Ok(OpResult {
            summary,
            outputs,
            truncated,
        })
    }
}

/// Log flavour of a file by content.
fn detect_kind(p: &Path) -> Option<LogKind> {
    let head = formats::read_head(p).ok()?;
    [LogKind::Blf, LogKind::Asc, LogKind::Candump]
        .into_iter()
        .map(|k| (LogFormat(k).sniff(p, &head), k))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, _)| *s)
        .map(|(_, k)| k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_candump_lines() {
        let (i, f) = parse_candump_line("(1436509052.249713) vcan0 044#2A366C2BBA").unwrap();
        assert_eq!((i, f.id, f.ext, f.data.len()), ("vcan0", 0x44, false, 5));
        let (_, f) = parse_candump_line("(0.1) can1 18FEF100##3001122").unwrap();
        assert!(f.fd && f.brs && f.esi && f.ext);
        assert_eq!(f.data, vec![0x00, 0x11, 0x22]);
        let (_, f) = parse_candump_line("(0.2) can0 123#R4").unwrap();
        assert!(f.rtr && f.len == 4);
        let (_, f) = parse_candump_line("(0.3) can0 20000080#0000000000000000").unwrap();
        assert!(f.err);
        let (_, f) = parse_candump_line(" (0.4)  can0  1F0   [3]  01 02 03").unwrap();
        assert_eq!(f.data, vec![1, 2, 3]);
        assert!(parse_candump_line("hello world").is_none());
    }

    #[test]
    fn parses_asc_lines() {
        let l = "3.098426 1  18EBFF00x       Rx d 8 01 A0 0F A6 60 3B D1 40    Length = 273910 BitCount = 141 ID = 418119424x";
        let toks: Vec<&str> = l.split_whitespace().collect();
        let (ch, f) = parse_asc_event(&toks, true).unwrap();
        assert_eq!(
            (ch, f.id, f.ext, f.data.len(), f.data[7]),
            ("1", 0x18EBFF00, true, 8, 0x40)
        );
        let l = "30.005071 CANFD   2 Rx        300  Generic_Name_12                  1 0 8  8 01 02 03 04 05 06 07 08   102203  133   303000 e0006659 46500250 4b140250 20011736 2001040d";
        let toks: Vec<&str> = l.split_whitespace().collect();
        let (ch, f) = parse_asc_event(&toks, true).unwrap();
        assert_eq!(
            (ch, f.id, f.fd, f.brs, f.data.len()),
            ("2", 0x300, true, true, 8)
        );
        for skip in [
            "1.015991 1  Statistic: D 0 R 0 XD 0 XR 0 E 0 O 0 B 0.00%",
            "0.015991 CAN 1 Status:chip status error active",
            "3.297743 1  J1939TP FEE3p        6    0  0   -   Rx   d 23 A0",
        ] {
            let toks: Vec<&str> = skip.split_whitespace().collect();
            assert!(parse_asc_event(&toks, true).is_none(), "{skip}");
        }
    }
}
