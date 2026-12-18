//! SPICE raw result files (`.raw`): ngspice, LTspice (UTF-16, float32 traces, fastaccess, stepped, compressed time),
//! Xyce and QSPICE flavours; ASCII (`Values:`) and binary (`Binary:`), real and complex, several plots per file.

use crate::plot::{Chart, Panel, Trace, chart_svg, fit_range};
use crate::{
    arg_f64, arg_list, arg_str, arg_width, eng, file_stem, rows_json, write_csv, write_json,
    write_svg_png,
};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult};
use serde_json::{Value, json};
use std::path::Path;

/// SPICE raw result format.
pub struct SpiceRawFormat;

static INFO: FormatInfo = FormatInfo {
    id: "spice_raw",
    name: "SPICE raw simulation results (ngspice / LTspice / Xyce)",
    family: "electronics",
    extensions: &["raw"],
    used_for: "Simulation waveforms: variables, sweep type, values at a point or over a range, stats, waveform/Bode plots, CSV export, trace deviation between runs",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["csv", "json"],
};

const MAX_BYTES: u64 = 2 << 30;

#[derive(Clone, Debug)]
pub(crate) struct Var {
    pub name: String,
    pub vtype: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Plot {
    pub title: String,
    pub date: String,
    pub plotname: String,
    pub flags: Vec<String>,
    pub command: String,
    pub vars: Vec<Var>,
    pub declared_points: usize,
    pub complex: bool,
    /// Column-major real parts (or values).
    pub re: Vec<Vec<f64>>,
    pub im: Option<Vec<Vec<f64>>>,
    /// Start index of each step (stepped runs); `[0]` otherwise.
    pub steps: Vec<usize>,
    pub layout: &'static str,
    pub binary: bool,
}

impl Plot {
    pub fn points(&self) -> usize {
        self.re.first().map(Vec::len).unwrap_or(0)
    }
    pub fn sweep(&self) -> &'static str {
        let pn = self.plotname.to_ascii_lowercase();
        let v0 = self
            .vars
            .first()
            .map(|v| v.name.to_ascii_lowercase())
            .unwrap_or_default();
        if pn.contains("operating point") {
            "op"
        } else if v0 == "time" || pn.contains("transient") {
            "transient"
        } else if v0 == "frequency" || pn.contains("ac analysis") {
            if pn.contains("noise") { "noise" } else { "ac" }
        } else if pn.contains("dc") {
            "dc"
        } else if pn.contains("noise") {
            "noise"
        } else {
            "other"
        }
    }
    pub fn has_axis(&self) -> bool {
        self.sweep() != "op"
    }
    /// The sweep axis (real part of var 0).
    pub fn axis(&self) -> &[f64] {
        &self.re[0]
    }
    pub fn var_index(&self, name: &str) -> Option<usize> {
        let l = name.to_ascii_lowercase();
        let strip = |s: &str| -> String {
            let s = s.to_ascii_lowercase();
            for p in ["v(", "i("] {
                if let Some(r) = s.strip_prefix(p).and_then(|r| r.strip_suffix(')')) {
                    return r.to_string();
                }
            }
            s
        };
        self.vars
            .iter()
            .position(|v| v.name.to_ascii_lowercase() == l)
            .or_else(|| self.vars.iter().position(|v| strip(&v.name) == strip(&l)))
    }
}

pub(crate) fn unit_of(vtype: &str) -> &'static str {
    match vtype.to_ascii_lowercase().as_str() {
        "voltage" => "V",
        "current" | "device_current" | "subckt_current" => "A",
        "time" => "s",
        "frequency" => "Hz",
        "voltage-density" | "voltage_density" => "V/√Hz",
        "current-density" | "current_density" => "A/√Hz",
        "power" => "W",
        "impedance" => "Ω",
        _ => "",
    }
}

/// Byte source that reads ASCII text in UTF-8/Latin-1 or UTF-16LE.
struct Src<'a> {
    b: &'a [u8],
    utf16: bool,
}

impl Src<'_> {
    fn step(&self) -> usize {
        if self.utf16 { 2 } else { 1 }
    }
    fn ch(&self, pos: usize) -> Option<char> {
        if self.utf16 {
            let lo = *self.b.get(pos)?;
            let hi = *self.b.get(pos + 1)?;
            char::from_u32(u32::from(u16::from_le_bytes([lo, hi])))
        } else {
            self.b.get(pos).map(|&c| c as char)
        }
    }
    fn line(&self, mut pos: usize) -> Option<(String, usize)> {
        if pos >= self.b.len() {
            return None;
        }
        let mut s = String::new();
        while let Some(c) = self.ch(pos) {
            pos += self.step();
            if c == '\n' {
                break;
            }
            if s.len() > 1 << 20 {
                break;
            }
            s.push(c);
        }
        Some((s.trim_end_matches('\r').to_string(), pos))
    }
    fn token(&self, mut pos: usize) -> Option<(String, usize)> {
        while let Some(c) = self.ch(pos) {
            if !c.is_whitespace() {
                break;
            }
            pos += self.step();
        }
        let mut s = String::new();
        while let Some(c) = self.ch(pos) {
            if c.is_whitespace() {
                break;
            }
            s.push(c);
            pos += self.step();
            if s.len() > 256 {
                break;
            }
        }
        if s.is_empty() { None } else { Some((s, pos)) }
    }
}

pub(crate) fn sniff_head(head: &[u8]) -> bool {
    let utf16 = head.len() > 2 && head[1] == 0 && head[0] != 0;
    let s = Src { b: head, utf16 };
    let Some((first, _)) = s.line(0) else {
        return false;
    };
    let first = first.trim_start_matches('\u{feff}');
    (first.starts_with("Title:") || first.starts_with("Plotname:")) && {
        let mut pos = 0;
        let mut seen = false;
        for _ in 0..12 {
            let Some((l, p)) = s.line(pos) else { break };
            pos = p;
            if l.starts_with("Variables:")
                || l.starts_with("No. Variables:")
                || l.starts_with("Flags:")
            {
                seen = true;
            }
        }
        seen
    }
}

