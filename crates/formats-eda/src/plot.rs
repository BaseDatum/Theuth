//! Waveform plots as SVG: stacked panels sharing an x axis, linear or log x, min/max decimation per pixel column.

use crate::{eng, esc, f};
use std::fmt::Write as _;

pub(crate) struct Trace {
    pub name: String,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    /// Palette index (traces of the same signal across steps share a colour family).
    pub color: usize,
    pub dashed: bool,
}

pub(crate) struct Panel {
    pub y_label: String,
    pub traces: Vec<Trace>,
    /// Fixed y range (for before/after pairs); else fitted.
    pub y_range: Option<(f64, f64)>,
}

pub(crate) struct Chart<'a> {
    pub title: &'a str,
    pub subtitle: &'a str,
    pub x_label: &'a str,
    pub log_x: bool,
    pub x_range: Option<(f64, f64)>,
    pub panels: Vec<Panel>,
}

const PALETTE: [&str; 12] = [
    "#1f77b4", "#d62728", "#2ca02c", "#ff7f0e", "#9467bd", "#17becf", "#8c564b", "#e377c2",
    "#7f7f7f", "#bcbd22", "#393b79", "#ad494a",
];

pub(crate) fn color(i: usize) -> &'static str {
    PALETTE[i % PALETTE.len()]
}

/// "Nice" linear ticks covering [lo, hi].
fn lin_ticks(lo: f64, hi: f64, target: usize) -> Vec<f64> {
    let span = (hi - lo).abs();
    if span <= 0.0 || !span.is_finite() {
        return vec![lo];
    }
    let raw = span / target.max(1) as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| span / s <= target as f64 + 0.5)
        .unwrap_or(10.0 * mag);
    let start = (lo / step).ceil() * step;
    let mut v = Vec::new();
    let mut t = start;
    while t <= hi + step * 1e-9 && v.len() < 50 {
        v.push(if t.abs() < step * 1e-9 { 0.0 } else { t });
        t += step;
    }
    v
}

