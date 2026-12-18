//! `create`: a new workbook from the JSON spec (contract §5) with rust_xlsxwriter.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use formats::FmtError;
use rust_xlsxwriter::{
    Chart, ChartType, Color, DocProperties, ExcelDateTime, Format, FormatAlign, FormatBorder,
    FormatUnderline, Formula, Table, TableColumn, TableStyle, Workbook, Worksheet, XlsxError,
};
use serde_json::{Map, Value, json};

use super::{a1, calc, pkg};
use crate::CreateReport;

const SPEC_KEYS: &[&str] = &["properties", "sheets"];
const SHEET_KEYS: &[&str] = &[
    "name",
    "rows",
    "start",
    "cells",
    "columns",
    "header_style",
    "freeze",
    "merge",
    "autofilter",
    "tables",
    "charts",
];
const STYLE_KEYS: &[&str] = &[
    "bold",
    "italic",
    "underline",
    "font",
    "font_size",
    "font_color",
    "bg_color",
    "align",
    "valign",
    "wrap",
    "border",
    "num_format",
];

fn xerr(what: &str) -> impl Fn(XlsxError) -> FmtError + '_ {
    move |e| FmtError::Args(format!("{what}: {e}"))
}

fn warn_keys(obj: &Map<String, Value>, allowed: &[&str], at: &str, warnings: &mut Vec<String>) {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            warnings.push(format!("{at}: unknown key {k:?} ignored"));
        }
    }
}

/// A cell to write.
#[derive(Clone, Default)]
struct CellSpec {
    value: Value,
    num_format: Option<String>,
    style: Option<Map<String, Value>>,
    date: bool,
}

/// Merge style objects (later keys win).
fn merged(styles: &[Option<&Map<String, Value>>]) -> Map<String, Value> {
    let mut m = Map::new();
    for s in styles.iter().flatten() {
        for (k, v) in s.iter() {
            m.insert(k.clone(), v.clone());
        }
    }
    m
}

fn color(v: &Value, key: &str, warnings: &mut Vec<String>) -> Option<Color> {
    let s = v.as_str()?;
    let hex = s.trim().trim_start_matches('#');
    match u32::from_str_radix(hex, 16) {
        Ok(n) if hex.len() == 6 => Some(Color::RGB(n)),
        _ => {
            warnings.push(format!("style.{key}: {s:?} is not #RRGGBB; ignored"));
            None
        }
    }
}

/// A rust_xlsxwriter Format from a style object (+ number format).
fn format_of(
    style: &Map<String, Value>,
    num_format: Option<&str>,
    warnings: &mut Vec<String>,
) -> Format {
    let mut f = Format::new();
    for (k, v) in style {
        f = match k.as_str() {
            "bold" if v.as_bool() == Some(true) => f.set_bold(),
            "italic" if v.as_bool() == Some(true) => f.set_italic(),
            "underline" if v.as_bool() == Some(true) => f.set_underline(FormatUnderline::Single),
            "font" => match v.as_str() {
                Some(n) => f.set_font_name(n),
                None => f,
            },
            "font_size" => match v.as_f64() {
                Some(n) if n > 0.0 && n < 410.0 => f.set_font_size(n),
                _ => f,
            },
            "font_color" => match color(v, k, warnings) {
                Some(c) => f.set_font_color(c),
                None => f,
            },
            "bg_color" => match color(v, k, warnings) {
                Some(c) => f.set_background_color(c),
                None => f,
            },
            "align" => match v.as_str().unwrap_or("") {
                "left" => f.set_align(FormatAlign::Left),
                "center" => f.set_align(FormatAlign::Center),
                "right" => f.set_align(FormatAlign::Right),
                o => {
                    warnings.push(format!("style.align {o:?}: use left|center|right"));
                    f
                }
            },
            "valign" => match v.as_str().unwrap_or("") {
                "top" => f.set_align(FormatAlign::Top),
                "center" | "middle" => f.set_align(FormatAlign::VerticalCenter),
                "bottom" => f.set_align(FormatAlign::Bottom),
                o => {
                    warnings.push(format!("style.valign {o:?}: use top|center|bottom"));
                    f
                }
            },
            "wrap" if v.as_bool() == Some(true) => f.set_text_wrap(),
            "border" => match v.as_str().unwrap_or("") {
                "thin" => f.set_border(FormatBorder::Thin),
                "medium" => f.set_border(FormatBorder::Medium),
                "thick" => f.set_border(FormatBorder::Thick),
                "none" => f,
                o => {
                    warnings.push(format!("style.border {o:?}: use thin|medium|thick"));
                    f
                }
            },
            "num_format" => match v.as_str() {
                Some(n) => f.set_num_format(n),
                None => f,
            },
            _ => f,
        };
    }
    if let Some(n) = num_format {
        f = f.set_num_format(n);
    }
    f
}