/// Parse every plot in a raw file.
pub(crate) fn parse(bytes: &[u8], ctx: &Ctx) -> Result<Vec<Plot>, FmtError> {
    let utf16 = bytes.len() > 2 && bytes[1] == 0 && bytes[0] != 0;
    let src = Src { b: bytes, utf16 };
    let mut pos = if utf16 && bytes.starts_with(&[0xFF, 0xFE]) {
        2
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let mut plots = Vec::new();
    loop {
        ctx.check_deadline()?;
        // Skip blank lines between plots.
        let mut hdr: Vec<(String, String)> = Vec::new();
        let mut vars: Vec<Var> = Vec::new();
        let mut nvars = 0usize;
        let mut npoints = 0usize;
        let mut data_kind = None;
        while let Some((line, next)) = src.line(pos) {
            pos = next;
            let t = line.trim_start_matches('\u{feff}');
            if t.trim().is_empty() && hdr.is_empty() {
                continue;
            }
            let (k, v) = match t.split_once(':') {
                Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                None => (t.trim().to_string(), String::new()),
            };
            match k.as_str() {
                "No. Variables" => {
                    nvars = v
                        .parse()
                        .map_err(|_| FmtError::Parse(format!("No. Variables: {v:?}")))?
                }
                "No. Points" => {
                    npoints = v
                        .parse()
                        .map_err(|_| FmtError::Parse(format!("No. Points: {v:?}")))?
                }
                "Variables" => {
                    let mut first = if v.is_empty() { None } else { Some(v.clone()) };
                    for _ in 0..nvars {
                        let l = match first.take() {
                            Some(l) => l,
                            None => {
                                let (l, n) = src.line(pos).ok_or_else(|| {
                                    FmtError::Parse("file ends inside Variables:".into())
                                })?;
                                pos = n;
                                l
                            }
                        };
                        let mut it = l.split_whitespace();
                        let _idx = it.next();
                        let name = it
                            .next()
                            .ok_or_else(|| FmtError::Parse(format!("bad variable line {l:?}")))?
                            .to_string();
                        let vtype = it.next().unwrap_or("").to_string();
                        vars.push(Var { name, vtype });
                    }
                }
                "Binary" => {
                    data_kind = Some(true);
                    break;
                }
                "Values" => {
                    data_kind = Some(false);
                    break;
                }
                _ => hdr.push((k, v)),
            }
        }
        let Some(binary) = data_kind else {
            if hdr.iter().any(|(k, _)| k == "Title" || k == "Plotname") {
                return Err(FmtError::Parse(
                    "header without Binary:/Values: section".into(),
                ));
            }
            break;
        };
        if vars.len() != nvars || nvars == 0 {
            return Err(FmtError::Parse(format!(
                "declared {nvars} variables, found {}",
                vars.len()
            )));
        }
        let get = |k: &str| {
            hdr.iter()
                .find(|(a, _)| a == k)
                .map(|(_, b)| b.clone())
                .unwrap_or_default()
        };
        let flags: Vec<String> = get("Flags")
            .split_whitespace()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let complex = flags.iter().any(|f| f == "complex");
        let command = get("Command");
        let ltspice = command.contains("LTspice") || command.contains("Linear Technology") || utf16;
        let mut plot = Plot {
            title: get("Title"),
            date: get("Date"),
            plotname: get("Plotname"),
            flags: flags.clone(),
            command,
            vars,
            declared_points: npoints,
            complex,
            re: vec![Vec::new(); nvars],
            im: if complex {
                Some(vec![Vec::new(); nvars])
            } else {
                None
            },
            steps: vec![0],
            layout: "",
            binary,
        };
        if binary {
            pos = read_binary(&mut plot, bytes, pos, ltspice, ctx)?;
        } else {
            pos = read_ascii(&mut plot, &src, pos, ctx)?;
        }
        if ltspice && plot.sweep() == "transient" {
            // Compressed LTspice time axis marks points with a negative sign.
            for t in plot.re[0].iter_mut() {
                *t = t.abs();
            }
        }
        plot.steps = find_steps(&plot);
        plots.push(plot);
        if pos >= bytes.len() {
            break;
        }
    }
    if plots.is_empty() {
        return Err(FmtError::Parse("no plots found".into()));
    }
    Ok(plots)
}

fn read_ascii(plot: &mut Plot, src: &Src, mut pos: usize, ctx: &Ctx) -> Result<usize, FmtError> {
    let nv = plot.vars.len();
    let mut p = 0;
    while plot.declared_points == 0 || p < plot.declared_points {
        if p % 4096 == 0 {
            ctx.check_deadline()?;
        }
        // Point index, then nv values.
        let Some((idx, n)) = src.token(pos) else {
            break;
        };
        if idx.parse::<usize>().is_err() {
            break; // next plot header
        }
        // ngspice puts the first value on the index line.
        pos = n;
        for v in 0..nv {
            let (tok, n) = src
                .token(pos)
                .ok_or_else(|| FmtError::Parse(format!("ASCII data ends inside point {p}")))?;
            pos = n;
            if plot.complex {
                let (a, b) = tok.split_once(',').unwrap_or((tok.as_str(), "0"));
                plot.re[v].push(
                    a.parse()
                        .map_err(|_| FmtError::Parse(format!("bad value {tok:?}")))?,
                );
                plot.im.as_mut().expect("complex")[v].push(
                    b.parse()
                        .map_err(|_| FmtError::Parse(format!("bad value {tok:?}")))?,
                );
            } else {
                plot.re[v].push(
                    tok.parse()
                        .map_err(|_| FmtError::Parse(format!("bad value {tok:?}")))?,
                );
            }
        }
        p += 1;
    }
    // Step past the rest of the last data line.
    while let Some(c) = src.ch(pos) {
        if c == '\n' {
            pos += src.step();
            break;
        }
        if !c.is_whitespace() {
            break;
        }
        pos += src.step();
    }
    plot.layout = "ascii";
    Ok(pos)
}

/// Binary layouts by bytes per value: (axis size, other size), row- or column-major.
fn read_binary(
    plot: &mut Plot,
    b: &[u8],
    pos: usize,
    ltspice: bool,
    ctx: &Ctx,
) -> Result<usize, FmtError> {
    let nv = plot.vars.len();
    let rem = b.len().saturating_sub(pos);
    let fast = plot.flags.iter().any(|f| f == "fastaccess");
    let double = plot.flags.iter().any(|f| f == "double");
    let candidates: Vec<(&'static str, usize, usize)> = if plot.complex {
        vec![("complex f64", 16, 16)]
    } else if ltspice && !double {
        if plot.has_axis() {
            vec![("f64 axis + f32", 8, 4), ("f64", 8, 8), ("f32", 4, 4)]
        } else {
            vec![("f32", 4, 4), ("f64", 8, 8)]
        }
    } else {
        vec![("f64", 8, 8), ("f64 axis + f32", 8, 4)]
    };
    let row = |c: &(&str, usize, usize)| c.1 + c.2 * (nv - 1);
    let np = plot.declared_points;
    let chosen = candidates
        .iter()
        .find(|c| np > 0 && row(c) * np == rem)
        .or_else(|| {
            candidates
                .iter()
                .find(|c| np > 0 && row(c) * np < rem && looks_like_header(b, pos + row(c) * np))
        })
        .or_else(|| candidates.first())
        .copied()
        .ok_or_else(|| FmtError::Parse("no binary layout".into()))?;
    let rs = row(&chosen);
    let npoints = if np > 0 && rs * np <= rem {
        np
    } else {
        rem / rs
    };
    let rd = |off: usize, size: usize| -> f64 {
        if size == 8 {
            f64::from_le_bytes(b[off..off + 8].try_into().expect("8 bytes"))
        } else {
            f64::from(f32::from_le_bytes(
                b[off..off + 4].try_into().expect("4 bytes"),
            ))
        }
    };
    for col in plot.re.iter_mut().take(nv) {
        col.reserve(npoints);
    }
    if plot.complex {
        let im = plot.im.as_mut().expect("complex");
        for p in 0..npoints {
            if p % 65536 == 0 {
                ctx.check_deadline()?;
            }
            for (v, imv) in im.iter_mut().enumerate() {
                let off = if fast {
                    pos + (v * npoints + p) * 16
                } else {
                    pos + p * rs + v * 16
                };
                plot.re[v].push(rd(off, 8));
                imv.push(rd(off + 8, 8));
            }
        }
    } else if fast {
        // Column-major: the axis column, then each trace.
        for (v, col) in plot.re.iter_mut().enumerate().take(nv) {
            ctx.check_deadline()?;
            let (start, size) = if v == 0 {
                (pos, chosen.1)
            } else {
                (
                    pos + npoints * chosen.1 + (v - 1) * npoints * chosen.2,
                    chosen.2,
                )
            };
            for p in 0..npoints {
                col.push(rd(start + p * size, size));
            }
        }
    } else {
        for p in 0..npoints {
            if p % 65536 == 0 {
                ctx.check_deadline()?;
            }
            let base = pos + p * rs;
            plot.re[0].push(rd(base, chosen.1));
            for (v, col) in plot.re.iter_mut().enumerate().take(nv).skip(1) {
                col.push(rd(base + chosen.1 + (v - 1) * chosen.2, chosen.2));
            }
        }
    }
    plot.layout = chosen.0;
    Ok(pos + npoints * rs)
}

fn looks_like_header(b: &[u8], pos: usize) -> bool {
    let rest = &b[pos.min(b.len())..];
    let rest = rest.strip_prefix(b"\n").unwrap_or(rest);
    rest.starts_with(b"Title:")
        || rest.starts_with(b"Plotname:")
        || rest.starts_with(b"T\0i\0t\0l\0e\0")
}

/// Stepped runs: the axis restarts (time or frequency drops back).
fn find_steps(p: &Plot) -> Vec<usize> {
    let mut steps = vec![0];
    if !p.has_axis() || p.points() < 2 {
        return steps;
    }
    let ax = p.axis();
    let increasing = ax
        .get(1)
        .zip(ax.first())
        .map(|(b, a)| b >= a)
        .unwrap_or(true);
    for i in 1..ax.len() {
        let restart = if increasing {
            ax[i] < ax[i - 1]
        } else {
            ax[i] > ax[i - 1]
        };
        if restart {
            steps.push(i);
        }
    }
    // DC sweeps can legitimately go both ways; only trust restarts that recur.
    if steps.len() > 1 && !p.flags.iter().any(|f| f == "stepped") && p.sweep() == "dc" {
        return vec![0];
    }
    steps
}

fn load(path: &Path, ctx: &Ctx) -> Result<Vec<Plot>, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; raw files over 2 GiB are not loaded"
        )));
    }
    parse(&std::fs::read(path)?, ctx)
}

