//! Vehicle bus formats: CAN DBC databases (`dbc`), Vector BLF binary logs (`blf`), Vector ASC text logs (`asc`)
//! and Linux SocketCAN `candump -l` logs (`candump`). Logs decode into physical signal values with a DBC.

mod db;
mod dbc;
mod dbcedit;
mod layout;
mod logs;

use formats::{Ctx, FmtError, Output, Registry};
use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub use dbc::DbcFormat;
pub use logs::{LogFormat, LogKind};

/// A loaded CAN database (DBC) that decodes frame payloads into physical signal values.
/// Shared with other format crates (MDF bus-logging groups decode through it).
pub struct CanDb(db::Db);

/// One decoded signal of a frame.
pub struct DecodedSignal<'a> {
    pub name: &'a str,
    pub unit: &'a str,
    /// Raw integer (or float) value before factor/offset.
    pub raw: f64,
    /// Physical value: raw * factor + offset.
    pub value: f64,
    /// Value-table label of the raw value, if the DBC defines one.
    pub label: Option<&'a str>,
}

/// A frame decoded against its DBC message.
pub struct DecodedMessage<'a> {
    /// Index of the message in the database (stable for the life of the `CanDb`).
    pub index: usize,
    pub name: &'a str,
    pub signals: Vec<DecodedSignal<'a>>,
}

impl CanDb {
    /// Parse a DBC file.
    pub fn load(path: &Path) -> Result<Self, FmtError> {
        db::Db::load(path).map(CanDb)
    }

    pub fn message_count(&self) -> usize {
        self.0.msgs.len()
    }

    pub fn signal_count(&self) -> usize {
        self.0.signal_count()
    }

    /// Decode a frame. `extended` = None when the log does not say: the 11-bit id is tried first for ids
    /// that fit, then the 29-bit one. None when the database has no message with this id.
    pub fn decode(
        &self,
        id: u32,
        extended: Option<bool>,
        data: &[u8],
    ) -> Option<DecodedMessage<'_>> {
        let index = match extended {
            Some(ext) => self.0.message_index(id, ext)?,
            None => (id <= 0x7FF)
                .then(|| self.0.message_index(id, false))
                .flatten()
                .or_else(|| self.0.message_index(id, true))?,
        };
        let m = &self.0.msgs[index];
        let signals = db::decode(m, data)
            .into_iter()
            .map(|d| DecodedSignal {
                name: &d.sig.name,
                unit: &d.sig.unit,
                raw: d.raw,
                value: d.value,
                label: d.label,
            })
            .collect();
        Some(DecodedMessage {
            index,
            name: &m.name,
            signals,
        })
    }
}

/// Register every vehicle-bus format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(DbcFormat));
    reg.add(Box::new(LogFormat(LogKind::Blf)));
    reg.add(Box::new(LogFormat(LogKind::Asc)));
    reg.add(Box::new(LogFormat(LogKind::Candump)));
}

/// Parse a number given as JSON number, decimal string or `0x` hex string.
pub(crate) fn parse_num(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => parse_num_str(s),
        _ => None,
    }
}

pub(crate) fn parse_num_str(s: &str) -> Option<u64> {
    let s = s.trim().replace('_', "");
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse().ok()
    }
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn arg_f64(args: &Value, key: &str) -> Result<Option<f64>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64()),
        Some(Value::String(s)) => s
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| FmtError::Args(format!("`{key}` must be a number, got {s:?}"))),
        Some(v) => Err(FmtError::Args(format!("`{key}` must be a number, got {v}"))),
    }
}

pub(crate) fn arg_usize(args: &Value, key: &str, default: usize) -> Result<usize, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => parse_num(v)
            .map(|n| n as usize)
            .ok_or_else(|| FmtError::Args(format!("`{key}` must be a non-negative integer"))),
    }
}

/// A string or list of strings/numbers argument as strings.
pub(crate) fn arg_list(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        Some(Value::Number(n)) => vec![n.to_string()],
        _ => Vec::new(),
    }
}

pub(crate) fn lower_ext_is(path: &Path, ext: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

pub(crate) fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string()
}

