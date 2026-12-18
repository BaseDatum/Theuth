//! ASAM MDF4 bus logging (CAN / CAN FD / LIN frames, per the ASAM MDF bus-logging standard): frame rows,
//! per-id statistics, and DBC decoding into signal time series through `formats-can`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use falcon_mdf::{Channel, ChannelGroup, Mf4File};
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{json, Value};

use crate::model;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BusKind {
    Can,
    Lin,
}

impl BusKind {
    fn name(self) -> &'static str {
        match self {
            BusKind::Can => "CAN",
            BusKind::Lin => "LIN",
        }
    }
}

/// A bus-logging channel group: model group index and its (data group, channel group).
#[derive(Clone, Copy, Debug)]
pub(crate) struct BusGroup {
    pub g: usize,
    pub d: usize,
    pub c: usize,
    pub kind: BusKind,
}

/// One logged frame.
pub(crate) struct Frame<'a> {
    pub t: f64,
    pub bus: u8,
    pub id: u32,
    pub ext: Option<bool>,
    pub fd: Option<bool>,
    pub brs: Option<bool>,
    pub tx: Option<bool>,
    pub dlc: Option<u8>,
    pub data: &'a [u8],
}

fn ferr(e: falcon_mdf::Mf4Error) -> FmtError {
    FmtError::Parse(format!("mdf bus: {e}"))
}

pub(crate) fn is_can_group(cg: &ChannelGroup) -> bool {
    cg.find_channel("CAN_DataFrame.ID").is_some()
        && cg.find_channel("CAN_DataFrame.DataBytes").is_some()
}

/// Bus-logging groups of the file, given the model groups' (data group, channel group) keys.
pub(crate) fn detect(f: &Mf4File, keys: &[(usize, usize)]) -> Vec<BusGroup> {
    let lin: Vec<*const ChannelGroup> = f
        .lin_frame_groups()
        .into_iter()
        .map(|g| g as *const _)
        .collect();
    keys.iter()
        .enumerate()
        .filter_map(|(g, &(d, c))| {
            let cg = &f.data_groups()[d].channel_groups[c];
            let kind = if is_can_group(cg) {
                BusKind::Can
            } else if lin.contains(&(cg as *const _)) {
                BusKind::Lin
            } else {
                return None;
            };
            Some(BusGroup { g, d, c, kind })
        })
        .collect()
}

fn numbers(f: &Mf4File, ch: Option<&Channel>, n: usize) -> Result<Option<Vec<f64>>, FmtError> {
    let Some(ch) = ch else { return Ok(None) };
    let v = f
        .signal(ch)
        .map_err(ferr)?
        .raw_values()
        .map_err(ferr)?
        .to_f64();
    Ok((v.len() == n).then_some(v))
}

/// CAN FD data length code for a payload length.
pub(crate) fn dlc_of(len: usize) -> u8 {
    match len {
        0..=8 => len as u8,
        9..=12 => 9,
        13..=16 => 10,
        17..=20 => 11,
        21..=24 => 12,
        25..=32 => 13,
        33..=48 => 14,
        _ => 15,
    }
}

