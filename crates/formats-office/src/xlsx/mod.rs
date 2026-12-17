//! Excel: create (rust_xlsxwriter), edit (umya-spreadsheet), read xlsx/xlsm/xlsb/xls (calamine). Lane xlsx owns this directory.

use std::path::Path;

use formats::{FmtError, Registry};
use serde_json::{Value, json};

use crate::CreateReport;

pub mod a1;
pub mod calc;
mod create;
mod edit;
pub mod pkg;
mod read;

pub use read::{Excel, Kind};

/// Register this lane's formats.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Excel(Kind::Xlsx)));
    reg.add(Box::new(Excel(Kind::Xlsb)));
    reg.add(Box::new(Excel(Kind::Xls)));
}

/// Write a new file at `out` from `spec`.
pub fn create(spec: &Value, out: &Path) -> Result<CreateReport, FmtError> {
    create::create(spec, out)
}

/// JSON Schema of `create`'s spec.
pub fn spec_schema() -> Value {
    let style = json!({
        "type": "object",
        "description": "cell style",
        "properties": {
            "bold": {"type": "boolean"}, "italic": {"type": "boolean"}, "underline": {"type": "boolean"},
            "font": {"type": "string", "description": "font name, e.g. Calibri"},
            "font_size": {"type": "number"},
            "font_color": {"type": "string", "pattern": "^#?[0-9A-Fa-f]{6}$", "description": "#RRGGBB"},
            "bg_color": {"type": "string", "pattern": "^#?[0-9A-Fa-f]{6}$", "description": "fill #RRGGBB"},
            "align": {"enum": ["left", "center", "right"]},
            "valign": {"enum": ["top", "center", "bottom"]},
            "wrap": {"type": "boolean", "description": "wrap text"},
            "border": {"enum": ["thin", "medium", "thick"], "description": "border on all four sides"},
            "num_format": {"type": "string", "description": "Excel number format, e.g. \"#,##0.00\", \"0%\", \"yyyy-mm-dd\""}
        }
    });
    let value = json!({
        "description": "number, bool, null, or string; a string starting with '=' is a formula (simple arithmetic and SUM/AVERAGE/MIN/MAX/COUNT/PRODUCT get a cached result). Object form for a per-cell format/style or a date.",
        "oneOf": [
            {"type": ["number", "boolean", "null", "string"]},
            {"type": "object", "required": ["v"], "properties": {
                "v": {"description": "the value (ISO date string with type: date)"},
                "format": {"type": "string", "description": "number format, e.g. \"0%\""},
                "style": style,
                "type": {"enum": ["date"], "description": "write `v` (\"2026-03-01\" or \"2026-03-01T09:30:00\") as an Excel date"}
            }}
        ]
    });
    let range = |d: &str| json!({"type": "string", "description": d});
    let columns = json!({"type": "array", "items": {"type": "object", "required": ["col"], "properties": {
        "col": range("column or span: \"A\" or \"B:D\""),
        "width": {"type": "number", "description": "width in characters"},
        "format": {"type": "string", "description": "number format for the column's cells that have none of their own"}}}});
    let freeze = json!({"description": "freeze panes: rows above `row` and columns left of `col` stay put; {row:1,col:0} freezes the header row. A cell like \"B2\" also works.",
        "oneOf": [{"type": "object", "properties": {"row": {"type": "integer", "minimum": 0}, "col": {"type": "integer", "minimum": 0}}}, {"type": "string"}]});
    let merge = json!({"type": "array", "items": {"oneOf": [range("range to merge"), {"type": "object", "required": ["range"], "properties": {
        "range": range("range to merge, e.g. A12:D12"), "value": {"description": "text or number shown in the merged cell; default the first cell's value"}, "style": style}}]}});
    let tables = json!({"type": "array", "items": {"type": "object", "required": ["range"], "properties": {
        "range": range("table range including its header row, e.g. A1:D9"),
        "name": {"type": "string", "description": "table name (no spaces)"},
        "style": {"type": "string", "description": "TableStyleLight1..21, TableStyleMedium1..28, TableStyleDark1..11 or None; default Medium9"},
        "total_row": {"type": "boolean", "description": "the range's last row is a total row"}}}});
    let series = json!({"type": "array", "minItems": 1, "items": {"type": "object", "required": ["values"], "properties": {
        "name": {"type": "string"}, "values": range("values, e.g. B2:B9")}}});
    let charts = json!({"type": "array", "items": {"type": "object", "required": ["type", "series"], "properties": {
        "type": {"enum": ["column", "bar", "line", "pie", "doughnut", "scatter", "area"]},
        "title": {"type": "string"},
        "categories": range("category (x) labels, e.g. A2:A9 or Sheet!A2:A9"),
        "series": series,
        "anchor": range("top-left cell of the chart, default G2"),
        "size": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2, "description": "[width, height] px, default [480, 288]"},
        "x_title": {"type": "string"}, "y_title": {"type": "string"}}}});
    let cells = json!({"type": "array", "description": "single cells, written after rows (override them)", "items": {
        "type": "object", "required": ["ref"], "properties": {
            "ref": range("cell, e.g. F1"), "value": value,
            "format": {"type": "string", "description": "number format"}, "style": style,
            "type": {"enum": ["date"]}}}});
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "xlsx create spec",
        "description": "A new Excel workbook. Output is .xlsx, or a template when the path ends in .xltx. All A1 references are on the sheet being described unless written Sheet!A1:B2.",
        "type": "object",
        "required": ["sheets"],
        "properties": {
            "properties": {"type": "object", "description": "document properties", "properties": {
                "title": {"type": "string"}, "author": {"type": "string"}, "subject": {"type": "string"},
                "company": {"type": "string"}, "keywords": {"type": "string"}, "comment": {"type": "string"},
                "manager": {"type": "string"}, "category": {"type": "string"}}},
            "sheets": {"type": "array", "minItems": 1, "items": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "maxLength": 31, "description": "sheet name; default Sheet<n>"},
                    "rows": {"type": "array", "items": {"type": "array", "items": value}, "description": "rows written from `start`; the first row is the header row (gets header_style)"},
                    "start": range("top-left cell of `rows`, default A1"),
                    "cells": cells,
                    "columns": columns,
                    "header_style": style,
                    "freeze": freeze,
                    "merge": merge,
                    "autofilter": range("filter buttons over a range, e.g. A1:D9 (not with a table on the same range)"),
                    "tables": tables,
                    "charts": charts
                }
            }}
        }
    })
}
