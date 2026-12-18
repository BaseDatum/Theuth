//! Registry formats `xlsx` (xlsx/xlsm/xltx/xltm), `xlsb`, `xls`: inspect, query, render, convert, diff via calamine.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use calamine::{Data, Range, Reader, SheetType, Sheets, Xls, Xlsb, Xlsx, open_workbook_from_rs};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, TextUnit};
use serde_json::{Map, Value, json};

use super::{a1, edit, pkg};

/// Which reader a registry entry uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// OOXML workbook (xlsx/xlsm/xltx/xltm).
    Xlsx,
    /// Excel binary workbook.
    Xlsb,
    /// Legacy BIFF (Excel 97-2003).
    Xls,
}

const READ_OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];
const ALL_OPS: &[Op] = &[
    Op::Inspect,
    Op::Query,
    Op::Render,
    Op::Convert,
    Op::Diff,
    Op::Edit,
];
const CONVERT: &[&str] = &["csv", "xlsx", "json", "png"];
/// Biggest workbook read into memory.
const MAX_BYTES: u64 = 256 << 20;

static XLSX: FormatInfo = FormatInfo {
    id: "xlsx",
    name: "Excel workbook (xlsx/xlsm/xltx/xltm)",
    family: "office",
    extensions: &["xlsx", "xlsm", "xltx", "xltm"],
    used_for: "Excel workbooks, macro workbooks and templates: sheets, cells, defined names, tables; query ranges as rows, render a range to PNG, CSV/JSON export, cell diff, edit cells/rows/sheets/formats keeping styles and macros",
    ops: ALL_OPS,
    convert_to: CONVERT,
};
static XLSB: FormatInfo = FormatInfo {
    id: "xlsb",
    name: "Excel binary workbook (xlsb)",
    family: "office",
    extensions: &["xlsb"],
    used_for: "Excel binary workbooks (read-only): sheets, cells, defined names; query, render a range to PNG, CSV/JSON, values-only .xlsx, cell diff",
    ops: READ_OPS,
    convert_to: CONVERT,
};
static XLS: FormatInfo = FormatInfo {
    id: "xls",
    name: "Excel 97-2003 workbook (xls)",
    family: "office",
    extensions: &["xls"],
    used_for: "legacy Excel 97-2003 workbooks (read-only): sheets, cells, defined names; query, render a range to PNG, CSV/JSON, values-only .xlsx, cell diff",
    ops: READ_OPS,
    convert_to: CONVERT,
};

/// One registry entry.
pub struct Excel(pub Kind);

type Book = Sheets<Cursor<Vec<u8>>>;

struct Loaded {
    book: Book,
    parts: Vec<String>,
}

fn cerr<E: std::fmt::Display>(e: E) -> FmtError {
    FmtError::Parse(format!("workbook: {e}"))
}

/// Run a calamine call, turning a panic on malformed input into a parse error.
fn guard<T>(f: impl FnOnce() -> Result<T, FmtError>) -> Result<T, FmtError> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(FmtError::Parse(
            "workbook reader failed on malformed input".into(),
        ))
    })
}

fn load(kind: Kind, path: &Path) -> Result<Loaded, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes (limit {MAX_BYTES})"
        )));
    }
    let bytes = std::fs::read(path)?;
    let parts = pkg::part_names(Cursor::new(&bytes));
    guard(|| {
        let c = Cursor::new(bytes);
        let book = match kind {
            Kind::Xlsx => Sheets::Xlsx(open_workbook_from_rs::<Xlsx<_>, _>(c).map_err(cerr)?),
            Kind::Xlsb => Sheets::Xlsb(open_workbook_from_rs::<Xlsb<_>, _>(c).map_err(cerr)?),
            Kind::Xls => Sheets::Xls(open_workbook_from_rs::<Xls<_>, _>(c).map_err(cerr)?),
        };
        Ok(Loaded { book, parts })
    })
}

