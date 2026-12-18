//! A measurement file seen as groups of channels with time bases, and the ops (query, render, convert, diff) shared by
//! MDF and TDMS on top of it.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{json, Map, Value};

use crate::plot::{self, Panel, Trace};

/// Rows past which query/convert refuse to align without `resample` or a time slice.
const MAX_ALIGNED_ROWS: usize = 5_000_000;
/// Samples loaded per channel for plotting before decimation by stride.
const PLOT_POINTS: usize = 2_000_000;

pub(crate) struct Meas {
    pub groups: Vec<MGroup>,
}

pub(crate) struct MGroup {
    pub name: String,
    pub channels: Vec<MChan>,
}

pub(crate) struct MChan {
    pub name: String,
    pub unit: String,
    pub samples: u64,
    /// Decodes to one number per sample.
    pub numeric: bool,
    /// The group's time/master channel.
    pub is_master: bool,
}

/// One channel's samples against its time base.
pub(crate) struct Series {
    pub t: Arc<Vec<f64>>,
    pub v: Vec<f64>,
}

pub(crate) trait Source {
    fn meas(&self) -> &Meas;
    /// Numeric samples of channel `c` of group `g`; `max_points` decimates by stride.
    fn series(
        &self,
        ctx: &Ctx,
        g: usize,
        c: usize,
        max_points: Option<usize>,
    ) -> Result<Series, FmtError>;
    /// Label of the time axis ("time (s)" or "sample").
    fn time_label(&self, g: usize, c: usize) -> String;
}

/// A selected channel.
#[derive(Clone)]
pub(crate) struct Sel {
    pub g: usize,
    pub c: usize,
    pub key: String,
    pub name: String,
    pub unit: String,
}

// ---------- arg helpers ----------

pub(crate) fn f64_arg(a: &Value, k: &str) -> Option<f64> {
    a.get(k).and_then(Value::as_f64)
}

pub(crate) fn usize_arg(a: &Value, k: &str) -> Option<usize> {
    a.get(k).and_then(Value::as_u64).map(|v| v as usize)
}

fn str_list(a: &Value, k: &str) -> Vec<String> {
    match a.get(k) {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(v)) => v
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn selection_schema() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(
        "channels".into(),
        json!({"type": "array", "items": {"type": "string"},
               "description": "Channel names, or \"group/channel\" to disambiguate. Exact match first, else case-insensitive."}),
    );
    m.insert(
        "pattern".into(),
        json!({"type": "string", "description": "Regex matched against \"group/channel\" (case-insensitive), e.g. \"speed|temp\". Combined with `channels` as a union."}),
    );
    m.insert("group".into(), json!({"type": ["string", "integer"], "description": "Restrict to one group (name or 0-based index)."}));
    m.insert("t_start".into(), json!({"type": "number", "description": "Keep samples with time >= t_start (time-axis units, usually s)."}));
    m.insert(
        "t_end".into(),
        json!({"type": "number", "description": "Keep samples with time <= t_end."}),
    );
    m
}

