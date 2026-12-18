//! Electronics formats: KiCad schematics (`.kicad_sch`) and boards (`.kicad_pcb`), Gerber RS-274X layers and
//! Excellon drill files. KiCad files go through a span-preserving S-expression parser (so `edit` splices the original
//! text); Gerber and Excellon have their own interpreters feeding an SVG renderer.

mod excellon;
mod gerber;
mod gerber_fmt;
mod kicad_pcb;
mod kicad_sch;
mod sexpr;

use formats::{Ctx, FmtError, Output, Registry};
use serde_json::Value;
use std::path::Path;

pub use gerber_fmt::{ExcellonFormat, GerberFormat};
pub use kicad_pcb::KicadPcbFormat;
pub use kicad_sch::KicadSchFormat;

/// Register every electronics format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(KicadSchFormat));
    reg.add(Box::new(KicadPcbFormat));
    reg.add(Box::new(GerberFormat));
    reg.add(Box::new(ExcellonFormat));
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub(crate) fn arg_u32(args: &Value, key: &str, default: u32) -> u32 {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|v| v.clamp(64, 8192) as u32)
        .unwrap_or(default)
}

/// A string-list argument given as a JSON array or a comma-separated string.
pub(crate) fn arg_list(args: &Value, key: &str) -> Option<Vec<String>> {
    match args.get(key)? {
        Value::Array(a) => Some(
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
        ),
        Value::String(s) => Some(
            s.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect(),
        ),
        _ => None,
    }
}

pub(crate) fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string()
}