/// Call `each` for every frame of a bus group in logging order; stop early when it returns false.
pub(crate) fn for_each_frame(
    f: &Mf4File,
    bg: &BusGroup,
    ctx: &Ctx,
    mut each: impl FnMut(&Frame) -> Result<bool, FmtError>,
) -> Result<(), FmtError> {
    let cg = &f.data_groups()[bg.d].channel_groups[bg.c];
    match bg.kind {
        BusKind::Can => {
            let frames = f.can_frames(cg).map_err(ferr)?;
            let n = frames.len();
            let flag = |name: &str| -> Result<Option<Vec<f64>>, FmtError> {
                numbers(f, cg.find_channel(&format!("CAN_DataFrame.{name}")), n)
            };
            let (edl, brs, dir, dlc) = (flag("EDL")?, flag("BRS")?, flag("Dir")?, flag("DLC")?);
            let at = |v: &Option<Vec<f64>>, i: usize| v.as_ref().map(|v| v[i] != 0.0);
            for (i, fr) in frames.iter().enumerate() {
                if i % 65536 == 0 {
                    ctx.check_deadline()?;
                }
                let frame = Frame {
                    t: fr.timestamp,
                    bus: fr.bus_channel,
                    id: fr.id,
                    ext: fr.extended,
                    fd: at(&edl, i),
                    brs: at(&brs, i),
                    tx: at(&dir, i),
                    dlc: dlc.as_ref().map(|v| v[i] as u8),
                    data: fr.data,
                };
                if !each(&frame)? {
                    break;
                }
            }
        }
        BusKind::Lin => {
            let frames = f.lin_frames(cg).map_err(ferr)?;
            for (i, fr) in frames.iter().enumerate() {
                if i % 65536 == 0 {
                    ctx.check_deadline()?;
                }
                let frame = Frame {
                    t: fr.timestamp,
                    bus: fr.bus_channel,
                    id: u32::from(fr.id),
                    ext: None,
                    fd: None,
                    brs: None,
                    tx: None,
                    dlc: Some(fr.data.len() as u8),
                    data: fr.data,
                };
                if !each(&frame)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn id_hex(id: u32, ext: Option<bool>) -> String {
    if ext == Some(true) || id > 0x7FF {
        format!("0x{id:08X}")
    } else {
        format!("0x{id:03X}")
    }
}

fn hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len() * 3);
    for (i, b) in data.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{b:02X}"));
    }
    s
}

fn parse_id(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_u64().map(|x| x as u32),
        Value::String(s) => {
            let s = s.trim();
            match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                Some(h) => u32::from_str_radix(h, 16).ok(),
                None => s.parse().ok(),
            }
        }
        _ => None,
    }
}

#[derive(Default)]
struct IdStat {
    count: u64,
    first: f64,
    last: f64,
    min_len: usize,
    max_len: usize,
    ext: bool,
    fd: u64,
    buses: BTreeSet<u8>,
}

/// Per bus group: frame count, time span, buses, FD/extended counts and the busiest ids.
pub(crate) fn inspect(
    f: &Mf4File,
    groups: &[BusGroup],
    names: &[String],
    ctx: &Ctx,
) -> Result<Value, FmtError> {
    let mut out = Vec::new();
    for bg in groups {
        let mut ids: BTreeMap<u32, IdStat> = BTreeMap::new();
        let (mut n, mut fd, mut ext, mut lo, mut hi) =
            (0u64, 0u64, 0u64, f64::INFINITY, f64::NEG_INFINITY);
        let mut buses = BTreeSet::new();
        for_each_frame(f, bg, ctx, |fr| {
            n += 1;
            lo = lo.min(fr.t);
            hi = hi.max(fr.t);
            buses.insert(fr.bus);
            fd += u64::from(fr.fd == Some(true));
            ext += u64::from(fr.ext == Some(true));
            let s = ids.entry(fr.id).or_insert_with(|| IdStat {
                first: fr.t,
                min_len: usize::MAX,
                ..Default::default()
            });
            s.count += 1;
            s.last = fr.t;
            s.min_len = s.min_len.min(fr.data.len());
            s.max_len = s.max_len.max(fr.data.len());
            s.ext |= fr.ext == Some(true);
            s.fd += u64::from(fr.fd == Some(true));
            s.buses.insert(fr.bus);
            Ok(true)
        })?;
        let mut busiest: Vec<(&u32, &IdStat)> = ids.iter().collect();
        busiest.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(b.0)));
        let top: Vec<Value> = busiest
            .iter()
            .take(50)
            .map(|(id, s)| {
                let period = if s.count > 1 { (s.last - s.first) / (s.count - 1) as f64 } else { f64::NAN };
                json!({"id": id_hex(**id, Some(s.ext)), "count": s.count, "period_ms": model::num(period * 1000.0),
                       "len": if s.min_len == s.max_len { json!(s.min_len) } else { json!([s.min_len, s.max_len]) },
                       "fd": s.fd > 0, "buses": s.buses})
            })
            .collect();
        let mut j = json!({"group": names[bg.g], "index": bg.g, "kind": bg.kind.name(), "frames": n, "unique_ids": ids.len(),
                           "buses": buses, "ids": top});
        if n > 0 {
            j["t_start"] = model::num(lo);
            j["t_end"] = model::num(hi);
        }
        if bg.kind == BusKind::Can {
            j["fd_frames"] = json!(fd);
            j["extended_frames"] = json!(ext);
        }
        out.push(j);
    }
    Ok(Value::Array(out))
}