/// Channels selected by `channels` / `pattern` / `group`; `default_n` numeric non-master channels when neither is given.
pub(crate) fn select(m: &Meas, a: &Value, default_n: usize) -> Result<Vec<Sel>, FmtError> {
    let group_ok = |gi: usize| -> bool {
        match a.get("group") {
            Some(Value::Number(n)) => n.as_u64() == Some(gi as u64),
            Some(Value::String(s)) => {
                m.groups[gi].name == *s || m.groups[gi].name.eq_ignore_ascii_case(s)
            }
            _ => true,
        }
    };
    if let Some(Value::String(s)) = a.get("group") {
        if !m.groups.iter().any(|g| g.name.eq_ignore_ascii_case(s)) {
            return Err(FmtError::Args(format!(
                "no group {s:?}; groups: {}",
                names(m.groups.iter().map(|g| g.name.as_str()))
            )));
        }
    }
    let mk = |gi: usize, ci: usize| {
        let g = &m.groups[gi];
        let c = &g.channels[ci];
        Sel {
            g: gi,
            c: ci,
            key: format!("{}/{}", g.name, c.name),
            name: c.name.clone(),
            unit: c.unit.clone(),
        }
    };
    let wanted = str_list(a, "channels");
    let pattern = a
        .get("pattern")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let mut out: Vec<Sel> = Vec::new();
    let push = |out: &mut Vec<Sel>, s: Sel| {
        if !out.iter().any(|o| o.g == s.g && o.c == s.c) {
            out.push(s);
        }
    };
    let all = || {
        m.groups
            .iter()
            .enumerate()
            .filter(|(gi, _)| group_ok(*gi))
            .flat_map(|(gi, g)| {
                g.channels
                    .iter()
                    .enumerate()
                    .map(move |(ci, c)| (gi, ci, g, c))
            })
    };
    for w in &wanted {
        let exact: Vec<_> = all()
            .filter(|(_, _, g, c)| c.name == *w || format!("{}/{}", g.name, c.name) == *w)
            .collect();
        let hits = if exact.is_empty() {
            all()
                .filter(|(_, _, g, c)| {
                    c.name.eq_ignore_ascii_case(w)
                        || format!("{}/{}", g.name, c.name).eq_ignore_ascii_case(w)
                })
                .collect()
        } else {
            exact
        };
        if hits.is_empty() {
            let mut known: Vec<&str> = all().map(|(_, _, _, c)| c.name.as_str()).collect();
            known.truncate(60);
            return Err(FmtError::Args(format!(
                "no channel {w:?}; channels include: {}",
                known.join(", ")
            )));
        }
        for (gi, ci, _, _) in hits {
            push(&mut out, mk(gi, ci));
        }
    }
    if let Some(p) = pattern {
        let re = regex::RegexBuilder::new(p)
            .case_insensitive(true)
            .build()
            .map_err(|e| FmtError::Args(format!("pattern: {e}")))?;
        for (gi, ci, g, c) in all() {
            if re.is_match(&format!("{}/{}", g.name, c.name)) {
                push(&mut out, mk(gi, ci));
            }
        }
        if out.is_empty() {
            return Err(FmtError::Args(format!("pattern {p:?} matched no channel")));
        }
    }
    if wanted.is_empty() && pattern.is_none() {
        for (gi, ci, _, c) in all() {
            if c.numeric && !c.is_master && c.samples > 0 && out.len() < default_n {
                push(&mut out, mk(gi, ci));
            }
        }
        if out.is_empty() {
            return Err(FmtError::Args(
                "the file has no numeric channels with samples".into(),
            ));
        }
    }
    let bad: Vec<&str> = out
        .iter()
        .filter(|s| !m.groups[s.g].channels[s.c].numeric)
        .map(|s| s.key.as_str())
        .collect();
    if !bad.is_empty() && bad.len() == out.len() {
        return Err(FmtError::Args(format!(
            "selected channels are not numeric: {}",
            bad.join(", ")
        )));
    }
    out.retain(|s| m.groups[s.g].channels[s.c].numeric);
    Ok(out)
}

fn names<'a>(it: impl Iterator<Item = &'a str>) -> String {
    let v: Vec<&str> = it.take(40).collect();
    v.join(", ")
}

/// Samples with `t` in `[t_start, t_end]`.
pub(crate) fn slice(s: Series, a: &Value) -> Series {
    let (lo, hi) = (
        f64_arg(a, "t_start").unwrap_or(f64::NEG_INFINITY),
        f64_arg(a, "t_end").unwrap_or(f64::INFINITY),
    );
    if lo == f64::NEG_INFINITY && hi == f64::INFINITY {
        return s;
    }
    let (mut t, mut v) = (Vec::new(), Vec::new());
    for (tt, vv) in s.t.iter().zip(&s.v) {
        if *tt >= lo && *tt <= hi {
            t.push(*tt);
            v.push(*vv);
        }
    }
    Series { t: Arc::new(t), v }
}

// ---------- stats ----------

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stats {
    pub count: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub std: f64,
    pub t_start: f64,
    pub t_end: f64,
}

pub(crate) fn stats(s: &Series) -> Stats {
    let mut n = 0usize;
    let (mut min, mut max, mut mean, mut m2) = (f64::INFINITY, f64::NEG_INFINITY, 0.0, 0.0);
    for v in s.v.iter().copied().filter(|v| v.is_finite()) {
        n += 1;
        min = min.min(v);
        max = max.max(v);
        let d = v - mean;
        mean += d / n as f64;
        m2 += d * (v - mean);
    }
    let (t_start, t_end) = (
        s.t.first().copied().unwrap_or(f64::NAN),
        s.t.last().copied().unwrap_or(f64::NAN),
    );
    if n == 0 {
        return Stats {
            count: 0,
            min: f64::NAN,
            max: f64::NAN,
            mean: f64::NAN,
            std: f64::NAN,
            t_start,
            t_end,
        };
    }
    Stats {
        count: n,
        min,
        max,
        mean,
        std: (m2 / n as f64).sqrt(),
        t_start,
        t_end,
    }
}

