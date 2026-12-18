//! Line, bar and scatter charts as SVG (neutral theme). Backs `render::chart_svg`.

use std::fmt::Write as _;

use serde_json::Value;

use crate::FmtError;

const W: f64 = 860.0;
const H: f64 = 500.0;
const PALETTE: [&str; 10] = [
    "#4C78A8", "#F58518", "#54A24B", "#E45756", "#72B7B2", "#B279A2", "#EECA3B", "#9D755D",
    "#FF9DA6", "#79706E",
];
const FONT: &str = "font-family=\"-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif\"";

struct Series {
    name: String,
    values: Vec<Option<f64>>,
}

pub(crate) fn chart_svg(spec: &Value) -> Result<String, FmtError> {
    let kind = spec.get("kind").and_then(Value::as_str).unwrap_or("line");
    if !matches!(kind, "line" | "bar" | "scatter") {
        return Err(FmtError::Args(format!(
            "chart kind {kind:?}: expected line, bar or scatter"
        )));
    }
    let text = |k: &str| {
        spec.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let (title, x_label, y_label) = (text("title"), text("x_label"), text("y_label"));
    let xs: Vec<Value> = spec
        .get("x")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let series: Vec<Series> = spec
        .get("series")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, s)| Series {
                    name: s
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or(format!("series {}", i + 1)),
                    values: s
                        .get("values")
                        .and_then(Value::as_array)
                        .map(|v| v.iter().map(num).collect())
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    if series.is_empty() {
        return Err(FmtError::Args(
            "chart needs at least one series with values".into(),
        ));
    }
    let n = series
        .iter()
        .map(|s| s.values.len())
        .max()
        .unwrap_or(0)
        .max(xs.len());
    if n == 0 {
        return Err(FmtError::Args("chart series are empty".into()));
    }

    // X axis: numeric when every x is a number (and the chart is not a bar chart), else categorical by index.
    let x_nums: Option<Vec<f64>> = if kind != "bar" && xs.len() >= n && !xs.is_empty() {
        xs.iter().map(num).collect()
    } else {
        None
    };
    let x_cat: Vec<String> = (0..n)
        .map(|i| match xs.get(i) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => (i + 1).to_string(),
            Some(v) => num(v).map(fmt_num).unwrap_or_else(|| v.to_string()),
        })
        .collect();

    let ys = series
        .iter()
        .flat_map(|s| s.values.iter().flatten().copied());
    let (mut y0, mut y1) = ys.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
        (a.min(v), b.max(v))
    });
    if !y0.is_finite() {
        (y0, y1) = (0.0, 1.0);
    }
    if kind == "bar" {
        y0 = y0.min(0.0);
        y1 = y1.max(0.0);
    }
    let (y_ticks, y0, y1) = nice_ticks(y0, y1, 6);

    let legend = series.len() > 1;
    let top = if title.is_empty() { 24.0 } else { 52.0 } + if legend { 24.0 } else { 0.0 };
    let left = 78.0;
    let right = 28.0;
    let bottom = if x_label.is_empty() { 58.0 } else { 78.0 };
    let (pw, ph) = (W - left - right, H - top - bottom);
    let sy = |v: f64| top + ph - (v - y0) / (y1 - y0) * ph;

    let mut s = String::with_capacity(16 * 1024);
    let _ = write!(
        s,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{W}\" height=\"{H}\" viewBox=\"0 0 {W} {H}\" {FONT}>\
<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>"
    );
    if !title.is_empty() {
        let _ = write!(
            s,
            "<text x=\"{}\" y=\"32\" font-size=\"18\" font-weight=\"600\" fill=\"#1f2328\" text-anchor=\"middle\">{}</text>",
            W / 2.0,
            esc(&title)
        );
    }
    if legend {
        let ly = top - 16.0;
        let mut lx = left;
        for (i, se) in series.iter().enumerate() {
            let c = PALETTE[i % PALETTE.len()];
            let _ = write!(
                s,
                "<rect x=\"{lx}\" y=\"{}\" width=\"12\" height=\"12\" rx=\"2\" fill=\"{c}\"/>\
<text x=\"{}\" y=\"{}\" font-size=\"12\" fill=\"#424a53\">{}</text>",
                ly - 10.0,
                lx + 17.0,
                ly,
                esc(&se.name)
            );
            lx += 30.0 + 7.0 * se.name.chars().count() as f64;
        }
    }

    // Grid and Y ticks.
    for t in &y_ticks {
        let y = sy(*t);
        let _ = write!(
            s,
            "<line x1=\"{left}\" x2=\"{}\" y1=\"{y:.1}\" y2=\"{y:.1}\" stroke=\"#eaeef2\"/>\
<text x=\"{}\" y=\"{:.1}\" font-size=\"11\" fill=\"#57606a\" text-anchor=\"end\">{}</text>",
            left + pw,
            left - 8.0,
            y + 4.0,
            fmt_num(*t)
        );
    }

    // X mapping and ticks.
    let x_pos: Vec<f64>;
    let band = pw / n as f64;
    if let Some(xn) = &x_nums {
        let (lo, hi) = xn
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &v| {
                (a.min(v), b.max(v))
            });
        let (x_ticks, x0, x1) = nice_ticks(lo, hi, 8);
        let sx = |v: f64| left + (v - x0) / (x1 - x0) * pw;
        x_pos = xn.iter().map(|&v| sx(v)).collect();
        for t in &x_ticks {
            let x = sx(*t);
            let _ = write!(
                s,
                "<line x1=\"{x:.1}\" x2=\"{x:.1}\" y1=\"{top}\" y2=\"{}\" stroke=\"#f3f5f7\"/>\
<text x=\"{x:.1}\" y=\"{}\" font-size=\"11\" fill=\"#57606a\" text-anchor=\"middle\">{}</text>",
                top + ph,
                top + ph + 18.0,
                fmt_num(*t)
            );
        }
    } else {
        x_pos = (0..n).map(|i| left + band * (i as f64 + 0.5)).collect();
        let every = (n as f64 / (pw / 70.0)).ceil().max(1.0) as usize;
        let rotate = n > 1
            && x_cat.iter().map(|c| c.chars().count()).max().unwrap_or(0) as f64 * 6.5
                > band * every as f64;
        for (i, label) in x_cat.iter().enumerate().step_by(every) {
            let x = x_pos[i];
            let y = top + ph + 18.0;
            let label: String = label.chars().take(24).collect();
            if rotate {
                let _ = write!(
                    s,
                    "<text x=\"{x:.1}\" y=\"{y}\" font-size=\"11\" fill=\"#57606a\" text-anchor=\"end\" transform=\"rotate(-30 {x:.1} {y})\">{}</text>",
                    esc(&label)
                );
            } else {
                let _ = write!(
                    s,
                    "<text x=\"{x:.1}\" y=\"{y}\" font-size=\"11\" fill=\"#57606a\" text-anchor=\"middle\">{}</text>",
                    esc(&label)
                );
            }
        }
    }

    // Data.
    match kind {
        "bar" => {
            let k = series.len() as f64;
            let group = band * 0.8;
            let bw = group / k;
            let base = sy(0.0_f64.clamp(y0, y1));
            if y0 < 0.0 {
                let _ = write!(
                    s,
                    "<line x1=\"{left}\" x2=\"{}\" y1=\"{base:.1}\" y2=\"{base:.1}\" stroke=\"#8c959f\"/>",
                    left + pw
                );
            }
            for (si, se) in series.iter().enumerate() {
                let c = PALETTE[si % PALETTE.len()];
                for (i, v) in se.values.iter().enumerate() {
                    let Some(v) = v else { continue };
                    let x = left + band * i as f64 + band * 0.1 + bw * si as f64;
                    let y = sy(*v);
                    let (ya, hb) = if y < base {
                        (y, base - y)
                    } else {
                        (base, y - base)
                    };
                    let _ = write!(
                        s,
                        "<rect x=\"{x:.1}\" y=\"{ya:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{c}\"/>",
                        (bw - 1.0).max(0.5),
                        hb.max(0.5)
                    );
                }
            }
        }
        _ => {
            for (si, se) in series.iter().enumerate() {
                let c = PALETTE[si % PALETTE.len()];
                let pts: Vec<(f64, f64)> = se
                    .values
                    .iter()
                    .enumerate()
                    .filter_map(|(i, v)| Some((*x_pos.get(i)?, sy((*v)?))))
                    .collect();
                if kind == "line" {
                    let mut d = String::new();
                    let mut pen_up = true;
                    for (i, v) in se.values.iter().enumerate() {
                        match (v, x_pos.get(i)) {
                            (Some(v), Some(x)) => {
                                let _ = write!(
                                    d,
                                    "{}{x:.1},{:.1} ",
                                    if pen_up { "M" } else { "L" },
                                    sy(*v)
                                );
                                pen_up = false;
                            }
                            _ => pen_up = true,
                        }
                    }
                    let _ = write!(
                        s,
                        "<path d=\"{}\" fill=\"none\" stroke=\"{c}\" stroke-width=\"2\" stroke-linejoin=\"round\" stroke-linecap=\"round\"/>",
                        d.trim_end()
                    );
                    if pts.len() <= 60 {
                        for (x, y) in &pts {
                            let _ = write!(
                                s,
                                "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"2.5\" fill=\"{c}\"/>"
                            );
                        }
                    }
                } else {
                    let r = if pts.len() > 2000 { 1.5 } else { 3.0 };
                    for (x, y) in &pts {
                        let _ = write!(
                            s,
                            "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{r}\" fill=\"{c}\" fill-opacity=\"0.75\"/>"
                        );
                    }
                }
            }
        }
    }

    // Axes and labels.
    let _ = write!(
        s,
        "<line x1=\"{left}\" x2=\"{left}\" y1=\"{top}\" y2=\"{}\" stroke=\"#8c959f\"/>\
<line x1=\"{left}\" x2=\"{}\" y1=\"{}\" y2=\"{}\" stroke=\"#8c959f\"/>",
        top + ph,
        left + pw,
        top + ph,
        top + ph
    );
    if !x_label.is_empty() {
        let _ = write!(
            s,
            "<text x=\"{}\" y=\"{}\" font-size=\"13\" fill=\"#424a53\" text-anchor=\"middle\">{}</text>",
            left + pw / 2.0,
            H - 16.0,
            esc(&x_label)
        );
    }
    if !y_label.is_empty() {
        let cy = top + ph / 2.0;
        let _ = write!(
            s,
            "<text x=\"18\" y=\"{cy}\" font-size=\"13\" fill=\"#424a53\" text-anchor=\"middle\" transform=\"rotate(-90 18 {cy})\">{}</text>",
            esc(&y_label)
        );
    }
    s.push_str("</svg>");
    Ok(s)
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// Ticks covering `[lo, hi]` at a 1/2/5 step; returns the ticks and the padded range.
fn nice_ticks(lo: f64, hi: f64, target: usize) -> (Vec<f64>, f64, f64) {
    let (mut lo, mut hi) = (lo, hi);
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
    let ticks = (0..=count.min(50)).map(|i| a + step * i as f64).collect();
    (ticks, a, b)
}

fn fmt_num(v: f64) -> String {
    let a = v.abs();
    if a == 0.0 {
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
