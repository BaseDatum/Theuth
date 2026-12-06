//! show_time receipt contract v1 (Rust side, task 01a24772-3ba5; the ShowTime card 01a24772-3bda parses this)
//!
//! Args: {"times": [ "<value>" | {"value": str, "label"?: str, "zone_hint"?: str} ], "reference"?: RFC 3339 str}
//! - label defaults to t1, t2, … (1-based position). Characters `|`, `=`, newline in a label are replaced by `_`.
//! - zone_hint: a fixed offset ("Z", "UTC", "+02:00", "+0200", "-05"); used only for formats with no zone (syslog, naive ISO). No IANA names in v1.
//! - reference: anchors the year of yearless syslog stamps (default: now, UTC).
//!
//! Receipt line 1 (machine contract, exactly one line):
//!   show_time v1 | <label>=<instant> | <label>=<instant> | …
//!   <instant> is UTC RFC 3339 with millisecond precision and `Z`, e.g. 2026-12-05T18:09:01.000Z,
//!   or the literal ERR when the value could not be parsed. Order = input order.
//! Lines 2..n (human rows, one per input):
//!   - <label>: <input> → <instant> (<format>[; assumed <what>])
//!   - <label>: <input> → error: <reason>
//!   <format> ∈ rfc3339 | epoch_s | epoch_ms | epoch_us | syslog | clf
//!   `assumed` appears when the year (syslog) or zone (syslog / naive) was not in the value, e.g. "assumed year 2026, zone UTC".
//! Epoch unit by magnitude of the integer part: < 1e11 → seconds (fractional allowed), < 1e14 → ms, otherwise µs.

#![allow(clippy::doc_lazy_continuation)]

use std::fmt::Write as _;

use chrono::{
    DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat,
    TimeZone, Utc,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

/// Prompt guidance for `show_time`, registered via `RegisterPrompt` (pure `const &str` so the prompt stays cached).
pub const SHOW_TIME_PROMPT: &str = "When reading timestamps in logs or events of different shapes \
(RFC 3339, epoch s/ms/µs, syslog, nginx/CLF), call `show_time{times:[...]}` with labels so the \
user sees one moment in their zones on a single card.\n\
Pass `zone_hint` (a fixed offset like `UTC`, `+02:00`, `-05`) for zoneless syslog or naive ISO \
stamps, and `reference` (RFC 3339) when anchoring yearless syslog stamps outside the current day.\n\
The receipt's first line (`show_time v1 | <label>=<instant> | ...`) gives the UTC RFC 3339 \
instants (or `ERR`) in input order.";

/// One input item in [`ShowTimeArgs::times`]: either a bare timestamp string or an object with
/// optional display `label` and fixed-offset `zone_hint`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TimeArg {
    /// A bare timestamp string; its label defaults to `t1`, `t2`, …
    Bare(String),
    /// A timestamp string with optional `label` and `zone_hint`.
    Detailed {
        /// Raw timestamp string to parse.
        value: String,
        /// Optional label for the receipt (defaults to `t1`, `t2`, …).
        #[serde(default)]
        label: Option<String>,
        /// Optional fixed offset (`"Z"`, `"UTC"`, `"+02:00"`, `"+0200"`, `"-05"`) used only for
        /// formats without a zone (syslog, naive ISO).
        #[serde(default)]
        zone_hint: Option<String>,
    },
}

impl TimeArg {
    fn parts(&self) -> (&str, Option<&str>, Option<&str>) {
        match self {
            Self::Bare(v) => (v.as_str(), None, None),
            Self::Detailed {
                value,
                label,
                zone_hint,
            } => (value.as_str(), label.as_deref(), zone_hint.as_deref()),
        }
    }
}

/// Arguments of `show_time`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ShowTimeArgs {
    /// One or more timestamps to parse into UTC instants.
    pub times: Vec<TimeArg>,
    /// Optional RFC 3339 instant anchoring the year of yearless syslog timestamps (default: now, UTC).
    #[serde(default)]
    pub reference: Option<String>,
}