pub(crate) fn num(v: f64) -> Value {
    if v.is_finite() {
        // Trim float noise for the agent while keeping 9 significant digits.
        let r: f64 = format!("{v:.9e}").parse().unwrap_or(v);
        json!(r)
    } else {
        Value::Null
    }
}

fn stats_json(s: &Stats) -> Value {
    let rate = if s.count > 1 && s.t_end > s.t_start {
        num((s.count - 1) as f64 / (s.t_end - s.t_start))
    } else {
        Value::Null
    };
    json!({"count": s.count, "min": num(s.min), "max": num(s.max), "mean": num(s.mean), "std": num(s.std),
           "t_start": num(s.t_start), "t_end": num(s.t_end), "rate_hz": rate})
}

// ---------- alignment ----------

/// Values of `s` at `grid` times: linear interpolation, or the previous sample (`hold`). Outside the series: NaN.
fn interp(s: &Series, grid: &[f64], hold: bool) -> Vec<f64> {
    let (t, v) = (&s.t, &s.v);
    let mut out = Vec::with_capacity(grid.len());
    let mut j = 0usize;
    for &g in grid {
        if t.is_empty() || g < t[0] || g > t[t.len() - 1] {
            out.push(f64::NAN);
            continue;
        }
        while j + 1 < t.len() && t[j + 1] <= g {
            j += 1;
        }
        if t[j] == g || hold || j + 1 >= t.len() {
            out.push(v[j]);
        } else {
            let (t0, t1) = (t[j], t[j + 1]);
            let w = if t1 > t0 { (g - t0) / (t1 - t0) } else { 0.0 };
            out.push(v[j] + (v[j + 1] - v[j]) * w);
        }
    }
    out
}

/// A table of `time` plus one column per series. Shares the time base when every series has the same one; else
/// resamples onto a uniform grid (`resample` points) or onto the densest series' time base.
pub(crate) struct Aligned {
    pub time: Vec<f64>,
    pub cols: Vec<Vec<f64>>,
    pub method: String,
}

pub(crate) fn align(series: &[Series], a: &Value) -> Result<Aligned, FmtError> {
    let hold = a.get("interp").and_then(Value::as_str) == Some("previous");
    if let Some(n) = usize_arg(a, "resample") {
        if !(2..=MAX_ALIGNED_ROWS).contains(&n) {
            return Err(FmtError::Args(format!(
                "resample must be between 2 and {MAX_ALIGNED_ROWS}"
            )));
        }
        let lo = series
            .iter()
            .filter_map(|s| s.t.first())
            .copied()
            .fold(f64::INFINITY, f64::min);
        let hi = series
            .iter()
            .filter_map(|s| s.t.last())
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        if !lo.is_finite() || !hi.is_finite() {
            return Ok(Aligned {
                time: Vec::new(),
                cols: vec![Vec::new(); series.len()],
                method: "empty".into(),
            });
        }
        let grid: Vec<f64> = (0..n)
            .map(|i| lo + (hi - lo) * i as f64 / (n - 1) as f64)
            .collect();
        let cols = series.iter().map(|s| interp(s, &grid, hold)).collect();
        return Ok(Aligned {
            time: grid,
            cols,
            method: format!(
                "resampled to {n} points ({})",
                if hold { "previous" } else { "linear" }
            ),
        });
    }
    let first = &series[0].t;
    if series
        .iter()
        .all(|s| Arc::ptr_eq(&s.t, first) || *s.t == **first)
    {
        if first.len() > MAX_ALIGNED_ROWS {
            return Err(FmtError::TooLarge(format!(
                "{} rows; pass resample or t_start/t_end",
                first.len()
            )));
        }
        return Ok(Aligned {
            time: (**first).clone(),
            cols: series.iter().map(|s| s.v.clone()).collect(),
            method: "shared time base".into(),
        });
    }
    let densest = series.iter().max_by_key(|s| s.t.len()).unwrap();
    if densest.t.len() > MAX_ALIGNED_ROWS {
        return Err(FmtError::TooLarge(format!(
            "{} rows; pass resample or t_start/t_end",
            densest.t.len()
        )));
    }
    let grid = (*densest.t).clone();
    let cols = series.iter().map(|s| interp(s, &grid, hold)).collect();
    Ok(Aligned {
        time: grid,
        cols,
        method: format!(
            "aligned to the densest time base ({})",
            if hold { "previous" } else { "linear" }
        ),
    })
}

pub(crate) fn cell(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        String::new()
    }
}

