//! Small native formats on mature crates: SQLite databases (`rusqlite`, read-only, immutable, defensive), fonts
//! (`skrifa`; WOFF/WOFF2 unwrapped by `wuff`), BSON / MessagePack / CBOR / Avro decoded to capped JSON, and
//! iCalendar / vCard as event and contact tables. Every op is read-only and bounded by `Ctx`.

mod calendar;
mod font;
mod serial;
mod sqlite;

use std::path::Path;

use formats::{FmtError, Registry};

/// Register every format of this crate.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(sqlite::Sqlite));
    reg.add(Box::new(font::Font));
    serial::register(reg);
    calendar::register(reg);
}

/// The whole file, refused above `max` bytes (checked from metadata before reading).
pub(crate) fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > max {
        return Err(FmtError::TooLarge(format!(
            "{} is {len} bytes; this format reads at most {max} bytes",
            path.display()
        )));
    }
    Ok(std::fs::read(path)?)
}

/// `s` cut to at most `max` bytes on a char boundary, with `…` appended when cut.
pub(crate) fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Lowercase hex of `b`.
pub(crate) fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

/// Unsigned integer `args[key]`, else `default`, at most `max`.
pub(crate) fn arg_usize(args: &serde_json::Value, key: &str, default: usize, max: usize) -> usize {
    args.get(key)
        .and_then(serde_json::Value::as_u64)
        .map_or(default, |v| usize::try_from(v).unwrap_or(max))
        .min(max)
}
