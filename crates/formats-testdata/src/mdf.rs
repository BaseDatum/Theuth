//! ASAM MDF 3.x and 4.x through falcon_mdf.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use falcon_mdf::mdf3::Mdf3File;
use falcon_mdf::{Conversion, Mf4File, SignalValues};
use formats::{Ctx, FmtError};
use serde_json::{json, Map, Value};

use crate::bus::{self, BusGroup};
use crate::model::{self, MChan, MGroup, Meas, Series, Source};

pub(crate) enum File {
    V4(Box<Mf4File>),
    V3(Box<Mdf3File>),
}

/// Groups above this many samples get no time span in inspect (it would decode the whole master channel).
const INSPECT_TIMING_MAX_SAMPLES: u64 = 50_000_000;

pub(crate) struct Mdf {
    pub file: File,
    meas: Meas,
    /// (data group, channel group) per model group read from the file; groups past these are DBC-decoded.
    keys: Vec<(usize, usize)>,
    times: RefCell<HashMap<usize, Arc<Vec<f64>>>>,
    /// Bus-logging (CAN / LIN frame) groups.
    pub bus: Vec<BusGroup>,
    /// Signals decoded with `dbc`, one entry per decoded group: (times, values) per channel.
    virt: Vec<Vec<Series>>,
    decoded: Option<Value>,
}

fn ferr(e: falcon_mdf::Mf4Error) -> FmtError {
    FmtError::Parse(format!("mdf: {e}"))
}

/// MDF version from the identification block: 3xx or 4xx; None if this is not MDF.
pub(crate) fn id_version(head: &[u8]) -> Option<u16> {
    if head.len() < 64 || !(head.starts_with(b"MDF     ") || head.starts_with(b"UnFinMF ")) {
        return None;
    }
    let v = u16::from_le_bytes([head[28], head[29]]);
    if (200..500).contains(&v) {
        return Some(v);
    }
    // Some writers leave the numeric field 0; fall back to the text "4.10".
    let txt = std::str::from_utf8(&head[8..12]).ok()?;
    let (a, b) = txt.trim().split_once('.')?;
    Some(a.parse::<u16>().ok()? * 100 + b.trim().parse::<u16>().ok()?)
}

fn unique(names: &mut Vec<String>, n: String) -> String {
    let mut s = n.clone();
    let mut k = 2;
    while names.contains(&s) {
        s = format!("{n} ({k})");
        k += 1;
    }
    names.push(s.clone());
    s
}

impl Mdf {
    /// Open a file; with `args.dbc`, CAN frames of bus-logging groups are decoded into extra signal groups.
    pub(crate) fn open(path: &Path, args: &Value, ctx: &Ctx) -> Result<Self, FmtError> {
        let head = formats::read_head(path)?;
        let v = id_version(&head)
            .ok_or_else(|| FmtError::Parse("mdf: missing MDF identification block".into()))?;
        let mut names = Vec::new();
        let mut groups = Vec::new();
        let mut keys = Vec::new();
        let file = if v >= 400 {
            let f = Mf4File::open(path).map_err(ferr)?;
            for (d, dg) in f.data_groups().iter().enumerate() {
                for (c, cg) in dg.channel_groups.iter().enumerate() {
                    let base = if !cg.acquisition_name.is_empty() {
                        cg.acquisition_name.clone()
                    } else if let Some(s) = cg.source.as_ref().filter(|s| !s.name.is_empty()) {
                        s.name.clone()
                    } else {
                        format!("DG{d}.CG{c}")
                    };
                    groups.push(MGroup {
                        name: unique(&mut names, base),
                        channels: cg
                            .channels
                            .iter()
                            .map(|ch| MChan {
                                name: ch.name.clone(),
                                unit: ch.unit.clone(),
                                samples: cg.sample_count,
                                numeric: ch.is_numeric()
                                    && !ch.is_array()
                                    && ch.unreadable().is_none(),
                                is_master: ch.is_master(),
                            })
                            .collect(),
                    });
                    keys.push((d, c));
                }
            }
            File::V4(Box::new(f))
        } else {
            let f = Mdf3File::open(path).map_err(ferr)?;
            for (d, dg) in f.data_groups().iter().enumerate() {
                for (c, cg) in dg.channel_groups.iter().enumerate() {
                    let base = if cg.comment.trim().is_empty() {
                        format!("DG{d}.CG{c}")
                    } else {
                        cg.comment.trim().to_string()
                    };
                    groups.push(MGroup {
                        name: unique(&mut names, base),
                        channels: cg
                            .channels
                            .iter()
                            .map(|ch| MChan {
                                name: ch.name.clone(),
                                unit: ch.unit.clone(),
                                samples: u64::from(cg.cycle_count),
                                numeric: !matches!(ch.data_type, 7 | 8),
                                is_master: ch.is_time(),
                            })
                            .collect(),
                    });
                    keys.push((d, c));
                }
            }
            File::V3(Box::new(f))
        };
        let mut m = Mdf {
            file,
            meas: Meas { groups },
            keys,
            times: RefCell::new(HashMap::new()),
            bus: Vec::new(),
            virt: Vec::new(),
            decoded: None,
        };
        if let File::V4(f) = &m.file {
            m.bus = bus::detect(f, &m.keys);
            // Frame fields (ids, payload bytes, flags) are not signals: keep them out of default plots and tables.
            for bg in &m.bus {
                for ch in &mut m.meas.groups[bg.g].channels {
                    ch.numeric = false;
                }
            }
        }
        if let Some(dbc) = args.get("dbc").and_then(Value::as_str) {
            let File::V4(f) = &m.file else {
                return Err(FmtError::Args(
                    "dbc: MDF 3 files have no bus-logging groups".into(),
                ));
            };
            if m.bus.iter().all(|b| b.kind != bus::BusKind::Can) {
                return Err(FmtError::Args(
                    "dbc: this file has no CAN bus-logging groups to decode".into(),
                ));
            }
            let dec = bus::decode(f, &m.bus, Path::new(dbc), ctx)?;
            for (name, sigs) in dec.groups {
                m.meas.groups.push(MGroup {
                    name: unique(&mut names, name),
                    channels: sigs
                        .iter()
                        .map(|(n, u, t, _)| MChan {
                            name: n.clone(),
                            unit: u.clone(),
                            samples: t.len() as u64,
                            numeric: true,
                            is_master: false,
                        })
                        .collect(),
                });
                m.virt.push(
                    sigs.into_iter()
                        .map(|(_, _, t, v)| Series { t, v })
                        .collect(),
                );
            }
            m.decoded = Some(dec.summary);
        }
        Ok(m)
    }