/// Parsed timestamp value returned by [`parse_one`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    /// Parsed UTC instant.
    pub instant: DateTime<Utc>,
    /// Canonical format tag: `rfc3339` | `epoch_s` | `epoch_ms` | `epoch_us` | `syslog` | `clf`.
    pub format: &'static str,
    /// Assumption note when year or zone was not in the value (e.g. `"assumed year 2026, zone UTC"`).
    pub assumed: Option<String>,
}

/// `show_time`: parse timestamps into one UTC receipt with a documented machine-readable first line.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShowTimeTool;

#[async_trait::async_trait]
impl Tool for ShowTimeTool {
    const NAME: &'static str = "show_time";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "str";
    const DIRECT: bool = true;
    type Args = ShowTimeArgs;

    fn description(&self) -> String {
        concat!(
            "Parse timestamps of mixed formats into one UTC receipt so the user sees the moments in their zones.\n\n",
            "show_time receipt contract v1 (Rust side, task 01a24772-3ba5; the ShowTime card 01a24772-3bda parses this)\n\n",
            "Args: {\"times\": [ \"<value>\" | {\"value\": str, \"label\"?: str, \"zone_hint\"?: str} ], \"reference\"?: RFC 3339 str}\n",
            "- label defaults to t1, t2, … (1-based position). Characters `|`, `=`, newline in a label are replaced by `_`.\n",
            "- zone_hint: a fixed offset (\"Z\", \"UTC\", \"+02:00\", \"+0200\", \"-05\"); used only for formats with no zone (syslog, naive ISO). No IANA names in v1.\n",
            "- reference: anchors the year of yearless syslog stamps (default: now, UTC).\n\n",
            "Receipt line 1 (machine contract, exactly one line):\n",
            "  show_time v1 | <label>=<instant> | <label>=<instant> | …\n",
            "  <instant> is UTC RFC 3339 with millisecond precision and `Z`, e.g. 2026-12-05T18:09:01.000Z,\n",
            "  or the literal ERR when the value could not be parsed. Order = input order.\n",
            "Lines 2..n (human rows, one per input):\n",
            "  - <label>: <input> → <instant> (<format>[; assumed <what>])\n",
            "  - <label>: <input> → error: <reason>\n",
            "  <format> ∈ rfc3339 | epoch_s | epoch_ms | epoch_us | syslog | clf\n",
            "  `assumed` appears when the year (syslog) or zone (syslog / naive) was not in the value, e.g. \"assumed year 2026, zone UTC\".\n",
            "Epoch unit by magnitude of the integer part: < 1e11 → seconds (fractional allowed), < 1e14 → ms, otherwise µs."
        )
        .to_owned()
    }

    async fn call(&self, args: ShowTimeArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if args.times.is_empty() {
            return Ok(ToolOutput::err("show_time: times must not be empty"));
        }
        let reference = match args.reference.as_deref() {
            Some(raw) => match parse_reference(raw) {
                Ok(dt) => dt,
                Err(msg) => return Ok(ToolOutput::err(format!("show_time: {msg}"))),
            },
            None => Utc::now(),
        };
        Ok(ToolOutput::ok(render_receipt(&args.times, reference)))
    }
}