/// Worksheet names in order (chart sheets and VBA modules skipped).
fn sheet_names(book: &Book) -> Vec<String> {
    book.sheets_metadata()
        .iter()
        .filter(|s| {
            matches!(
                s.typ,
                SheetType::WorkSheet | SheetType::MacroSheet | SheetType::DialogSheet
            )
        })
        .map(|s| s.name.clone())
        .collect()
}

fn range_of(book: &mut Book, name: &str) -> Result<Range<Data>, FmtError> {
    guard(|| book.worksheet_range(name).map_err(cerr))
}

/// A cell as JSON: numbers, strings, bools, ISO dates, error text; empty → null.
pub fn cell_json(d: &Data) -> Value {
    match d {
        Data::Int(i) => json!(i),
        Data::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => json!(s),
        Data::Bool(b) => json!(b),
        Data::DateTime(_) => json!(cell_text(d)),
        Data::Error(e) => json!(e.to_string()),
        Data::Empty => Value::Null,
    }
}

/// A cell as text (CSV, tables, diffs).
pub fn cell_text(d: &Data) -> String {
    match d {
        Data::DateTime(dt) if dt.is_datetime() => match dt.as_datetime() {
            Some(t) if t.time() == Default::default() => t.format("%Y-%m-%d").to_string(),
            Some(t) => t.format("%Y-%m-%dT%H:%M:%S").to_string(),
            None => dt.as_f64().to_string(),
        },
        Data::DateTime(dt) => match dt.as_duration() {
            // Durations as [h]:mm:ss, rounded to the second (xls and xlsb store the fraction differently).
            Some(d) => {
                let secs = (d.num_milliseconds() as f64 / 1000.0).round() as i64;
                let sign = if secs < 0 { "-" } else { "" };
                let s = secs.abs();
                format!("{sign}{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
            }
            None => dt.as_f64().to_string(),
        },
        other => other.to_string(),
    }
}

/// The used rectangle of a range in sheet coordinates.
fn used(r: &Range<Data>) -> Option<a1::Rect> {
    let (s, e) = (r.start()?, r.end()?);
    Some(a1::Rect {
        r0: s.0,
        c0: s.1 as u16,
        r1: e.0,
        c1: e.1 as u16,
    })
}

/// Rows of `r` restricted to `want` (sheet coordinates); the window clipped to the used area.
fn window(r: &Range<Data>, want: Option<a1::Rect>) -> (Option<a1::Rect>, Vec<Vec<Data>>) {
    let Some(u) = used(r) else {
        return (want, Vec::new());
    };
    let w = match want {
        Some(w) => w,
        None => u,
    };
    let mut rows = Vec::new();
    for row in w.r0..=w.r1.min(u.r1.max(w.r0)) {
        if row > u.r1 {
            break;
        }
        let mut out = Vec::with_capacity(usize::from(w.cols()));
        for col in w.c0..=w.c1 {
            out.push(
                r.get_value((row, u32::from(col)))
                    .cloned()
                    .unwrap_or(Data::Empty),
            );
        }
        rows.push(out);
    }
    (Some(w), rows)
}

fn pick_sheet(names: &[String], args: &Value) -> Result<String, FmtError> {
    match args.get("sheet") {
        Some(Value::String(s)) => names
            .iter()
            .find(|n| n.as_str() == s)
            .or_else(|| names.iter().find(|n| n.eq_ignore_ascii_case(s)))
            .cloned()
            .ok_or_else(|| FmtError::Args(format!("no sheet {s:?}; sheets: {names:?}"))),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|i| names.get(i as usize))
            .cloned()
            .ok_or_else(|| {
                FmtError::Args(format!("sheet index {n} out of range (0..{})", names.len()))
            }),
        _ => names
            .first()
            .cloned()
            .ok_or_else(|| FmtError::Parse("workbook has no worksheets".into())),
    }
}

fn arg_range(args: &Value) -> Result<Option<a1::Rect>, FmtError> {
    args.get("range")
        .and_then(Value::as_str)
        .map(|r| a1::rect(a1::split_sheet(r).1))
        .transpose()
}

