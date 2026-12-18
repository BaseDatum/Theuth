//! Industrial automation formats: PLCopen TC6 XML, IEC 61131-3 Structured Text and AutomationML (CAEX).
//! PLCopen and ST share one program model (`model::Project`), so inspect / query / render / diff / edit behave the
//! same for both; CAEX has its own hierarchy model (`aml`).

mod aml;
mod graph;
mod model;
mod net;
mod plc;
mod plcopen;
mod stlex;
mod stparse;

use formats::{Ctx, FmtError, Output, Registry};
use serde_json::Value;

pub use aml::AmlFormat;
pub use plc::{PlcOpenFormat, StFormat};

/// Register every industrial format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(PlcOpenFormat));
    reg.add(Box::new(StFormat));
    reg.add(Box::new(AmlFormat));
}

/// XML/SVG text escape.
pub(crate) fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// Approximate rendered width of `s` in a Helvetica-like font at `size` px.
pub(crate) fn text_width(s: &str, size: f64, bold: bool) -> f64 {
    let w: f64 = s
        .chars()
        .map(|c| match c {
            'i' | 'l' | 'j' | 't' | 'f' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.3,
            ' ' | 'r' | '(' | ')' | '[' | ']' | '-' => 0.36,
            'm' | 'w' | 'M' | 'W' => 0.85,
            c if c.is_ascii_uppercase() => 0.68,
            c if c.is_ascii_digit() => 0.56,
            '_' => 0.56,
            _ => 0.55,
        })
        .sum();
    w * size * if bold { 1.08 } else { 1.0 }
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Write an SVG and its PNG rendering; returns `[png, svg]` outputs (roles `<role>` and `<role>-svg`).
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

/// Rows as JSON objects capped at `ctx.max_rows`; a CSV output with every row when there are more than 50 rows,
/// the cap was hit, or `always_csv`.
pub(crate) fn rows_result(
    ctx: &Ctx,
    stem: &str,
    headers: &[&str],
    rows: Vec<Vec<String>>,
    always_csv: bool,
) -> Result<(Value, Vec<Output>, bool), FmtError> {
    let truncated = rows.len() > ctx.max_rows;
    let mut outputs = Vec::new();
    if truncated || always_csv || rows.len() > 50 {
        let p = ctx.out_path(stem, "csv");
        let h: Vec<String> = headers.iter().map(|s| s.to_string()).collect();
        formats::table::write_csv(&h, &rows, &p)?;
        outputs.push(Output::file(p));
    }
    let json_rows: Vec<Value> = rows
        .into_iter()
        .take(ctx.max_rows)
        .map(|r| {
            let mut m = serde_json::Map::new();
            for (h, v) in headers.iter().zip(r) {
                if !v.is_empty() {
                    m.insert(h.to_string(), Value::String(v));
                }
            }
            Value::Object(m)
        })
        .collect();
    Ok((Value::Array(json_rows), outputs, truncated))
}
