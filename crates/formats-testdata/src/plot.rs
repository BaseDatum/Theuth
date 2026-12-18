//! Time-series plots: stacked panels sharing one time axis, one y-axis (and unit) per panel, min/max decimation per
//! pixel column so spikes survive.

use std::fmt::Write as _;

const W: f64 = 1200.0;
const LEFT: f64 = 92.0;
const RIGHT: f64 = 28.0;
const PALETTE: [&str; 10] = [
    "#4C78A8", "#F58518", "#54A24B", "#E45756", "#72B7B2", "#B279A2", "#EECA3B", "#9D755D",
    "#FF9DA6", "#79706E",
];
const FONT: &str = "font-family=\"-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif\"";

pub(crate) struct Trace<'a> {
    pub label: String,
    pub t: &'a [f64],
    pub v: &'a [f64],
    pub color: usize,
    pub dashed: bool,
}

pub(crate) struct Panel<'a> {
    pub unit: String,
    pub traces: Vec<Trace<'a>>,
    /// Fixed y range (for before/after pairs); else fitted to the traces.
    pub y: Option<(f64, f64)>,
    /// Fixed time range (for before/after pairs); else the traces' extent.
    pub x: Option<(f64, f64)>,
}

/// Finite min/max of the values whose time falls in `x`.
pub(crate) fn y_extent(traces: &[Trace<'_>], x: (f64, f64)) -> Option<(f64, f64)> {
    let mut r: Option<(f64, f64)> = None;
    for tr in traces {
        for (t, v) in tr.t.iter().zip(tr.v) {
            if v.is_finite() && *t >= x.0 && *t <= x.1 {
                r = Some(r.map_or((*v, *v), |(a, b)| (a.min(*v), b.max(*v))));
            }
        }
    }
    r
}

/// Finite min/max time over the traces.
pub(crate) fn x_extent<'a>(traces: impl Iterator<Item = &'a Trace<'a>>) -> Option<(f64, f64)> {
    let mut r: Option<(f64, f64)> = None;
    for tr in traces {
        let ts = tr.t.iter().copied().filter(|t| t.is_finite());
        for t in ts {
            r = Some(r.map_or((t, t), |(a, b)| (a.min(t), b.max(t))));
        }
    }
    r
}

