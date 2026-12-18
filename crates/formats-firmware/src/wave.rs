//! Digital waveforms: VCD and FST through wellen (inspect, query, GTKWave-style render, CSV/VCD export, diff).

use crate::{
    arg_bool, arg_num, arg_str, arg_usize, file_stem, rows_result, write_svg_png, xml_esc,
};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use wellen::{Hierarchy, ScopeRef, SignalRef, SignalValueRef, VarRef};

pub struct VcdFormat;
pub struct FstFormat;
pub struct GhwFormat;

static GHW_INFO: FormatInfo = FormatInfo {
    id: "ghw",
    name: "GHW (GHDL waveform)",
    family: "firmware",
    extensions: &["ghw"],
    used_for: "VHDL simulation waveforms from GHDL (records, enums, std_logic): scope tree, values at a time, transitions, waveform image, VCD export, run-to-run divergence",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["csv", "vcd"],
};

static VCD_INFO: FormatInfo = FormatInfo {
    id: "vcd",
    name: "Value Change Dump digital waveform",
    family: "firmware",
    extensions: &["vcd"],
    used_for: "Logic simulation / logic analyser captures: scope tree, signal values at a time, transitions, bus values in hex, waveform image, first divergence between runs",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["csv", "vcd"],
};

static FST_INFO: FormatInfo = FormatInfo {
    id: "fst",
    name: "FST (Fast Signal Trace) digital waveform",
    family: "firmware",
    extensions: &["fst"],
    used_for: "Compressed logic-simulation waveforms (GTKWave/Verilator): scope tree, values at a time, transitions, bus values in hex, waveform image, VCD export, run-to-run divergence",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["csv", "vcd"],
};

/// A loaded variable with its changes (time, value) in time order.
#[derive(Clone)]
struct Sig {
    path: String,
    width: Option<u32>,
    kind: String,
    sref: SignalRef,
    changes: Vec<(u64, String)>,
}

impl Sig {
    fn is_bit(&self) -> bool {
        self.width == Some(1) && self.kind != "real" && self.kind != "string"
    }
    fn value_at(&self, t: u64) -> Option<&str> {
        let i = self.changes.partition_point(|c| c.0 <= t);
        (i > 0).then(|| self.changes[i - 1].1.as_str())
    }
}

struct Wave {
    hier: Hierarchy,
    times: Vec<u64>,
    sigs: Vec<Sig>,
    /// All variables in the file (path, var ref), whether loaded or not.
    all: Vec<(String, VarRef)>,
}

fn timescale_str(h: &Hierarchy) -> Option<String> {
    h.timescale().map(|t| {
        let u = match t.unit.to_exponent() {
            Some(0) => "s",
            Some(-3) => "ms",
            Some(-6) => "us",
            Some(-9) => "ns",
            Some(-12) => "ps",
            Some(-15) => "fs",
            Some(-18) => "as",
            Some(-21) => "zs",
            _ => "?",
        };
        format!("{}{u}", t.factor)
    })
}

/// Timescale factor and base-10 exponent (None when the file has no timescale).
fn time_unit(h: &Hierarchy) -> (u32, Option<i8>) {
    match h.timescale() {
        Some(t) => (t.factor, t.unit.to_exponent()),
        None => (1, None),
    }
}

/// Axis label for tick `t` (file units): scaled to the SI unit that keeps the tick step under 1000.
fn tick_label(t: u64, step: f64, unit: (u32, Option<i8>)) -> String {
    let Some(exp) = unit.1 else {
        return t.to_string();
    };
    let step_val = step * unit.0 as f64;
    let mut k = 0i32;
    while step_val / 10f64.powi(3 * (k + 1)) >= 1.0 && exp as i32 + 3 * (k + 1) <= 0 {
        k += 1;
    }
    let v = t as f64 * unit.0 as f64 / 10f64.powi(3 * k);
    let suffix = match exp as i32 + 3 * k {
        0 => "s",
        -3 => "ms",
        -6 => "µs",
        -9 => "ns",
        -12 => "ps",
        -15 => "fs",
        -18 => "as",
        _ => "",
    };
    let num = format!("{v:.3}");
    format!(
        "{}{suffix}",
        num.trim_end_matches('0').trim_end_matches('.')
    )
}

fn var_kind(h: &Hierarchy, v: VarRef) -> String {
    let var = &h[v];
    if var.is_real(h) {
        "real".into()
    } else if var.is_string(h) {
        "string".into()
    } else {
        format!("{:?}", var.var_type()).to_lowercase()
    }
}

fn value_str(v: SignalValueRef<'_>) -> String {
    match v {
        SignalValueRef::Event => "event".into(),
        SignalValueRef::Real(r) => format!("{r}"),
        SignalValueRef::String(s) => s.to_string(),
        b @ SignalValueRef::BitVec(_) => b.to_bit_string().unwrap_or_default(),
    }
}

/// Binary (with x/z/...) to hex; nibbles mixing known and unknown bits print as `X`.
fn to_hex(bits: &str) -> String {
    if bits.is_empty() || !bits.bytes().all(|b| b"01xzXZuwlh-".contains(&b)) {
        return bits.to_string();
    }
    let pad = (4 - bits.len() % 4) % 4;
    let lead = if bits.starts_with(['x', 'X', 'z', 'Z']) {
        bits.as_bytes()[0] as char
    } else {
        '0'
    };
    let full: String = std::iter::repeat_n(lead, pad).chain(bits.chars()).collect();
    full.as_bytes()
        .chunks(4)
        .map(|n| {
            if n.iter().all(|b| *b == b'0' || *b == b'1') {
                let v = n.iter().fold(0u8, |a, b| (a << 1) | (b - b'0'));
                char::from_digit(v as u32, 16).unwrap()
            } else if n.iter().all(|b| b.eq_ignore_ascii_case(&b'x')) {
                'x'
            } else if n.iter().all(|b| b.eq_ignore_ascii_case(&b'z')) {
                'z'
            } else {
                'X'
            }
        })
        .collect()
}