fn table_style(name: &str) -> Option<TableStyle> {
    use TableStyle::*;
    const LIGHT: [TableStyle; 21] = [
        Light1, Light2, Light3, Light4, Light5, Light6, Light7, Light8, Light9, Light10, Light11,
        Light12, Light13, Light14, Light15, Light16, Light17, Light18, Light19, Light20, Light21,
    ];
    const MEDIUM: [TableStyle; 28] = [
        Medium1, Medium2, Medium3, Medium4, Medium5, Medium6, Medium7, Medium8, Medium9, Medium10,
        Medium11, Medium12, Medium13, Medium14, Medium15, Medium16, Medium17, Medium18, Medium19,
        Medium20, Medium21, Medium22, Medium23, Medium24, Medium25, Medium26, Medium27, Medium28,
    ];
    const DARK: [TableStyle; 11] = [
        Dark1, Dark2, Dark3, Dark4, Dark5, Dark6, Dark7, Dark8, Dark9, Dark10, Dark11,
    ];
    let n = name
        .trim()
        .trim_start_matches("TableStyle")
        .to_ascii_lowercase();
    if n == "none" {
        return Some(None);
    }
    let pick = |list: &[TableStyle], rest: &str| {
        rest.parse::<usize>()
            .ok()
            .filter(|i| *i >= 1)
            .and_then(|i| list.get(i - 1).copied())
    };
    if let Some(r) = n.strip_prefix("light") {
        pick(&LIGHT, r)
    } else if let Some(r) = n.strip_prefix("medium") {
        pick(&MEDIUM, r)
    } else if let Some(r) = n.strip_prefix("dark") {
        pick(&DARK, r)
    } else {
        Option::None
    }
}

fn chart_type(t: &str) -> Option<ChartType> {
    Some(match t {
        "column" => ChartType::Column,
        "bar" => ChartType::Bar,
        "line" => ChartType::Line,
        "pie" => ChartType::Pie,
        "doughnut" => ChartType::Doughnut,
        "scatter" => ChartType::Scatter,
        "area" => ChartType::Area,
        _ => return None,
    })
}

/// (sheet, r0, c0, r1, c1) of a chart range, defaulting to `sheet`.
fn chart_range(r: &str, sheet: &str) -> Result<(String, u32, u16, u32, u16), FmtError> {
    let (s, rest) = a1::split_sheet(r);
    let rc = a1::rect(rest)?;
    Ok((
        s.unwrap_or_else(|| sheet.to_string()),
        rc.r0,
        rc.c0,
        rc.r1,
        rc.c1,
    ))
}

fn cell_from(v: &Value) -> CellSpec {
    match v {
        Value::Object(o) if o.contains_key("v") || o.contains_key("value") => CellSpec {
            value: o
                .get("v")
                .or_else(|| o.get("value"))
                .cloned()
                .unwrap_or(Value::Null),
            num_format: o.get("format").and_then(Value::as_str).map(str::to_string),
            style: o.get("style").and_then(Value::as_object).cloned(),
            date: o.get("type").and_then(Value::as_str) == Some("date"),
        },
        other => CellSpec {
            value: other.clone(),
            ..CellSpec::default()
        },
    }
}

struct SheetOut {
    cells: usize,
    formulas: usize,
    cached: usize,
}