pub(crate) fn plot_svg(title: &str, x_label: &str, panels: &[Panel<'_>]) -> String {
    let n = panels.len().max(1);
    let ph = if n <= 2 {
        300.0
    } else if n <= 4 {
        220.0
    } else {
        170.0
    };
    // One time axis for all panels, unless their spans differ by more than 5x (then each panel gets its own).
    let spans: Vec<Option<(f64, f64)>> = panels
        .iter()
        .map(|p| p.x.or_else(|| x_extent(p.traces.iter())))
        .collect();
    let widths: Vec<f64> = spans
        .iter()
        .flatten()
        .map(|(a, b)| (b - a).max(1e-12))
        .collect();
    let shared = widths.is_empty()
        || widths.iter().copied().fold(0.0, f64::max)
            <= 5.0 * widths.iter().copied().fold(f64::INFINITY, f64::min);
    let gap = if shared { 44.0 } else { 66.0 }; // legend row (+ own tick labels) per panel
    let top0 = if title.is_empty() { 16.0 } else { 52.0 };
    let bottom = 62.0;
    let h = top0 + n as f64 * (ph + gap) + bottom;
    let pw = W - LEFT - RIGHT;
    let global = spans
        .iter()
        .flatten()
        .fold(None, |acc: Option<(f64, f64)>, &(a, b)| {
            Some(acc.map_or((a, b), |(p, q)| (p.min(a), q.max(b))))
        })
        .unwrap_or((0.0, 1.0));

    let mut s = String::with_capacity(64 * 1024);
    let _ = write!(
        s,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{W}\" height=\"{h}\" viewBox=\"0 0 {W} {h}\" {FONT}>\
<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>"
    );
    if !title.is_empty() {
        let _ = write!(
            s,
            "<text x=\"{}\" y=\"32\" font-size=\"19\" font-weight=\"600\" fill=\"#1f2328\" text-anchor=\"middle\">{}</text>",
            W / 2.0,
            esc(title)
        );
    }
    for (pi, p) in panels.iter().enumerate() {
        let top = top0 + gap + pi as f64 * (ph + gap);
        let (x0, x1) = if shared {
            global
        } else {
            spans[pi].unwrap_or(global)
        };
        let (x_ticks, x0, x1) = nice_ticks(x0, x1, 10);
        let sx = |t: f64| LEFT + (t - x0) / (x1 - x0) * pw;
        // Legend.
        let mut lx = LEFT;
        for tr in &p.traces {
            let c = PALETTE[tr.color % PALETTE.len()];
            let dash = if tr.dashed {
                " stroke-dasharray=\"6 4\""
            } else {
                ""
            };
            let _ = write!(
                s,
                "<line x1=\"{lx}\" x2=\"{}\" y1=\"{}\" y2=\"{}\" stroke=\"{c}\" stroke-width=\"3\"{dash}/>\
<text x=\"{}\" y=\"{}\" font-size=\"13\" fill=\"#424a53\">{}</text>",
                lx + 22.0,
                top - 14.0,
                top - 14.0,
                lx + 28.0,
                top - 9.5,
                esc(&tr.label)
            );
            lx += 44.0 + 7.4 * tr.label.chars().count() as f64;
        }
        let (y0, y1) =
            p.y.or_else(|| y_extent(&p.traces, (x0, x1)))
                .unwrap_or((0.0, 1.0));
        let (y_ticks, y0, y1) = nice_ticks(y0, y1, if ph > 250.0 { 6 } else { 4 });
        let sy = |v: f64| top + ph - (v - y0) / (y1 - y0) * ph;
        let _ = write!(s, "<rect x=\"{LEFT}\" y=\"{top}\" width=\"{pw}\" height=\"{ph}\" fill=\"#fbfcfd\" stroke=\"#d0d7de\"/>");
        for t in &y_ticks {
            let y = sy(*t);
            let _ = write!(
                s,
                "<line x1=\"{LEFT}\" x2=\"{}\" y1=\"{y:.1}\" y2=\"{y:.1}\" stroke=\"#eaeef2\"/>\
<text x=\"{}\" y=\"{:.1}\" font-size=\"12\" fill=\"#57606a\" text-anchor=\"end\">{}</text>",
                LEFT + pw,
                LEFT - 8.0,
                y + 4.0,
                fmt_num(*t)
            );
        }
        for t in &x_ticks {
            let xx = sx(*t);
            let _ = write!(
                s,
                "<line x1=\"{xx:.1}\" x2=\"{xx:.1}\" y1=\"{top}\" y2=\"{}\" stroke=\"#eef1f4\"/>",
                top + ph
            );
            if pi + 1 == n || !shared {
                let _ = write!(
                    s,
                    "<text x=\"{xx:.1}\" y=\"{}\" font-size=\"12\" fill=\"#57606a\" text-anchor=\"middle\">{}</text>",
                    top + ph + 18.0,
                    fmt_num(*t)
                );
            }
        }
        if !p.unit.is_empty() {
            let cy = top + ph / 2.0;
            let max = (ph / 8.5) as usize;
            let label: String = if p.unit.chars().count() > max {
                p.unit
                    .chars()
                    .take(max.saturating_sub(1))
                    .chain(std::iter::once('…'))
                    .collect()
            } else {
                p.unit.clone()
            };
            let _ = write!(
                s,
                "<text x=\"20\" y=\"{cy}\" font-size=\"14\" font-weight=\"600\" fill=\"#424a53\" text-anchor=\"middle\" transform=\"rotate(-90 20 {cy})\">{}</text>",
                esc(&label)
            );
        }
        let _ = write!(s, "<clipPath id=\"c{pi}\"><rect x=\"{LEFT}\" y=\"{top}\" width=\"{pw}\" height=\"{ph}\"/></clipPath><g clip-path=\"url(#c{pi})\">");
        for tr in &p.traces {
            let c = PALETTE[tr.color % PALETTE.len()];
            let d = path(tr, &sx, &sy, x0, x1, pw);
            let dash = if tr.dashed {
                " stroke-dasharray=\"7 5\""
            } else {
                ""
            };
            let _ = write!(
                s,
                "<path d=\"{d}\" fill=\"none\" stroke=\"{c}\" stroke-width=\"1.8\" stroke-linejoin=\"round\"{dash}/>"
            );
        }
        s.push_str("</g>");
    }
    let base = top0 + n as f64 * (ph + gap);
    if !x_label.is_empty() {
        let _ = write!(
            s,
            "<text x=\"{}\" y=\"{}\" font-size=\"14\" fill=\"#424a53\" text-anchor=\"middle\">{}</text>",
            LEFT + pw / 2.0,
            base + 46.0,
            esc(x_label)
        );
    }
    s.push_str("</svg>");
    s
}

/// SVG path for one trace: all points when sparse, else first/min/max/last per pixel column.
fn path(
    tr: &Trace<'_>,
    sx: &dyn Fn(f64) -> f64,
    sy: &dyn Fn(f64) -> f64,
    x0: f64,
    x1: f64,
    pw: f64,
) -> String {
    let mut d = String::new();
    let mut pen_up = true;
    let emit = |d: &mut String, t: f64, v: f64, pen_up: &mut bool| {
        let _ = write!(
            d,
            "{}{:.1},{:.1}",
            if *pen_up { "M" } else { "L" },
            sx(t),
            sy(v)
        );
        *pen_up = false;
    };
    let pts =
        tr.t.iter()
            .zip(tr.v)
            .filter(|(t, _)| **t >= x0 && **t <= x1);
    let n = pts.clone().count();
    if n as f64 <= pw * 2.0 {
        for (t, v) in pts {
            if v.is_finite() {
                emit(&mut d, *t, *v, &mut pen_up)
            } else {
                pen_up = true
            }
        }
        return d;
    }
    let cols = pw.ceil() as usize;
    let col = |t: f64| (((t - x0) / (x1 - x0) * cols as f64) as usize).min(cols - 1);
    // Per pixel column: column, first, min, max, last (each a (t, v) point).
    type Bucket = (usize, (f64, f64), (f64, f64), (f64, f64), (f64, f64));
    let mut cur: Option<Bucket> = None;
    let flush = |d: &mut String, c: &Bucket, pen_up: &mut bool| {
        let mut v = [c.1, c.2, c.3, c.4];
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (t, y) in v {
            emit(d, t, y, pen_up);
        }
    };
    for (t, v) in pts {
        if !v.is_finite() {
            if let Some(c) = cur.take() {
                flush(&mut d, &c, &mut pen_up);
            }
            pen_up = true;
            continue;
        }
        let k = col(*t);
        match &mut cur {
            Some(c) if c.0 == k => {
                if *v < c.2 .1 {
                    c.2 = (*t, *v);
                }
                if *v > c.3 .1 {
                    c.3 = (*t, *v);
                }
                c.4 = (*t, *v);
            }
            _ => {
                if let Some(c) = cur.take() {
                    flush(&mut d, &c, &mut pen_up);
                }
                cur = Some((k, (*t, *v), (*t, *v), (*t, *v), (*t, *v)));
            }
        }
    }
    if let Some(c) = cur.take() {
        flush(&mut d, &c, &mut pen_up);
    }
    d
}

/// Ticks covering `[lo, hi]` at a 1/2/2.5/5 step; returns the ticks and the padded range.
pub(crate) fn nice_ticks(lo: f64, hi: f64, target: usize) -> (Vec<f64>, f64, f64) {
    let (mut lo, mut hi) = (lo, hi);
    if !lo.is_finite() || !hi.is_finite() {
        (lo, hi) = (0.0, 1.0);
    }
    if (hi - lo).abs() < 1e-12 {
        let pad = if lo.abs() > 1e-12 {
            lo.abs() * 0.1
        } else {
            1.0
        };
        lo -= pad;
        hi += pad;
    }
    let raw = (hi - lo) / target.max(2) as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(10.0 * mag);
    let a = (lo / step).floor() * step;
    let b = (hi / step).ceil() * step;
    let count = ((b - a) / step).round() as usize;
    let ticks = (0..=count.min(60)).map(|i| a + step * i as f64).collect();
    (ticks, a, b)
}

pub(crate) fn fmt_num(v: f64) -> String {
    let a = v.abs();
    if a < 1e-12 {
        return "0".into();
    }
    if a >= 1e6 || a < 1e-3 {
        return format!("{v:.2e}");
    }
    let s = if a >= 100.0 {
        format!("{v:.0}")
    } else if a >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.4}")
    };
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
