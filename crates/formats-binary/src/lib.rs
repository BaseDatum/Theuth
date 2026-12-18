//! Executables and libraries for the formats registry: ELF, PE (exe/dll/sys/efi), Mach-O (incl. universal/fat),
//! WebAssembly modules, DOS MZ and flat DOS `.COM` images.
//!
//! One format, `binary`: `inspect` (container depth: PE imports/exports/resources/version info/signature, Mach-O load
//! commands/dylibs/code signature/entitlements, ELF dynamic section and hardening, wasm sections/imports/exports),
//! `query` (disassembly with iced-x86 and yaxpeax-arm, CFG data, functions, symbols, sections, imports, exports,
//! strings, hexdump, address resolution) and `render` (CFG of one function as SVG + PNG).
//!
//! Nothing here executes or loads the input: every op parses bytes. The firmware `elf` format (formats-firmware)
//! keeps the firmware views (memory map, size by compile unit, addr2line, HEX/S-record export, size diff).

mod cfg;
mod container;
mod disasm;
mod format;
mod inspect;
mod program;
mod query;
mod wasm;

use formats::{Ctx, FmtError, Output, Registry};
use serde_json::Value;

pub use format::BinaryFormat;

/// Register the binary format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(BinaryFormat));
}

/// Largest file `binary` reads into memory.
pub(crate) const MAX_FILE: u64 = 2 << 30;

/// `0x1000`-style hex.
pub(crate) fn hex(v: u64) -> String {
    format!("{v:#x}")
}

/// Human-readable byte count ("1.5 KiB").
pub(crate) fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// A number given as JSON number, decimal string or `0x` hex string.
pub(crate) fn parse_num(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let s = s.trim().replace('_', "");
            match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                Some(h) => u64::from_str_radix(h, 16).ok(),
                None => s.parse().ok(),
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
                "`{key}` must be a non-negative integer or \"0x...\" string"
            ))
        }),
    }
}

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub(crate) fn file_stem(path: &std::path::Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string()
}

/// Read the whole file, refusing anything over [`MAX_FILE`].
pub(crate) fn read_file(path: &std::path::Path) -> Result<Vec<u8>, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_FILE {
        return Err(FmtError::TooLarge(format!(
            "{} binary; limit is {}",
            human(len),
            human(MAX_FILE)
        )));
    }
    Ok(std::fs::read(path)?)
}

/// Cap a row list at `ctx.max_rows`; when capped (or long) write every row to a CSV output.
pub(crate) fn rows_result(
    ctx: &Ctx,
    stem: &str,
    headers: &[&str],
    rows: Vec<Vec<String>>,
) -> Result<(Value, Vec<Output>, bool), FmtError> {
    let total = rows.len();
    let truncated = total > ctx.max_rows;
    let mut outputs = Vec::new();
    if truncated || total > 50 {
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

/// Escape text for SVG/XML.
pub(crate) fn xml_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' => o.push('?'),
            c => o.push(c),
        }
    }
    o
}

/// Demangle Rust, Itanium C++ and MSVC names; anything else comes back unchanged.
pub(crate) fn demangle(raw: &str) -> String {
    let stripped = raw
        .strip_prefix('_')
        .filter(|s| s.starts_with("_Z") || s.starts_with("_R"))
        .unwrap_or(raw);
    if let Ok(d) = rustc_demangle::try_demangle(stripped) {
        return format!("{d:#}");
    }
    if stripped.starts_with("_Z") {
        if let Ok(s) = cpp_demangle::Symbol::new(stripped) {
            if let Ok(d) = s.demangle() {
                return d;
            }
        }
    }
    if raw.starts_with('?') {
        if let Ok(d) = msvc_demangler::demangle(raw, msvc_demangler::DemangleFlags::llvm()) {
            return d;
        }
    }
    raw.to_string()
}
