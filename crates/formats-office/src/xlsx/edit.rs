//! `edit` for xlsx/xlsm/xltx/xltm with umya-spreadsheet (contract §6): read, apply every op in memory, write once.
//! A failing op writes nothing. Untouched cells keep their styles; other sheets, defined names and an xlsm's
//! `vbaProject.bin` are carried through by umya.

use std::path::Path;

use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Map, Value, json};
use umya_spreadsheet::{
    HorizontalAlignmentValues, Style, VerticalAlignmentValues, Workbook, Worksheet,
};

use super::{a1, pkg};

fn uerr<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> FmtError + '_ {
    move |e| FmtError::Args(format!("{what}: {e}"))
}

/// JSON Schema of `edit`'s args.
pub fn args_schema() -> Value {
    let rows = json!({"type": "array", "items": {"type": "array"}, "description": "rows of cell values: number, bool, null, string; a string starting with '=' is a formula"});
    json!({"type": "object", "required": ["ops"], "properties": {
        "ops": {"type": "array", "description": "applied in order; all-or-nothing", "items": {"oneOf": [
            {"type": "object", "required": ["op", "sheet", "ref", "value"], "properties": {"op": {"const": "set"}, "sheet": {"type": "string"}, "ref": {"type": "string", "description": "cell, e.g. B2"}, "value": {"description": "number, bool, null (clears), string; '=…' is a formula"}}},
            {"type": "object", "required": ["op", "sheet", "start", "rows"], "properties": {"op": {"const": "set_range"}, "sheet": {"type": "string"}, "start": {"type": "string"}, "rows": rows}},
            {"type": "object", "required": ["op", "sheet", "rows"], "properties": {"op": {"const": "append_rows"}, "sheet": {"type": "string"}, "rows": rows}},
            {"type": "object", "required": ["op", "sheet", "at"], "properties": {"op": {"const": "insert_rows"}, "sheet": {"type": "string"}, "at": {"type": "integer", "minimum": 1, "description": "1-based row the new rows take; rows below shift down and references follow"}, "count": {"type": "integer", "minimum": 1, "default": 1}}},
            {"type": "object", "required": ["op", "sheet", "at"], "properties": {"op": {"const": "delete_rows"}, "sheet": {"type": "string"}, "at": {"type": "integer", "minimum": 1}, "count": {"type": "integer", "minimum": 1, "default": 1}}},
            {"type": "object", "required": ["op", "name"], "properties": {"op": {"const": "add_sheet"}, "name": {"type": "string"}, "rows": rows}},
            {"type": "object", "required": ["op", "from", "to"], "properties": {"op": {"const": "rename_sheet"}, "from": {"type": "string"}, "to": {"type": "string"}}},
            {"type": "object", "required": ["op", "sheet", "range"], "properties": {"op": {"const": "format"}, "sheet": {"type": "string"}, "range": {"type": "string"}, "num_format": {"type": "string", "description": "e.g. \"#,##0.00\", \"0%\", \"yyyy-mm-dd\""}, "style": {"type": "object", "description": "bold, italic, underline, font, font_size, font_color, bg_color (#RRGGBB), align (left|center|right), valign (top|center|bottom), wrap, border (thin|medium|thick)"}}},
            {"type": "object", "required": ["op", "sheet", "col", "width"], "properties": {"op": {"const": "column_width"}, "sheet": {"type": "string"}, "col": {"type": "string", "description": "B or B:D"}, "width": {"type": "number"}}}
        ]}},
        "strict": {"type": "boolean", "default": false, "description": "an op that changes nothing is an error instead of a warning"},
        "out": {"type": "string", "description": "write here; default <stem>.edited.<ext> next to the input"},
        "in_place": {"type": "boolean", "description": "overwrite the input"}}})
}

fn s<'a>(op: &'a Map<String, Value>, k: &str, i: usize) -> Result<&'a str, FmtError> {
    op.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| FmtError::Args(format!("ops[{i}].{k} (string) is required")))
}

fn u(op: &Map<String, Value>, k: &str, i: usize, default: Option<u32>) -> Result<u32, FmtError> {
    match op.get(k) {
        Some(v) => v
            .as_u64()
            .filter(|n| *n >= 1 && *n <= u64::from(a1::MAX_ROW) + 1)
            .map(|n| n as u32)
            .ok_or_else(|| FmtError::Args(format!("ops[{i}].{k} must be a positive integer"))),
        None => default.ok_or_else(|| FmtError::Args(format!("ops[{i}].{k} is required"))),
    }
}

fn sheet_mut<'a>(book: &'a mut Workbook, name: &str) -> Result<&'a mut Worksheet, FmtError> {
    let names: Vec<String> = book
        .sheet_collection_no_check()
        .iter()
        .map(|w| w.name().to_string())
        .collect();
    if !names.iter().any(|n| n == name) {
        return Err(FmtError::Args(format!(
            "no sheet {name:?}; sheets: {names:?}"
        )));
    }
    book.sheet_by_name_mut(name).map_err(uerr("sheet"))
}