fn stats(v: &[f64]) -> Value {
    let n = v.iter().filter(|x| x.is_finite()).count();
    if n == 0 {
        return json!({"n": 0});
    }
    let (mut lo, mut hi, mut sum, mut sq) = (f64::INFINITY, f64::NEG_INFINITY, 0.0, 0.0);
    for &x in v.iter().filter(|x| x.is_finite()) {
        lo = lo.min(x);
        hi = hi.max(x);
        sum += x;
        sq += x * x;
    }
    let mean = sum / n as f64;
    json!({"min": lo, "max": hi, "mean": mean, "rms": (sq / n as f64).sqrt(), "pk_pk": hi - lo, "first": v.first(), "last": v.last()})
}

fn plot_overview(p: &Plot, i: usize) -> Value {
    let ax = if p.has_axis() && p.points() > 0 {
        let a = p.axis();
        let (lo, hi) = a
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), &x| {
                (l.min(x), h.max(x))
            });
        json!({"name": p.vars[0].name, "unit": unit_of(&p.vars[0].vtype), "min": lo, "max": hi})
    } else {
        Value::Null
    };
    json!({
        "index": i,
        "plotname": p.plotname,
        "title": p.title,
        "date": p.date,
        "command": p.command,
        "flags": p.flags,
        "sweep": p.sweep(),
        "complex": p.complex,
        "encoding": if p.binary { format!("binary ({})", p.layout) } else { "ascii".into() },
        "points": p.points(),
        "declared_points": p.declared_points,
        "steps": p.steps.len(),
        "axis": ax,
        "variables": p.vars.iter().map(|v| json!({"name": v.name, "type": v.vtype, "unit": unit_of(&v.vtype)})).collect::<Vec<_>>(),
    })
}