fn display(sig: &Sig, v: &str) -> String {
    match sig.width {
        Some(w) if w > 1 && sig.kind != "real" && sig.kind != "string" => to_hex(v),
        _ => v.to_string(),
    }
}

fn collect_vars(h: &Hierarchy) -> Vec<(String, VarRef)> {
    h.all_vars().map(|v| (h[v].full_name(h), v)).collect()
}

/// Glob (`*`, `?`) or exact match against a dotted path; a bare name also matches the last segment.
fn glob_re(p: &str) -> Regex {
    let mut r = String::from("^");
    for c in p.chars() {
        match c {
            '*' => r.push_str(".*"),
            '?' => r.push('.'),
            c => r.push_str(&regex::escape(&c.to_string())),
        }
    }
    r.push('$');
    Regex::new(&r).unwrap()
}

fn select(
    all: &[(String, VarRef)],
    args: &Value,
    default_cap: usize,
) -> Result<Vec<usize>, FmtError> {
    let globs: Vec<Regex> = match args.get("signals") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(glob_re).collect(),
        Some(Value::String(s)) => s.split(',').map(|x| glob_re(x.trim())).collect(),
        _ => vec![],
    };
    let re = arg_str(args, "pattern")
        .map(Regex::new)
        .transpose()
        .map_err(|e| FmtError::Args(format!("bad `pattern`: {e}")))?;
    let scope = arg_str(args, "scope");
    let mut idx: Vec<usize> = Vec::new();
    if !globs.is_empty() {
        // Keep the order the caller listed the signals in.
        for g in &globs {
            for (i, (p, _)) in all.iter().enumerate() {
                let last = p.rsplit('.').next().unwrap_or(p);
                if (g.is_match(p) || g.is_match(last)) && !idx.contains(&i) {
                    idx.push(i);
                }
            }
        }
        if idx.is_empty() {
            let names: Vec<&str> = all.iter().map(|(p, _)| p.as_str()).take(40).collect();
            return Err(FmtError::Args(format!(
                "no signal matched `signals`; available: {}",
                names.join(", ")
            )));
        }
    } else {
        idx = (0..all.len()).collect();
    }
    idx.retain(|&i| re.as_ref().is_none_or(|r| r.is_match(&all[i].0)));
    idx.retain(|&i| scope.is_none_or(|s| all[i].0.starts_with(&format!("{s}."))));
    if globs.is_empty() && re.is_none() && scope.is_none() {
        idx.truncate(default_cap);
    }
    Ok(idx)
}

fn open(path: &Path) -> Result<wellen::simple::Waveform, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > 4 << 30 {
        return Err(FmtError::TooLarge(format!(
            "{len} byte waveform; limit is 4 GiB"
        )));
    }
    wellen::simple::read(path).map_err(|e| FmtError::Parse(format!("{e}")))
}

/// Load the variables at `which` (indices into `collect_vars`).
fn load(
    path: &Path,
    which: impl FnOnce(&[(String, VarRef)]) -> Result<Vec<usize>, FmtError>,
) -> Result<Wave, FmtError> {
    let mut w = open(path)?;
    let all = collect_vars(w.hierarchy());
    let idx = which(&all)?;
    let h = w.hierarchy();
    let mut refs: Vec<SignalRef> = idx.iter().map(|&i| h[all[i].1].signal_ref()).collect();
    refs.sort_unstable_by_key(|r| r.index());
    refs.dedup();
    w.load_signals_multi_threaded(&refs);
    let times = w.time_table().to_vec();
    let mut cache: HashMap<SignalRef, Vec<(u64, String)>> = HashMap::new();
    for r in &refs {
        if let Some(s) = w.get_signal(*r) {
            let ch = s
                .iter_changes()
                .map(|(ti, v)| (times[ti as usize], value_str(v)))
                .collect();
            cache.insert(*r, ch);
        }
    }
    let h = w.hierarchy();
    let sigs = idx
        .iter()
        .map(|&i| {
            let v = all[i].1;
            let sref = h[v].signal_ref();
            Sig {
                path: all[i].0.clone(),
                width: h[v].length(h),
                kind: var_kind(h, v),
                sref,
                changes: cache.get(&sref).cloned().unwrap_or_default(),
            }
        })
        .collect();
    let (hier, times) = {
        let (h, t) = (w.hierarchy().clone(), times);
        (h, t)
    };
    Ok(Wave {
        hier,
        times,
        sigs,
        all,
    })
}

fn span(w: &Wave) -> (u64, u64) {
    (
        w.times.first().copied().unwrap_or(0),
        w.times.last().copied().unwrap_or(0),
    )
}

fn scope_tree(h: &Hierarchy, s: ScopeRef, depth: usize, max_depth: usize, out: &mut Vec<Value>) {
    let sc = &h[s];
    out.push(json!({
        "path": sc.full_name(h), "type": format!("{:?}", sc.scope_type()).to_lowercase(), "depth": depth,
        "signals": sc.vars(h).count(), "children": sc.scopes(h).count(),
    }));
    if depth < max_depth {
        for c in sc.scopes(h) {
            scope_tree(h, c, depth + 1, max_depth, out);
        }
    }
}