/// One decoded signal: (name, unit, times, values).
pub(crate) type SignalSeries = (String, String, Arc<Vec<f64>>, Vec<f64>);

/// Signals decoded from the bus groups with a DBC, as extra measurement groups (one per bus and message).
pub(crate) struct Decoded {
    /// (group name, signals).
    pub groups: Vec<(String, Vec<SignalSeries>)>,
    pub summary: Value,
}

pub(crate) fn decode(
    f: &Mf4File,
    groups: &[BusGroup],
    dbc: &Path,
    ctx: &Ctx,
) -> Result<Decoded, FmtError> {
    let db = formats_can::CanDb::load(dbc)?;
    // (bus, message index) -> (message name, signal name -> (unit, t, v)), signal order preserved.
    type Sigs = Vec<(String, String, Vec<f64>, Vec<f64>)>;
    let mut acc: BTreeMap<(u8, usize), (String, Sigs)> = BTreeMap::new();
    let mut unknown: BTreeMap<u32, u64> = BTreeMap::new();
    let (mut frames, mut decoded) = (0u64, 0u64);
    let mut buses = BTreeSet::new();
    for bg in groups.iter().filter(|b| b.kind == BusKind::Can) {
        for_each_frame(f, bg, ctx, |fr| {
            frames += 1;
            let Some(m) = db.decode(fr.id, fr.ext, fr.data) else {
                *unknown.entry(fr.id).or_default() += 1;
                return Ok(true);
            };
            decoded += 1;
            buses.insert(fr.bus);
            let slot = acc
                .entry((fr.bus, m.index))
                .or_insert_with(|| (m.name.to_string(), Vec::new()));
            for s in &m.signals {
                let i = match slot.1.iter().position(|(n, ..)| n == s.name) {
                    Some(i) => i,
                    None => {
                        slot.1.push((
                            s.name.to_string(),
                            s.unit.to_string(),
                            Vec::new(),
                            Vec::new(),
                        ));
                        slot.1.len() - 1
                    }
                };
                slot.1[i].2.push(fr.t);
                slot.1[i].3.push(s.value);
            }
            Ok(true)
        })?;
    }
    let multi_bus = buses.len() > 1;
    let mut out = Vec::new();
    let mut msgs = Vec::new();
    for ((bus, _), (name, sigs)) in acc {
        let gname = if multi_bus {
            format!("CAN{bus}.{name}")
        } else {
            name.clone()
        };
        msgs.push(json!({"group": gname, "message": name, "bus": bus, "frames": sigs.first().map_or(0, |s| s.2.len()),
                         "signals": sigs.iter().map(|s| s.0.as_str()).collect::<Vec<_>>()}));
        // Signals of one message usually share the frame times; share the Arc then.
        let mut shared: Option<Arc<Vec<f64>>> = None;
        let sigs = sigs
            .into_iter()
            .map(|(n, u, t, v)| {
                let t = match &shared {
                    Some(s) if **s == t => s.clone(),
                    _ => {
                        let a = Arc::new(t);
                        shared = Some(a.clone());
                        a
                    }
                };
                (n, u, t, v)
            })
            .collect();
        out.push((gname, sigs));
    }
    let mut unk: Vec<(u32, u64)> = unknown.into_iter().collect();
    unk.sort_by_key(|u| std::cmp::Reverse(u.1));
    let summary = json!({
        "dbc": dbc, "dbc_messages": db.message_count(), "dbc_signals": db.signal_count(),
        "frames": frames, "decoded_frames": decoded,
        "unknown_ids": unk.iter().take(50).map(|(id, n)| json!({"id": id_hex(*id, None), "frames": n})).collect::<Vec<_>>(),
        "messages": msgs,
    });
    Ok(Decoded {
        groups: out,
        summary,
    })
}

// ---------- frames query / convert ----------