fn pick_plot<'a>(plots: &'a [Plot], args: &Value) -> Result<(usize, &'a Plot), FmtError> {
    match args.get("plot") {
        None | Some(Value::Null) => Ok((0, &plots[0])),
        Some(Value::Number(n)) => {
            let i = n.as_u64().unwrap_or(u64::MAX) as usize;
            plots.get(i).map(|p| (i, p)).ok_or_else(|| {
                FmtError::Args(format!("plot {i} out of range (file has {})", plots.len()))
            })
        }
        Some(Value::String(s)) => {
            let l = s.to_ascii_lowercase();
            plots
                .iter()
                .enumerate()
                .find(|(_, p)| p.plotname.to_ascii_lowercase().contains(&l) || p.sweep() == l)
                .ok_or_else(|| FmtError::Args(format!("no plot matching {s:?}")))
        }
        _ => Err(FmtError::Args("`plot` is an index or a plot name".into())),
    }
}

fn pick_vars(p: &Plot, args: &Value, default_max: usize) -> Result<Vec<usize>, FmtError> {
    let names = arg_list(args, "vars");
    if names.is_empty() {
        let start = if p.has_axis() { 1 } else { 0 };
        return Ok((start..p.vars.len()).take(default_max).collect());
    }
    names
        .iter()
        .map(|n| {
            p.var_index(n).ok_or_else(|| {
                FmtError::Args(format!(
                    "no variable {n:?}; have {:?}",
                    p.vars
                        .iter()
                        .map(|v| v.name.as_str())
                        .take(40)
                        .collect::<Vec<_>>()
                ))
            })
        })
        .collect()
}

/// Complex value presentation.
#[derive(Clone, Copy, PartialEq)]
enum Cfmt {
    DbPhase,
    MagPhase,
    ReIm,
}

fn cfmt(args: &Value) -> Result<Cfmt, FmtError> {
    match arg_str(args, "complex") {
        None | Some("db_phase") => Ok(Cfmt::DbPhase),
        Some("mag_phase") => Ok(Cfmt::MagPhase),
        Some("re_im") => Ok(Cfmt::ReIm),
        Some(o) => Err(FmtError::Args(format!(
            "complex {o:?}: use db_phase, mag_phase or re_im"
        ))),
    }
}

fn cparts(re: f64, im: f64, c: Cfmt) -> (f64, f64) {
    match c {
        Cfmt::ReIm => (re, im),
        Cfmt::MagPhase => (re.hypot(im), im.atan2(re).to_degrees()),
        Cfmt::DbPhase => (
            20.0 * re.hypot(im).max(1e-300).log10(),
            im.atan2(re).to_degrees(),
        ),
    }
}

fn col_names(p: &Plot, v: usize, c: Cfmt) -> Vec<String> {
    let n = &p.vars[v].name;
    if !p.complex {
        return vec![n.clone()];
    }
    match c {
        Cfmt::ReIm => vec![format!("re({n})"), format!("im({n})")],
        Cfmt::MagPhase => vec![format!("mag({n})"), format!("phase_deg({n})")],
        Cfmt::DbPhase => vec![format!("db({n})"), format!("phase_deg({n})")],
    }
}

fn cells(p: &Plot, v: usize, i: usize, c: Cfmt) -> Vec<f64> {
    if let Some(im) = &p.im {
        let (a, b) = cparts(p.re[v][i], im[v][i], c);
        vec![a, b]
    } else {
        vec![p.re[v][i]]
    }
}

/// Linear interpolation of `y` over increasing `x` at `at` (within one step).
fn interp(x: &[f64], y: &[f64], at: f64) -> Option<f64> {
    if x.is_empty() {
        return None;
    }
    let inc = x.len() < 2 || x[x.len() - 1] >= x[0];
    let (lo, hi) = if inc {
        (x[0], x[x.len() - 1])
    } else {
        (x[x.len() - 1], x[0])
    };
    if at < lo.min(hi) || at > hi.max(lo) {
        return None;
    }
    let k = if inc {
        x.partition_point(|&v| v < at)
    } else {
        x.partition_point(|&v| v > at)
    };
    if k == 0 {
        return Some(y[0]);
    }
    if k >= x.len() {
        return Some(y[x.len() - 1]);
    }
    let (x0, x1) = (x[k - 1], x[k]);
    if x1 == x0 {
        return Some(y[k]);
    }
    Some(y[k - 1] + (y[k] - y[k - 1]) * (at - x0) / (x1 - x0))
}