fn header_names(row: &[Data], c0: u16) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    row.iter()
        .enumerate()
        .map(|(i, d)| {
            let base = match cell_text(d).trim() {
                "" => a1::col_name(u32::from(c0) + i as u32),
                t => t.to_string(),
            };
            let n = seen.entry(base.clone()).or_insert(0);
            *n += 1;
            if *n == 1 { base } else { format!("{base}_{n}") }
        })
        .collect()
}

fn xml_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\t' => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// A sheet window drawn as an SVG grid with column letters and row numbers.
fn table_svg(title: &str, win: a1::Rect, rows: &[Vec<Data>]) -> String {
    const ROW_H: f64 = 22.0;
    const CHAR_W: f64 = 7.2;
    const NUM_W: f64 = 44.0;
    let ncols = usize::from(win.cols());
    let mut widths = vec![48.0f64; ncols];
    for r in rows {
        for (i, d) in r.iter().enumerate() {
            let n = cell_text(d).chars().count().min(40) as f64;
            widths[i] = widths[i].max(n * CHAR_W + 12.0);
        }
    }
    let total_w = NUM_W + widths.iter().sum::<f64>();
    let top = 30.0;
    let total_h = top + ROW_H * (rows.len() as f64 + 1.0) + 1.0;
    let mut s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{total_w:.0}\" height=\"{total_h:.0}\" viewBox=\"0 0 {total_w:.0} {total_h:.0}\" font-family=\"Helvetica, Arial, sans-serif\" font-size=\"12\">\
         <rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>\
         <text x=\"6\" y=\"20\" font-size=\"14\" font-weight=\"bold\" fill=\"#222\">{}</text>",
        xml_esc(title)
    );
    // Header band.
    s.push_str(&format!(
        "<rect x=\"0\" y=\"{top}\" width=\"{total_w:.0}\" height=\"{ROW_H}\" fill=\"#eef1f5\"/>"
    ));
    s.push_str(&format!(
        "<rect x=\"0\" y=\"{top}\" width=\"{NUM_W}\" height=\"{:.0}\" fill=\"#eef1f5\"/>",
        ROW_H * (rows.len() as f64 + 1.0)
    ));
    let mut x = NUM_W;
    for (i, w) in widths.iter().enumerate() {
        s.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#555\">{}</text>",
            x + w / 2.0,
            top + 15.0,
            a1::col_name(u32::from(win.c0) + i as u32)
        ));
        x += w;
    }
    for (ri, r) in rows.iter().enumerate() {
        let y = top + ROW_H * (ri as f64 + 1.0);
        s.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"#555\">{}</text>",
            NUM_W / 2.0,
            y + 15.0,
            win.r0 as usize + ri + 1
        ));
        let mut x = NUM_W;
        for (ci, d) in r.iter().enumerate() {
            let w = widths[ci];
            let mut t: String = cell_text(d);
            if t.chars().count() > 40 {
                t = t.chars().take(39).collect::<String>() + "…";
            }
            let numeric = matches!(d, Data::Int(_) | Data::Float(_));
            let (tx, anchor) = if numeric {
                (x + w - 6.0, "end")
            } else {
                (x + 6.0, "start")
            };
            s.push_str(&format!(
                "<text x=\"{tx:.1}\" y=\"{:.1}\" text-anchor=\"{anchor}\" fill=\"#111\">{}</text>",
                y + 15.0,
                xml_esc(&t)
            ));
            x += w;
        }
    }
    // Grid.
    let bottom = top + ROW_H * (rows.len() as f64 + 1.0);
    for i in 0..=rows.len() + 1 {
        let y = top + ROW_H * i as f64;
        s.push_str(&format!("<line x1=\"0\" y1=\"{y:.1}\" x2=\"{total_w:.1}\" y2=\"{y:.1}\" stroke=\"#c8ccd2\" stroke-width=\"1\"/>"));
    }
    let mut x = 0.0;
    for w in std::iter::once(NUM_W).chain(widths.iter().copied()) {
        s.push_str(&format!("<line x1=\"{x:.1}\" y1=\"{top}\" x2=\"{x:.1}\" y2=\"{bottom:.1}\" stroke=\"#c8ccd2\" stroke-width=\"1\"/>"));
        x += w;
    }
    s.push_str(&format!("<line x1=\"{x:.1}\" y1=\"{top}\" x2=\"{x:.1}\" y2=\"{bottom:.1}\" stroke=\"#c8ccd2\" stroke-width=\"1\"/>"));
    s.push_str("</svg>");
    s
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("workbook")
        .to_string()
}