const FRAME_HEAD: [&str; 10] = [
    "time_s", "group", "bus", "id", "extended", "fd", "brs", "dir", "dlc", "data",
];

pub(crate) fn frames_schema() -> Value {
    json!({
        "type": "string", "enum": ["frames"],
        "description": "frames: return the raw logged bus frames (CAN / CAN FD / LIN) of the bus-logging groups as rows (time_s, group, bus, id, extended, fd, brs, dir, dlc, data hex), with `ids`, `bus`, `t_start`, `t_end` filters; with `dbc`, rows also carry the message name. Without `bus`, the regular channel query runs (with `dbc`, decoded signals are channels too)."
    })
}

pub(crate) fn frame_filter_schema(p: &mut serde_json::Map<String, Value>) {
    p.insert("ids".into(), json!({"type": "array", "items": {"type": ["string", "integer"]}, "description": "bus=frames: keep these frame ids (\"0x1F0\", \"496\" or 496)."}));
    p.insert("bus_channel".into(), json!({"type": "integer", "description": "bus=frames: keep frames of this bus channel (1-based as logged)."}));
}

struct FrameRows {
    head: Vec<String>,
    rows: Vec<Vec<String>>,
    total: usize,
}

fn frame_rows(
    f: &Mf4File,
    groups: &[BusGroup],
    names: &[String],
    ctx: &Ctx,
    a: &Value,
    keep_all: bool,
) -> Result<FrameRows, FmtError> {
    let ids: Option<Vec<u32>> = a
        .get("ids")
        .and_then(Value::as_array)
        .map(|v| v.iter().filter_map(parse_id).collect());
    let bus = a
        .get("bus_channel")
        .and_then(Value::as_u64)
        .map(|b| b as u8);
    let (lo, hi) = (
        model::f64_arg(a, "t_start").unwrap_or(f64::NEG_INFINITY),
        model::f64_arg(a, "t_end").unwrap_or(f64::INFINITY),
    );
    let db = match a.get("dbc").and_then(Value::as_str) {
        Some(p) => Some(formats_can::CanDb::load(Path::new(p))?),
        None => None,
    };
    let mut head: Vec<String> = FRAME_HEAD.iter().map(|s| s.to_string()).collect();
    if db.is_some() {
        head.push("message".into());
    }
    let mut rows = Vec::new();
    let mut total = 0usize;
    let cap = if keep_all { usize::MAX } else { ctx.max_rows };
    let opt = |b: Option<bool>| b.map_or(String::new(), |b| u8::from(b).to_string());
    for bg in groups {
        for_each_frame(f, bg, ctx, |fr| {
            if fr.t < lo
                || fr.t > hi
                || bus.is_some_and(|b| b != fr.bus)
                || ids.as_ref().is_some_and(|v| !v.contains(&fr.id))
            {
                return Ok(true);
            }
            total += 1;
            if rows.len() < cap {
                let mut r = vec![
                    model::cell(fr.t),
                    names[bg.g].clone(),
                    fr.bus.to_string(),
                    id_hex(fr.id, fr.ext),
                    opt(fr.ext),
                    opt(fr.fd),
                    opt(fr.brs),
                    fr.tx
                        .map_or(String::new(), |t| if t { "Tx".into() } else { "Rx".into() }),
                    fr.dlc.unwrap_or_else(|| dlc_of(fr.data.len())).to_string(),
                    hex(fr.data),
                ];
                if let Some(db) = &db {
                    r.push(
                        db.decode(fr.id, fr.ext, fr.data)
                            .map_or(String::new(), |m| m.name.to_string()),
                    );
                }
                rows.push(r);
            }
            Ok(true)
        })?;
    }
    Ok(FrameRows { head, rows, total })
}