fn step_range(p: &Plot, step: Option<usize>) -> Result<(usize, usize), FmtError> {
    let n = p.points();
    match step {
        None => Ok((0, n)),
        Some(s) => {
            let a = *p.steps.get(s).ok_or_else(|| {
                FmtError::Args(format!("step {s} out of range ({} steps)", p.steps.len()))
            })?;
            let b = p.steps.get(s + 1).copied().unwrap_or(n);
            Ok((a, b))
        }
    }
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let plots = load(path, ctx)?;
    let (pi, p) = pick_plot(&plots, args)?;
    let vars = pick_vars(p, args, usize::MAX)?;
    let c = cfmt(args)?;
    let step = args.get("step").and_then(Value::as_u64).map(|s| s as usize);
    let mut summary = serde_json::Map::new();
    summary.insert(
        "plot".into(),
        json!({"index": pi, "plotname": p.plotname, "sweep": p.sweep(), "steps": p.steps.len()}),
    );
    if let Some(at) = arg_f64(args, "at")? {
        if !p.has_axis() {
            return Err(FmtError::Args(
                "an operating-point plot has no sweep axis; omit `at`".into(),
            ));
        }
        let steps: Vec<usize> = match step {
            Some(s) => vec![s],
            None => (0..p.steps.len()).collect(),
        };
        let mut rows = Vec::new();
        for s in steps {
            let (a, b) = step_range(p, Some(s))?;
            let x = &p.re[0][a..b];
            let mut row = serde_json::Map::new();
            row.insert("step".into(), json!(s));
            row.insert(p.vars[0].name.clone(), json!(at));
            for &v in &vars {
                let names = col_names(p, v, c);
                let vals: Vec<Option<f64>> = if let Some(im) = &p.im {
                    let re = interp(x, &p.re[v][a..b], at);
                    let ii = interp(x, &im[v][a..b], at);
                    match (re, ii) {
                        (Some(r), Some(i)) => {
                            let (u, w) = cparts(r, i, c);
                            vec![Some(u), Some(w)]
                        }
                        _ => vec![None, None],
                    }
                } else {
                    vec![interp(x, &p.re[v][a..b], at)]
                };
                for (n, val) in names.into_iter().zip(vals) {
                    row.insert(n, json!(val));
                }
            }
            rows.push(Value::Object(row));
        }
        summary.insert("at".into(), json!(at));
        summary.insert("values".into(), Value::Array(rows));
        return Ok(OpResult {
            summary: Value::Object(summary),
            outputs: vec![],
            truncated: false,
        });
    }
    // Range rows (+ stats).
    let (a, b) = step_range(p, step)?;
    let from = arg_f64(args, "from")?;
    let to = arg_f64(args, "to")?;
    let idx: Vec<usize> = (a..b)
        .filter(|&i| {
            !p.has_axis() || {
                let x = p.re[0][i];
                from.is_none_or(|f| x >= f) && to.is_none_or(|t| x <= t)
            }
        })
        .collect();
    let mut headers: Vec<String> = Vec::new();
    if p.has_axis() {
        headers.push(p.vars[0].name.clone());
        if p.steps.len() > 1 {
            headers.push("step".into());
        }
    }
    for &v in &vars {
        if p.has_axis() && v == 0 {
            continue;
        }
        headers.extend(col_names(p, v, c));
    }
    let step_of = |i: usize| p.steps.partition_point(|&s| s <= i) - 1;
    let rows: Vec<Vec<String>> = idx
        .iter()
        .map(|&i| {
            let mut r = Vec::new();
            if p.has_axis() {
                r.push(format!("{}", p.re[0][i]));
                if p.steps.len() > 1 {
                    r.push(step_of(i).to_string());
                }
            }
            for &v in &vars {
                if p.has_axis() && v == 0 {
                    continue;
                }
                r.extend(cells(p, v, i, c).iter().map(|x| format!("{x}")));
            }
            r
        })
        .collect();
    // Stats per column over the selected range.
    let mut st = serde_json::Map::new();
    for &v in &vars {
        if p.has_axis() && v == 0 {
            continue;
        }
        let names = col_names(p, v, c);
        for (k, n) in names.iter().enumerate() {
            let col: Vec<f64> = idx.iter().map(|&i| cells(p, v, i, c)[k]).collect();
            let mut s = stats(&col);
            if p.has_axis() && !col.is_empty() {
                let (imin, imax) = col.iter().enumerate().filter(|(_, x)| x.is_finite()).fold(
                    (0, 0),
                    |(lo, hi), (i, &x)| {
                        (
                            if x < col[lo] { i } else { lo },
                            if x > col[hi] { i } else { hi },
                        )
                    },
                );
                s["x_at_min"] = json!(p.re[0][idx[imin]]);
                s["x_at_max"] = json!(p.re[0][idx[imax]]);
            }
            s["unit"] = json!(unit_of(&p.vars[v].vtype));
            st.insert(n.clone(), s);
        }
    }
    summary.insert("stats".into(), Value::Object(st));
    summary.insert("rows_selected".into(), json!(rows.len()));
    let h: Vec<&str> = headers.iter().map(String::as_str).collect();
    let want_rows = args.get("rows").and_then(Value::as_bool).unwrap_or(true);
    let mut truncated = false;
    let mut outputs = vec![];
    if want_rows {
        let (rj, t) = rows_json(ctx, &h, &rows);
        truncated = t;
        summary.insert("rows".into(), rj);
        if rows.len() > 100 {
            outputs.push(write_csv(
                ctx,
                &format!("{}-query", file_stem(path)),
                &h,
                &rows,
            )?);
        }
    }
    Ok(OpResult {
        summary: Value::Object(summary),
        outputs,
        truncated,
    })
}

/// Build the chart for one plot.
struct ChartIn<'a> {
    p: &'a Plot,
    vars: &'a [usize],
    step: Option<usize>,
    log_x: bool,
    x_range: Option<(f64, f64)>,
    y_ranges: Option<Vec<(f64, f64)>>,
}

fn build_panels(ci: &ChartIn) -> Result<Vec<Panel>, FmtError> {
    let p = ci.p;
    let steps: Vec<usize> = match ci.step {
        Some(s) => vec![s],
        None => (0..p.steps.len()).collect(),
    };
    let multi = steps.len() > 1;
    let mut mag = Panel {
        y_label: String::new(),
        traces: vec![],
        y_range: None,
    };
    let mut ph = Panel {
        y_label: "phase (°)".into(),
        traces: vec![],
        y_range: None,
    };
    let units: Vec<&str> = ci.vars.iter().map(|&v| unit_of(&p.vars[v].vtype)).collect();
    let unit = if units.iter().all(|u| *u == units[0]) {
        units[0]
    } else {
        ""
    };
    mag.y_label = if p.complex {
        format!(
            "magnitude (dB{})",
            if unit.is_empty() {
                String::new()
            } else {
                format!(" re 1 {unit}")
            }
        )
    } else if unit.is_empty() {
        "value".into()
    } else {
        format!("value ({unit})")
    };
    for (ci_idx, &v) in ci.vars.iter().enumerate() {
        for &s in &steps {
            let (a, b) = step_range(p, Some(s))?;
            let x: Vec<f64> = p.re[0][a..b].to_vec();
            let name = if multi {
                format!("{} step {}", p.vars[v].name, s + 1)
            } else {
                p.vars[v].name.clone()
            };
            let color = if multi && ci.vars.len() == 1 {
                s
            } else {
                ci_idx
            };
            let dashed = multi && ci.vars.len() > 1 && s % 2 == 1;
            if let Some(im) = &p.im {
                let (m, phs): (Vec<f64>, Vec<f64>) = (a..b)
                    .map(|i| cparts(p.re[v][i], im[v][i], Cfmt::DbPhase))
                    .unzip();
                mag.traces.push(Trace {
                    name: name.clone(),
                    x: x.clone(),
                    y: m,
                    color,
                    dashed,
                });
                ph.traces.push(Trace {
                    name,
                    x,
                    y: phs,
                    color,
                    dashed,
                });
            } else {
                mag.traces.push(Trace {
                    name,
                    x,
                    y: p.re[v][a..b].to_vec(),
                    color,
                    dashed,
                });
            }
        }
    }
    if let Some(r) = &ci.y_ranges {
        mag.y_range = r.first().copied();
        ph.y_range = r.get(1).copied();
    }
    Ok(if p.complex { vec![mag, ph] } else { vec![mag] })
}