/// `0x1F0` / `0x18FEF100` (8 digits for extended ids).
pub(crate) fn id_hex(id: u32, ext: bool) -> String {
    if ext {
        format!("0x{id:08X}")
    } else {
        format!("0x{id:03X}")
    }
}

/// Compact float formatting for summaries and DBC text (no exponent, no trailing zeros).
pub(crate) fn fnum(v: f64) -> String {
    if v.is_finite() && v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else if v.is_finite() {
        let s = format!("{v:.9}");
        let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        if s == "-0" {
            "0".into()
        } else {
            s
        }
    } else {
        v.to_string()
    }
}

pub(crate) fn json_num(v: f64) -> Value {
    if v.is_finite() && v == v.trunc() && v.abs() < 9e15 {
        Value::from(v as i64)
    } else {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

pub(crate) fn xml_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c => o.push(c),
        }
    }
    o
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

/// Rows written to a CSV as they arrive; the first `keep` rows are also kept for the JSON summary.
pub(crate) struct RowSink {
    headers: Vec<&'static str>,
    keep: usize,
    pub(crate) rows: Vec<Vec<String>>,
    pub(crate) total: usize,
    path: PathBuf,
    w: std::io::BufWriter<std::fs::File>,
}

impl RowSink {
    pub(crate) fn new(ctx: &Ctx, stem: &str, headers: &[&'static str]) -> Result<Self, FmtError> {
        let path = ctx.out_path(stem, "csv");
        let mut w = std::io::BufWriter::new(std::fs::File::create(&path)?);
        write_csv_line(&mut w, headers.iter().copied())?;
        Ok(Self {
            headers: headers.to_vec(),
            keep: ctx.max_rows,
            rows: Vec::new(),
            total: 0,
            path,
            w,
        })
    }

    pub(crate) fn push(&mut self, row: Vec<String>) -> Result<(), FmtError> {
        write_csv_line(&mut self.w, row.iter().map(String::as_str))?;
        self.total += 1;
        if self.rows.len() < self.keep {
            self.rows.push(row);
        }
        Ok(())
    }

    /// JSON rows, CSV output (kept when more than `csv_min` rows, or `force_csv`), truncated flag.
    pub(crate) fn finish(
        mut self,
        csv_min: usize,
        force_csv: bool,
    ) -> Result<(Value, Vec<Output>, bool), FmtError> {
        self.w.flush()?;
        drop(self.w);
        let mut outputs = Vec::new();
        if force_csv || self.total > csv_min {
            outputs.push(Output::file(&self.path));
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
        let truncated = self.total > self.rows.len();
        let rows = self
            .rows
            .into_iter()
            .map(|r| {
                let mut m = serde_json::Map::new();
                for (h, v) in self.headers.iter().zip(r) {
                    m.insert((*h).to_string(), Value::String(v));
                }
                Value::Object(m)
            })
            .collect();
        Ok((Value::Array(rows), outputs, truncated))
    }
}

pub(crate) fn write_csv_line<'a>(
    w: &mut impl std::io::Write,
    fields: impl Iterator<Item = &'a str>,
) -> Result<(), FmtError> {
    let mut first = true;
    for f in fields {
        if !first {
            w.write_all(b",")?;
        }
        first = false;
        if f.contains([',', '"', '\n', '\r']) {
            w.write_all(b"\"")?;
            w.write_all(f.replace('"', "\"\"").as_bytes())?;
            w.write_all(b"\"")?;
        } else {
            w.write_all(f.as_bytes())?;
        }
    }
    w.write_all(b"\n")?;
    Ok(())
}

/// Read a text file that may be UTF-8 or Latin-1 / CP1252 (common for DBC files). Returns the text and whether it
/// was decoded as Latin-1.
pub(crate) fn read_text(path: &Path) -> Result<(String, bool), FmtError> {
    let bytes = std::fs::read(path)?;
    match String::from_utf8(bytes) {
        Ok(s) => Ok((s, false)),
        Err(e) => Ok((e.into_bytes().iter().map(|&b| b as char).collect(), true)),
    }
}