fn header(sel: &[Sel], time_label: &str) -> Vec<String> {
    let mut h = vec![time_label.to_string()];
    let dup = |n: &str| sel.iter().filter(|s| s.name == n).count() > 1;
    for s in sel {
        let base = if dup(&s.name) {
            s.key.clone()
        } else {
            s.name.clone()
        };
        h.push(if s.unit.is_empty() {
            base
        } else {
            format!("{base} [{}]", s.unit)
        });
    }
    h
}

fn load(
    src: &dyn Source,
    ctx: &Ctx,
    sel: &[Sel],
    a: &Value,
    max_points: Option<usize>,
) -> Result<Vec<Series>, FmtError> {
    sel.iter()
        .map(|s| {
            ctx.check_deadline()?;
            Ok(slice(src.series(ctx, s.g, s.c, max_points)?, a))
        })
        .collect()
}

fn time_axis(src: &dyn Source, sel: &[Sel]) -> String {
    sel.first()
        .map(|s| src.time_label(s.g, s.c))
        .unwrap_or_else(|| "time (s)".into())
}

// ---------- query ----------

pub(crate) fn query_schema() -> Value {
    let mut p = selection_schema();
    p.insert("resample".into(), json!({"type": "integer", "minimum": 2, "description": "Resample all selected channels onto N evenly spaced times spanning the selection."}));
    p.insert("interp".into(), json!({"type": "string", "enum": ["linear", "previous"], "default": "linear", "description": "How to fill values between samples when aligning channels with different time bases."}));
    p.insert("stats_only".into(), json!({"type": "boolean", "default": false, "description": "Return only per-channel stats (min/max/mean/std/count/time span/rate), no rows."}));
    p.insert("csv".into(), json!({"type": "boolean", "description": "Force (true) or suppress (false) the CSV output; default writes it when there are more than 20 rows."}));
    json!({"type": "object", "description": "Select channels and a time slice; returns per-channel stats and time-aligned rows (CSV for the full table). With no selection, the first 20 numeric channels.", "properties": p})
}

pub(crate) fn query(
    src: &dyn Source,
    ctx: &Ctx,
    path: &Path,
    a: &Value,
) -> Result<OpResult, FmtError> {
    let sel = select(src.meas(), a, 20)?;
    let series = load(src, ctx, &sel, a, None)?;
    let mut chans = Vec::new();
    for (s, se) in sel.iter().zip(&series) {
        chans.push(json!({"channel": s.key, "unit": s.unit, "stats": stats_json(&stats(se))}));
    }
    let mut summary = json!({"channels": chans});
    let mut res = OpResult::default();
    if a.get("stats_only").and_then(Value::as_bool) != Some(true) {
        let al = align(&series, a)?;
        let head = header(&sel, &time_axis(src, &sel));
        let n = al.time.len();
        let row = |i: usize| -> Vec<String> {
            let mut r = vec![cell(al.time[i])];
            r.extend(al.cols.iter().map(|c| cell(c[i])));
            r
        };
        let shown = n.min(ctx.max_rows);
        let rows: Vec<Value> = (0..shown)
            .map(|i| {
                let mut r = vec![num(al.time[i])];
                r.extend(al.cols.iter().map(|c| num(c[i])));
                Value::Array(r)
            })
            .collect();
        res.truncated = shown < n;
        summary["columns"] = json!(head);
        summary["row_count"] = json!(n);
        summary["alignment"] = json!(al.method);
        summary["rows"] = Value::Array(rows);
        let want_csv = a.get("csv").and_then(Value::as_bool).unwrap_or(n > 20);
        if want_csv && n > 0 {
            let out = ctx.out_path(&format!("{}-query", stem(path)), "csv");
            let all: Vec<Vec<String>> = (0..n).map(row).collect();
            formats::table::write_csv(&head, &all, &out)?;
            res.outputs.push(Output::file(out));
        }
    }
    res.summary = summary;
    Ok(res)
}

pub(crate) fn stem(p: &Path) -> String {
    p.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("data")
        .to_string()
}

// ---------- render ----------

pub(crate) fn render_schema() -> Value {
    let mut p = selection_schema();
    p.insert("layout".into(), json!({"type": "string", "enum": ["auto", "stacked", "overlay"], "default": "auto",
        "description": "auto: one panel per unit (channels sharing a unit overlay); stacked: one panel per channel; overlay: everything in one panel."}));
    p.insert("width".into(), json!({"type": "integer", "default": 1600, "minimum": 200, "maximum": 8000, "description": "PNG width in pixels."}));
    p.insert(
        "title".into(),
        json!({"type": "string", "description": "Chart title (default: the file name)."}),
    );
    json!({"type": "object", "description": "Line charts of channels over time (PNG + SVG). With no selection, the first 8 numeric channels.", "properties": p})
}