    pub(crate) fn group_names(&self) -> Vec<String> {
        self.meas.groups.iter().map(|g| g.name.clone()).collect()
    }

    /// True when no channel outside the bus-logging groups is numeric (a pure bus log without `dbc`).
    pub(crate) fn bus_only(&self) -> bool {
        !self.bus.is_empty()
            && !self.meas.groups.iter().any(|g| {
                g.channels
                    .iter()
                    .any(|c| c.numeric && !c.is_master && c.samples > 0)
            })
    }

    fn time(&self, g: usize) -> Result<Arc<Vec<f64>>, FmtError> {
        if let Some(t) = self.times.borrow().get(&g) {
            return Ok(t.clone());
        }
        let (d, c) = self.keys[g];
        let t = match &self.file {
            File::V4(f) => {
                let cg = &f.data_groups()[d].channel_groups[c];
                match cg.channels.first() {
                    Some(ch) => f.channel_timestamps(ch).map_err(ferr)?,
                    None => Vec::new(),
                }
            }
            File::V3(f) => {
                let cg = &f.data_groups()[d].channel_groups[c];
                match cg.channels.iter().position(|ch| ch.is_time()) {
                    Some(i) => to_f64(f.channel_physical(d, c, i).map_err(ferr)?),
                    None => (0..cg.cycle_count).map(f64::from).collect(),
                }
            }
        };
        let t = Arc::new(t);
        self.times.borrow_mut().insert(g, t.clone());
        Ok(t)
    }