fn chart_for(ci: &ChartIn, title: &str, subtitle: &str) -> Result<String, FmtError> {
    let p = ci.p;
    let panels = build_panels(ci)?;
    let x_label = format!("{} ({})", p.vars[0].name, unit_of(&p.vars[0].vtype));
    Ok(chart_svg(
        &Chart {
            title,
            subtitle,
            x_label: &x_label,
            log_x: ci.log_x,
            x_range: ci.x_range,
            panels,
        },
        1600.0,
    ))
}

fn default_log_x(p: &Plot, args: &Value) -> bool {
    match args.get("log_x").and_then(Value::as_bool) {
        Some(b) => b,
        None => {
            matches!(p.sweep(), "ac" | "noise") && p.points() > 1 && {
                let ax = p.axis();
                let (lo, hi) = ax
                    .iter()
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), &x| {
                        (l.min(x), h.max(x))
                    });
                lo > 0.0 && hi / lo > 20.0
            }
        }
    }
}

fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let plots = load(path, ctx)?;
    let (pi, p) = pick_plot(&plots, args)?;
    let vars = pick_vars(p, args, 8)?;
    let stem = format!("{}-plot{}", file_stem(path), pi);
    if !p.has_axis() || p.points() == 1 {
        // Operating point: a bar chart of the values.
        let names: Vec<String> = vars.iter().map(|&v| p.vars[v].name.clone()).collect();
        let vals: Vec<f64> = vars.iter().map(|&v| p.re[v][0]).collect();
        let spec = json!({"kind": "bar", "title": format!("{} — {}", p.plotname, p.title), "x": names, "series": [{"name": "value", "values": vals}]});
        let svg = formats::render::chart_svg(&spec)?;
        let outputs = write_svg_png(ctx, &stem, &svg, arg_width(args), None)?;
        return Ok(OpResult {
            summary: json!({"plot": pi, "plotname": p.plotname, "kind": "operating point bar chart",
                             "values": names.iter().zip(&vals).map(|(n, v)| json!({"name": n, "value": v, "eng": eng(*v)})).collect::<Vec<_>>()}),
            outputs,
            truncated: false,
        });
    }
    let step = args.get("step").and_then(Value::as_u64).map(|s| s as usize);
    let log_x = default_log_x(p, args);
    let from = arg_f64(args, "from")?;
    let to = arg_f64(args, "to")?;
    let x_range = if from.is_some() || to.is_some() {
        let ax = p.axis();
        let (lo, hi) = ax
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), &x| {
                (l.min(x), h.max(x))
            });
        Some((from.unwrap_or(lo), to.unwrap_or(hi)))
    } else {
        None
    };
    let title = format!(
        "{} — {}",
        p.plotname,
        if p.title.is_empty() {
            file_stem(path)
        } else {
            p.title.clone()
        }
    );
    let subtitle = format!(
        "{} points{}{}",
        p.points(),
        if p.steps.len() > 1 {
            format!(", {} steps", p.steps.len())
        } else {
            String::new()
        },
        if p.complex {
            ", magnitude and phase"
        } else {
            ""
        }
    );
    let svg = chart_for(
        &ChartIn {
            p,
            vars: &vars,
            step,
            log_x,
            x_range,
            y_ranges: None,
        },
        &title,
        &subtitle,
    )?;
    let outputs = write_svg_png(ctx, &stem, &svg, arg_width(args), None)?;
    Ok(OpResult {
        summary: json!({"plot": pi, "plotname": p.plotname, "sweep": p.sweep(), "traces": vars.iter().map(|&v| &p.vars[v].name).collect::<Vec<_>>(),
                        "log_x": log_x, "steps": p.steps.len(), "complex": p.complex}),
        outputs,
        truncated: false,
    })
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let plots = load(path, ctx)?;
    let c = cfmt(args)?;
    let stem = file_stem(path);
    match to {
        "csv" => {
            let sel: Vec<usize> = match args.get("plot") {
                None | Some(Value::Null) => (0..plots.len()).collect(),
                _ => vec![pick_plot(&plots, args)?.0],
            };
            let mut outputs = vec![];
            let mut written = vec![];
            for pi in sel {
                let p = &plots[pi];
                let mut headers: Vec<String> = Vec::new();
                if p.steps.len() > 1 {
                    headers.push("step".into());
                }
                for v in 0..p.vars.len() {
                    if v == 0 && p.has_axis() {
                        headers.push(p.vars[0].name.clone());
                    } else {
                        headers.extend(col_names(p, v, c));
                    }
                }
                let rows: Vec<Vec<String>> = (0..p.points())
                    .map(|i| {
                        let mut r = Vec::new();
                        if p.steps.len() > 1 {
                            r.push((p.steps.partition_point(|&s| s <= i) - 1).to_string());
                        }
                        for v in 0..p.vars.len() {
                            if v == 0 && p.has_axis() {
                                r.push(format!("{}", p.re[0][i]));
                            } else {
                                r.extend(cells(p, v, i, c).iter().map(|x| format!("{x}")));
                            }
                        }
                        r
                    })
                    .collect();
                let h: Vec<&str> = headers.iter().map(String::as_str).collect();
                let name = if plots.len() > 1 {
                    format!("{stem}-plot{pi}")
                } else {
                    stem.clone()
                };
                let out = write_csv(ctx, &name, &h, &rows)?;
                written.push(json!({"plot": pi, "plotname": p.plotname, "rows": rows.len(), "columns": headers.len(), "path": out.path}));
                outputs.push(out);
            }
            Ok(OpResult {
                summary: json!({"written": written}),
                outputs,
                truncated: false,
            })
        }
        "json" => {
            let v: Vec<Value> = plots
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let mut o = plot_overview(p, i);
                    o["step_starts"] = json!(p.steps);
                    o["data"] = json!(
                        p.vars
                            .iter()
                            .enumerate()
                            .map(|(vi, var)| {
                                let mut d = json!({"name": var.name, "re": p.re[vi]});
                                if let Some(im) = &p.im {
                                    d["im"] = json!(im[vi]);
                                }
                                d
                            })
                            .collect::<Vec<_>>()
                    );
                    o
                })
                .collect();
            let out = write_json(ctx, &stem, &json!({"plots": v}))?;
            Ok(OpResult {
                summary: json!({"plots": plots.len(), "written": out.path}),
                outputs: vec![out],
                truncated: false,
            })
        }
        t => Err(FmtError::Unsupported(format!(
            "convert to {t:?}; supported: csv, json"
        ))),
    }
}