fn inspect(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let cap = arg_usize(args, "max_signals", 2000)?;
    let w = load(path, |all| Ok((0..all.len().min(cap)).collect()))?;
    let h = &w.hier;
    let mut scopes = Vec::new();
    for s in h.scopes() {
        scope_tree(h, s, 0, arg_usize(args, "max_depth", 6)?, &mut scopes);
    }
    let (t0, t1) = span(&w);
    let mut signals: Vec<Value> = w
        .sigs
        .iter()
        .map(|s| json!({"path": s.path, "width": s.width, "type": s.kind, "transitions": s.changes.len().saturating_sub(1),
                         "initial": s.changes.first().map(|c| display(s, &c.1)), "final": s.changes.last().map(|c| display(s, &c.1))}))
        .collect();
    let truncated =
        signals.len() > ctx.max_rows || w.all.len() > w.sigs.len() || scopes.len() > ctx.max_rows;
    signals.truncate(ctx.max_rows);
    scopes.truncate(ctx.max_rows);
    let mut busiest: Vec<&Sig> = w.sigs.iter().collect();
    busiest.sort_by_key(|s| std::cmp::Reverse(s.changes.len()));
    let unique: std::collections::HashSet<SignalRef> = w.sigs.iter().map(|s| s.sref).collect();
    let summary = json!({
        "file_format": format!("{:?}", h.file_format()).to_lowercase(),
        "date": h.date(), "version": h.version(),
        "timescale": timescale_str(h),
        "time_start": t0, "time_end": t1, "time_steps": w.times.len(),
        "signal_count": w.all.len(), "unique_signals": unique.len(),
        "loaded_signals": w.sigs.len(),
        "scopes": scopes,
        "signals": signals,
        "busiest": busiest.iter().take(10).map(|s| json!({"path": s.path, "transitions": s.changes.len().saturating_sub(1)})).collect::<Vec<_>>(),
    });
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let w = load(path, |all| select(all, args, 200))?;
    let kind = arg_str(args, "kind").unwrap_or(if args.get("time").is_some() {
        "values_at"
    } else {
        "transitions"
    });
    match kind {
        "values_at" | "value" => {
            let t = arg_num(args, "time")?
                .ok_or_else(|| FmtError::Args("`time` is required for values_at".into()))?;
            let rows = w
                .sigs
                .iter()
                .map(|s| {
                    let v = s.value_at(t).unwrap_or("");
                    vec![
                        s.path.clone(),
                        s.width.map(|x| x.to_string()).unwrap_or_default(),
                        v.to_string(),
                        display(s, v),
                    ]
                })
                .collect();
            let (rows, outputs, truncated) = rows_result(
                ctx,
                "values-at",
                &["signal", "width", "value", "display"],
                rows,
                false,
            )?;
            Ok(OpResult {
                summary: json!({"query": "values_at", "time": t, "timescale": timescale_str(&w.hier), "rows": rows}),
                outputs,
                truncated,
            })
        }
        "transitions" => {
            let (t0, t1) = span(&w);
            let from = arg_num(args, "from")?.unwrap_or(t0);
            let to = arg_num(args, "to")?.unwrap_or(t1);
            let mut ev: Vec<(u64, usize, &str)> = Vec::new();
            for (i, s) in w.sigs.iter().enumerate() {
                for (t, v) in &s.changes {
                    if *t >= from && *t <= to {
                        ev.push((*t, i, v));
                    }
                }
            }
            ev.sort_by_key(|e| (e.0, e.1));
            let n = ev.len();
            let rows = ev
                .into_iter()
                .map(|(t, i, v)| {
                    vec![
                        t.to_string(),
                        w.sigs[i].path.clone(),
                        v.to_string(),
                        display(&w.sigs[i], v),
                    ]
                })
                .collect();
            let (rows, outputs, truncated) = rows_result(
                ctx,
                "transitions",
                &["time", "signal", "value", "display"],
                rows,
                false,
            )?;
            Ok(OpResult {
                summary: json!({"query": "transitions", "from": from, "to": to, "timescale": timescale_str(&w.hier),
                                "signals": w.sigs.len(), "transitions": n, "rows": rows}),
                outputs,
                truncated,
            })
        }
        k => Err(FmtError::Args(format!(
            "unknown query kind `{k}`; use values_at or transitions"
        ))),
    }
}

// ---------- render ----------

const W: f32 = 1000.0;
const LABEL_W: f32 = 210.0;
const X0: f32 = 220.0;
const X1: f32 = 985.0;
const ROW_H: f32 = 30.0;
const TOP: f32 = 96.0;

fn nice_step(span: f64, target: usize) -> f64 {
    let raw = span / target as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let n = raw / mag;
    (if n < 1.5 {
        1.0
    } else if n < 3.0 {
        2.0
    } else if n < 7.0 {
        5.0
    } else {
        10.0
    }) * mag
}

struct View {
    from: u64,
    to: u64,
}

impl View {
    fn x(&self, t: u64) -> f32 {
        let span = (self.to - self.from).max(1) as f64;
        X0 + ((t.clamp(self.from, self.to) - self.from) as f64 / span * (X1 - X0) as f64) as f32
    }
}

/// Highlight for a diff row: background tint, a tag, and whether the signal is missing from this file.
struct RowTint {
    fill: &'static str,
    color: &'static str,
    tag: &'static str,
    absent: bool,
}