/// `query` with bus=frames.
pub(crate) fn query_frames(
    f: &Mf4File,
    groups: &[BusGroup],
    names: &[String],
    ctx: &Ctx,
    path: &Path,
    a: &Value,
) -> Result<OpResult, FmtError> {
    if groups.is_empty() {
        return Err(FmtError::Args(
            "bus=frames: this file has no bus-logging (CAN/LIN frame) groups".into(),
        ));
    }
    let want_csv = a.get("csv").and_then(Value::as_bool);
    let fr = frame_rows(f, groups, names, ctx, a, want_csv != Some(false))?;
    let shown = fr.rows.len().min(ctx.max_rows);
    let mut res = OpResult {
        truncated: shown < fr.total,
        ..Default::default()
    };
    if want_csv.unwrap_or(fr.total > 20) && fr.total > 0 {
        let out = ctx.out_path(&format!("{}-frames", model::stem(path)), "csv");
        formats::table::write_csv(&fr.head, &fr.rows, &out)?;
        res.outputs.push(Output::file(out));
    }
    res.summary = json!({"mode": "frames", "columns": fr.head, "row_count": fr.total, "rows": &fr.rows[..shown]});
    Ok(res)
}

/// `convert to=csv` with bus=frames.
pub(crate) fn convert_frames(
    f: &Mf4File,
    groups: &[BusGroup],
    names: &[String],
    ctx: &Ctx,
    path: &Path,
    a: &Value,
) -> Result<OpResult, FmtError> {
    if groups.is_empty() {
        return Err(FmtError::Args(
            "bus=frames: this file has no bus-logging (CAN/LIN frame) groups".into(),
        ));
    }
    let fr = frame_rows(f, groups, names, ctx, a, true)?;
    let out = ctx.out_path(&format!("{}-frames", model::stem(path)), "csv");
    formats::table::write_csv(&fr.head, &fr.rows, &out)?;
    Ok(OpResult {
        summary: json!({"to": "csv", "mode": "frames", "rows": fr.total, "columns": fr.head, "path": out}),
        outputs: vec![Output::file(out)],
        truncated: false,
    })
}

/// Render of a bus log without a DBC: frames per id (bar chart, busiest 40 ids).
pub(crate) fn render_overview(
    f: &Mf4File,
    groups: &[BusGroup],
    ctx: &Ctx,
    path: &Path,
    a: &Value,
) -> Result<OpResult, FmtError> {
    let mut counts: HashMap<(u32, bool), u64> = HashMap::new();
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for bg in groups {
        for_each_frame(f, bg, ctx, |fr| {
            *counts.entry((fr.id, fr.ext == Some(true))).or_default() += 1;
            lo = lo.min(fr.t);
            hi = hi.max(fr.t);
            Ok(true)
        })?;
    }
    if counts.is_empty() {
        return Err(FmtError::Args(
            "the bus-logging groups hold no frames".into(),
        ));
    }
    let mut v: Vec<((u32, bool), u64)> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let total_ids = v.len();
    v.truncate(40);
    v.sort_by_key(|(k, _)| *k);
    let dur = (hi - lo).max(f64::MIN_POSITIVE);
    let title = a
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "{}: frames per id ({} ids, {:.1} s; add `dbc` to chart decoded signals)",
                model::file_name(path),
                total_ids,
                hi - lo
            )
        });
    let spec = json!({
        "kind": "bar", "title": title, "x_label": "frame id", "y_label": "frames/s",
        "x": v.iter().map(|((id, ext), _)| id_hex(*id, Some(*ext))).collect::<Vec<_>>(),
        "series": [{"name": "frames/s", "values": v.iter().map(|(_, n)| *n as f64 / dur).collect::<Vec<_>>()}],
    });
    let svg = formats::render::chart_svg(&spec)?;
    let width = model::usize_arg(a, "width")
        .unwrap_or(1600)
        .clamp(200, 8000) as u32;
    let stem = format!("{}-bus", model::stem(path));
    let svg_p = ctx.out_path(&stem, "svg");
    std::fs::write(&svg_p, &svg)?;
    let png_p = ctx.out_path(&stem, "png");
    formats::render::svg_to_png(&svg, &png_p, width)?;
    Ok(OpResult {
        summary: json!({"mode": "bus_overview", "ids": total_ids, "charted_ids": v.len(), "duration_s": model::num(hi - lo),
                        "rates": v.iter().map(|((id, ext), n)| json!({"id": id_hex(*id, Some(*ext)), "frames": n})).collect::<Vec<_>>()}),
        outputs: vec![Output::file(png_p), Output::file(svg_p)],
        truncated: false,
    })
}
