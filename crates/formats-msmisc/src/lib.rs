//! Other Microsoft formats, read side (contract: docs/design/office-formats-contract.md): Outlook .msg/.pst,
//! Access .mdb/.accdb, EMF/WMF. Lane ms-misc owns this crate.

use formats::{FmtError, Registry};
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

pub mod access;
pub mod meta;
pub mod msg;
pub mod pst;

/// Register every format of this crate.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(msg::Msg));
    reg.add(Box::new(pst::Pst));
    reg.add(Box::new(access::Access));
    reg.add(Box::new(meta::Emf));
    reg.add(Box::new(meta::Wmf));
}

/// OLE compound file (CFB) signature shared by .msg, .xls, .doc, …
pub(crate) const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Run a third-party parser, turning a panic inside it into `FmtError::Parse` (formats must not panic on bad input).
pub(crate) fn guarded<T>(
    what: &str,
    f: impl FnOnce() -> Result<T, FmtError>,
) -> Result<T, FmtError> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            Err(FmtError::Parse(format!(
                "{what}: the file is malformed ({msg})"
            )))
        }
    }
}

/// `args[key]` as a non-empty string.
pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// `args[key]` as a positive count.
pub(crate) fn arg_usize(args: &Value, key: &str) -> Result<Option<usize>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|n| Some(n as usize))
            .ok_or_else(|| FmtError::Args(format!("`{key}` must be a non-negative integer"))),
    }
}

/// The lowercase extension of `path` is `ext`.
pub(crate) fn ext_of_is(path: &Path, ext: &str) -> bool {
    formats::ext_of(path) == ext
}

/// The file stem of `path` for output names.
pub(crate) fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string()
}

/// Write pretty JSON to `out`.
pub(crate) fn write_json(v: &Value, out: &Path) -> Result<(), FmtError> {
    let s = serde_json::to_string_pretty(v).map_err(|e| FmtError::Other(format!("json: {e}")))?;
    std::fs::write(out, s)?;
    Ok(())
}

/// A FILETIME (100 ns ticks since 1601-01-01 UTC) as ISO 8601, or None when zero/out of range.
pub(crate) fn filetime_iso(ticks: i64) -> Option<String> {
    if ticks <= 0 {
        return None;
    }
    let secs = ticks / 10_000_000 - 11_644_473_600;
    unix_iso(secs)
}

/// Unix seconds as `YYYY-MM-DDThh:mm:ssZ` (proleptic Gregorian, civil-from-days).
pub(crate) fn unix_iso(secs: i64) -> Option<String> {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    if !(1..=9999).contains(&y) {
        return None;
    }
    Some(format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    ))
}

/// True when `hay` contains `needle`, ASCII case-insensitively.
pub(crate) fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(&needle.to_lowercase())
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso_dates() {
        assert_eq!(super::unix_iso(0).unwrap(), "1970-01-01T00:00:00Z");
        assert_eq!(
            super::unix_iso(951_782_400).unwrap(),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(
            super::filetime_iso(116_444_736_000_000_000).unwrap(),
            "1970-01-01T00:00:00Z"
        );
        assert!(super::filetime_iso(0).is_none());
    }
}
