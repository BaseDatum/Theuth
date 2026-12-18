//! Small helpers: time formatting, byte counts, arg access, outputs.

use formats::{Ctx, FmtError, Output};
use serde_json::Value;
use std::time::Duration;

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's civil_from_days.
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// RFC 3339 UTC with microseconds: "2004-05-13T10:17:07.311224Z".
pub fn iso_time(t: Duration) -> String {
    let secs = t.as_secs() as i64;
    let (y, mo, d) = civil(secs.div_euclid(86400));
    let r = secs.rem_euclid(86400);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{:06}Z",
        r / 3600,
        (r / 60) % 60,
        r % 60,
        t.subsec_micros()
    )
}

/// Parse "YYYY-MM-DD[T ]HH:MM:SS[.frac][Z|±HH:MM]" (or a bare date) → seconds since the epoch.
pub fn parse_rfc3339(s: &str) -> Option<f64> {
    let s = s.trim();
    let date = s.get(..10)?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let mut secs = days_from_civil(y, mo, d) as f64 * 86400.0;
    let rest = &s[10..];
    if rest.is_empty() {
        return Some(secs);
    }
    let rest = rest.strip_prefix(['T', 't', ' '])?;
    let (clock, tz) = match rest.find(['Z', 'z', '+', '-']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let mut cp = clock.split(':');
    let h: f64 = cp.next()?.parse().ok()?;
    let mi: f64 = cp.next()?.parse().ok()?;
    let se: f64 = cp.next().unwrap_or("0").parse().ok()?;
    secs += h * 3600.0 + mi * 60.0 + se;
    if let Some(off) = tz
        .strip_prefix('+')
        .map(|o| (1.0, o))
        .or_else(|| tz.strip_prefix('-').map(|o| (-1.0, o)))
    {
        let (sign, o) = off;
        let (oh, om) = o
            .split_once(':')
            .unwrap_or((o.get(..2)?, o.get(2..).unwrap_or("0")));
        let off_s = oh.parse::<f64>().ok()? * 3600.0 + om.parse::<f64>().unwrap_or(0.0) * 60.0;
        secs -= sign * off_s;
    }
    Some(secs)
}

/// "1.5 MB"-style count (SI, as Wireshark shows).
pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// "12.3 kbit/s"-style rate.
pub fn human_rate(bits_per_s: f64) -> String {
    const U: [&str; 5] = ["bit/s", "kbit/s", "Mbit/s", "Gbit/s", "Tbit/s"];
    let mut v = bits_per_s;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

pub fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub fn arg_usize(args: &Value, key: &str, default: usize) -> Result<usize, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .map(|n| n as usize)
            .ok_or_else(|| FmtError::Args(format!("`{key}` must be a non-negative integer"))),
    }
}

pub fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub fn width(args: &Value) -> Result<u32, FmtError> {
    Ok(arg_usize(args, "width", 1600)?.clamp(200, 8000) as u32)
}

/// Write an SVG and its PNG; returns `[png, svg]` with an optional role.
pub fn write_svg_png(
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
    let mut s = Output::file(svg_path);
    if let Some(r) = role {
        png = png.with_role(r);
        s = s.with_role(format!("{r}-svg"));
    }
    Ok(vec![png, s])
}

/// Cap rows at `ctx.max_rows` as JSON objects; write every row to a CSV when capped, when more than 50 rows, or
/// when `always_csv`.
pub fn rows_result(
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
                if !v.is_empty() {
                    m.insert(h.to_string(), Value::String(v));
                }
            }
            Value::Object(m)
        })
        .collect();
    Ok((Value::Array(json_rows), outputs, truncated))
}

/// XML-escape text for SVG.
pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn file_stem(path: &std::path::Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("capture")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_round_trip() {
        let t = Duration::from_micros(1_084_443_427_311_224);
        assert_eq!(iso_time(t), "2004-05-13T10:17:07.311224Z");
        let back = parse_rfc3339("2004-05-13T10:17:07.311224Z").unwrap();
        assert!((back - t.as_secs_f64()).abs() < 1e-5);
        assert_eq!(
            parse_rfc3339("2004-05-13T12:17:07+02:00").unwrap().floor(),
            1_084_443_427.0
        );
    }
}