fn panels<'a>(sel: &[Sel], series: &'a [Series], layout: &str) -> Vec<Panel<'a>> {
    let mut out: Vec<Panel<'a>> = Vec::new();
    let mut by_unit: BTreeMap<String, usize> = BTreeMap::new();
    for (i, (s, se)) in sel.iter().zip(series).enumerate() {
        let tr = Trace {
            label: s.name.clone(),
            t: &se.t,
            v: &se.v,
            color: i,
            dashed: false,
        };
        let slot = match layout {
            "overlay" => (!out.is_empty()).then_some(0),
            "stacked" => None,
            // Unitless channels share nothing: each gets its own panel.
            _ => by_unit.get(&s.unit).copied().filter(|_| !s.unit.is_empty()),
        };
        match slot {
            Some(k) => {
                out[k].traces.push(tr);
                if layout == "overlay" && out[k].unit != s.unit {
                    out[k].unit = "mixed units".into();
                }
            }
            None => {
                by_unit.insert(s.unit.clone(), out.len());
                let unit = if s.unit.is_empty() && layout != "overlay" {
                    s.name.clone()
                } else if layout == "stacked" {
                    format!("{} [{}]", s.name, s.unit)
                } else {
                    s.unit.clone()
                };
                out.push(Panel {
                    unit,
                    traces: vec![tr],
                    y: None,
                    x: None,
                });
            }
        }
    }
    out
}

fn write_plot(ctx: &Ctx, stem: &str, svg: &str, width: u32) -> Result<Vec<Output>, FmtError> {
    let svg_p = ctx.out_path(stem, "svg");
    std::fs::write(&svg_p, svg)?;
    let png_p = ctx.out_path(stem, "png");
    formats::render::svg_to_png(svg, &png_p, width)?;
    Ok(vec![Output::file(png_p), Output::file(svg_p)])
}

pub(crate) fn render(
    src: &dyn Source,
    ctx: &Ctx,
    path: &Path,
    a: &Value,
) -> Result<OpResult, FmtError> {
    let sel = select(src.meas(), a, 8)?;
    if sel.len() > 24 {
        return Err(FmtError::Args(format!(
            "{} channels selected; plot at most 24",
            sel.len()
        )));
    }
    let series = load(src, ctx, &sel, a, Some(PLOT_POINTS))?;
    let layout = a.get("layout").and_then(Value::as_str).unwrap_or("auto");
    let ps = panels(&sel, &series, layout);
    let title = a
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| file_name(path));
    let svg = plot::plot_svg(&title, &time_axis(src, &sel), &ps);
    let width = usize_arg(a, "width").unwrap_or(1600).clamp(200, 8000) as u32;
    let outputs = write_plot(ctx, &format!("{}-chart", stem(path)), &svg, width)?;
    let chans: Vec<Value> = sel
        .iter()
        .zip(&series)
        .map(|(s, se)| {
            let st = stats(se);
            json!({"channel": s.key, "unit": s.unit, "samples": se.v.len(), "min": num(st.min), "max": num(st.max)})
        })
        .collect();
    Ok(OpResult {
        summary: json!({"panels": ps.len(), "layout": layout, "channels": chans}),
        outputs,
        truncated: false,
    })
}

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

// ---------- convert ----------

pub(crate) fn convert_schema() -> Value {
    let mut p = selection_schema();
    p.insert("resample".into(), json!({"type": "integer", "minimum": 2, "description": "Resample the selection onto N evenly spaced times (one merged table)."}));
    p.insert(
        "interp".into(),
        json!({"type": "string", "enum": ["linear", "previous"], "default": "linear"}),
    );
    json!({"type": "object", "description": "Export samples to CSV or Parquet. With no channel selection and no resample: one table per group (time + every numeric channel). With a selection: one merged, time-aligned table.", "properties": p})
}

/// One table: column names and nullable float columns.
struct Table {
    name: String,
    head: Vec<String>,
    cols: Vec<Vec<f64>>,
}