/// Format an instant as UTC RFC 3339 with millisecond precision and `Z`.
pub fn format_instant(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Parse one timestamp string into a UTC [`Parsed`] value.
///
/// Formats are tried in order:
/// 1. epoch (`^\d+(\.\d+)?$`) — `< 1e11` seconds (fractional allowed), `< 1e14` ms, else µs
/// 2. RFC 3339 (also accepting space instead of `T`) or naive ISO `YYYY-MM-DDTHH:MM:SS[.f]`
/// 3. CLF / nginx (`05/Dec/2026:18:09:01 +0000`, optionally wrapped in `[...]`)
/// 4. syslog (`Dec  5 18:09:01` / `Dec 5 18:09:01`, optional fractional seconds)
pub fn parse_one(
    value: &str,
    zone_hint: Option<&str>,
    reference: DateTime<Utc>,
) -> Result<Parsed, String> {
    let parsed_zone = match zone_hint {
        Some(h) => Some(parse_zone_hint(h)?),
        None => None,
    };

    let s = value.trim();
    if s.is_empty() {
        return Err("unrecognised timestamp format".to_owned());
    }

    if let Some(res) = try_parse_epoch(s) {
        return res;
    }

    if let Some(parsed) = try_parse_rfc3339_or_naive(s, parsed_zone) {
        return Ok(parsed);
    }

    if let Some(parsed) = try_parse_clf(s) {
        return Ok(parsed);
    }

    if let Some(parsed) = try_parse_syslog(s, parsed_zone, reference) {
        return Ok(parsed);
    }

    Err("unrecognised timestamp format".to_owned())
}

/// Render the v1 receipt for `times` anchored to `reference`.
pub fn render_receipt(times: &[TimeArg], reference: DateTime<Utc>) -> String {
    let mut header = String::from("show_time v1");
    let mut rows = String::new();

    for (idx, item) in times.iter().enumerate() {
        let (value, raw_label, zone_hint) = item.parts();
        let label = sanitize_label(raw_label, idx + 1);
        let display_input = value.replace(['\r', '\n'], " ");

        match parse_one(value, zone_hint, reference) {
            Ok(parsed) => {
                let instant = format_instant(parsed.instant);
                let _ = write!(header, " | {label}={instant}");
                match parsed.assumed {
                    Some(assumed) => {
                        let _ = write!(
                            rows,
                            "\n- {label}: {display_input} → {instant} ({}; {assumed})",
                            parsed.format
                        );
                    }
                    None => {
                        let _ = write!(
                            rows,
                            "\n- {label}: {display_input} → {instant} ({})",
                            parsed.format
                        );
                    }
                }
            }
            Err(reason) => {
                let _ = write!(header, " | {label}=ERR");
                let _ = write!(rows, "\n- {label}: {display_input} → error: {reason}");
            }
        }
    }

    header.push_str(&rows);
    header
}

fn sanitize_label(raw: Option<&str>, one_based_index: usize) -> String {
    let Some(s) = raw else {
        return format!("t{one_based_index}");
    };
    if s.trim().is_empty() {
        return format!("t{one_based_index}");
    }
    let normalized = s.replace("\r\n", "_");
    normalized
        .chars()
        .map(|c| match c {
            '|' | '=' | '\n' | '\r' => '_',
            other => other,
        })
        .collect()
}

fn parse_reference(raw: &str) -> Result<DateTime<Utc>, String> {
    let normalized = normalize_iso_separator(raw.trim());
    DateTime::parse_from_rfc3339(&normalized)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| format!("invalid reference RFC 3339 timestamp `{raw}`"))
}

fn parse_zone_hint(raw: &str) -> Result<FixedOffset, String> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("Z") || s.eq_ignore_ascii_case("UTC") {
        return FixedOffset::east_opt(0).ok_or_else(|| format!("bad zone_hint `{raw}`"));
    }
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return Err(format!("bad zone_hint `{raw}`"));
    }
    let sign = match bytes[0] {
        b'+' => 1_i32,
        b'-' => -1_i32,
        _ => return Err(format!("bad zone_hint `{raw}`")),
    };
    let rest = &s[1..];
    // Byte-index slicing below needs ASCII: a multibyte char would put an index inside it.
    if !rest.is_ascii() {
        return Err(format!("bad zone_hint `{raw}`"));
    }
    let (hh_str, mm_str) = match rest.len() {
        2 => (rest, "00"),
        4 => (&rest[0..2], &rest[2..4]),
        5 if rest.as_bytes()[2] == b':' => (&rest[0..2], &rest[3..5]),
        _ => return Err(format!("bad zone_hint `{raw}`")),
    };
    if !hh_str.bytes().all(|b| b.is_ascii_digit()) || !mm_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad zone_hint `{raw}`"));
    }
    let hh: i32 = hh_str
        .parse()
        .map_err(|_| format!("bad zone_hint `{raw}`"))?;
    let mm: i32 = mm_str
        .parse()
        .map_err(|_| format!("bad zone_hint `{raw}`"))?;
    if !(0..=23).contains(&hh) || !(0..=59).contains(&mm) {
        return Err(format!("bad zone_hint `{raw}`"));
    }
    let secs = sign * (hh * 3600 + mm * 60);
    FixedOffset::east_opt(secs).ok_or_else(|| format!("bad zone_hint `{raw}`"))
}