#[allow(clippy::too_many_lines)]
fn build_sheet(
    ws: &mut Worksheet,
    sheet: &Map<String, Value>,
    name: &str,
    at: &str,
    warnings: &mut Vec<String>,
) -> Result<SheetOut, FmtError> {
    let mut cells: BTreeMap<(u32, u16), CellSpec> = BTreeMap::new();
    let (sr, sc) = match sheet.get("start").and_then(Value::as_str) {
        Some(s) => a1::cell(s)?,
        None => (0, 0),
    };
    let mut header_row = None;
    if let Some(rows) = sheet.get("rows") {
        let rows = rows
            .as_array()
            .ok_or_else(|| FmtError::Args(format!("{at}.rows must be an array of arrays")))?;
        for (i, row) in rows.iter().enumerate() {
            let row = row
                .as_array()
                .ok_or_else(|| FmtError::Args(format!("{at}.rows[{i}] must be an array")))?;
            let r = sr + i as u32;
            if r > a1::MAX_ROW {
                return Err(FmtError::TooLarge(format!("{at}.rows: past row 1048576")));
            }
            for (j, v) in row.iter().enumerate() {
                let c = u32::from(sc) + j as u32;
                if c > u32::from(a1::MAX_COL) {
                    return Err(FmtError::TooLarge(format!(
                        "{at}.rows[{i}]: past column XFD"
                    )));
                }
                cells.insert((r, c as u16), cell_from(v));
            }
        }
        if !rows.is_empty() {
            header_row = Some(sr);
        }
    }
    if let Some(list) = sheet.get("cells") {
        let list = list
            .as_array()
            .ok_or_else(|| FmtError::Args(format!("{at}.cells must be an array")))?;
        for (i, c) in list.iter().enumerate() {
            let o = c
                .as_object()
                .ok_or_else(|| FmtError::Args(format!("{at}.cells[{i}] must be an object")))?;
            let r = o
                .get("ref")
                .and_then(Value::as_str)
                .ok_or_else(|| FmtError::Args(format!("{at}.cells[{i}].ref missing")))?;
            let key = a1::cell(r)?;
            let mut cs = cell_from(o.get("value").unwrap_or(&Value::Null));
            if let Some(f) = o.get("format").and_then(Value::as_str) {
                cs.num_format = Some(f.into());
            }
            if let Some(s) = o.get("style").and_then(Value::as_object) {
                cs.style = Some(s.clone());
            }
            if o.get("type").and_then(Value::as_str) == Some("date") {
                cs.date = true;
            }
            cells.insert(key, cs);
        }
    }

    // Columns: width + default number format per column.
    let mut col_fmt: HashMap<u16, String> = HashMap::new();
    if let Some(list) = sheet.get("columns") {
        let list = list
            .as_array()
            .ok_or_else(|| FmtError::Args(format!("{at}.columns must be an array")))?;
        for (i, c) in list.iter().enumerate() {
            let o = c
                .as_object()
                .ok_or_else(|| FmtError::Args(format!("{at}.columns[{i}] must be an object")))?;
            let span = o
                .get("col")
                .and_then(Value::as_str)
                .ok_or_else(|| FmtError::Args(format!("{at}.columns[{i}].col missing")))?;
            let (c0, c1) = a1::cols(span)?;
            for col in c0..=c1 {
                if let Some(w) = o.get("width").and_then(Value::as_f64) {
                    ws.set_column_width(col, w).map_err(xerr("column width"))?;
                }
                if let Some(f) = o.get("format").and_then(Value::as_str) {
                    ws.set_column_format(col, &Format::new().set_num_format(f))
                        .map_err(xerr("column format"))?;
                    col_fmt.insert(col, f.into());
                }
            }
        }
    }
    let header_style = sheet.get("header_style").and_then(Value::as_object);
    if let Some(h) = header_style {
        warn_keys(h, STYLE_KEYS, &format!("{at}.header_style"), warnings);
    }

    // Numbers known up front feed the formula evaluator.
    let mut vals = calc::Values::new();
    for (k, c) in &cells {
        if let Some(n) = c.value.as_f64() {
            vals.insert(*k, n);
        } else if c.value.as_str().is_some_and(|s| s.starts_with('=')) {
            vals.insert(*k, f64::NAN);
        }
    }
    let mut results: HashMap<(u32, u16), f64> = HashMap::new();
    for _ in 0..8 {
        let before = results.len();
        for (k, c) in &cells {
            if let Some(f) = c.value.as_str().filter(|s| s.starts_with('=')) {
                if results.contains_key(k) {
                    continue;
                }
                if let Some(v) = calc::eval(f, &vals) {
                    results.insert(*k, v);
                    vals.insert(*k, v);
                }
            }
        }
        if results.len() == before {
            break;
        }
    }

    let mut out = SheetOut {
        cells: 0,
        formulas: 0,
        cached: 0,
    };
    for (&(r, c), cs) in &cells {
        if let Some(s) = &cs.style {
            warn_keys(
                s,
                STYLE_KEYS,
                &format!("{at} {}", a1::cell_name(r, c.into())),
                warnings,
            );
        }
        let hs = if header_row == Some(r) {
            header_style
        } else {
            None
        };
        let style = merged(&[hs, cs.style.as_ref()]);
        let nf = cs
            .num_format
            .clone()
            .or_else(|| col_fmt.get(&c).cloned())
            .or_else(|| cs.date.then(|| "yyyy-mm-dd".into()));
        let fmt = format_of(&style, nf.as_deref(), warnings);
        let res = match &cs.value {
            Value::Null => {
                if style.is_empty() && nf.is_none() {
                    continue;
                }
                ws.write_blank(r, c, &fmt)
            }
            Value::Bool(b) => ws.write_boolean_with_format(r, c, *b, &fmt),
            Value::Number(n) => ws.write_number_with_format(r, c, n.as_f64().unwrap_or(0.0), &fmt),
            Value::String(s) if s.starts_with('=') && s.len() > 1 => {
                out.formulas += 1;
                let mut f = Formula::new(s);
                if let Some(v) = results.get(&(r, c)) {
                    out.cached += 1;
                    f = f.set_result(fmt_num(*v));
                }
                ws.write_formula_with_format(r, c, f, &fmt)
            }
            Value::String(s) if cs.date => match ExcelDateTime::parse_from_str(s) {
                Ok(d) => ws.write_datetime_with_format(r, c, &d, &fmt),
                Err(e) => {
                    warnings.push(format!(
                        "{at} {}: {s:?} is not an ISO date ({e}); written as text",
                        a1::cell_name(r, c.into())
                    ));
                    ws.write_string_with_format(r, c, s, &fmt)
                }
            },
            Value::String(s) => ws.write_string_with_format(r, c, s, &fmt),
            other => {
                warnings.push(format!(
                    "{at} {}: unsupported value {other}; written as text",
                    a1::cell_name(r, c.into())
                ));
                ws.write_string_with_format(r, c, other.to_string(), &fmt)
            }
        };
        res.map_err(xerr(&format!("{at} {}", a1::cell_name(r, c.into()))))?;
        out.cells += 1;
    }

    if let Some(list) = sheet.get("merge").and_then(Value::as_array) {
        for (i, m) in list.iter().enumerate() {
            let (range, value, style) = match m {
                Value::String(s) => (s.as_str(), Value::Null, None),
                Value::Object(o) => (
                    o.get("range")
                        .and_then(Value::as_str)
                        .ok_or_else(|| FmtError::Args(format!("{at}.merge[{i}].range missing")))?,
                    o.get("value").cloned().unwrap_or(Value::Null),
                    o.get("style").and_then(Value::as_object),
                ),
                _ => {
                    return Err(FmtError::Args(format!(
                        "{at}.merge[{i}] must be a range string or an object"
                    )));
                }
            };
            let rc = a1::rect(range)?;
            let existing = cells.get(&(rc.r0, rc.c0));
            let value = if value.is_null() {
                existing.map(|c| c.value.clone()).unwrap_or(Value::Null)
            } else {
                value
            };
            let fmt = format_of(&style.cloned().unwrap_or_default(), None, warnings);
            let text = match &value {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                v => v.to_string(),
            };
            ws.merge_range(rc.r0, rc.c0, rc.r1, rc.c1, &text, &fmt)
                .map_err(xerr(&format!("{at}.merge[{i}]")))?;
            if let Some(n) = value.as_f64() {
                ws.write_number_with_format(rc.r0, rc.c0, n, &fmt)
                    .map_err(xerr("merge value"))?;
            }
        }
    }
    if let Some(fz) = sheet.get("freeze") {
        let (r, c) = match fz {
            Value::String(s) => a1::cell(s)?,
            Value::Object(o) => (
                o.get("row").and_then(Value::as_u64).unwrap_or(0) as u32,
                o.get("col").and_then(Value::as_u64).unwrap_or(0) as u16,
            ),
            _ => {
                return Err(FmtError::Args(format!(
                    "{at}.freeze must be {{row, col}} or a cell like \"B2\""
                )));
            }
        };
        ws.set_freeze_panes(r, c).map_err(xerr("freeze"))?;
    }
    if let Some(af) = sheet.get("autofilter").and_then(Value::as_str) {
        let rc = a1::rect(af)?;
        ws.autofilter(rc.r0, rc.c0, rc.r1, rc.c1)
            .map_err(xerr("autofilter"))?;
    }
    if let Some(list) = sheet.get("tables").and_then(Value::as_array) {
        for (i, t) in list.iter().enumerate() {
            let o = t
                .as_object()
                .ok_or_else(|| FmtError::Args(format!("{at}.tables[{i}] must be an object")))?;
            let range = o
                .get("range")
                .and_then(Value::as_str)
                .ok_or_else(|| FmtError::Args(format!("{at}.tables[{i}].range missing")))?;
            let rc = a1::rect(range)?;
            let mut tb = Table::new();
            if let Some(n) = o.get("name").and_then(Value::as_str) {
                tb = tb.set_name(n);
            }
            if let Some(s) = o.get("style").and_then(Value::as_str) {
                match table_style(s) {
                    Some(st) => tb = tb.set_style(st),
                    None => warnings.push(format!("{at}.tables[{i}].style {s:?} unknown (TableStyleLight1..21, Medium1..28, Dark1..11)")),
                }
            }
            let total = o.get("total_row").and_then(Value::as_bool) == Some(true);
            tb = tb.set_total_row(total);
            // Keep the header captions the rows already hold (rust_xlsxwriter writes "Column1"… otherwise).
            let headers: Vec<TableColumn> = (rc.c0..=rc.c1)
                .map(|c| {
                    let cap = match cells.get(&(rc.r0, c)).map(|c| &c.value) {
                        Some(Value::String(s)) => s.clone(),
                        Some(v) if !v.is_null() => v.to_string(),
                        _ => format!("Column{}", c - rc.c0 + 1),
                    };
                    TableColumn::new().set_header(cap)
                })
                .collect();
            tb = tb.set_columns(&headers);
            ws.add_table(rc.r0, rc.c0, rc.r1, rc.c1, &tb)
                .map_err(xerr(&format!("{at}.tables[{i}]")))?;
        }
    }
    if let Some(list) = sheet.get("charts").and_then(Value::as_array) {
        for (i, ch) in list.iter().enumerate() {
            let cat = format!("{at}.charts[{i}]");
            let o = ch
                .as_object()
                .ok_or_else(|| FmtError::Args(format!("{cat} must be an object")))?;
            let t = o.get("type").and_then(Value::as_str).unwrap_or("column");
            let ty = chart_type(t).ok_or_else(|| {
                FmtError::Args(format!(
                    "{cat}.type {t:?}: use column|bar|line|pie|doughnut|scatter|area"
                ))
            })?;
            let mut chart = Chart::new(ty);
            let series = o
                .get("series")
                .and_then(Value::as_array)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    FmtError::Args(format!("{cat}.series must list at least one {{values}}"))
                })?;
            let categories = o
                .get("categories")
                .and_then(Value::as_str)
                .map(|c| chart_range(c, name))
                .transpose()?;
            for (k, s) in series.iter().enumerate() {
                let values = s.get("values").and_then(Value::as_str).ok_or_else(|| {
                    FmtError::Args(format!(
                        "{cat}.series[{k}].values must be a range like \"B2:B9\""
                    ))
                })?;
                let (vs, r0, c0, r1, c1) = chart_range(values, name)?;
                let se = chart.add_series();
                se.set_values((vs.as_str(), r0, c0, r1, c1));
                if let Some((cs, a, b, c, d)) = &categories {
                    se.set_categories((cs.as_str(), *a, *b, *c, *d));
                }
                if let Some(n) = s.get("name").and_then(Value::as_str) {
                    se.set_name(n);
                }
            }
            if let Some(ti) = o.get("title").and_then(Value::as_str) {
                chart.title().set_name(ti);
            }
            if !matches!(ty, ChartType::Pie | ChartType::Doughnut) {
                if let Some(x) = o.get("x_title").and_then(Value::as_str) {
                    chart.x_axis().set_name(x);
                }
                if let Some(y) = o.get("y_title").and_then(Value::as_str) {
                    chart.y_axis().set_name(y);
                }
            }
            if let Some([w, h]) = o.get("size").and_then(Value::as_array).map(Vec::as_slice) {
                chart.set_width(w.as_u64().unwrap_or(480).clamp(50, 4000) as u32);
                chart.set_height(h.as_u64().unwrap_or(288).clamp(50, 4000) as u32);
            }
            let (ar, ac) = match o.get("anchor").and_then(Value::as_str) {
                Some(a) => a1::cell(a)?,
                None => (1, 6),
            };
            ws.insert_chart(ar, ac, &chart).map_err(xerr(&cat))?;
        }
    }
    Ok(out)
}