    pub(crate) fn inspect(&self, ctx: &Ctx) -> Result<(Value, bool), FmtError> {
        let mut out = Map::new();
        let mut truncated = false;
        let mut listed = 0usize;
        let mut groups = Vec::new();
        let mut t_lo = f64::INFINITY;
        let mut t_hi = f64::NEG_INFINITY;
        let mut total_channels = 0usize;
        for (gi, g) in self.meas.groups.iter().enumerate().take(self.keys.len()) {
            ctx.check_deadline()?;
            total_channels += g.channels.len();
            let (d, c) = self.keys[gi];
            let mut gj = Map::new();
            gj.insert("index".into(), json!(gi));
            gj.insert("name".into(), json!(g.name));
            gj.insert("data_group".into(), json!(d));
            gj.insert("channel_group".into(), json!(c));
            gj.insert(
                "samples".into(),
                json!(g.channels.first().map_or(0, |c| c.samples)),
            );
            if let Some(m) = g.channels.iter().find(|c| c.is_master) {
                gj.insert("master".into(), json!(m.name));
            }
            // Timing decodes the master channel; skip it for huge groups so inspect stays fast.
            let samples = g.channels.first().map_or(0, |c| c.samples);
            if samples > INSPECT_TIMING_MAX_SAMPLES {
                gj.insert(
                    "timing".into(),
                    json!(format!(
                        "skipped: {samples} samples; query with stats_only for the time span"
                    )),
                );
            } else {
                match self.time(gi) {
                    Ok(t) => {
                        if let (Some(a), Some(b)) = (t.first(), t.last()) {
                            t_lo = t_lo.min(*a);
                            t_hi = t_hi.max(*b);
                            gj.insert("t_start".into(), model::num(*a));
                            gj.insert("t_end".into(), model::num(*b));
                            if t.len() > 1 && b > a {
                                gj.insert(
                                    "rate_hz".into(),
                                    model::num((t.len() - 1) as f64 / (b - a)),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        gj.insert("timing".into(), json!(format!("unreadable: {e}")));
                    }
                }
            }
            let mut chans = Vec::new();
            match &self.file {
                File::V4(f) => {
                    let dg = &f.data_groups()[d];
                    let cg = &dg.channel_groups[c];
                    if !cg.comment.is_empty() {
                        gj.insert("comment".into(), json!(clip(&cg.comment, 300)));
                    }
                    if let Some(s) = &cg.source {
                        gj.insert("source".into(), json!({"name": s.name, "path": s.path, "bus": s.bus_type.as_ref().map(|b| format!("{b:?}"))}));
                    }
                    if cg.is_bus_event() {
                        gj.insert("bus_logging".into(), json!(true));
                    }
                    gj.insert("sorted".into(), json!(!dg.is_unsorted()));
                    for ch in &cg.channels {
                        listed += 1;
                        if listed > ctx.max_rows {
                            truncated = true;
                            continue;
                        }
                        let mut cj = Map::new();
                        cj.insert("name".into(), json!(ch.name));
                        if !ch.unit.is_empty() {
                            cj.insert("unit".into(), json!(ch.unit));
                        }
                        cj.insert("type".into(), json!(ch.value_kind().name()));
                        if ch.is_master() {
                            cj.insert("master".into(), json!(true));
                        }
                        if let Some(c) = conv(&ch.conversion) {
                            cj.insert("conversion".into(), c);
                        }
                        if let Some(shape) = ch.array_shape() {
                            cj.insert("array_shape".into(), json!(shape));
                        }
                        if let Some(r) = ch.unreadable() {
                            cj.insert("unreadable".into(), json!(r.detail()));
                        }
                        if !ch.comment.is_empty() {
                            cj.insert("comment".into(), json!(clip(&ch.comment, 200)));
                        }
                        chans.push(Value::Object(cj));
                    }
                }
                File::V3(f) => {
                    let cg = &f.data_groups()[d].channel_groups[c];
                    if !cg.comment.is_empty() {
                        gj.insert("comment".into(), json!(clip(&cg.comment, 300)));
                    }
                    for (i, ch) in cg.channels.iter().enumerate() {
                        listed += 1;
                        if listed > ctx.max_rows {
                            truncated = true;
                            continue;
                        }
                        let mut cj = Map::new();
                        cj.insert("name".into(), json!(ch.name));
                        if !ch.unit.is_empty() {
                            cj.insert("unit".into(), json!(ch.unit));
                        }
                        cj.insert("type".into(), json!(v3_type(ch.data_type, ch.bit_count)));
                        if ch.is_time() {
                            cj.insert("master".into(), json!(true));
                        }
                        if let Ok(cv) = f.channel_conversion(d, c, i) {
                            let s = format!("{cv:?}");
                            if s != "None" && !s.starts_with("Identity") {
                                let kind: String =
                                    s.chars().take_while(|ch| ch.is_alphanumeric()).collect();
                                cj.insert("conversion".into(), json!(kind));
                            }
                        }
                        if !ch.description.is_empty() {
                            cj.insert("comment".into(), json!(clip(&ch.description, 200)));
                        }
                        if ch.sampling_rate > 0.0 {
                            cj.insert("sampling_period_s".into(), json!(ch.sampling_rate));
                        }
                        chans.push(Value::Object(cj));
                    }
                }
            }
            gj.insert("channels".into(), Value::Array(chans));
            groups.push(Value::Object(gj));
        }
        match &self.file {
            File::V4(f) => {
                out.insert("format".into(), json!("mdf4"));
                out.insert("version".into(), json!(f.version().to_string()));
                out.insert("finalized".into(), json!(f.unfinalized().is_none()));
                out.insert(
                    "sorted".into(),
                    json!(f.data_groups().iter().all(|d| !d.is_unsorted())),
                );
                let mut h = Map::new();
                h.insert("start_time".into(), json!(f.start_time().to_iso8601()));
                if !f.comment().is_empty() {
                    h.insert("comment".into(), json!(clip(f.comment(), 2000)));
                }
                let props: Map<String, Value> = f
                    .metadata()
                    .properties()
                    .map(|(k, v)| (k.to_string(), json!(v)))
                    .collect();
                if !props.is_empty() {
                    h.insert("properties".into(), Value::Object(props));
                }
                let hist: Vec<Value> = f
                    .file_history()
                    .iter()
                    .take(20)
                    .map(|e| json!({"time": e.time.to_iso8601(), "tool": e.tool_id(), "vendor": e.tool_vendor(), "version": e.tool_version()}))
                    .collect();
                if !hist.is_empty() {
                    h.insert("history".into(), json!(hist));
                }
                out.insert("header".into(), Value::Object(h));
                let att: Vec<Value> = f
                    .attachments()
                    .iter()
                    .map(|a| {
                        json!({"file_name": a.file_name, "embedded": a.is_embedded, "compressed": a.is_compressed,
                               "size": a.original_size, "comment": clip(&a.comment, 200), "encrypted": a.is_encrypted()})
                    })
                    .collect();
                out.insert("attachments".into(), json!(att));
                let ev: Vec<Value> = f
                    .events()
                    .iter()
                    .take(ctx.max_rows)
                    .map(|e| json!({"name": e.name, "type": format!("{:?}", e.event_type), "position": model::num(e.position()), "comment": clip(&e.comment, 200)}))
                    .collect();
                if !ev.is_empty() {
                    out.insert("events".into(), json!(ev));
                }
                out.insert("file_size".into(), json!(f.file_size()));
            }
            File::V3(f) => {
                out.insert("format".into(), json!("mdf3"));
                out.insert("version".into(), json!(f.version()));
                let h = f.header();
                let mut hj = Map::new();
                hj.insert("date".into(), json!(h.date));
                hj.insert("time".into(), json!(h.time));
                if let Some(ns) = f.start_time_ns() {
                    hj.insert(
                        "start_time".into(),
                        json!(crate::tdms::timestamp_iso(ns as f64 / 1e9)),
                    );
                }
                for (k, v) in [
                    ("author", &h.author),
                    ("department", &h.department),
                    ("project", &h.project),
                    ("subject", &h.subject),
                ] {
                    if !v.is_empty() {
                        hj.insert(k.into(), json!(v));
                    }
                }
                if !f.comment().is_empty() {
                    hj.insert("comment".into(), json!(clip(f.comment(), 2000)));
                }
                if !f.program().is_empty() {
                    hj.insert("program".into(), json!(f.program()));
                }
                out.insert("header".into(), Value::Object(hj));
                out.insert(
                    "sorted".into(),
                    json!(f.data_groups().iter().all(|d| d.channel_groups.len() <= 1)),
                );
            }
        }
        out.insert(
            "counts".into(),
            json!({"groups": self.meas.groups.len(), "channels": total_channels,
                   "samples": self.meas.groups.iter().map(|g| g.channels.first().map_or(0, |c| c.samples)).sum::<u64>()}),
        );
        if t_lo.is_finite() {
            out.insert("time_span".into(), json!({"start": model::num(t_lo), "end": model::num(t_hi), "duration_s": model::num(t_hi - t_lo)}));
        }
        out.insert("groups".into(), Value::Array(groups));
        if let File::V4(f) = &self.file {
            if !self.bus.is_empty() {
                out.insert(
                    "bus_logging".into(),
                    bus::inspect(f, &self.bus, &self.group_names(), ctx)?,
                );
            }
        }
        if let Some(d) = &self.decoded {
            out.insert("decoded".into(), d.clone());
        }
        Ok((Value::Object(out), truncated))
    }
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.len() <= n {
        return s.to_string();
    }
    let mut e = n;
    while !s.is_char_boundary(e) {
        e -= 1;
    }
    format!("{}…", &s[..e])
}

fn v3_type(t: u16, bits: u16) -> String {
    let k = match t {
        0 | 9 | 13 => "uint",
        1 | 10 | 14 => "int",
        2 | 3 | 11 | 12 | 15 | 16 => "float",
        7 => "string",
        8 => "bytes",
        _ => "unknown",
    };
    format!("{k}{bits}")
}

fn conv(c: &Conversion) -> Option<Value> {
    Some(match c {
        Conversion::None => return None,
        Conversion::Linear { offset, factor } if *offset == 0.0 && *factor == 1.0 => return None,
        Conversion::Linear { offset, factor } => {
            json!({"kind": "linear", "factor": factor, "offset": offset})
        }
        Conversion::Rational { coefficients } => {
            json!({"kind": "rational", "coefficients": coefficients})
        }
        Conversion::Algebraic { formula, .. } => json!({"kind": "algebraic", "formula": formula}),
        Conversion::TableInterpolated { keys, .. } => {
            json!({"kind": "table_interpolated", "entries": keys.len()})
        }
        Conversion::TableLookup { keys, .. } => {
            json!({"kind": "table_lookup", "entries": keys.len()})
        }
        Conversion::RangeTable { lower, .. } => {
            json!({"kind": "range_table", "entries": lower.len()})
        }
        Conversion::ValueToText { keys, entries, .. } => {
            let map: Map<String, Value> = keys
                .iter()
                .zip(entries)
                .take(32)
                .map(|(k, e)| {
                    let key = if k.fract() == 0.0 && k.abs() < 1e15 {
                        format!("{}", *k as i64)
                    } else {
                        k.to_string()
                    };
                    (
                        key,
                        json!(match e {
                            falcon_mdf::TableEntry::Text(t) => t.clone(),
                            _ => "<nested>".into(),
                        }),
                    )
                })
                .collect();
            json!({"kind": "value_to_text", "entries": keys.len(), "map": map})
        }
        Conversion::RangeToText { lower, .. } => {
            json!({"kind": "range_to_text", "entries": lower.len()})
        }
        Conversion::TextToValue { keys, .. } => {
            json!({"kind": "text_to_value", "entries": keys.len()})
        }
        Conversion::TextToText { keys, .. } => {
            json!({"kind": "text_to_text", "entries": keys.len()})
        }
        Conversion::Bitfield { masks, .. } => json!({"kind": "bitfield", "masks": masks.len()}),
        Conversion::Unsupported { reason, .. } => json!({"kind": "unsupported", "reason": reason}),
        _ => json!({"kind": "other"}),
    })
}

fn to_f64(v: SignalValues) -> Vec<f64> {
    v.to_f64()
}

impl Source for Mdf {
    fn meas(&self) -> &Meas {
        &self.meas
    }

    fn series(
        &self,
        ctx: &Ctx,
        g: usize,
        c: usize,
        max_points: Option<usize>,
    ) -> Result<Series, FmtError> {
        ctx.check_deadline()?;
        if let Some(vg) = g.checked_sub(self.keys.len()) {
            let src = &self.virt[vg][c];
            let mut s = Series {
                t: src.t.clone(),
                v: src.v.clone(),
            };
            if let Some(m) = max_points.filter(|m| s.v.len() > *m) {
                let step = s.v.len().div_ceil(m);
                s = Series {
                    t: Arc::new(s.t.iter().step_by(step).copied().collect()),
                    v: s.v.into_iter().step_by(step).collect(),
                };
            }
            return Ok(s);
        }
        let t = self.time(g)?;
        let (d, cg) = self.keys[g];
        let mut v = match &self.file {
            File::V4(f) => {
                let ch = &f.data_groups()[d].channel_groups[cg].channels[c];
                let sig = f.signal(ch).map_err(ferr)?;
                let phys = sig.values().map_err(ferr)?;
                // Text conversions (value→text) give strings; plot and summarise the raw numbers instead.
                if phys.kind().is_numeric() {
                    phys.to_f64()
                } else {
                    sig.raw_values().map_err(ferr)?.to_f64()
                }
            }
            File::V3(f) => {
                let phys = f.channel_physical(d, cg, c).map_err(ferr)?;
                if phys.kind().is_numeric() {
                    phys.to_f64()
                } else {
                    f.channel_values(d, cg, c).map_err(ferr)?.to_f64()
                }
            }
        };
        let mut t = t;
        if v.len() != t.len() {
            let n = v.len().min(t.len());
            v.truncate(n);
            t = Arc::new(t[..n].to_vec());
        }
        if let Some(m) = max_points.filter(|m| v.len() > *m) {
            let step = v.len().div_ceil(m);
            let tt: Vec<f64> = t.iter().step_by(step).copied().collect();
            v = v.into_iter().step_by(step).collect();
            t = Arc::new(tt);
        }
        Ok(Series { t, v })
    }

    fn time_label(&self, _g: usize, _c: usize) -> String {
        "time (s)".into()
    }
}