fn try_parse_epoch(s: &str) -> Option<Result<Parsed, String>> {
    let (int_part, frac_part) = match s.split_once('.') {
        Some((i, f)) => {
            if i.is_empty()
                || f.is_empty()
                || !i.bytes().all(|b| b.is_ascii_digit())
                || !f.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            (i, Some(f))
        }
        None => {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (s, None)
        }
    };

    let Ok(int_val) = int_part.parse::<i64>() else {
        return Some(Err("epoch timestamp out of range".to_owned()));
    };

    const S_LIMIT: i64 = 100_000_000_000; // 1e11
    const MS_LIMIT: i64 = 100_000_000_000_000; // 1e14

    let (instant, format) = if int_val < S_LIMIT {
        let nanos = frac_part.map_or(0_u32, parse_frac_nanos);
        let Some(dt) = DateTime::<Utc>::from_timestamp(int_val, nanos) else {
            return Some(Err("epoch timestamp out of range".to_owned()));
        };
        (dt, "epoch_s")
    } else if int_val < MS_LIMIT {
        if frac_part.is_some() {
            return Some(Err(
                "fractional epoch is only supported for seconds".to_owned()
            ));
        }
        let Some(dt) = DateTime::<Utc>::from_timestamp_millis(int_val) else {
            return Some(Err("epoch timestamp out of range".to_owned()));
        };
        (dt, "epoch_ms")
    } else {
        if frac_part.is_some() {
            return Some(Err(
                "fractional epoch is only supported for seconds".to_owned()
            ));
        }
        let Some(dt) = DateTime::<Utc>::from_timestamp_micros(int_val) else {
            return Some(Err("epoch timestamp out of range".to_owned()));
        };
        (dt, "epoch_us")
    };

    if !(0..=9999).contains(&instant.year()) {
        return Some(Err("epoch timestamp out of range".to_owned()));
    }

    Some(Ok(Parsed {
        instant,
        format,
        assumed: None,
    }))
}

fn parse_frac_nanos(frac: &str) -> u32 {
    let mut nanos: u32 = 0;
    let mut scale: u32 = 100_000_000;
    for b in frac.bytes().take(9) {
        nanos += u32::from(b - b'0') * scale;
        scale /= 10;
    }
    nanos
}

fn normalize_iso_separator(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() >= 19
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && (b[10] == b' ' || b[10] == b't')
    {
        let mut out = String::with_capacity(s.len());
        out.push_str(&s[..10]);
        out.push('T');
        out.push_str(&s[11..]);
        return out;
    }
    s.to_owned()
}

fn try_parse_rfc3339_or_naive(s: &str, zone_hint: Option<FixedOffset>) -> Option<Parsed> {
    let normalized = normalize_iso_separator(s);
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(Parsed {
            instant: dt.with_timezone(&Utc),
            format: "rfc3339",
            assumed: None,
        });
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f") {
        let (offset, assumed) = match zone_hint {
            Some(off) => (off, None),
            None => (
                FixedOffset::east_opt(0).expect("UTC offset"),
                Some("assumed zone UTC".to_owned()),
            ),
        };
        let instant = offset
            .from_local_datetime(&naive)
            .single()?
            .with_timezone(&Utc);
        return Some(Parsed {
            instant,
            format: "rfc3339",
            assumed,
        });
    }
    None
}