fn wave_svg(
    title: &str,
    subtitle: &str,
    sigs: &[&Sig],
    tints: &[Option<RowTint>],
    view: &View,
    unit: (u32, Option<i8>),
    marker: Option<(u64, &str)>,
) -> String {
    let height = TOP + sigs.len() as f32 * ROW_H + 30.0;
    let mut s = String::new();
    let _ = writeln!(
        s,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{W}\" height=\"{height}\" viewBox=\"0 0 {W} {height}\" font-family=\"Helvetica Neue, Helvetica, Arial, sans-serif\">"
    );
    let _ = writeln!(
        s,
        "<rect width=\"{W}\" height=\"{height}\" fill=\"#ffffff\"/>"
    );
    let _ = writeln!(
        s,
        "<text x=\"16\" y=\"32\" font-size=\"20\" font-weight=\"700\" fill=\"#1d1d1f\">{}</text>",
        xml_esc(title)
    );
    let _ = writeln!(
        s,
        "<text x=\"16\" y=\"54\" font-size=\"13\" fill=\"#555\">{}</text>",
        xml_esc(subtitle)
    );
    // Time axis.
    let span = (view.to - view.from).max(1) as f64;
    let step = nice_step(span, 8).max(1.0);
    let mut t = (view.from as f64 / step).ceil() * step;
    let bottom = TOP + sigs.len() as f32 * ROW_H;
    let _ = writeln!(
        s,
        "<line x1=\"{X0}\" y1=\"{}\" x2=\"{X1}\" y2=\"{}\" stroke=\"#999\"/>",
        TOP - 12.0,
        TOP - 12.0
    );
    while t <= view.to as f64 + 0.5 {
        let x = view.x(t as u64);
        let _ = writeln!(s, "<line x1=\"{x:.1}\" y1=\"{:.1}\" x2=\"{x:.1}\" y2=\"{bottom:.1}\" stroke=\"#ececec\"/>", TOP - 12.0);
        let _ = writeln!(
            s,
            "<line x1=\"{x:.1}\" y1=\"{:.1}\" x2=\"{x:.1}\" y2=\"{:.1}\" stroke=\"#999\"/>",
            TOP - 16.0,
            TOP - 12.0
        );
        let label = tick_label(t as u64, step, unit);
        let _ = writeln!(s, "<text x=\"{x:.1}\" y=\"{:.1}\" font-size=\"11\" fill=\"#555\" text-anchor=\"middle\">{label}</text>", TOP - 20.0);
        t += step;
    }
    let mono = "font-family=\"Menlo, SF Mono, DejaVu Sans Mono, monospace\"";
    for (i, sig) in sigs.iter().enumerate() {
        let y = TOP + i as f32 * ROW_H;
        let (hi, lo, mid) = (y + 6.0, y + ROW_H - 8.0, y + ROW_H / 2.0 - 1.0);
        if i % 2 == 1 {
            let _ = writeln!(
                s,
                "<rect x=\"0\" y=\"{y:.1}\" width=\"{W}\" height=\"{ROW_H}\" fill=\"#f7f8fa\"/>"
            );
        }
        let tint = tints.get(i).and_then(Option::as_ref);
        if let Some(t) = tint {
            let _ = writeln!(
                s,
                "<rect x=\"0\" y=\"{y:.1}\" width=\"{W}\" height=\"{ROW_H}\" fill=\"{}\"/>",
                t.fill
            );
            let _ = writeln!(
                s,
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"14\" rx=\"7\" fill=\"#ffffff\" stroke=\"{}\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10\" font-weight=\"700\" fill=\"{}\" text-anchor=\"middle\">{}</text>",
                6.0,
                mid - 6.0,
                t.tag.len() as f32 * 6.2 + 10.0,
                t.color,
                6.0 + (t.tag.len() as f32 * 6.2 + 10.0) / 2.0,
                mid + 4.0,
                t.color,
                t.tag
            );
        }
        // Menlo 12px is ~7.2px per char; keep the tail of long paths inside the label column.
        let n = sig.path.chars().count();
        let budget = if tint.is_some() { 18usize } else { 26 };
        let keep = budget.saturating_sub(
            sig.width
                .filter(|w| *w > 1)
                .map(|w| format!("[{}:0]", w - 1).len())
                .unwrap_or(0),
        );
        let name = if n > keep {
            format!(
                "…{}",
                sig.path.chars().skip(n - keep + 1).collect::<String>()
            )
        } else {
            sig.path.clone()
        };
        let width_txt = match sig.width {
            Some(w) if w > 1 => format!("[{}:0]", w - 1),
            _ => String::new(),
        };
        let _ = writeln!(
            s,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12\" fill=\"#1d1d1f\" text-anchor=\"end\" {mono}>{}<tspan fill=\"#888\">{}</tspan></text>",
            LABEL_W,
            mid + 4.0,
            xml_esc(&name),
            xml_esc(&width_txt)
        );
        if tint.is_some_and(|t| t.absent) {
            let _ = writeln!(
                s,
                "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12\" font-style=\"italic\" fill=\"#777\" text-anchor=\"middle\">not in this file</text>",
                (X0 + X1) / 2.0,
                mid + 4.0
            );
            continue;
        }
        // Segments within the view: (start, end, value).
        let mut segs: Vec<(u64, u64, &str)> = Vec::new();
        let start_val = sig.value_at(view.from);
        let mut cur_t = view.from;
        let mut cur_v = start_val;
        for (t, v) in sig
            .changes
            .iter()
            .filter(|c| c.0 > view.from && c.0 <= view.to)
        {
            if let Some(cv) = cur_v {
                segs.push((cur_t, *t, cv));
            }
            cur_t = *t;
            cur_v = Some(v.as_str());
        }
        if let Some(cv) = cur_v {
            segs.push((cur_t, view.to, cv));
        }
        if sig.kind == "event" {
            for (t, _) in sig
                .changes
                .iter()
                .filter(|c| c.0 >= view.from && c.0 <= view.to)
            {
                let x = view.x(*t);
                let _ = writeln!(s, "<line x1=\"{x:.1}\" y1=\"{hi:.1}\" x2=\"{x:.1}\" y2=\"{lo:.1}\" stroke=\"#1b7f3b\" stroke-width=\"1.5\"/><path d=\"M{:.1},{:.1} L{x:.1},{hi:.1} L{:.1},{:.1}\" fill=\"none\" stroke=\"#1b7f3b\"/>", x - 3.0, hi + 4.0, x + 3.0, hi + 4.0);
            }
            continue;
        }
        if sig.is_bit() {
            let mut d = String::new();
            let mut prev_y: Option<f32> = None;
            for &(a, b, v) in &segs {
                let (xa, xb) = (view.x(a), view.x(b));
                match v {
                    "1" | "h" | "H" => {
                        if let Some(py) = prev_y {
                            let _ = write!(d, "L{xa:.1},{py:.1} ");
                        }
                        let _ = write!(
                            d,
                            "{}{xa:.1},{hi:.1} L{xb:.1},{hi:.1} ",
                            if prev_y.is_some() { "L" } else { "M" }
                        );
                        prev_y = Some(hi);
                    }
                    "0" | "l" | "L" => {
                        if let Some(py) = prev_y {
                            let _ = write!(d, "L{xa:.1},{py:.1} ");
                        }
                        let _ = write!(
                            d,
                            "{}{xa:.1},{lo:.1} L{xb:.1},{lo:.1} ",
                            if prev_y.is_some() { "L" } else { "M" }
                        );
                        prev_y = Some(lo);
                    }
                    "z" | "Z" => {
                        let _ = writeln!(s, "<line x1=\"{xa:.1}\" y1=\"{mid:.1}\" x2=\"{xb:.1}\" y2=\"{mid:.1}\" stroke=\"#c9a400\" stroke-width=\"1.6\"/>");
                        prev_y = None;
                    }
                    _ => {
                        let _ = writeln!(s, "<rect x=\"{xa:.1}\" y=\"{hi:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"#f6c9c9\" stroke=\"#c0392b\"/>", (xb - xa).max(0.5), lo - hi);
                        prev_y = None;
                    }
                }
            }
            if !d.is_empty() {
                let _ = writeln!(
                    s,
                    "<path d=\"{}\" fill=\"none\" stroke=\"#1b7f3b\" stroke-width=\"1.6\"/>",
                    d.trim()
                );
            }
        } else {
            for &(a, b, v) in &segs {
                let (xa, xb) = (view.x(a), view.x(b));
                let txt = display(sig, v);
                let unknown = txt.contains(['x', 'X']);
                let hiz = !unknown && txt.chars().all(|c| c == 'z');
                let (fill, stroke) = if unknown {
                    ("#f6c9c9", "#c0392b")
                } else if hiz {
                    ("none", "#c9a400")
                } else {
                    ("#e3f1e6", "#1b7f3b")
                };
                let e = 3.0f32.min((xb - xa) / 2.0);
                let _ = writeln!(
                    s,
                    "<path d=\"M{xa:.1},{mid:.1} L{:.1},{hi:.1} L{:.1},{hi:.1} L{xb:.1},{mid:.1} L{:.1},{lo:.1} L{:.1},{lo:.1} Z\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"1.2\"/>",
                    xa + e,
                    xb - e,
                    xb - e,
                    xa + e
                );
                let room = ((xb - xa - 8.0) / 6.6).floor() as usize;
                if room >= 1 {
                    let shown = if txt.chars().count() <= room {
                        txt.clone()
                    } else if room >= 2 {
                        txt.chars().take(room - 1).collect::<String>() + "…"
                    } else {
                        String::new()
                    };
                    if !shown.is_empty() {
                        let _ = writeln!(
                            s,
                            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" fill=\"#123\" text-anchor=\"middle\" {mono}>{}</text>",
                            (xa + xb) / 2.0,
                            mid + 4.0,
                            xml_esc(&shown)
                        );
                    }
                }
            }
        }
    }
    if let Some((t, label)) = marker {
        if t >= view.from && t <= view.to {
            let x = view.x(t);
            let _ = writeln!(s, "<line x1=\"{x:.1}\" y1=\"{:.1}\" x2=\"{x:.1}\" y2=\"{bottom:.1}\" stroke=\"#d62728\" stroke-width=\"1.5\" stroke-dasharray=\"5 3\"/>", TOP - 12.0);
            let _ = writeln!(s, "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12\" font-weight=\"700\" fill=\"#d62728\">{}</text>", x + 4.0, bottom + 18.0, xml_esc(label));
        }
    }
    s.push_str("</svg>\n");
    s
}

fn window(args: &Value, full: (u64, u64)) -> Result<View, FmtError> {
    let from = arg_num(args, "from")?.unwrap_or(full.0);
    let to = arg_num(args, "to")?.unwrap_or(full.1).max(from + 1);
    Ok(View { from, to })
}

fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let max = arg_usize(args, "max_signals", 40)?;
    let w = load(path, |all| select(all, args, max))?;
    let sigs: Vec<&Sig> = w.sigs.iter().take(max).collect();
    if sigs.is_empty() {
        return Err(FmtError::Args("no signals selected".into()));
    }
    let view = window(args, span(&w))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("waveform");
    let sub = format!(
        "{} of {} signals · time {}–{} · timescale {}",
        sigs.len(),
        w.all.len(),
        view.from,
        view.to,
        timescale_str(&w.hier).unwrap_or_else(|| "unknown".into())
    );
    let svg = wave_svg(name, &sub, &sigs, &[], &view, time_unit(&w.hier), None);
    let outputs = write_svg_png(
        ctx,
        &format!("{}-wave", file_stem(path)),
        &svg,
        arg_usize(args, "width", 1600)? as u32,
        None,
    )?;
    Ok(OpResult {
        summary: json!({"signals_drawn": sigs.len(), "signal_count": w.all.len(), "from": view.from, "to": view.to}),
        outputs,
        truncated: w.sigs.len() > sigs.len(),
    })
}

