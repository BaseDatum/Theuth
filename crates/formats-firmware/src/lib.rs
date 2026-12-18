//! Firmware and embedded formats: ELF/DWARF (plus Mach-O and PE through `object`), Intel HEX,
//! Motorola S-record, raw binary images, CMSIS SVD, device trees (blobs and preprocessed
//! sources) and VCD/FST waveforms.

mod dtb;
mod dts;
mod dtspp;
mod elf;
mod hexfmt;
mod mapsvg;
mod memimg;
mod svd;
mod wave;

use formats::{Ctx, FmtError, Output, Registry};
use serde_json::Value;
use std::path::Path;

pub use dtb::DtbFormat;
pub use dts::DtsFormat;
pub use elf::ElfFormat;
pub use hexfmt::{BinFormat, IhexFormat, SrecFormat};
pub use svd::SvdFormat;
pub use wave::{FstFormat, GhwFormat, VcdFormat};

/// Register every firmware format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(ElfFormat));
    reg.add(Box::new(IhexFormat));
    reg.add(Box::new(SrecFormat));
    reg.add(Box::new(BinFormat));
    reg.add(Box::new(SvdFormat));
    reg.add(Box::new(DtbFormat));
    reg.add(Box::new(DtsFormat));
    reg.add(Box::new(VcdFormat));
    reg.add(Box::new(FstFormat));
    reg.add(Box::new(GhwFormat));
}

/// `0x0800_0000`-style hex with a width that fits the address space.
pub(crate) fn hex(v: u64) -> String {
    if v > 0xFFFF_FFFF {
        format!("{v:#018x}")
    } else {
        format!("{v:#010x}")
    }
}

/// Human-readable byte count ("1.5 KiB").
pub(crate) fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

/// Parse a number given as JSON number, decimal string or `0x` hex string.
pub(crate) fn parse_num(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let s = s.trim().replace('_', "");
            if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                u64::from_str_radix(h, 16).ok()
            } else {
                s.parse().ok()
            }
        }
        _ => None,
    }
}

/// Optional numeric argument; `Err` when present but malformed.
pub(crate) fn arg_num(args: &Value, key: &str) -> Result<Option<u64>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => parse_num(v).map(Some).ok_or_else(|| {
            FmtError::Args(format!(
                "`{key}` must be a number or a 0x-prefixed hex string"
            ))
        }),
    }
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(crate) fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub(crate) fn arg_usize(args: &Value, key: &str, default: usize) -> Result<usize, FmtError> {
    Ok(arg_num(args, key)?.map(|v| v as usize).unwrap_or(default))
}

pub(crate) fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string()
}

pub(crate) fn lower_ext(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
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

/// Cap a row list at `ctx.max_rows`; when capped and `csv` is set, write every row to a CSV output.
pub(crate) fn rows_result(
    ctx: &Ctx,
    stem: &str,
    headers: &[&str],
    rows: Vec<Vec<String>>,
    always_csv: bool,
) -> Result<(Value, Vec<Output>, bool), FmtError> {
    let total = rows.len();
    let truncated = total > ctx.max_rows;
    let mut outputs = Vec::new();
    if truncated || always_csv || total > 50 {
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
                m.insert(h.to_string(), Value::String(v));
            }
            Value::Object(m)
        })
        .collect();
    Ok((Value::Array(json_rows), outputs, truncated))
}

/// CRC-32 (IEEE 802.3, as used by zlib/PNG), incremental.
pub(crate) struct Crc32(u32);
impl Crc32 {
    pub fn new() -> Self {
        Crc32(0xFFFF_FFFF)
    }
    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.0;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        self.0 = c;
    }
    pub fn finish(&self) -> u32 {
        !self.0
    }
}

/// Escape text for SVG/XML.
pub(crate) fn xml_esc(s: &str) -> String {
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