pub(crate) fn convert(
    src: &dyn Source,
    ctx: &Ctx,
    path: &Path,
    to: &str,
    a: &Value,
) -> Result<OpResult, FmtError> {
    if !matches!(to, "csv" | "parquet") {
        return Err(FmtError::Unsupported(format!(
            "convert to {to:?}: csv or parquet"
        )));
    }
    let m = src.meas();
    let merged =
        a.get("channels").is_some() || a.get("pattern").is_some() || a.get("resample").is_some();
    let mut tables = Vec::new();
    let mut skipped = Vec::new();
    if merged {
        let sel = select(m, a, usize::MAX)?;
        let series = load(src, ctx, &sel, a, None)?;
        let al = align(&series, a)?;
        let mut cols = vec![al.time];
        cols.extend(al.cols);
        tables.push(Table {
            name: stem(path),
            head: header(&sel, &time_axis(src, &sel)),
            cols,
        });
    } else {
        for (gi, g) in m.groups.iter().enumerate() {
            let sel: Vec<Sel> = g
                .channels
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    if !c.numeric && c.samples > 0 {
                        skipped.push(format!("{}/{}", g.name, c.name));
                    }
                    c.numeric && !c.is_master && c.samples > 0
                })
                .map(|(ci, c)| Sel {
                    g: gi,
                    c: ci,
                    key: format!("{}/{}", g.name, c.name),
                    name: c.name.clone(),
                    unit: c.unit.clone(),
                })
                .collect();
            if sel.is_empty() {
                continue;
            }
            let series = load(src, ctx, &sel, a, None)?;
            tables.push(group_table(
                &g.name,
                &sel,
                &series,
                &src.time_label(gi, sel[0].c),
            ));
        }
    }
    let mut res = OpResult::default();
    let mut list = Vec::new();
    for t in &tables {
        ctx.check_deadline()?;
        let rows = t.cols.iter().map(Vec::len).max().unwrap_or(0);
        let s = if tables.len() == 1 {
            stem(path)
        } else {
            format!("{}-{}", stem(path), t.name)
        };
        let out = ctx.out_path(&s, to);
        if to == "csv" {
            let all: Vec<Vec<String>> = (0..rows)
                .map(|i| {
                    t.cols
                        .iter()
                        .map(|c| c.get(i).map_or(String::new(), |v| cell(*v)))
                        .collect()
                })
                .collect();
            formats::table::write_csv(&t.head, &all, &out)?;
        } else {
            write_parquet(&t.head, &t.cols, &out)?;
        }
        list.push(json!({"table": t.name, "path": out, "rows": rows, "columns": t.head}));
        res.outputs
            .push(Output::file(out).with_role(t.name.clone()));
    }
    res.summary = json!({"to": to, "tables": list, "skipped_non_numeric": skipped});
    Ok(res)
}

/// A group's channels as columns; channels sharing a time base share one time column.
fn group_table(name: &str, sel: &[Sel], series: &[Series], time_label: &str) -> Table {
    let mut head = Vec::new();
    let mut cols: Vec<Vec<f64>> = Vec::new();
    let mut times: Vec<(Arc<Vec<f64>>, usize)> = Vec::new();
    let single = series
        .iter()
        .all(|s| Arc::ptr_eq(&s.t, &series[0].t) || *s.t == *series[0].t);
    for (s, se) in sel.iter().zip(series) {
        if !times
            .iter()
            .any(|(t, _)| Arc::ptr_eq(t, &se.t) || **t == *se.t)
        {
            head.push(if single {
                time_label.to_string()
            } else {
                format!("{} {}", s.name, time_label)
            });
            cols.push((*se.t).clone());
            times.push((se.t.clone(), cols.len() - 1));
        }
        head.push(if s.unit.is_empty() {
            s.name.clone()
        } else {
            format!("{} [{}]", s.name, s.unit)
        });
        cols.push(se.v.clone());
    }
    Table {
        name: name.to_string(),
        head,
        cols,
    }
}

fn write_parquet(head: &[String], cols: &[Vec<f64>], out: &Path) -> Result<(), FmtError> {
    use arrow_array::{ArrayRef, Float64Array, RecordBatch};
    use arrow_schema::{DataType, Field, Schema};
    use parquet::arrow::ArrowWriter;
    use parquet::basic::Compression;
    use parquet::file::properties::WriterProperties;

    let rows = cols.iter().map(Vec::len).max().unwrap_or(0);
    let mut seen = std::collections::HashSet::new();
    let fields: Vec<Field> = head
        .iter()
        .map(|h| {
            let mut n = h.clone();
            let mut k = 2;
            while !seen.insert(n.clone()) {
                n = format!("{h}_{k}");
                k += 1;
            }
            Field::new(n, DataType::Float64, true)
        })
        .collect();
    let schema = Arc::new(Schema::new(fields));
    let arrays: Vec<ArrayRef> = cols
        .iter()
        .map(|c| {
            Arc::new(Float64Array::from_iter(
                (0..rows).map(|i| c.get(i).copied().filter(|v| !v.is_nan())),
            )) as ArrayRef
        })
        .collect();
    let batch = RecordBatch::try_new(schema.clone(), arrays)
        .map_err(|e| FmtError::Other(format!("arrow: {e}")))?;
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let f = std::fs::File::create(out)?;
    let mut w = ArrowWriter::try_new(f, schema, Some(props))
        .map_err(|e| FmtError::Other(format!("parquet: {e}")))?;
    w.write(&batch)
        .map_err(|e| FmtError::Other(format!("parquet: {e}")))?;
    w.close()
        .map_err(|e| FmtError::Other(format!("parquet: {e}")))?;
    Ok(())
}

