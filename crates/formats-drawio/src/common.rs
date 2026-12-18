//! Helpers shared by the draw.io and Visio formats.

use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Value, json};
use std::path::Path;

pub fn stem(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("diagram");
    let name = name
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    slug(name)
}

pub fn slug(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    if s.is_empty() { "page".into() } else { s }
}

/// PNG width: `args.width`, else 1600 px but never more than 4x the SVG's own width.
pub fn png_width(svg: &str, args: &Value) -> u32 {
    if let Some(w) = args.get("width").and_then(Value::as_u64) {
        return w.clamp(64, 8000) as u32;
    }
    let natural = svg
        .find("width=\"")
        .and_then(|i| svg[i + 7..].split('"').next())
        .and_then(|w| w.trim_end_matches("px").parse::<f64>().ok())
        .unwrap_or(400.0);
    (natural * 4.0).clamp(200.0, 1600.0) as u32
}

pub fn write_rows_csv(
    ctx: &Ctx,
    stem: &str,
    headers: &[&str],
    rows: &[Vec<String>],
) -> Result<Output, FmtError> {
    let out = ctx.out_path(stem, "csv");
    let h: Vec<String> = headers.iter().map(|s| s.to_string()).collect();
    formats::table::write_csv(&h, rows, &out)?;
    Ok(Output::file(out))
}

/// Rows capped at ctx.max_rows; a JSON copy of all rows is written when capped.
pub fn rows_result(
    ctx: &Ctx,
    stem: &str,
    mut summary: Value,
    mut rows: Vec<Value>,
    _args: &Value,
) -> OpResult {
    let total = rows.len();
    let truncated = total > ctx.max_rows;
    let mut outputs = vec![];
    if truncated {
        let out = ctx.out_path(&format!("{stem}-rows"), "json");
        if std::fs::write(&out, serde_json::to_vec(&rows).unwrap_or_default()).is_ok() {
            outputs.push(Output::file(out));
        }
        rows.truncate(ctx.max_rows);
    }
    summary["count"] = json!(total);
    summary["rows"] = Value::Array(rows);
    OpResult {
        summary,
        outputs,
        truncated,
    }
}