fn try_parse_clf(s: &str) -> Option<Parsed> {
    let inner = s
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .map_or(s, str::trim);
    let dt = DateTime::parse_from_str(inner, "%d/%b/%Y:%H:%M:%S%.f %z").ok()?;
    Some(Parsed {
        instant: dt.with_timezone(&Utc),
        format: "clf",
        assumed: None,
    })
}

fn parse_month_abbrev(s: &str) -> Option<u32> {
    if s.len() != 3 {
        return None;
    }
    if s.eq_ignore_ascii_case("jan") {
        Some(1)
    } else if s.eq_ignore_ascii_case("feb") {
        Some(2)
    } else if s.eq_ignore_ascii_case("mar") {
        Some(3)
    } else if s.eq_ignore_ascii_case("apr") {
        Some(4)
    } else if s.eq_ignore_ascii_case("may") {
        Some(5)
    } else if s.eq_ignore_ascii_case("jun") {
        Some(6)
    } else if s.eq_ignore_ascii_case("jul") {
        Some(7)
    } else if s.eq_ignore_ascii_case("aug") {
        Some(8)
    } else if s.eq_ignore_ascii_case("sep") {
        Some(9)
    } else if s.eq_ignore_ascii_case("oct") {
        Some(10)
    } else if s.eq_ignore_ascii_case("nov") {
        Some(11)
    } else if s.eq_ignore_ascii_case("dec") {
        Some(12)
    } else {
        None
    }
}