pub(crate) fn read_text(path: &Path) -> Result<String, FmtError> {
    let bytes = std::fs::read(path)?;
    String::from_utf8(bytes).or_else(|e| Ok(String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Write an SVG and its PNG rendering; returns `[png, svg]` outputs with an optional role.
pub(crate) fn write_svg_png(
    ctx: &Ctx,
    stem: &str,
    svg: &str,
    width_px: u32,
    role: Option<&str>,
) -> Result<Vec<Output>, FmtError> {
    let svg_path = ctx.out_path(stem, "svg");
    std::fs::write(&svg_path, svg)?;
    let png_path = ctx.out_path(stem, "png");
    formats::render::svg_to_png(svg, &png_path, width_px)?;
    let mut png = Output::file(png_path);
    let mut svgo = Output::file(svg_path);
    if let Some(r) = role {
        png = png.with_role(r);
        svgo = svgo.with_role(format!("{r}-svg"));
    }
    Ok(vec![png, svgo])
}

/// Write a CSV and return its output.
pub(crate) fn write_csv(
    ctx: &Ctx,
    stem: &str,
    headers: &[&str],
    rows: &[Vec<String>],
) -> Result<Output, FmtError> {
    let p = ctx.out_path(stem, "csv");
    let h: Vec<String> = headers.iter().map(|s| s.to_string()).collect();
    formats::table::write_csv(&h, rows, &p)?;
    Ok(Output::file(p))
}

/// Write pretty JSON and return its output.
pub(crate) fn write_json(ctx: &Ctx, stem: &str, v: &Value) -> Result<Output, FmtError> {
    let p = ctx.out_path(stem, "json");
    std::fs::write(
        &p,
        serde_json::to_vec_pretty(v).map_err(|e| FmtError::Other(e.to_string()))?,
    )?;
    Ok(Output::file(p))
}

/// Rows → JSON objects keyed by `headers`, capped at `ctx.max_rows`. Returns (rows, truncated).
pub(crate) fn rows_json(ctx: &Ctx, headers: &[&str], rows: &[Vec<String>]) -> (Vec<Value>, bool) {
    let out = rows
        .iter()
        .take(ctx.max_rows)
        .map(|r| {
            let mut m = serde_json::Map::new();
            for (h, v) in headers.iter().zip(r) {
                m.insert(h.to_string(), Value::String(v.clone()));
            }
            Value::Object(m)
        })
        .collect();
    (out, rows.len() > ctx.max_rows)
}

/// Natural ordering for references like R2 < R10.
pub(crate) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let split = |s: &str| {
        let i = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
        let (p, n) = s.split_at(i);
        let digits: String = n.chars().take_while(char::is_ascii_digit).collect();
        (
            p.to_string(),
            digits.parse::<u64>().unwrap_or(0),
            n[digits.len()..].to_string(),
        )
    };
    split(a).cmp(&split(b)).then_with(|| a.cmp(b))
}

/// Round to 4 decimals for JSON.
pub(crate) fn r4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

/// Format a number for SVG output.
pub(crate) fn f(v: f64) -> String {
    let s = format!("{:.4}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".into()
    } else {
        s.to_string()
    }
}

/// Escape text for XML.
pub(crate) fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// SVG arc path segment ("A ...") from `start` through `mid` to `end` (any orientation). Returns None when the points are
/// collinear (caller draws a line).
pub(crate) fn arc3_svg(start: (f64, f64), mid: (f64, f64), end: (f64, f64)) -> Option<String> {
    let (c, r) = circle3(start, mid, end)?;
    let ang = |p: (f64, f64)| (p.1 - c.1).atan2(p.0 - c.0);
    let a0 = ang(start);
    let am = ang(mid);
    let a1 = ang(end);
    let tau = std::f64::consts::TAU;
    let norm = |x: f64| ((x % tau) + tau) % tau;
    // Sweep positive (increasing angle) if mid lies between start and end going positive.
    let pos = norm(am - a0) < norm(a1 - a0);
    let span = if pos { norm(a1 - a0) } else { norm(a0 - a1) };
    let large = if span > std::f64::consts::PI { 1 } else { 0 };
    let sweep = if pos { 1 } else { 0 };
    Some(format!(
        "A {} {} 0 {} {} {} {}",
        f(r),
        f(r),
        large,
        sweep,
        f(end.0),
        f(end.1)
    ))
}

/// Circle through three points: (center, radius).
pub(crate) fn circle3(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> Option<((f64, f64), f64)> {
    let d = 2.0 * (a.0 * (b.1 - c.1) + b.0 * (c.1 - a.1) + c.0 * (a.1 - b.1));
    if d.abs() < 1e-12 {
        return None;
    }
    let sq = |p: (f64, f64)| p.0 * p.0 + p.1 * p.1;
    let ux = (sq(a) * (b.1 - c.1) + sq(b) * (c.1 - a.1) + sq(c) * (a.1 - b.1)) / d;
    let uy = (sq(a) * (c.0 - b.0) + sq(b) * (a.0 - c.0) + sq(c) * (b.0 - a.0)) / d;
    let r = ((a.0 - ux).powi(2) + (a.1 - uy).powi(2)).sqrt();
    Some(((ux, uy), r))
}

/// Length of the arc start→mid→end.
pub(crate) fn arc3_len(start: (f64, f64), mid: (f64, f64), end: (f64, f64)) -> f64 {
    let Some((c, r)) = circle3(start, mid, end) else {
        return ((end.0 - start.0).powi(2) + (end.1 - start.1).powi(2)).sqrt();
    };
    let ang = |p: (f64, f64)| (p.1 - c.1).atan2(p.0 - c.0);
    let tau = std::f64::consts::TAU;
    let norm = |x: f64| ((x % tau) + tau) % tau;
    let (a0, am, a1) = (ang(start), ang(mid), ang(end));
    let span = if norm(am - a0) < norm(a1 - a0) {
        norm(a1 - a0)
    } else {
        norm(a0 - a1)
    };
    r * span
}

#[cfg(test)]
mod tests {
    #[test]
    fn natural_sort() {
        let mut v = vec!["R10", "R2", "C1", "R1"];
        v.sort_by(|a, b| super::natural_cmp(a, b));
        assert_eq!(v, ["C1", "R1", "R2", "R10"]);
    }

    #[test]
    fn arc_through_points() {
        let s = super::arc3_svg((1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)).unwrap();
        assert_eq!(s, "A 1 1 0 0 1 -1 0");
        let l = super::arc3_len((1.0, 0.0), (0.0, 1.0), (-1.0, 0.0));
        assert!((l - std::f64::consts::PI).abs() < 1e-9);
    }
}