/// A cached formula result as Excel writes it.
fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Write a new workbook at `out`.
pub fn create(spec: &Value, out: &Path) -> Result<CreateReport, FmtError> {
    let mut warnings = Vec::new();
    let spec = spec.as_object().ok_or_else(|| {
        FmtError::Args("xlsx spec must be an object {properties?, sheets: [...]}".into())
    })?;
    warn_keys(spec, SPEC_KEYS, "spec", &mut warnings);
    let ext = formats::ext_of(out);
    if !matches!(ext.as_str(), "xlsx" | "xltx") {
        return Err(FmtError::Args(format!(
            "xlsx create writes .xlsx or .xltx, not {:?} (macros cannot be created)",
            ext
        )));
    }
    let sheets = spec
        .get("sheets")
        .and_then(Value::as_array)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            FmtError::Args(
                "spec.sheets must list at least one sheet (see the xlsx spec schema)".into(),
            )
        })?;
    let mut wb = Workbook::new();
    let mut summary_sheets = Vec::new();
    let (mut cells, mut formulas, mut cached, mut tables, mut charts) = (0, 0, 0, 0, 0);
    for (i, s) in sheets.iter().enumerate() {
        let at = format!("sheets[{i}]");
        let s = s
            .as_object()
            .ok_or_else(|| FmtError::Args(format!("{at} must be an object")))?;
        warn_keys(s, SHEET_KEYS, &at, &mut warnings);
        let name = s
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Sheet{}", i + 1));
        let ws = wb.add_worksheet();
        ws.set_name(&name).map_err(xerr(&format!("{at}.name")))?;
        let o = build_sheet(ws, s, &name, &at, &mut warnings)?;
        cells += o.cells;
        formulas += o.formulas;
        cached += o.cached;
        let nt = s
            .get("tables")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let nc = s
            .get("charts")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        tables += nt;
        charts += nc;
        summary_sheets.push(json!({"name": name, "cells": o.cells, "tables": nt, "charts": nc}));
    }
    if let Some(p) = spec.get("properties").and_then(Value::as_object) {
        let mut dp = DocProperties::new();
        for (k, v) in p {
            let Some(s) = v.as_str() else { continue };
            dp = match k.as_str() {
                "title" => dp.set_title(s),
                "author" => dp.set_author(s),
                "subject" => dp.set_subject(s),
                "company" => dp.set_company(s),
                "keywords" => dp.set_keywords(s),
                "comment" | "comments" => dp.set_comment(s),
                "manager" => dp.set_manager(s),
                "category" => dp.set_category(s),
                _ => {
                    warnings.push(format!("properties.{k}: unknown; ignored"));
                    dp
                }
            };
        }
        wb.set_properties(&dp);
    }
    let mut bytes = wb.save_to_buffer().map_err(xerr("save"))?;
    if ext == "xltx" {
        bytes = pkg::retype_main(&bytes, "xltx")?;
    }
    if formulas > cached {
        warnings.push(format!(
            "{} of {formulas} formulas have no cached result (Excel computes them on open; non-recalculating readers show 0)",
            formulas - cached
        ));
    }
    std::fs::write(out, &bytes)?;
    Ok(CreateReport {
        summary: json!({"path": out, "sheets": summary_sheets, "cells": cells, "formulas": formulas,
                        "tables": tables, "charts": charts, "bytes": bytes.len()}),
        warnings,
    })
}