fn try_parse_syslog(
    s: &str,
    zone_hint: Option<FixedOffset>,
    reference: DateTime<Utc>,
) -> Option<Parsed> {
    let mut parts = s.split_whitespace();
    let mon_str = parts.next()?;
    let day_str = parts.next()?;
    let time_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let month = parse_month_abbrev(mon_str)?;
    if !(1..=2).contains(&day_str.len()) || !day_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let day: u32 = day_str.parse().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }
    if time_str.len() < 8 || time_str.as_bytes()[2] != b':' || time_str.as_bytes()[5] != b':' {
        return None;
    }
    let time = NaiveTime::parse_from_str(time_str, "%H:%M:%S%.f").ok()?;

    let offset = zone_hint.unwrap_or_else(|| FixedOffset::east_opt(0).expect("UTC offset"));
    let ref_year = reference.year();
    let future_cutoff = reference + Duration::days(1);

    let (chosen_year, instant) = match NaiveDate::from_ymd_opt(ref_year, month, day) {
        Some(date) => {
            let dt = offset
                .from_local_datetime(&date.and_time(time))
                .single()?
                .with_timezone(&Utc);
            if dt > future_cutoff {
                let prev_year = ref_year.checked_sub(1)?;
                let prev_date = NaiveDate::from_ymd_opt(prev_year, month, day)?;
                let prev_dt = offset
                    .from_local_datetime(&prev_date.and_time(time))
                    .single()?
                    .with_timezone(&Utc);
                (prev_year, prev_dt)
            } else {
                (ref_year, dt)
            }
        }
        None if month == 2 && day == 29 => {
            let prev_year = ref_year.checked_sub(1)?;
            let prev_date = NaiveDate::from_ymd_opt(prev_year, month, day)?;
            let prev_dt = offset
                .from_local_datetime(&prev_date.and_time(time))
                .single()?
                .with_timezone(&Utc);
            (prev_year, prev_dt)
        }
        None => return None,
    };

    let assumed = if zone_hint.is_some() {
        format!("assumed year {chosen_year}")
    } else {
        format!("assumed year {chosen_year}, zone UTC")
    };

    Some(Parsed {
        instant,
        format: "syslog",
        assumed: Some(assumed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_dt() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-05T19:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn parse_one_table() {
        let reference = ref_dt();
        let epoch_exact =
            format_instant(DateTime::<Utc>::from_timestamp(1_796_494_141, 0).unwrap());
        let epoch_half =
            format_instant(DateTime::<Utc>::from_timestamp(1_796_494_141, 500_000_000).unwrap());

        struct Case<'a> {
            input: &'a str,
            zone_hint: Option<&'a str>,
            expected_instant: &'a str,
            expected_format: Option<&'a str>,
            expected_assumed: Option<&'a str>,
        }

        let cases = [
            Case {
                input: "2026-12-05T18:09:01Z",
                zone_hint: None,
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("rfc3339"),
                expected_assumed: None,
            },
            Case {
                input: "2026-12-05T20:09:01+02:00",
                zone_hint: None,
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("rfc3339"),
                expected_assumed: None,
            },
            Case {
                input: "2026-12-05 18:09:01Z",
                zone_hint: None,
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("rfc3339"),
                expected_assumed: None,
            },
            Case {
                input: "2026-12-05T18:09:01",
                zone_hint: None,
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("rfc3339"),
                expected_assumed: Some("assumed zone UTC"),
            },
            Case {
                input: "2026-12-05T20:09:01",
                zone_hint: Some("+02:00"),
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("rfc3339"),
                expected_assumed: None,
            },
            Case {
                input: "1796494141",
                zone_hint: None,
                expected_instant: epoch_exact.as_str(),
                expected_format: Some("epoch_s"),
                expected_assumed: None,
            },
            Case {
                input: "1796494141.5",
                zone_hint: None,
                expected_instant: epoch_half.as_str(),
                expected_format: Some("epoch_s"),
                expected_assumed: None,
            },
            Case {
                input: "1796494141000",
                zone_hint: None,
                expected_instant: epoch_exact.as_str(),
                expected_format: Some("epoch_ms"),
                expected_assumed: None,
            },
            Case {
                input: "1796494141000000",
                zone_hint: None,
                expected_instant: epoch_exact.as_str(),
                expected_format: Some("epoch_us"),
                expected_assumed: None,
            },
            Case {
                input: "Dec  5 18:09:01",
                zone_hint: None,
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("syslog"),
                expected_assumed: Some("assumed year 2026, zone UTC"),
            },
            Case {
                input: "Dec 5 19:09:01",
                zone_hint: Some("+01:00"),
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("syslog"),
                expected_assumed: Some("assumed year 2026"),
            },
            Case {
                input: "Dec 20 18:09:01",
                zone_hint: None,
                expected_instant: "2025-12-20T18:09:01.000Z",
                expected_format: Some("syslog"),
                expected_assumed: Some("assumed year 2025, zone UTC"),
            },
            Case {
                input: "05/Dec/2026:18:09:01 +0000",
                zone_hint: None,
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("clf"),
                expected_assumed: None,
            },
            Case {
                input: "[05/Dec/2026:19:09:01 +0100]",
                zone_hint: None,
                expected_instant: "2026-12-05T18:09:01.000Z",
                expected_format: Some("clf"),
                expected_assumed: None,
            },
            Case {
                input: "not a time",
                zone_hint: None,
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "99999999999999999999999",
                zone_hint: None,
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "Dec  5 18:09:01",
                zone_hint: Some("America/New_York"),
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "Dec  5 18:09:01",
                zone_hint: Some("+aé0"),
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "Dec  5 18:09:01",
                zone_hint: Some("+éé"),
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "Dec  5 18:09:01",
                zone_hint: Some("-1é:00"),
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "2026-12-05Té18:09:01Z",
                zone_hint: None,
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "2026-12-05 é8:09:01Z",
                zone_hint: None,
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
            Case {
                input: "Dec  5 18:0é:01",
                zone_hint: None,
                expected_instant: "ERR",
                expected_format: None,
                expected_assumed: None,
            },
        ];

        for case in &cases {
            let res = parse_one(case.input, case.zone_hint, reference);
            if case.expected_instant == "ERR" {
                assert!(
                    res.is_err(),
                    "expected ERR for input={:?} zone_hint={:?}, got {res:?}",
                    case.input,
                    case.zone_hint
                );
            } else {
                let parsed = res.unwrap_or_else(|e| {
                    panic!(
                        "expected Ok for input={:?} zone_hint={:?}, got Err({e})",
                        case.input, case.zone_hint
                    )
                });
                assert_eq!(
                    format_instant(parsed.instant),
                    case.expected_instant,
                    "instant mismatch for input={:?} zone_hint={:?}",
                    case.input,
                    case.zone_hint
                );
                assert_eq!(
                    Some(parsed.format),
                    case.expected_format,
                    "format mismatch for input={:?}",
                    case.input
                );
                assert_eq!(
                    parsed.assumed.as_deref(),
                    case.expected_assumed,
                    "assumed mismatch for input={:?} zone_hint={:?}",
                    case.input,
                    case.zone_hint
                );
            }
        }
    }

    #[test]
    fn receipt_mixed_inputs_and_label_sanitizing() {
        let reference = ref_dt();
        let times = vec![
            TimeArg::Bare("2026-12-05T18:09:01Z".to_owned()),
            TimeArg::Detailed {
                value: "Dec  5 18:09:01".to_owned(),
                label: Some("deploy".to_owned()),
                zone_hint: None,
            },
            TimeArg::Bare("not a time".to_owned()),
        ];

        let receipt = render_receipt(&times, reference);
        let lines: Vec<&str> = receipt.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines[0],
            "show_time v1 | t1=2026-12-05T18:09:01.000Z | deploy=2026-12-05T18:09:01.000Z | t3=ERR"
        );
        assert_eq!(
            lines[1],
            "- t1: 2026-12-05T18:09:01Z → 2026-12-05T18:09:01.000Z (rfc3339)"
        );
        assert_eq!(
            lines[2],
            "- deploy: Dec  5 18:09:01 → 2026-12-05T18:09:01.000Z (syslog; assumed year 2026, zone UTC)"
        );
        assert_eq!(
            lines[3],
            "- t3: not a time → error: unrecognised timestamp format"
        );

        let sanitized = render_receipt(
            &[TimeArg::Detailed {
                value: "2026-12-05T18:09:01Z".to_owned(),
                label: Some("a|b=c\nd".to_owned()),
                zone_hint: None,
            }],
            reference,
        );
        let first_line = sanitized.lines().next().unwrap();
        assert_eq!(
            first_line,
            "show_time v1 | a_b_c_d=2026-12-05T18:09:01.000Z"
        );
    }

    #[tokio::test]
    async fn tool_rejects_empty_times_and_parses_reference() {
        let mk_cx = || ToolCx {
            session: runtime::SessionId::new(),
            call_id: "c1".to_owned(),
            quiet: false,
            resources: tools::SessionResources::durable_arc(std::path::Path::new("/tmp")),
            cancel: tools::CancellationToken::new(),
            promote_after: None,
        };
        let empty = ShowTimeTool
            .call(
                ShowTimeArgs {
                    times: vec![],
                    reference: None,
                },
                mk_cx(),
            )
            .await
            .unwrap();
        assert!(empty.is_error);

        let args: ShowTimeArgs = serde_json::from_value(serde_json::json!({
            "times": [
                "Dec  5 18:09:01",
                {"value": "2026-12-05T20:09:01+02:00", "label": "api"},
                {"value": "Dec 5 19:09:01", "label": "sys", "zone_hint": "+01:00"}
            ],
            "reference": "2026-12-05T19:00:00Z"
        }))
        .unwrap();
        let ok = ShowTimeTool.call(args, mk_cx()).await.unwrap();
        assert!(!ok.is_error);
        assert_eq!(
            ok.content.lines().next().unwrap(),
            "show_time v1 | t1=2026-12-05T18:09:01.000Z | api=2026-12-05T18:09:01.000Z | sys=2026-12-05T18:09:01.000Z"
        );
    }
}