/// Fitted range with 5 % headroom; flat signals get ±1 or ±10 %.
pub(crate) fn fit_range(vals: impl Iterator<Item = f64>) -> (f64, f64) {
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for v in vals.filter(|v| v.is_finite()) {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if !lo.is_finite() {
        return (0.0, 1.0);
    }
    if hi - lo <= f64::EPSILON * hi.abs().max(1.0) {
        let d = if lo == 0.0 { 1.0 } else { lo.abs() * 0.1 };
        return (lo - d, hi + d);
    }
    let pad = (hi - lo) * 0.05;
    (lo - pad, hi + pad)
}

pub(crate) fn chart_svg(c: &Chart, width: f64) -> String {
    let left = 96.0;
    let right = 24.0;
    let top = 70.0;
    let panel_h = if c.panels.len() > 1 { 330.0 } else { 520.0 };
    let gap = 56.0;
    let legend_rows: usize = c
        .panels
        .iter()
        .map(|p| p.traces.len().div_ceil(4))
        .max()
        .unwrap_or(1);
    let legend_h = 20.0 * legend_rows as f64 + 12.0;
    let pw = width - left - right;
    let height = top + c.panels.len() as f64 * (panel_h + gap + legend_h) + 30.0;
    // X range.
    let (mut x0, mut x1) = c.x_range.unwrap_or_else(|| {
        let it = c
            .panels
            .iter()
            .flat_map(|p| p.traces.iter())
            .flat_map(|t| t.x.iter().copied())
            .filter(|v| !c.log_x || *v > 0.0);
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for v in it.filter(|v| v.is_finite()) {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        if lo.is_finite() { (lo, hi) } else { (0.0, 1.0) }
    });
    if x1 <= x0 {
        x1 = x0 + 1.0;
    }
    if c.log_x {
        x0 = x0.max(1e-300);
        x1 = x1.max(x0 * 10.0);
    }
    let tx = |x: f64| -> f64 {
        if c.log_x {
            left + (x.max(1e-300).log10() - x0.log10()) / (x1.log10() - x0.log10()) * pw
        } else {
            left + (x - x0) / (x1 - x0) * pw
        }
    };
    let mut s = String::new();
    let _ = write!(
        s,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="Helvetica, Arial, sans-serif"><rect width="100%" height="100%" fill="#ffffff"/><text x="{left}" y="32" font-size="22" font-weight="bold" fill="#222">{t}</text><text x="{left}" y="54" font-size="14" fill="#666">{st}</text>"##,
        w = f(width),
        h = f(height),
        t = esc(c.title),
        st = esc(c.subtitle)
    );
    for (pi, p) in c.panels.iter().enumerate() {
        let py = top + pi as f64 * (panel_h + gap + legend_h);
        let (y0, y1) = p
            .y_range
            .unwrap_or_else(|| fit_range(p.traces.iter().flat_map(|t| t.y.iter().copied())));
        let ty = |y: f64| py + panel_h - (y - y0) / (y1 - y0) * panel_h;
        // Frame and grid.
        let _ = write!(
            s,
            r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#fbfbfc" stroke="#c8cdd3"/>"##,
            f(left),
            f(py),
            f(pw),
            f(panel_h)
        );
        for t in lin_ticks(y0, y1, 7) {
            let yy = ty(t);
            let _ = write!(
                s,
                r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#e3e6ea"/><text x="{}" y="{}" font-size="13" text-anchor="end" fill="#444">{}</text>"##,
                f(left),
                f(yy),
                f(left + pw),
                f(yy),
                f(left - 8.0),
                f(yy + 4.5),
                esc(&eng(t))
            );
        }
        if c.log_x {
            let d0 = x0.log10().floor() as i32;
            let d1 = x1.log10().ceil() as i32;
            let decades = (d1 - d0).max(1);
            for d in d0..=d1 {
                for m in 1..10 {
                    let x = (m as f64) * 10f64.powi(d);
                    if x < x0 * 0.999_999 || x > x1 * 1.000_001 {
                        continue;
                    }
                    let xx = tx(x);
                    let major = m == 1;
                    if !major && decades > 12 {
                        continue;
                    }
                    let _ = write!(
                        s,
                        r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{}"/>"##,
                        f(xx),
                        f(py),
                        f(xx),
                        f(py + panel_h),
                        if major { "#d5d9de" } else { "#eef0f2" }
                    );
                    if major && (decades <= 12 || d % 2 == 0) {
                        let _ = write!(
                            s,
                            r##"<text x="{}" y="{}" font-size="13" text-anchor="middle" fill="#444">{}</text>"##,
                            f(xx),
                            f(py + panel_h + 18.0),
                            esc(&eng(x))
                        );
                    }
                }
            }
        } else {
            for t in lin_ticks(x0, x1, 10) {
                let xx = tx(t);
                let _ = write!(
                    s,
                    r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#e3e6ea"/><text x="{}" y="{}" font-size="13" text-anchor="middle" fill="#444">{}</text>"##,
                    f(xx),
                    f(py),
                    f(xx),
                    f(py + panel_h),
                    f(xx),
                    f(py + panel_h + 18.0),
                    esc(&eng(t))
                );
            }
        }
        let _ = write!(
            s,
            r##"<text transform="translate({},{}) rotate(-90)" font-size="14" text-anchor="middle" fill="#333">{}</text>"##,
            f(22.0),
            f(py + panel_h / 2.0),
            esc(&p.y_label)
        );
        if pi + 1 == c.panels.len() || c.panels.len() > 1 {
            let _ = write!(
                s,
                r##"<text x="{}" y="{}" font-size="14" text-anchor="middle" fill="#333">{}</text>"##,
                f(left + pw / 2.0),
                f(py + panel_h + 38.0),
                esc(c.x_label)
            );
        }
        // Traces, decimated to min/max per pixel column.
        let _ = write!(
            s,
            r##"<clipPath id="clip{pi}"><rect x="{}" y="{}" width="{}" height="{}"/></clipPath><g clip-path="url(#clip{pi})">"##,
            f(left),
            f(py),
            f(pw),
            f(panel_h)
        );
        for t in &p.traces {
            let pts = decimate(&t.x, &t.y, &tx, &ty, pw as usize);
            if pts.is_empty() {
                continue;
            }
            let mut d = String::with_capacity(pts.len() * 16);
            for (i, (x, y)) in pts.iter().enumerate() {
                let _ = write!(d, "{}{},{}", if i == 0 { "M" } else { " L" }, f(*x), f(*y));
            }
            let dash = if t.dashed {
                r#" stroke-dasharray="7 4""#
            } else {
                ""
            };
            let _ = write!(
                s,
                r##"<path d="{d}" fill="none" stroke="{}" stroke-width="1.8" stroke-linejoin="round"{dash}/>"##,
                color(t.color)
            );
            if pts.len() == 1 {
                let _ = write!(
                    s,
                    r##"<circle cx="{}" cy="{}" r="3" fill="{}"/>"##,
                    f(pts[0].0),
                    f(pts[0].1),
                    color(t.color)
                );
            }
        }
        s.push_str("</g>");
        // Legend.
        let ly0 = py + panel_h + 52.0;
        let colw = pw / 4.0;
        for (i, t) in p.traces.iter().enumerate() {
            let lx = left + (i % 4) as f64 * colw;
            let ly = ly0 + (i / 4) as f64 * 20.0;
            let name: String = if t.name.chars().count() > 40 {
                format!("{}…", t.name.chars().take(39).collect::<String>())
            } else {
                t.name.clone()
            };
            let dash = if t.dashed {
                r#" stroke-dasharray="7 4""#
            } else {
                ""
            };
            let _ = write!(
                s,
                r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{}" stroke-width="3"{dash}/><text x="{}" y="{}" font-size="13" fill="#333">{}</text>"##,
                f(lx),
                f(ly),
                f(lx + 22.0),
                f(ly),
                color(t.color),
                f(lx + 28.0),
                f(ly + 4.5),
                esc(&name)
            );
        }
    }
    s.push_str("</svg>");
    s
}

/// Map to pixels and keep first/min/max/last per pixel column.
fn decimate(
    x: &[f64],
    y: &[f64],
    tx: &dyn Fn(f64) -> f64,
    ty: &dyn Fn(f64) -> f64,
    cols: usize,
) -> Vec<(f64, f64)> {
    let n = x.len().min(y.len());
    let mut out: Vec<(f64, f64)> = Vec::new();
    if n <= cols * 2 {
        for i in 0..n {
            if x[i].is_finite() && y[i].is_finite() {
                out.push((tx(x[i]), ty(y[i])));
            }
        }
        return out;
    }
    let mut cur: Option<(i64, f64, f64, f64, f64, f64)> = None; // col, firstx, first, min, max, last
    for i in 0..n {
        if !x[i].is_finite() || !y[i].is_finite() {
            continue;
        }
        let px = tx(x[i]);
        let py = ty(y[i]);
        let col = px.floor() as i64;
        match &mut cur {
            Some(c) if c.0 == col => {
                c.3 = c.3.min(py);
                c.4 = c.4.max(py);
                c.5 = py;
            }
            _ => {
                if let Some(c) = cur.take() {
                    push_col(&mut out, c);
                }
                cur = Some((col, px, py, py, py, py));
            }
        }
    }
    if let Some(c) = cur {
        push_col(&mut out, c);
    }
    out
}

fn push_col(out: &mut Vec<(f64, f64)>, c: (i64, f64, f64, f64, f64, f64)) {
    let x = c.1;
    out.push((x, c.2));
    if c.3 != c.2 || c.4 != c.2 {
        out.push((x, c.3));
        out.push((x, c.4));
    }
    out.push((x, c.5));
}