impl Excel {
    fn render_png(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut l = load(self.0, path)?;
        let names = sheet_names(&l.book);
        let sheet = pick_sheet(&names, args)?;
        let r = range_of(&mut l.book, &sheet)?;
        let max_rows = args
            .get("max_rows")
            .and_then(Value::as_u64)
            .unwrap_or(60)
            .clamp(1, 1000) as u32;
        let max_cols = args
            .get("max_cols")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 200) as u16;
        let want = arg_range(args)?.or_else(|| used(&r)).unwrap_or(a1::Rect {
            r0: 0,
            c0: 0,
            r1: 0,
            c1: 0,
        });
        let clipped = a1::Rect {
            r1: want.r1.min(want.r0 + max_rows - 1),
            c1: want.c1.min(want.c0 + max_cols - 1),
            ..want
        };
        let (_, rows) = window(&r, Some(clipped));
        let svg = table_svg(&format!("{sheet} — {}", clipped.name()), clipped, &rows);
        let width = args.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
        let out = ctx.out_path(&format!("{}-{sheet}", stem(path)), "png");
        let natural = svg_width(&svg);
        formats::render::svg_to_png(
            &svg,
            &out,
            if width > 0 {
                width
            } else {
                (natural * 1.5) as u32
            },
        )?;
        Ok(OpResult {
            summary: json!({"sheet": sheet, "range": clipped.name(), "rows": rows.len(), "clipped": clipped != want}),
            outputs: vec![Output::file(out)],
            truncated: clipped != want,
        })
    }
}