fn inspect(ctx: &Ctx, path: &Path) -> Result<OpResult, FmtError> {
    let plots = load(path, ctx)?;
    let mut truncated = false;
    let ov: Vec<Value> = plots
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut o = plot_overview(p, i);
            if let Some(vars) = o["variables"].as_array_mut()
                && vars.len() > ctx.max_rows
            {
                vars.truncate(ctx.max_rows);
                truncated = true;
            }
            // Per-trace ranges (magnitude for complex).
            let ranges: Vec<Value> = (if p.has_axis() { 1 } else { 0 }..p.vars.len())
                .take(60)
                .map(|v| {
                    let col: Vec<f64> = match &p.im {
                        Some(im) => p.re[v].iter().zip(&im[v]).map(|(a, b)| a.hypot(*b)).collect(),
                        None => p.re[v].clone(),
                    };
                    let s = stats(&col);
                    json!({"name": p.vars[v].name, "min": s.get("min"), "max": s.get("max"), "of": if p.complex { "magnitude" } else { "value" }})
                })
                .collect();
            o["trace_ranges"] = json!(ranges);
            if p.steps.len() > 1 {
                o["step_starts"] = json!(p.steps.iter().take(50).collect::<Vec<_>>());
            }
            o
        })
        .collect();
    Ok(OpResult {
        summary: json!({"format": "spice_raw", "plots": ov.len(), "plot_list": ov}),
        outputs: vec![],
        truncated,
    })
}