// ---------- diff ----------

pub(crate) fn diff_schema() -> Value {
    json!({"type": "object", "description": "Compare two measurement files: channels added/removed/unit-changed, stats deltas per common channel, and before/after charts of the changed channels on one shared time axis (plus an overlay).",
    "properties": {
        "channels": {"type": "array", "items": {"type": "string"}, "description": "Channels to chart (default: up to 6 common channels whose stats changed most)."},
        "rel_tol": {"type": "number", "default": 1e-6, "description": "Relative tolerance below which a stat counts as unchanged."},
        "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
    }})
}

fn index(m: &Meas) -> BTreeMap<String, (usize, usize)> {
    // Key by channel name when unique in the file, else by group/name.
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for g in &m.groups {
        for c in &g.channels {
            *count.entry(c.name.as_str()).or_default() += 1;
        }
    }
    let mut out = BTreeMap::new();
    for (gi, g) in m.groups.iter().enumerate() {
        for (ci, c) in g.channels.iter().enumerate() {
            if c.is_master {
                continue;
            }
            let k = if count[c.name.as_str()] == 1 {
                c.name.clone()
            } else {
                format!("{}/{}", g.name, c.name)
            };
            out.insert(k, (gi, ci));
        }
    }
    out
}

pub(crate) fn diff(
    sa: &dyn Source,
    sb: &dyn Source,
    ctx: &Ctx,
    pa: &Path,
    pb: &Path,
    a: &Value,
) -> Result<OpResult, FmtError> {
    let (ma, mb) = (sa.meas(), sb.meas());
    let (ia, ib) = (index(ma), index(mb));
    let tol = f64_arg(a, "rel_tol").unwrap_or(1e-6);
    let added: Vec<&String> = ib.keys().filter(|k| !ia.contains_key(*k)).collect();
    let removed: Vec<&String> = ia.keys().filter(|k| !ib.contains_key(*k)).collect();
    let groups_a: Vec<&str> = ma.groups.iter().map(|g| g.name.as_str()).collect();
    let groups_b: Vec<&str> = mb.groups.iter().map(|g| g.name.as_str()).collect();
    let mut changed = Vec::new();
    let mut unchanged = 0usize;
    let mut scored: Vec<(f64, String)> = Vec::new();
    let mut loaded: BTreeMap<String, (Series, Series)> = BTreeMap::new();
    for (k, &(ga, ca)) in &ia {
        let Some(&(gb, cb)) = ib.get(k) else { continue };
        ctx.check_deadline()?;
        let (ca_, cb_) = (&ma.groups[ga].channels[ca], &mb.groups[gb].channels[cb]);
        let mut d = Map::new();
        if ca_.unit != cb_.unit {
            d.insert("unit".into(), json!([ca_.unit, cb_.unit]));
        }
        if ca_.samples != cb_.samples {
            d.insert("samples".into(), json!([ca_.samples, cb_.samples]));
        }
        let mut score = 0.0;
        if ca_.numeric && cb_.numeric {
            let (x, y) = (
                sa.series(ctx, ga, ca, Some(PLOT_POINTS))?,
                sb.series(ctx, gb, cb, Some(PLOT_POINTS))?,
            );
            let (s1, s2) = (stats(&x), stats(&y));
            let scale = (s1.max - s1.min)
                .abs()
                .max((s2.max - s2.min).abs())
                .max(s1.mean.abs())
                .max(1e-12);
            for (name, v1, v2) in [
                ("min", s1.min, s2.min),
                ("max", s1.max, s2.max),
                ("mean", s1.mean, s2.mean),
                ("std", s1.std, s2.std),
                ("t_start", s1.t_start, s2.t_start),
                ("t_end", s1.t_end, s2.t_end),
            ] {
                let delta = v2 - v1;
                if (delta.abs() / scale) > tol || v1.is_finite() != v2.is_finite() {
                    d.insert(
                        name.into(),
                        json!({"a": num(v1), "b": num(v2), "delta": num(delta)}),
                    );
                    if name != "t_start" && name != "t_end" {
                        score += delta.abs() / scale;
                    }
                }
            }
            // Same sample times: count samples that differ.
            if x.t.len() == y.t.len() && *x.t == *y.t {
                let n =
                    x.v.iter()
                        .zip(&y.v)
                        .filter(|(p, q)| (*p - *q).abs() / scale > tol)
                        .count();
                if n > 0 {
                    d.insert("samples_differing".into(), json!(n));
                    score += 1e-3;
                }
            }
            loaded.insert(k.clone(), (x, y));
        }
        if d.is_empty() {
            unchanged += 1;
        } else {
            let unit = cb_.unit.clone();
            changed.push(json!({"channel": k, "unit": unit, "changes": Value::Object(d)}));
            scored.push((score, k.clone()));
        }
    }
    scored.sort_by(|p, q| q.0.total_cmp(&p.0));
    let mut res = OpResult::default();
    let picks: Vec<String> = {
        let want = str_list(a, "channels");
        if want.is_empty() {
            scored.iter().take(6).map(|(_, k)| k.clone()).collect()
        } else {
            want
        }
    };
    let width = usize_arg(a, "width").unwrap_or(1600).clamp(200, 8000) as u32;
    let picks: Vec<String> = picks
        .into_iter()
        .filter(|k| loaded.contains_key(k))
        .collect();
    if !picks.is_empty() {
        let unit_of = |k: &str| {
            ib.get(k)
                .map(|&(g, c)| mb.groups[g].channels[c].unit.clone())
                .unwrap_or_default()
        };
        let build = |which: u8| -> Vec<Panel<'_>> {
            picks
                .iter()
                .map(|k| {
                    let (x, y) = &loaded[k];
                    let ta = Trace {
                        label: format!("{k} (A)"),
                        t: &x.t,
                        v: &x.v,
                        color: 9,
                        dashed: which == 2,
                    };
                    let tb = Trace {
                        label: format!("{k} (B)"),
                        t: &y.t,
                        v: &y.v,
                        color: 0,
                        dashed: false,
                    };
                    let both = [
                        Trace {
                            label: String::new(),
                            t: &x.t,
                            v: &x.v,
                            color: 0,
                            dashed: false,
                        },
                        Trace {
                            label: String::new(),
                            t: &y.t,
                            v: &y.v,
                            color: 0,
                            dashed: false,
                        },
                    ];
                    // A and B share each panel's time and value range, so the pair compares like for like.
                    let xr = plot::x_extent(both.iter()).unwrap_or((0.0, 1.0));
                    let yr = plot::y_extent(&both, xr);
                    let u = unit_of(k);
                    let traces = match which {
                        0 => vec![Trace {
                            color: 0,
                            label: format!("{k} (A)"),
                            ..ta
                        }],
                        1 => vec![tb],
                        // B underneath, A dashed on top so both stay visible where they coincide.
                        _ => vec![tb, ta],
                    };
                    Panel {
                        unit: u,
                        traces,
                        y: yr,
                        x: Some(xr),
                    }
                })
                .collect()
        };
        let tl = time_axis(sb, &[]);
        let (na, nb) = (file_name(pa), file_name(pb));
        let base = format!("{}-vs-{}", stem(pa), stem(pb));
        let before = plot::plot_svg(&format!("A: {na}"), &tl, &build(0));
        let after = plot::plot_svg(&format!("B: {nb}"), &tl, &build(1));
        let overlay = plot::plot_svg(&format!("{na} (A, dashed) vs {nb} (B)"), &tl, &build(2));
        let pb_ = ctx.out_path(&format!("{base}-before"), "png");
        formats::render::svg_to_png(&before, &pb_, width)?;
        let pa_ = ctx.out_path(&format!("{base}-after"), "png");
        formats::render::svg_to_png(&after, &pa_, width)?;
        let po = ctx.out_path(&format!("{base}-overlay"), "png");
        formats::render::svg_to_png(&overlay, &po, width)?;
        res.outputs.push(Output::file(pb_).with_role("before"));
        res.outputs.push(Output::file(pa_).with_role("after"));
        res.outputs.push(Output::file(po).with_role("overlay"));
    }
    let cap = ctx.max_rows;
    res.truncated = changed.len() > cap || added.len() > cap || removed.len() > cap;
    changed.truncate(cap);
    res.summary = json!({
        "a": file_name(pa), "b": file_name(pb),
        "groups": {"a": groups_a, "b": groups_b},
        "counts": {"added": added.len(), "removed": removed.len(), "changed": scored.len(), "unchanged": unchanged},
        "added": added.iter().take(cap).collect::<Vec<_>>(),
        "removed": removed.iter().take(cap).collect::<Vec<_>>(),
        "changed": changed,
        "charted": picks,
    });
    Ok(res)
}