fn svg_width(svg: &str) -> f64 {
    svg.split("width=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(800.0)
}

/// One sheet's non-empty cells: (row, col) → (shown value, formula or "").
type SheetCells = HashMap<(u32, u16), (String, String)>;

/// Every non-empty cell of every sheet as text: sheet → (row, col) → text. Formulas are included as `=…` for xlsx.
fn cell_map(kind: Kind, path: &Path, ctx: &Ctx) -> Result<BTreeMap<String, SheetCells>, FmtError> {
    let mut l = load(kind, path)?;
    let mut out = BTreeMap::new();
    for name in sheet_names(&l.book) {
        ctx.check_deadline()?;
        let r = range_of(&mut l.book, &name)?;
        let mut m: SheetCells = HashMap::new();
        let (r0, c0) = r.start().unwrap_or((0, 0));
        for (row, col, d) in r.used_cells() {
            m.insert(
                (r0 + row as u32, (c0 as usize + col) as u16),
                (cell_text(d), String::new()),
            );
        }
        if let Ok(f) = guard(|| l.book.worksheet_formula(&name).map_err(cerr)) {
            let (f0, g0) = f.start().unwrap_or((0, 0));
            for (row, col, s) in f.used_cells() {
                if !s.is_empty() {
                    let k = (f0 + row as u32, (g0 as usize + col) as u16);
                    m.entry(k)
                        .or_insert_with(|| (String::new(), String::new()))
                        .1 = format!("={}", s.trim_start_matches('='));
                }
            }
        }
        out.insert(name, m);
    }
    Ok(out)
}

impl Format for Excel {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            Kind::Xlsx => &XLSX,
            Kind::Xlsb => &XLSB,
            Kind::Xls => &XLS,
        }
    }

    fn has_text(&self) -> bool {
        true
    }

    fn text(&self, ctx: &Ctx, path: &Path) -> Result<Vec<TextUnit>, FmtError> {
        // A password-protected OOXML workbook is an OLE container holding `EncryptedPackage`.
        if self.0 != Kind::Xls {
            let mut head = [0u8; 8];
            let n = std::io::Read::read(&mut std::fs::File::open(path)?, &mut head)?;
            if head[..n].starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
                return Err(FmtError::Encrypted("password-protected workbook".into()));
            }
        }
        let mut l = load(self.0, path).map_err(|e| match e {
            FmtError::Parse(m)
                if m.to_lowercase().contains("password")
                    || m.to_lowercase().contains("encrypt") =>
            {
                FmtError::Encrypted(m)
            }
            e => e,
        })?;
        let mut out = Vec::new();
        let mut total = 0usize;
        'sheets: for name in sheet_names(&l.book) {
            ctx.check_deadline()?;
            let r = range_of(&mut l.book, &name)?;
            let (r0, c0) = r.start().unwrap_or((0, 0));
            for (i, (row, col, d)) in r.used_cells().enumerate() {
                if i % 4096 == 0 {
                    ctx.check_deadline()?;
                }
                let t = cell_text(d);
                if t.is_empty() {
                    continue;
                }
                if total >= ctx.max_text {
                    break 'sheets;
                }
                total += t.len();
                let loc = format!(
                    "{name}!{}{}",
                    a1::col_name(c0 + col as u32),
                    r0 as usize + row + 1
                );
                out.push(TextUnit::at(loc, t));
            }
        }
        Ok(out)
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        let zip = head.starts_with(b"PK\x03\x04");
        let ole = head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]);
        match self.0 {
            Kind::Xlsx if zip && XLSX.extensions.contains(&ext.as_str()) => 60,
            Kind::Xlsb if zip && ext == "xlsb" => 60,
            Kind::Xls if ole && ext == "xls" => 60,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let sheet = json!({"description": "sheet name (or 0-based index); default the first worksheet", "type": ["string", "integer"]});
        let range = json!({"type": "string", "description": "A1 range in sheet coordinates, e.g. \"A1:D20\"; default the used range"});
        match op {
            Op::Inspect => json!({"type": "object", "properties": {}}),
            Op::Query => json!({"type": "object", "properties": {
                "sheet": sheet, "range": range,
                "header": {"type": "boolean", "default": true, "description": "first row of the range holds column names; rows come back as objects keyed by them (else as arrays)"},
                "limit": {"type": "integer", "minimum": 1, "description": "max rows (also capped by the call's max_rows)"}}}),
            Op::Render => json!({"type": "object", "properties": {
                "sheet": sheet, "range": range,
                "max_rows": {"type": "integer", "default": 60}, "max_cols": {"type": "integer", "default": 20},
                "width": {"type": "integer", "description": "PNG width in px; default 1.5x the table's natural width"}}}),
            Op::Convert => json!({"type": "object", "properties": {
                "sheet": {"description": "csv/png: only this sheet (default every sheet for csv, the first for png)", "type": ["string", "integer"]},
                "range": range}}),
            Op::Diff => {
                json!({"type": "object", "properties": {"sheet": {"type": "string", "description": "compare only this sheet"}}})
            }
            Op::Edit => edit::args_schema(),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let mut l = load(self.0, path)?;
        let meta: Vec<_> = l.book.sheets_metadata().to_vec();
        let mut sheets = Vec::new();
        let mut truncated = false;
        for m in &meta {
            ctx.check_deadline()?;
            if sheets.len() >= ctx.max_rows {
                truncated = true;
                break;
            }
            let mut o = json!({"name": m.name, "type": format!("{:?}", m.typ).to_lowercase(),
                               "visible": format!("{:?}", m.visible).to_lowercase()});
            if matches!(
                m.typ,
                SheetType::WorkSheet | SheetType::MacroSheet | SheetType::DialogSheet
            ) && let Ok(r) = range_of(&mut l.book, &m.name)
            {
                let u = used(&r);
                o["dimensions"] = json!(u.map(|u| u.name()));
                o["rows"] = json!(u.map_or(0, |u| u.rows()));
                o["cols"] = json!(u.map_or(0, |u| u.cols()));
                o["cells"] = json!(r.used_cells().count());
                if let Ok(f) = guard(|| l.book.worksheet_formula(&m.name).map_err(cerr)) {
                    o["formulas"] = json!(f.used_cells().filter(|(_, _, s)| !s.is_empty()).count());
                }
            }
            sheets.push(o);
        }
        let names: Vec<Value> = l
            .book
            .defined_names()
            .iter()
            .map(|(n, r)| json!({"name": n, "refers_to": r}))
            .collect();
        let mut tables = Vec::new();
        if let Sheets::Xlsx(x) = &mut l.book
            && guard(|| x.load_tables().map_err(cerr)).is_ok()
        {
            let all: Vec<String> = x.table_names().into_iter().cloned().collect();
            for s in &meta {
                for t in x.table_names_in_sheet(&s.name) {
                    tables.push(json!({"name": t, "sheet": s.name}));
                }
            }
            if tables.is_empty() {
                tables = all.iter().map(|t| json!({"name": t})).collect();
            }
        }
        let has_macros = pkg::has_vba(&l.parts)
            || guard(|| Ok(l.book.vba_project().ok().flatten().is_some())).unwrap_or(false);
        let mut summary = json!({
            "format": self.info().id,
            "container": formats::ext_of(path),
            "sheets": sheets,
            "sheet_count": meta.len(),
            "defined_names": names,
            "tables": tables,
            "charts": pkg::chart_count(&l.parts),
            "has_macros": has_macros,
        });
        if let Some(core) = pkg::part(std::fs::File::open(path)?, "docProps/core.xml") {
            let core = String::from_utf8_lossy(&core);
            let mut props = Map::new();
            for (k, tag) in [
                ("title", "dc:title"),
                ("author", "dc:creator"),
                ("subject", "dc:subject"),
                ("modified", "dcterms:modified"),
            ] {
                if let Some(v) = xml_text(&core, tag) {
                    props.insert(k.into(), json!(v));
                }
            }
            summary["properties"] = Value::Object(props);
        }
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut l = load(self.0, path)?;
        let names = sheet_names(&l.book);
        let sheet = pick_sheet(&names, args)?;
        let r = range_of(&mut l.book, &sheet)?;
        let (win, mut rows) = window(&r, arg_range(args)?);
        let header = args.get("header").and_then(Value::as_bool).unwrap_or(true);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(ctx.max_rows, |n| (n as usize).min(ctx.max_rows))
            .max(1);
        let c0 = win.map_or(0, |w| w.c0);
        let columns = if header && !rows.is_empty() {
            header_names(&rows.remove(0), c0)
        } else {
            Vec::new()
        };
        let total = rows.len();
        let out: Vec<Value> = rows
            .iter()
            .take(limit)
            .map(|row| {
                if header {
                    let mut o = Map::new();
                    for (k, d) in columns.iter().zip(row) {
                        o.insert(k.clone(), cell_json(d));
                    }
                    Value::Object(o)
                } else {
                    Value::Array(row.iter().map(cell_json).collect())
                }
            })
            .collect();
        Ok(OpResult {
            summary: json!({"sheet": sheet, "range": win.map(|w| w.name()), "columns": columns, "total_rows": total, "rows": out}),
            outputs: vec![],
            truncated: total > limit,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        self.render_png(ctx, path, args)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        match to {
            "png" => return self.render_png(ctx, path, args),
            "csv" | "json" | "xlsx" => {}
            o => {
                return Err(FmtError::Unsupported(format!(
                    "{} → {o}; use csv, xlsx, json or png",
                    self.info().id
                )));
            }
        }
        let mut l = load(self.0, path)?;
        let all = sheet_names(&l.book);
        let names = if args.get("sheet").is_some() {
            vec![pick_sheet(&all, args)?]
        } else {
            all
        };
        let want = arg_range(args)?;
        let mut sheets = Vec::new();
        for n in &names {
            ctx.check_deadline()?;
            let r = range_of(&mut l.book, n)?;
            let (win, rows) = window(&r, want);
            sheets.push((n.clone(), win, rows));
        }
        let base = stem(path);
        let mut outputs = Vec::new();
        let mut warnings = Vec::new();
        match to {
            "csv" => {
                for (n, _, rows) in &sheets {
                    let p = ctx.out_path(
                        &if sheets.len() == 1 {
                            base.clone()
                        } else {
                            format!("{base}-{n}")
                        },
                        "csv",
                    );
                    let text: Vec<Vec<String>> = rows
                        .iter()
                        .map(|r| r.iter().map(cell_text).collect())
                        .collect();
                    formats::table::write_csv(&[], &text, &p)?;
                    outputs.push(Output::file(p).with_role(n.clone()));
                }
            }
            "json" => {
                let doc: Vec<Value> = sheets
                    .iter()
                    .map(|(n, w, rows)| {
                        json!({"name": n, "range": w.map(|w| w.name()),
                               "rows": rows.iter().map(|r| r.iter().map(cell_json).collect::<Vec<_>>()).collect::<Vec<_>>()})
                    })
                    .collect();
                let p = ctx.out_path(&base, "json");
                std::fs::write(
                    &p,
                    serde_json::to_vec_pretty(&json!({"sheets": doc}))
                        .map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                outputs.push(Output::file(p));
            }
            _ => {
                let p = ctx.out_path(&base, "xlsx");
                values_xlsx(&sheets, &p)?;
                let ext = formats::ext_of(path);
                warnings.push("values only: formulas are written as their last computed values; styles, charts, tables and defined names are not carried over".to_string());
                if ext == "xlsm"
                    || ext == "xltm"
                    || pkg::has_vba(&l.parts)
                    || guard(|| Ok(l.book.vba_project().ok().flatten().is_some())).unwrap_or(false)
                {
                    warnings
                        .push("macros (vbaProject.bin) are dropped: .xlsx cannot hold them".into());
                }
                outputs.push(Output::file(p));
            }
        }
        Ok(OpResult {
            summary: json!({"to": to, "sheets": names, "files": outputs.len(), "warnings": warnings}),
            outputs,
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let kind_b = match formats::ext_of(b).as_str() {
            "xlsb" => Kind::Xlsb,
            "xls" => Kind::Xls,
            _ => Kind::Xlsx,
        };
        let mut ma = cell_map(self.0, a, ctx)?;
        let mut mb = cell_map(kind_b, b, ctx)?;
        if let Some(s) = args.get("sheet").and_then(Value::as_str) {
            ma.retain(|k, _| k == s);
            mb.retain(|k, _| k == s);
        }
        let sa: BTreeSet<&String> = ma.keys().collect();
        let sb: BTreeSet<&String> = mb.keys().collect();
        let added: Vec<&String> = sb.difference(&sa).copied().collect();
        let removed: Vec<&String> = sa.difference(&sb).copied().collect();
        let mut changes = Vec::new();
        let mut count = 0usize;
        let empty = HashMap::new();
        for s in sa.union(&sb) {
            let (x, y) = (ma.get(*s).unwrap_or(&empty), mb.get(*s).unwrap_or(&empty));
            let mut keys: Vec<&(u32, u16)> = x.keys().chain(y.keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            for k in keys {
                let blank = (String::new(), String::new());
                let (va, vb) = (x.get(k).unwrap_or(&blank), y.get(k).unwrap_or(&blank));
                if va == vb {
                    continue;
                }
                count += 1;
                if changes.len() < ctx.max_rows {
                    let kind = if va.0.is_empty() && va.1.is_empty() {
                        "added"
                    } else if vb.0.is_empty() && vb.1.is_empty() {
                        "removed"
                    } else {
                        "changed"
                    };
                    let mut c = json!({"sheet": s, "ref": a1::cell_name(k.0, k.1.into()), "change": kind, "before": va.0, "after": vb.0});
                    if va.1 != vb.1 {
                        c["formula_before"] = json!(va.1);
                        c["formula_after"] = json!(vb.1);
                    }
                    changes.push(c);
                }
            }
        }
        Ok(OpResult {
            summary: json!({"sheets_added": added, "sheets_removed": removed, "changed_cells": count, "changes": changes}),
            outputs: vec![],
            truncated: count > changes.len(),
        })
    }

    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        if self.0 != Kind::Xlsx {
            return Err(FmtError::Unsupported(format!(
                "{} is read-only; convert to xlsx, then edit",
                self.info().id
            )));
        }
        edit::edit(ctx, path, args)
    }
}

/// First `<tag>text</tag>` of a small XML part.
fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let open = xml.find(&format!("<{tag}"))?;
    let start = open + xml[open..].find('>')? + 1;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    let v = xml[start..end]
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    (!v.is_empty()).then_some(v)
}

/// A sheet to write: name, the range it came from (if any), its rows.
type SheetValues = (String, Option<a1::Rect>, Vec<Vec<Data>>);

/// Write sheets of plain values as a new .xlsx (dates keep a date format).
fn values_xlsx(sheets: &[SheetValues], out: &Path) -> Result<(), FmtError> {
    use rust_xlsxwriter::{Format as XFormat, Workbook};
    let xe = |e: rust_xlsxwriter::XlsxError| FmtError::Other(format!("xlsx write: {e}"));
    let mut wb = Workbook::new();
    let date = XFormat::new().set_num_format("yyyy-mm-dd hh:mm:ss");
    for (name, win, rows) in sheets {
        let ws = wb.add_worksheet();
        ws.set_name(name).map_err(xe)?;
        let (r0, c0) = win.map_or((0, 0), |w| (w.r0, w.c0));
        for (i, row) in rows.iter().enumerate() {
            for (j, d) in row.iter().enumerate() {
                let (r, c) = (r0 + i as u32, c0 + j as u16);
                match d {
                    Data::Int(v) => ws.write_number(r, c, *v as f64).map(|_| ()),
                    Data::Float(v) => ws.write_number(r, c, *v).map(|_| ()),
                    Data::Bool(v) => ws.write_boolean(r, c, *v).map(|_| ()),
                    Data::DateTime(dt) => ws
                        .write_number_with_format(r, c, dt.as_f64(), &date)
                        .map(|_| ()),
                    Data::Empty => Ok(()),
                    other => ws.write_string(r, c, cell_text(other)).map(|_| ()),
                }
                .map_err(xe)?;
            }
        }
    }
    wb.save(out).map_err(xe)
}

#[cfg(test)]
mod text_tests {
    use super::*;

    #[test]
    fn text_cells_use_absolute_refs() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.xlsx");
        let mut wb = rust_xlsxwriter::Workbook::new();
        wb.add_worksheet()
            .set_name("Sheet1")
            .unwrap()
            .write_string(0, 0, "head")
            .unwrap();
        wb.add_worksheet()
            .set_name("Sheet2")
            .unwrap()
            .write_string(3, 2, "needle")
            .unwrap();
        wb.save(&p).unwrap();
        let ctx = Ctx::new(dir.path().join("out"), std::time::Duration::from_secs(60)).unwrap();
        let u = Excel(Kind::Xlsx).text(&ctx, &p).unwrap();
        assert_eq!(
            u,
            vec![
                TextUnit::at("Sheet1!A1", "head"),
                TextUnit::at("Sheet2!C4", "needle")
            ]
        );
    }
}