// ---------- convert ----------

fn vcd_id(mut n: usize) -> String {
    let mut s = String::new();
    loop {
        s.push((b'!' + (n % 94) as u8) as char);
        n /= 94;
        if n == 0 {
            break;
        }
    }
    s
}

fn vcd_scope_type(t: wellen::ScopeType) -> &'static str {
    match t {
        wellen::ScopeType::Task => "task",
        wellen::ScopeType::Function => "function",
        wellen::ScopeType::Begin => "begin",
        wellen::ScopeType::Fork => "fork",
        _ => "module",
    }
}

fn write_vcd(w: &Wave, out: &Path) -> Result<usize, FmtError> {
    use std::io::Write;
    let h = &w.hier;
    let mut f = std::io::BufWriter::new(std::fs::File::create(out)?);
    let ids: HashMap<SignalRef, String> = {
        let mut m = HashMap::new();
        for s in &w.sigs {
            let n = m.len();
            m.entry(s.sref).or_insert_with(|| vcd_id(n));
        }
        m
    };
    let by_ref: HashMap<VarRef, &Sig> = w
        .all
        .iter()
        .filter_map(|(p, v)| w.sigs.iter().find(|s| &s.path == p).map(|s| (*v, s)))
        .collect();
    writeln!(f, "$date {} $end", h.date().trim())?;
    writeln!(
        f,
        "$version {} (converted by theuth formats-firmware) $end",
        h.version().trim()
    )?;
    if let Some(ts) = timescale_str(h) {
        writeln!(f, "$timescale {ts} $end")?;
    }
    fn var_line(h: &Hierarchy, v: VarRef, sig: &Sig, id: &str) -> String {
        let var = &h[v];
        let tpe = match sig.kind.as_str() {
            "real" => "real",
            "string" => "string",
            "event" => "event",
            "integer" => "integer",
            "parameter" => "parameter",
            "reg" => "reg",
            _ => "wire",
        };
        format!(
            "$var {tpe} {} {id} {} $end",
            sig.width.unwrap_or(1),
            var.name(h)
        )
    }
    fn scope_rec(
        h: &Hierarchy,
        s: ScopeRef,
        f: &mut impl std::io::Write,
        by_ref: &HashMap<VarRef, &Sig>,
        ids: &HashMap<SignalRef, String>,
    ) -> std::io::Result<()> {
        let sc = &h[s];
        writeln!(
            f,
            "$scope {} {} $end",
            vcd_scope_type(sc.scope_type()),
            sc.name(h)
        )?;
        for v in sc.vars(h) {
            if let Some(sig) = by_ref.get(&v) {
                writeln!(f, "{}", var_line(h, v, sig, &ids[&sig.sref]))?;
            }
        }
        for c in sc.scopes(h) {
            scope_rec(h, c, f, by_ref, ids)?;
        }
        writeln!(f, "$upscope $end")
    }
    for v in h.vars() {
        if let Some(sig) = by_ref.get(&v) {
            writeln!(f, "{}", var_line(h, v, sig, &ids[&sig.sref]))?;
        }
    }
    for s in h.scopes() {
        scope_rec(h, s, &mut f, &by_ref, &ids)?;
    }
    writeln!(f, "$enddefinitions $end")?;
    let mut ev: BTreeMap<u64, Vec<(&str, &Sig)>> = BTreeMap::new();
    let mut seen = std::collections::HashSet::new();
    for s in &w.sigs {
        if seen.insert(s.sref) {
            for (t, v) in &s.changes {
                ev.entry(*t).or_default().push((v.as_str(), s));
            }
        }
    }
    let mut n = 0;
    for (t, changes) in ev {
        writeln!(f, "#{t}")?;
        for (v, s) in changes {
            let id = &ids[&s.sref];
            match s.kind.as_str() {
                "real" => writeln!(f, "r{v} {id}")?,
                "string" => writeln!(f, "s{} {id}", v.replace(' ', "\\x20"))?,
                "event" => writeln!(f, "1{id}")?,
                _ if s.width == Some(1) => writeln!(f, "{v}{id}")?,
                _ => writeln!(f, "b{v} {id}")?,
            }
            n += 1;
        }
    }
    f.flush()?;
    Ok(n)
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    match to {
        "csv" => {
            let w = load(path, |all| select(all, args, usize::MAX))?;
            let (t0, t1) = span(&w);
            let from = arg_num(args, "from")?.unwrap_or(t0);
            let till = arg_num(args, "to")?.unwrap_or(t1);
            let mut ev: Vec<(u64, usize, &str)> = Vec::new();
            for (i, s) in w.sigs.iter().enumerate() {
                ctx.check_deadline()?;
                ev.extend(
                    s.changes
                        .iter()
                        .filter(|c| c.0 >= from && c.0 <= till)
                        .map(|(t, v)| (*t, i, v.as_str())),
                );
            }
            ev.sort_by_key(|e| (e.0, e.1));
            let rows: Vec<Vec<String>> = ev
                .iter()
                .map(|(t, i, v)| {
                    vec![
                        t.to_string(),
                        w.sigs[*i].path.clone(),
                        v.to_string(),
                        display(&w.sigs[*i], v),
                    ]
                })
                .collect();
            let out = ctx.out_path(&file_stem(path), "csv");
            formats::table::write_csv(
                &[
                    "time".into(),
                    "signal".into(),
                    "value".into(),
                    "display".into(),
                ],
                &rows,
                &out,
            )?;
            Ok(OpResult {
                summary: json!({"written": out.display().to_string(), "rows": rows.len(), "signals": w.sigs.len(), "timescale": timescale_str(&w.hier)}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "vcd" => {
            let w = load(path, |all| select(all, args, usize::MAX))?;
            let out = ctx.out_path(&file_stem(path), "vcd");
            let n = write_vcd(&w, &out)?;
            let mut o = Output::file(&out);
            o.kind = formats::OutputKind::Text;
            o.mime = "text/x-vcd".into();
            Ok(OpResult {
                summary: json!({"written": out.display().to_string(), "signals": w.sigs.len(), "value_changes": n, "timescale": timescale_str(&w.hier)}),
                outputs: vec![o],
                truncated: false,
            })
        }
        t => Err(FmtError::Unsupported(format!(
            "convert waveform to `{t}`; targets: csv, vcd"
        ))),
    }
}

// ---------- diff ----------

/// First time the two change lists disagree (value at that time differs).
fn first_divergence(a: &Sig, b: &Sig) -> Option<u64> {
    let mut times: Vec<u64> = a.changes.iter().chain(&b.changes).map(|c| c.0).collect();
    times.sort_unstable();
    times.dedup();
    times.into_iter().find(|&t| a.value_at(t) != b.value_at(t))
}

fn diff(ctx: &Ctx, pa: &Path, pb: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let wa = load(pa, |all| select(all, args, usize::MAX))?;
    let wb = load(pb, |all| select(all, args, usize::MAX))?;
    let ma: BTreeMap<&str, &Sig> = wa.sigs.iter().map(|s| (s.path.as_str(), s)).collect();
    let mb: BTreeMap<&str, &Sig> = wb.sigs.iter().map(|s| (s.path.as_str(), s)).collect();
    let added: Vec<&str> = mb
        .keys()
        .filter(|k| !ma.contains_key(*k))
        .copied()
        .collect();
    let removed: Vec<&str> = ma
        .keys()
        .filter(|k| !mb.contains_key(*k))
        .copied()
        .collect();
    let mut diverged: Vec<(u64, &str)> = Vec::new();
    let mut rows = Vec::new();
    let mut width_changed = Vec::new();
    for (p, a) in &ma {
        ctx.check_deadline()?;
        let Some(b) = mb.get(p) else { continue };
        if a.width != b.width {
            width_changed.push(json!({"signal": p, "before": a.width, "after": b.width}));
        }
        if let Some(t) = first_divergence(a, b) {
            diverged.push((t, p));
            let (va, vb) = (a.value_at(t).unwrap_or(""), b.value_at(t).unwrap_or(""));
            rows.push(vec![
                p.to_string(),
                t.to_string(),
                display(a, va),
                display(b, vb),
                a.changes.len().to_string(),
                b.changes.len().to_string(),
            ]);
        }
    }
    diverged.sort();
    rows.sort_by_key(|r| r[1].parse::<u64>().unwrap_or(0));
    let first = diverged.first().copied();
    let n_div = rows.len();
    let (rows, mut outputs, truncated) = rows_result(
        ctx,
        "wave-diff",
        &[
            "signal",
            "first_divergence",
            "before",
            "after",
            "changes_before",
            "changes_after",
        ],
        rows,
        false,
    )?;
    let ts_a = timescale_str(&wa.hier);
    let ts_b = timescale_str(&wb.hier);
    let summary = json!({
        "identical": added.is_empty() && removed.is_empty() && n_div == 0 && width_changed.is_empty(),
        "timescale": {"before": ts_a, "after": ts_b},
        "span": {"before": span(&wa), "after": span(&wb)},
        "signals": {"before": wa.sigs.len(), "after": wb.sigs.len(), "common": ma.len() - removed.len()},
        "added": added, "removed": removed, "width_changed": width_changed,
        "diverged_count": n_div,
        "first_divergence": first.map(|(t, p)| json!({"time": t, "signal": p})),
        "diverged": rows,
    });
    if arg_bool(args, "visual", true) && (n_div > 0 || !added.is_empty() || !removed.is_empty()) {
        let max = arg_usize(args, "max_signals", 24)?;
        // Diverged signals first (earliest first), then the rest of the common ones.
        let mut pick: Vec<&str> = diverged.iter().map(|d| d.1).collect();
        let rest: Vec<&str> = ma
            .keys()
            .filter(|k| mb.contains_key(*k) && !pick.contains(k))
            .copied()
            .collect();
        pick.extend(rest);
        pick.truncate(max - (added.len() + removed.len()).min(max / 2));
        let (sa, sb) = (span(&wa), span(&wb));
        let full = (sa.0.min(sb.0), sa.1.max(sb.1));
        let view = window(args, full)?;
        // Same rows in both images: common signals, then added ones, then removed ones.
        let room = max.saturating_sub(pick.len());
        let added_show: Vec<&str> = added
            .iter()
            .copied()
            .take(room.div_ceil(2).max(room.saturating_sub(removed.len())))
            .collect();
        let removed_show: Vec<&str> = removed
            .iter()
            .copied()
            .take(room - added_show.len())
            .collect();
        let empty = |s: &Sig| Sig {
            changes: vec![],
            ..s.clone()
        };
        let ghosts_a: Vec<Sig> = added_show.iter().map(|p| empty(mb[p])).collect();
        let ghosts_b: Vec<Sig> = removed_show.iter().map(|p| empty(ma[p])).collect();
        let mut sigs_a: Vec<&Sig> = pick.iter().map(|p| ma[p]).collect();
        let mut sigs_b: Vec<&Sig> = pick.iter().map(|p| mb[p]).collect();
        let mut tints_a: Vec<Option<RowTint>> = pick.iter().map(|_| None).collect();
        let mut tints_b: Vec<Option<RowTint>> = pick.iter().map(|_| None).collect();
        let green = |absent| {
            Some(RowTint {
                fill: "#e6f4ea",
                color: "#1b7f3b",
                tag: "added",
                absent,
            })
        };
        let red = |absent| {
            Some(RowTint {
                fill: "#fbe7e7",
                color: "#c0392b",
                tag: "removed",
                absent,
            })
        };
        for (i, p) in added_show.iter().enumerate() {
            sigs_a.push(&ghosts_a[i]);
            tints_a.push(green(true));
            sigs_b.push(mb[p]);
            tints_b.push(green(false));
        }
        for (i, p) in removed_show.iter().enumerate() {
            sigs_a.push(ma[p]);
            tints_a.push(red(false));
            sigs_b.push(&ghosts_b[i]);
            tints_b.push(red(true));
        }
        let label = first.map(|(t, _)| (t, format!("first divergence @ {t}")));
        let marker = label.as_ref().map(|(t, l)| (*t, l.as_str()));
        let na = pa.file_name().and_then(|s| s.to_str()).unwrap_or("before");
        let nb = pb.file_name().and_then(|s| s.to_str()).unwrap_or("after");
        let sub = format!(
            "{} diverged · {} added · {} removed · time {}–{}",
            n_div,
            added.len(),
            removed.len(),
            view.from,
            view.to
        );
        let unit = time_unit(&wa.hier);
        let svg_a = wave_svg(
            &format!("Before: {na}"),
            &sub,
            &sigs_a,
            &tints_a,
            &view,
            unit,
            marker,
        );
        let svg_b = wave_svg(
            &format!("After: {nb}"),
            &sub,
            &sigs_b,
            &tints_b,
            &view,
            unit,
            marker,
        );
        let w = arg_usize(args, "width", 1600)? as u32;
        let mut o = write_svg_png(ctx, "wave-before", &svg_a, w, Some("before"))?;
        o.extend(write_svg_png(ctx, "wave-after", &svg_b, w, Some("after"))?);
        o.append(&mut outputs);
        outputs = o;
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

fn schema(op: Op) -> Value {
    let sel = json!({
        "signals": {"type": ["array", "string"], "items": {"type": "string"}, "description": "Signals by dotted path or glob (\"top.cpu.*\", \"*clk\"); a bare name also matches the last path segment. Default: all (render caps at max_signals)"},
        "pattern": {"type": "string", "description": "Regex over full signal paths"},
        "scope": {"type": "string", "description": "Only signals under this dotted scope path"}
    });
    let window = json!({
        "from": {"type": ["integer", "string"], "description": "Window start, in file time units (see timescale)"},
        "to": {"type": ["integer", "string"], "description": "Window end, in file time units"}
    });
    let merge = |a: &Value, b: Value| {
        let mut m = a.as_object().unwrap().clone();
        m.extend(b.as_object().unwrap().clone());
        Value::Object(m)
    };
    match op {
        Op::Inspect => json!({"type": "object", "properties": {
            "max_depth": {"type": "integer", "default": 6, "description": "Deepest scope level listed"},
            "max_signals": {"type": "integer", "default": 2000, "description": "Load at most this many signals for transition counts"}
        }}),
        Op::Query => {
            json!({"type": "object", "properties": merge(&merge(&sel, window.clone()), json!({
                "kind": {"type": "string", "enum": ["values_at", "transitions"], "description": "values_at: every selected signal's value at `time`; transitions: value changes in [from, to]. Default: values_at when `time` is given"},
                "time": {"type": ["integer", "string"], "description": "values_at: the time, in file time units"}
            }))})
        }
        Op::Render => json!({"type": "object", "properties": merge(&merge(&sel, window), json!({
            "max_signals": {"type": "integer", "default": 40, "description": "Rows drawn"},
            "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels"}
        }))}),
        Op::Convert => {
            json!({"type": "object", "description": "to=csv: one row per value change (time, signal, binary value, hex display); to=vcd: VCD text of the selected signals (FST → VCD)", "properties": merge(&sel, window)})
        }
        Op::Diff => {
            json!({"type": "object", "description": "Signals added/removed and, per common signal, the first time the values diverge.", "properties": merge(&merge(&sel, window), json!({
                "visual": {"type": "boolean", "default": true, "description": "Before/after waveform PNGs on one time axis, diverged signals first, with a marker at the first divergence"},
                "max_signals": {"type": "integer", "default": 24, "description": "Rows in the diff images"},
                "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels"}
            }))})
        }
        Op::Edit => json!({"type": "object"}),
    }
}

macro_rules! wave_format {
    ($t:ty, $info:expr, $sniff:expr) => {
        impl Format for $t {
            fn info(&self) -> &'static FormatInfo {
                &$info
            }
            fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
                let f: fn(&Path, &[u8]) -> u8 = $sniff;
                f(path, head)
            }
            fn args_schema(&self, op: Op) -> Value {
                schema(op)
            }
            fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
                inspect(ctx, path, args)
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
            fn diff(
                &self,
                ctx: &Ctx,
                a: &Path,
                b: &Path,
                args: &Value,
            ) -> Result<OpResult, FmtError> {
                diff(ctx, a, b, args)
            }
        }
    };
}

wave_format!(VcdFormat, VCD_INFO, |path, head| {
    let text = String::from_utf8_lossy(head);
    let t = text.trim_start();
    let looks = [
        "$date",
        "$version",
        "$timescale",
        "$scope",
        "$comment",
        "$var",
    ]
    .iter()
    .any(|k| t.starts_with(k));
    match (crate::lower_ext(path) == "vcd", looks) {
        (true, true) => 100,
        (false, true) => 70,
        (true, false) => 30,
        _ => 0,
    }
});

wave_format!(FstFormat, FST_INFO, |path, head| {
    // FST starts with a header block: type 0 followed by a 64-bit section length of 329.
    let header = head.len() >= 9 && head[0] == 0 && head[1..9] == 329u64.to_be_bytes();
    match (crate::lower_ext(path) == "fst", header) {
        (true, true) => 100,
        (false, true) => 60,
        (true, false) => 40,
        _ => 0,
    }
});

wave_format!(GhwFormat, GHW_INFO, |path, head| {
    match (
        crate::lower_ext(path) == "ghw",
        head.starts_with(b"GHDLwave\n"),
    ) {
        (_, true) => 100,
        (true, false) => 30,
        _ => 0,
    }
});

#[cfg(test)]
mod tests {
    use super::{tick_label, to_hex};

    #[test]
    fn hex_of_bits() {
        assert_eq!(to_hex("10100101"), "a5");
        assert_eq!(to_hex("101"), "5");
        assert_eq!(to_hex("xxxx0001"), "x1");
        assert_eq!(to_hex("zzzzzzzz"), "zz");
        assert_eq!(to_hex("10x1"), "X");
    }

    #[test]
    fn axis_labels_pick_readable_units() {
        assert_eq!(tick_label(20_000_000, 20_000_000.0, (1, Some(-15))), "20ns");
        assert_eq!(tick_label(40, 20.0, (1, Some(-9))), "40ns");
        assert_eq!(tick_label(2500, 500.0, (1, Some(-12))), "2500ps");
        assert_eq!(tick_label(15_000, 5_000.0, (1, Some(-12))), "15ns");
        assert_eq!(tick_label(7, 1.0, (1, None)), "7");
    }
}