/// Write one value into a cell (keeps the cell's style).
fn put(ws: &mut Worksheet, row: u32, col: u16, v: &Value) -> Result<(), FmtError> {
    // umya coordinates are 1-based (col, row).
    let c = ws.cell_mut((u32::from(col) + 1, row + 1));
    match v {
        Value::Null => {
            c.set_blank();
        }
        Value::Bool(b) => {
            c.set_value_bool(*b);
        }
        Value::Number(n) => {
            c.set_value_number(n.as_f64().unwrap_or(0.0));
        }
        Value::String(s) if s.starts_with('=') && s.len() > 1 => {
            c.set_formula(&s[1..]);
        }
        Value::String(s) => {
            c.set_value_string(s.clone());
        }
        other => {
            return Err(FmtError::Args(format!(
                "cell value {other} must be a number, bool, null or string"
            )));
        }
    }
    Ok(())
}

fn put_rows(
    ws: &mut Worksheet,
    r0: u32,
    c0: u16,
    rows: &Value,
    i: usize,
) -> Result<usize, FmtError> {
    let rows = rows
        .as_array()
        .ok_or_else(|| FmtError::Args(format!("ops[{i}].rows must be an array of arrays")))?;
    let mut n = 0;
    for (ri, row) in rows.iter().enumerate() {
        let row = row
            .as_array()
            .ok_or_else(|| FmtError::Args(format!("ops[{i}].rows[{ri}] must be an array")))?;
        let r = r0 + ri as u32;
        if r > a1::MAX_ROW {
            return Err(FmtError::TooLarge(format!("ops[{i}]: past row 1048576")));
        }
        for (ci, v) in row.iter().enumerate() {
            let c = u32::from(c0) + ci as u32;
            if c > u32::from(a1::MAX_COL) {
                return Err(FmtError::TooLarge(format!("ops[{i}]: past column XFD")));
            }
            put(ws, r, c as u16, v)?;
            n += 1;
        }
    }
    Ok(n)
}

fn argb(v: &Value, key: &str) -> Result<String, FmtError> {
    let s = v.as_str().unwrap_or("");
    let hex = s.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(format!("FF{}", hex.to_ascii_uppercase()))
    } else {
        Err(FmtError::Args(format!("style.{key} {s:?} must be #RRGGBB")))
    }
}

fn apply_style(
    st: &mut Style,
    style: &Map<String, Value>,
    num_format: Option<&str>,
) -> Result<(), FmtError> {
    for (k, v) in style {
        match k.as_str() {
            "bold" => {
                st.font_mut().set_bold(v.as_bool().unwrap_or(false));
            }
            "italic" => {
                st.font_mut().set_italic(v.as_bool().unwrap_or(false));
            }
            "underline" => {
                st.font_mut().set_underline(if v.as_bool() == Some(true) {
                    "single"
                } else {
                    "none"
                });
            }
            "font" => {
                if let Some(n) = v.as_str() {
                    st.font_mut().set_name(n);
                }
            }
            "font_size" => {
                if let Some(n) = v.as_f64() {
                    st.font_mut().set_size(n);
                }
            }
            "font_color" => {
                st.font_mut().color_mut().set_argb_str(argb(v, k)?);
            }
            "bg_color" => {
                st.set_background_color(argb(v, k)?);
            }
            "align" => {
                let h = match v.as_str().unwrap_or("") {
                    "left" => HorizontalAlignmentValues::Left,
                    "center" => HorizontalAlignmentValues::Center,
                    "right" => HorizontalAlignmentValues::Right,
                    o => {
                        return Err(FmtError::Args(format!(
                            "style.align {o:?}: use left|center|right"
                        )));
                    }
                };
                st.alignment_mut().set_horizontal(h);
            }
            "valign" => {
                let h = match v.as_str().unwrap_or("") {
                    "top" => VerticalAlignmentValues::Top,
                    "center" | "middle" => VerticalAlignmentValues::Center,
                    "bottom" => VerticalAlignmentValues::Bottom,
                    o => {
                        return Err(FmtError::Args(format!(
                            "style.valign {o:?}: use top|center|bottom"
                        )));
                    }
                };
                st.alignment_mut().set_vertical(h);
            }
            "wrap" => st
                .alignment_mut()
                .set_wrap_text(v.as_bool().unwrap_or(false)),
            "border" => {
                let b = match v.as_str().unwrap_or("") {
                    w @ ("thin" | "medium" | "thick") => w,
                    o => {
                        return Err(FmtError::Args(format!(
                            "style.border {o:?}: use thin|medium|thick"
                        )));
                    }
                };
                let bs = st.borders_mut();
                bs.left_mut().set_border_style(b);
                bs.right_mut().set_border_style(b);
                bs.top_mut().set_border_style(b);
                bs.bottom_mut().set_border_style(b);
            }
            "num_format" => {
                if let Some(n) = v.as_str() {
                    st.number_format_mut().set_format_code(n);
                }
            }
            o => return Err(FmtError::Args(format!("unknown style key {o:?}"))),
        }
    }
    if let Some(n) = num_format {
        st.number_format_mut().set_format_code(n);
    }
    Ok(())
}

