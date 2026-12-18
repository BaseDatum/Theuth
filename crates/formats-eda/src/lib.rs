//! Electronics design exchange formats: IPC-2581 (rev B/C) PCB assembly/fabrication XML, SPICE netlists
//! (SPICE3/ngspice/LTspice/HSPICE dialects) and SPICE raw simulation results (ngspice, LTspice, Xyce; ASCII and
//! binary, real and complex, multiple plots, stepped runs).

mod ipc2581;
mod plot;
mod raw;
mod spice;

use formats::{Ctx, FmtError, Output, Registry};
use serde_json::Value;
use std::path::Path;

pub use ipc2581::Ipc2581Format;
pub use raw::SpiceRawFormat;
pub use spice::SpiceNetlistFormat;

/// Register every electronics-exchange format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Ipc2581Format));
    reg.add(Box::new(SpiceNetlistFormat));
    reg.add(Box::new(SpiceRawFormat));
}

/// Default raster width.
pub(crate) const DEFAULT_WIDTH: u32 = 1600;

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub(crate) fn arg_f64(args: &Value, key: &str) -> Result<Option<f64>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64()),
        Some(Value::String(s)) => spice::parse_spice_number(s).map(Some).ok_or_else(|| {
            FmtError::Args(format!(
                "`{key}` must be a number (SPICE suffixes like 1k, 2.5u are accepted)"
            ))
        }),
        Some(_) => Err(FmtError::Args(format!("`{key}` must be a number"))),
    }
}

pub(crate) fn arg_width(args: &Value) -> u32 {
    args.get("width")
        .and_then(Value::as_u64)
        .map(|w| w.clamp(200, 8000) as u32)
        .unwrap_or(DEFAULT_WIDTH)
}

/// A string or array-of-strings argument, as a list.
pub(crate) fn arg_list(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string()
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
        svgo = svgo.with_role(r);
    }
    Ok(vec![png, svgo])
}

/// Write `value` as pretty JSON into the output dir.
pub(crate) fn write_json(ctx: &Ctx, stem: &str, value: &Value) -> Result<Output, FmtError> {
    let p = ctx.out_path(stem, "json");
    let text =
        serde_json::to_string_pretty(value).map_err(|e| FmtError::Other(format!("json: {e}")))?;
    std::fs::write(&p, text)?;
    Ok(Output::file(p))
}

/// Write rows as CSV into the output dir.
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

/// Rows as JSON objects keyed by `headers`, capped at `ctx.max_rows`; returns (rows, truncated).
pub(crate) fn rows_json(ctx: &Ctx, headers: &[&str], rows: &[Vec<String>]) -> (Value, bool) {
    let take = rows.len().min(ctx.max_rows);
    let v: Vec<Value> = rows[..take]
        .iter()
        .map(|r| {
            let mut m = serde_json::Map::new();
            for (h, c) in headers.iter().zip(r) {
                m.insert((*h).to_string(), Value::String(c.clone()));
            }
            Value::Object(m)
        })
        .collect();
    (Value::Array(v), rows.len() > take)
}

/// XML text escaping for SVG.
pub(crate) fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' => {}
            c => o.push(c),
        }
    }
    o
}

/// Compact float for SVG coordinates.
pub(crate) fn f(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".into()
    } else {
        s.to_string()
    }
}

/// Short engineering formatting of a number (1.5k, 2.2µ, …).
pub(crate) fn eng(v: f64) -> String {
    if !v.is_finite() {
        return format!("{v}");
    }
    if v == 0.0 {
        return "0".into();
    }
    const P: [(f64, &str); 11] = [
        (1e12, "T"),
        (1e9, "G"),
        (1e6, "M"),
        (1e3, "k"),
        (1.0, ""),
        (1e-3, "m"),
        (1e-6, "µ"),
        (1e-9, "n"),
        (1e-12, "p"),
        (1e-15, "f"),
        (1e-18, "a"),
    ];
    let a = v.abs();
    for (s, p) in P {
        if a >= s * 0.999_999 {
            let x = v / s;
            let t = format!("{x:.3}");
            let t = t.trim_end_matches('0').trim_end_matches('.');
            return format!("{t}{p}");
        }
    }
    format!("{v:.3e}")
}