fn diff(ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let pa = load(a, ctx)?;
    let pb = load(b, ctx)?;
    let mut plot_reports = vec![];
    let mut outputs = vec![];
    let tol = arg_f64(args, "tolerance")?.unwrap_or(0.0);
    for (i, p) in pa.iter().enumerate() {
        let Some(q) = pb
            .get(i)
            .filter(|q| q.plotname == p.plotname)
            .or_else(|| pb.iter().find(|q| q.plotname == p.plotname))
        else {
            plot_reports.push(json!({"plot": i, "plotname": p.plotname, "status": "missing in b"}));
            continue;
        };
        let only_a: Vec<&str> = p
            .vars
            .iter()
            .filter(|v| q.var_index(&v.name).is_none())
            .map(|v| v.name.as_str())
            .collect();
        let only_b: Vec<&str> = q
            .vars
            .iter()
            .filter(|v| p.var_index(&v.name).is_none())
            .map(|v| v.name.as_str())
            .collect();
        let mut traces = vec![];
        let mut devs: Vec<(f64, usize, usize)> = vec![]; // (relative deviation, var in a, var in b)
        let (ar, br) = (step_range(p, Some(0))?, step_range(q, Some(0))?);
        for v in (if p.has_axis() { 1 } else { 0 })..p.vars.len() {
            let Some(w) = q.var_index(&p.vars[v].name) else {
                continue;
            };
            // Compare on a's axis (first step), interpolating b; complex compares |a-b|.
            let mut max_dev = 0.0f64;
            let mut at = None;
            let mut sq = 0.0;
            let mut n = 0usize;
            let mut peak = 0.0f64;
            for i in ar.0..ar.1 {
                let (va, vb) = if p.has_axis() {
                    let x = p.re[0][i];
                    let xb = &q.re[0][br.0..br.1];
                    let Some(rb) = interp(xb, &q.re[w][br.0..br.1], x) else {
                        continue;
                    };
                    let ib =
                        q.im.as_ref()
                            .and_then(|im| interp(xb, &im[w][br.0..br.1], x))
                            .unwrap_or(0.0);
                    let ia = p.im.as_ref().map(|im| im[v][i]).unwrap_or(0.0);
                    ((p.re[v][i], ia), (rb, ib))
                } else {
                    let Some(&rb) = q.re[w].get(i) else { continue };
                    ((p.re[v][i], 0.0), (rb, 0.0))
                };
                let d = (va.0 - vb.0).hypot(va.1 - vb.1);
                peak = peak.max(va.0.hypot(va.1));
                if d > max_dev || at.is_none() {
                    max_dev = d.max(max_dev);
                    if d >= max_dev {
                        at = if p.has_axis() { Some(p.re[0][i]) } else { None };
                    }
                }
                sq += d * d;
                n += 1;
            }
            if n == 0 {
                traces
                    .push(json!({"name": p.vars[v].name, "status": "no overlapping sweep range"}));
                continue;
            }
            let rel = if peak > 0.0 { max_dev / peak } else { 0.0 };
            devs.push((rel, v, w));
            traces.push(json!({"name": p.vars[v].name, "unit": unit_of(&p.vars[v].vtype), "max_abs_dev": max_dev, "at": at,
                               "rms_dev": (sq / n as f64).sqrt(), "rel_to_peak": rel, "compared_points": n,
                               "exceeds_tolerance": tol > 0.0 && max_dev > tol}));
        }
        traces.sort_by(|x, y| {
            let fx = x["rel_to_peak"].as_f64().unwrap_or(-1.0);
            let fy = y["rel_to_peak"].as_f64().unwrap_or(-1.0);
            fy.total_cmp(&fx)
        });
        // Before/after images of the most-deviating traces with shared ranges (first comparable plot only).
        if p.has_axis()
            && p.points() > 1
            && !devs.is_empty()
            && outputs.is_empty()
            && crate::arg_bool(args, "images", true)
        {
            devs.sort_by(|x, y| y.0.total_cmp(&x.0));
            let va: Vec<usize> = devs.iter().take(6).map(|d| d.1).collect();
            let vb: Vec<usize> = devs.iter().take(6).map(|d| d.2).collect();
            let log_x = default_log_x(p, args);
            let (lo, hi) = p
                .axis()
                .iter()
                .chain(q.axis())
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), &x| {
                    (l.min(x), h.max(x))
                });
            let x_range = Some((lo, hi));
            let pa_panels = build_panels(&ChartIn {
                p,
                vars: &va,
                step: None,
                log_x,
                x_range,
                y_ranges: None,
            })?;
            let pb_panels = build_panels(&ChartIn {
                p: q,
                vars: &vb,
                step: None,
                log_x,
                x_range,
                y_ranges: None,
            })?;
            let y_ranges: Vec<(f64, f64)> = pa_panels
                .iter()
                .zip(&pb_panels)
                .map(|(x, y)| {
                    fit_range(
                        x.traces
                            .iter()
                            .chain(&y.traces)
                            .flat_map(|t| t.y.iter().copied()),
                    )
                })
                .collect();
            for (role, plot, vars, path) in [("before", p, &va, a), ("after", q, &vb, b)] {
                let svg = chart_for(
                    &ChartIn {
                        p: plot,
                        vars,
                        step: None,
                        log_x,
                        x_range,
                        y_ranges: Some(y_ranges.clone()),
                    },
                    &format!(
                        "{} — {}",
                        plot.plotname,
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                    ),
                    &format!("{role}: {} points", plot.points()),
                )?;
                outputs.extend(write_svg_png(
                    ctx,
                    &format!("{}-{role}", file_stem(path)),
                    &svg,
                    arg_width(args),
                    Some(role),
                )?);
            }
        }
        let identical_values = traces
            .iter()
            .all(|t| t["max_abs_dev"].as_f64() == Some(0.0));
        plot_reports.push(json!({
            "plot": i, "plotname": p.plotname, "points": [p.points(), q.points()], "steps": [p.steps.len(), q.steps.len()],
            "variables_only_in_a": only_a, "variables_only_in_b": only_b,
            "identical_values": identical_values && only_a.is_empty() && only_b.is_empty(),
            "traces": traces,
        }));
    }
    let extra_b: Vec<String> = pb
        .iter()
        .filter(|q| !pa.iter().any(|p| p.plotname == q.plotname))
        .map(|q| q.plotname.clone())
        .collect();
    Ok(OpResult {
        summary: json!({"plots": plot_reports, "plots_only_in_b": extra_b,
                        "note": "deviation = |a - b| on a's sweep points (b linearly interpolated; complex values compared as phasors), first step only"}),
        outputs,
        truncated: false,
    })
}

fn schema(op: Op) -> Value {
    let plot = json!({"type": ["integer", "string"], "description": "Plot index (0-based) or a plot-name substring / sweep (\"ac\", \"transient\"). Default: the first plot."});
    let vars = json!({"type": ["array", "string"], "items": {"type": "string"}, "description": "Variable names, e.g. [\"v(out)\", \"I(R1)\"]; `out` matches v(out). Default: all (render: first 8)."});
    let step =
        json!({"type": "integer", "description": "Only this step of a stepped run (0-based)."});
    let complex = json!({"type": "string", "enum": ["db_phase", "mag_phase", "re_im"], "default": "db_phase", "description": "How complex (AC) values are reported."});
    match op {
        Op::Inspect => {
            json!({"type": "object", "properties": {}, "description": "Plots, variables with units, points, sweep type and axis range, steps, per-trace ranges."})
        }
        Op::Query => json!({"type": "object", "properties": {
            "plot": plot, "vars": vars, "step": step, "complex": complex,
            "at": {"type": ["number", "string"], "description": "Interpolated values at this sweep value (time, frequency, DC sweep value); SPICE suffixes accepted (\"1u\", \"10k\")."},
            "from": {"type": ["number", "string"], "description": "Range start on the sweep axis."},
            "to": {"type": ["number", "string"], "description": "Range end on the sweep axis."},
            "rows": {"type": "boolean", "default": true, "description": "Include rows (capped; a CSV is written when large). False = stats only."}
        }}),
        Op::Render => json!({"type": "object", "properties": {
            "plot": plot, "vars": vars, "step": step,
            "log_x": {"type": "boolean", "description": "Log frequency axis; default on for AC/noise sweeps."},
            "from": {"type": ["number", "string"], "description": "x-axis start."},
            "to": {"type": ["number", "string"], "description": "x-axis end."},
            "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
        }}),
        Op::Convert => {
            json!({"type": "object", "properties": {"plot": plot, "complex": complex}, "description": "csv: one file per plot (all variables, step column when stepped); json: every plot with full data."})
        }
        Op::Diff => json!({"type": "object", "properties": {
            "tolerance": {"type": ["number", "string"], "description": "Flag traces whose max |a-b| exceeds this."},
            "log_x": {"type": "boolean", "description": "Log x for the before/after images."},
            "images": {"type": "boolean", "default": true, "description": "Write before/after waveform images (most-deviating traces, shared axes)."},
            "width": {"type": "integer", "default": 1600}
        }}),
        Op::Edit => json!({"type": "object"}),
    }
}

impl Format for SpiceRawFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if sniff_head(head) { 95 } else { 0 }
    }
    fn args_schema(&self, op: Op) -> Value {
        schema(op)
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render(ctx, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, path, to, args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, a, b, args)
    }
}