/// `from!` → `to!` in a reference (quoted or not).
fn rename_ref(r: &str, from: &str, to: &str) -> String {
    let qt = a1::quote_sheet(to);
    r.replace(
        &format!("'{}'!", from.replace('\'', "''")),
        &format!("{qt}!"),
    )
    .replace(&format!("{from}!"), &format!("{qt}!"))
}

/// Apply `args.ops` to a copy of `path`, written to `formats::edit_target`.
pub fn edit(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let ops = args
        .get("ops")
        .and_then(Value::as_array)
        .filter(|o| !o.is_empty())
        .ok_or_else(|| FmtError::Args("args.ops must list at least one op".into()))?;
    let strict = args.get("strict").and_then(Value::as_bool) == Some(true);
    let target = formats::edit_target(path, args);
    let ext = formats::ext_of(&target);
    if pkg::main_type(&ext).is_none() {
        return Err(FmtError::Args(format!(
            "edit writes .xlsx/.xlsm/.xltx/.xltm, not {:?}",
            target.display()
        )));
    }
    let in_ext = formats::ext_of(path);
    let mut book = std::panic::catch_unwind(|| umya_spreadsheet::reader::xlsx::read(path))
        .map_err(|_| FmtError::Parse("workbook reader failed on malformed input".into()))?
        .map_err(|e| FmtError::Parse(format!("workbook: {e}")))?;
    let mut done = Vec::new();
    let mut warnings = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        ctx.check_deadline()?;
        let op = op
            .as_object()
            .ok_or_else(|| FmtError::Args(format!("ops[{i}] must be an object")))?;
        let name = s(op, "op", i)?;
        let report = match name {
            "set" => {
                let sheet = s(op, "sheet", i)?;
                let (r, c) = a1::cell(s(op, "ref", i)?)?;
                let v = op
                    .get("value")
                    .ok_or_else(|| FmtError::Args(format!("ops[{i}].value is required")))?;
                put(sheet_mut(&mut book, sheet)?, r, c, v)?;
                json!({"op": name, "sheet": sheet, "ref": a1::cell_name(r, c.into()), "count": 1})
            }
            "set_range" => {
                let sheet = s(op, "sheet", i)?;
                let (r, c) = a1::cell(s(op, "start", i)?)?;
                let rows = op
                    .get("rows")
                    .ok_or_else(|| FmtError::Args(format!("ops[{i}].rows is required")))?;
                let n = put_rows(sheet_mut(&mut book, sheet)?, r, c, rows, i)?;
                json!({"op": name, "sheet": sheet, "start": a1::cell_name(r, c.into()), "count": n})
            }
            "append_rows" => {
                let sheet = s(op, "sheet", i)?;
                let rows = op
                    .get("rows")
                    .ok_or_else(|| FmtError::Args(format!("ops[{i}].rows is required")))?;
                let ws = sheet_mut(&mut book, sheet)?;
                let next = ws.highest_row(); // 1-based last used row = 0-based first free row
                let n = put_rows(ws, next, 0, rows, i)?;
                json!({"op": name, "sheet": sheet, "first_row": next + 1, "rows": rows.as_array().map_or(0, Vec::len), "count": n})
            }
            "insert_rows" | "delete_rows" => {
                let sheet = s(op, "sheet", i)?.to_string();
                sheet_mut(&mut book, &sheet)?;
                let at = u(op, "at", i, None)?;
                let count = u(op, "count", i, Some(1))?;
                if name == "insert_rows" {
                    book.insert_new_row(&sheet, at, count);
                } else {
                    book.remove_row(&sheet, at, count);
                }
                json!({"op": name, "sheet": sheet, "at": at, "count": count})
            }
            "add_sheet" => {
                let sn = s(op, "name", i)?;
                let ws = book
                    .new_sheet(sn)
                    .map_err(uerr(&format!("ops[{i}] add_sheet {sn:?}")))?;
                let n = match op.get("rows") {
                    Some(rows) => put_rows(ws, 0, 0, rows, i)?,
                    None => 0,
                };
                json!({"op": name, "name": sn, "count": n})
            }
            "rename_sheet" => {
                let (from, to) = (s(op, "from", i)?, s(op, "to", i)?);
                if to.is_empty()
                    || to.len() > 31
                    || to.contains(['[', ']', ':', '*', '?', '/', '\\'])
                {
                    return Err(FmtError::Args(format!(
                        "ops[{i}].to {to:?} is not a valid sheet name (1-31 chars, none of []:*?/\\)"
                    )));
                }
                if book
                    .sheet_collection_no_check()
                    .iter()
                    .any(|w| w.name() == to)
                {
                    return Err(FmtError::Args(format!(
                        "ops[{i}]: a sheet named {to:?} exists"
                    )));
                }
                sheet_mut(&mut book, from)?.set_name(to);
                let mut names = 0;
                for d in book.defined_names_mut().iter_mut() {
                    let (old, new) = (d.address(), rename_ref(&d.address(), from, to));
                    if old != new {
                        d.set_address(new);
                        names += 1;
                    }
                }
                for ws in book.sheet_collection_mut() {
                    for d in ws.defined_names_mut().iter_mut() {
                        let (old, new) = (d.address(), rename_ref(&d.address(), from, to));
                        if old != new {
                            d.set_address(new);
                            names += 1;
                        }
                    }
                }
                json!({"op": name, "from": from, "to": to, "defined_names_updated": names})
            }
            "format" => {
                let sheet = s(op, "sheet", i)?;
                let rc = a1::rect(s(op, "range", i)?)?;
                if u64::from(rc.rows()) * u64::from(rc.cols()) > 1_000_000 {
                    return Err(FmtError::TooLarge(format!(
                        "ops[{i}].range covers over 1,000,000 cells"
                    )));
                }
                let style = op
                    .get("style")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let nf = op.get("num_format").and_then(Value::as_str);
                if style.is_empty() && nf.is_none() {
                    return Err(FmtError::Args(format!(
                        "ops[{i}] format needs num_format or style"
                    )));
                }
                let ws = sheet_mut(&mut book, sheet)?;
                for r in rc.r0..=rc.r1 {
                    for c in rc.c0..=rc.c1 {
                        apply_style(ws.style_mut((u32::from(c) + 1, r + 1)), &style, nf)?;
                    }
                }
                json!({"op": name, "sheet": sheet, "range": rc.name(), "count": rc.rows() * u32::from(rc.cols())})
            }
            "column_width" => {
                let sheet = s(op, "sheet", i)?;
                let (c0, c1) = a1::cols(s(op, "col", i)?)?;
                let w = op
                    .get("width")
                    .and_then(Value::as_f64)
                    .filter(|w| *w >= 0.0 && *w <= 255.0)
                    .ok_or_else(|| FmtError::Args(format!("ops[{i}].width must be 0..255")))?;
                let ws = sheet_mut(&mut book, sheet)?;
                for c in c0..=c1 {
                    ws.column_dimension_mut(&a1::col_name(c.into()))
                        .set_width(w);
                }
                json!({"op": name, "sheet": sheet, "cols": format!("{}:{}", a1::col_name(c0.into()), a1::col_name(c1.into())), "count": c1 - c0 + 1, "width": w})
            }
            o => {
                return Err(FmtError::Args(format!(
                    "ops[{i}].op {o:?}: use set, set_range, append_rows, insert_rows, delete_rows, add_sheet, rename_sheet, format, column_width"
                )));
            }
        };
        if report.get("count").and_then(Value::as_u64) == Some(0) {
            let w = format!("ops[{i}] {name} changed nothing");
            if strict {
                return Err(FmtError::Args(w));
            }
            warnings.push(w);
        }
        done.push(report);
    }
    // A macro target needs the VBA part; a macro-free target drops it.
    let macro_target = matches!(ext.as_str(), "xlsm" | "xltm");
    if !macro_target && book.has_macros() {
        book.remove_macros_code();
        warnings.push("macros (vbaProject.bin) dropped: the target extension cannot hold them; write .xlsm to keep them".into());
    }
    if macro_target && !book.has_macros() {
        warnings.push(format!(
            "{} has no macros; .{ext} written without a VBA project",
            in_ext
        ));
    }
    let mut buf = Vec::new();
    umya_spreadsheet::writer::xlsx::write_writer(&book, &mut buf)
        .map_err(|e| FmtError::Other(format!("write: {e}")))?;
    if ext != if book.has_macros() { "xlsm" } else { "xlsx" } {
        buf = pkg::retype_main(&buf, &ext)?;
    }
    // Write next to the target, then rename: a failed write never leaves a half file (or a broken input in place).
    let tmp = target.with_extension(format!("{ext}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, &buf)?;
    std::fs::rename(&tmp, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(OpResult {
        summary: json!({"path": target, "ops": done, "warnings": warnings}),
        outputs: vec![Output::file(&target)],
        truncated: false,
    })
}
