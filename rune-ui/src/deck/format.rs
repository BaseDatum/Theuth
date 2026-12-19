//! Formatting, timestamp parsing, cadence labels, countdowns, error summaries,
//! and runtime summary derivation for Decks.
//!
//! Port of `crates/desktop/ui/src/components/decks/deck-format.ts`.
//! Uses pure standard-library Rust (no `chrono` crate dependency).

#![allow(dead_code)]

use crate::wire::types::{
    DeckDetail, DeckRuntimeStatus, DecksRuntimeState, LastErrorInfo, RuntimeSummary,
    RuntimeSummaryState, SectionKind,
};

/// Preset cadence entry for the Deck interval picker (`deck-format.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntervalPreset {
    pub secs: Option<u64>,
    pub label: &'static str,
    pub short_label: &'static str,
}

/// Standard cadence presets matching `INTERVAL_PRESETS` in `deck-format.ts`.
pub const INTERVAL_PRESETS: &[IntervalPreset] = &[
    IntervalPreset {
        secs: None,
        label: "Manual",
        short_label: "Manual",
    },
    IntervalPreset {
        secs: Some(30),
        label: "Every 30s",
        short_label: "30s",
    },
    IntervalPreset {
        secs: Some(60),
        label: "Every 1m",
        short_label: "1m",
    },
    IntervalPreset {
        secs: Some(300),
        label: "Every 5m",
        short_label: "5m",
    },
    IntervalPreset {
        secs: Some(900),
        label: "Every 15m",
        short_label: "15m",
    },
    IntervalPreset {
        secs: Some(3_600),
        label: "Every 1h",
        short_label: "1h",
    },
    IntervalPreset {
        secs: Some(21_600),
        label: "Every 6h",
        short_label: "6h",
    },
    IntervalPreset {
        secs: Some(86_400),
        label: "Every 1d",
        short_label: "1d",
    },
];

/// Frozen seam helper: format a cadence in seconds into human-readable text.
pub fn format_cadence(secs: u64) -> String {
    format_interval(Some(secs))
}

/// Human-readable display label for a `SectionKind`.
pub const fn format_section_kind(kind: SectionKind) -> &'static str {
    match kind {
        SectionKind::JsonRender => "json-render",
        SectionKind::Note => "Note",
        SectionKind::Html => "HTML",
        SectionKind::Openui => "OpenUI",
        SectionKind::Model3d => "3D",
    }
}

/// Human-readable display label for an author identifier (`owner`, `engine`, `session:<uuid>`).
pub fn format_author_name(by: &str) -> String {
    let trimmed = by.trim();
    if trimmed.is_empty() {
        return "Unknown".to_string();
    }
    if trimmed.eq_ignore_ascii_case("owner") || trimmed.eq_ignore_ascii_case("user") {
        return "You".to_string();
    }
    if trimmed.eq_ignore_ascii_case("engine") || trimmed.eq_ignore_ascii_case("system") {
        return "Engine".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("session:") {
        let short = rest.get(..8).unwrap_or(rest);
        if short.is_empty() {
            return "Agent".to_string();
        }
        return format!("Agent ({short})");
    }
    trimmed.to_string()
}

/// Format an optional interval in seconds (`Every 30s`, `Every 5m`, `Every 1h`, `Daily`, `Manual`).
pub fn format_interval(secs: Option<u64>) -> String {
    let Some(s) = secs else {
        return "Manual".to_string();
    };
    if s == 0 {
        return "Manual".to_string();
    }
    if s < 60 {
        return format!("Every {s}s");
    }
    if s < 3_600 {
        let mins = s / 60;
        let rem = s % 60;
        return if rem == 0 {
            format!("Every {mins}m")
        } else {
            format!("Every {mins}m {rem}s")
        };
    }
    if s < 86_400 {
        let hrs = s / 3_600;
        let rem_mins = (s % 3_600) / 60;
        return if rem_mins == 0 {
            format!("Every {hrs}h")
        } else {
            format!("Every {hrs}h {rem_mins}m")
        };
    }
    let days = s / 86_400;
    let rem_hrs = (s % 86_400) / 3_600;
    if days == 1 && rem_hrs == 0 {
        "Daily".to_string()
    } else if rem_hrs == 0 {
        format!("Every {days}d")
    } else {
        format!("Every {days}d {rem_hrs}h")
    }
}

/// Compact cadence badge text (`30s`, `1m`, `5m`, `1h`, `1d`, `manual`).
pub fn format_short_interval(secs: Option<u64>) -> String {
    let Some(s) = secs else {
        return "manual".to_string();
    };
    if s == 0 {
        return "manual".to_string();
    }
    if s < 60 {
        format!("{s}s")
    } else if s < 3_600 {
        let m = s / 60;
        let r = s % 60;
        if r == 0 {
            format!("{m}m")
        } else {
            format!("{m}m{r}s")
        }
    } else if s < 86_400 {
        let h = s / 3_600;
        let r = (s % 3_600) / 60;
        if r == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{r}m")
        }
    } else {
        let d = s / 86_400;
        let r = (s % 86_400) / 3_600;
        if r == 0 {
            format!("{d}d")
        } else {
            format!("{d}d{r}h")
        }
    }
}

/// Civil UTC calendar breakdown (pure std Rust).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CivilDateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Day of week: 0 = Sunday, 1 = Monday, ..., 6 = Saturday.
    pub weekday: u32,
}

/// Convert Unix epoch milliseconds to UTC civil date/time (Howard Hinnant's algorithm).
pub fn epoch_ms_to_civil_utc(epoch_ms: i64) -> CivilDateTime {
    let secs = epoch_ms.div_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400) as u32;

    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // 1970-01-01 was Thursday (4).
    let weekday = (days + 4).rem_euclid(7) as u32;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = (y + i64::from(m <= 2)) as i32;

    CivilDateTime {
        year,
        month: m as u32,
        day: d as u32,
        hour,
        minute,
        second,
        weekday,
    }
}

/// Convert civil UTC `(year, month, day)` to days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(year: i32, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => return None,
    };
    if day > max_day {
        return None;
    }
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 {
        (month - 3) as u64
    } else {
        (month + 9) as u64
    };
    let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + (doe as i64) - 719_468)
}

/// Parse an RFC 3339 / ISO-8601 timestamp string into Unix epoch milliseconds.
///
/// Accepts `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS`, fractional seconds (`.123`, `.123456789`),
/// space or `T` separator, and timezone suffix (`Z`, `z`, `+HH:MM`, `-HH:MM`, `+HHMM`, `-HHMM`).
/// Also accepts integer epoch milliseconds or seconds strings as a defensive fallback.
pub fn to_epoch_ms(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }

    // Fast path: bare integer epoch seconds or milliseconds.
    if s.bytes().all(|b| b.is_ascii_digit()) {
        let raw = s.parse::<i64>().ok()?;
        return Some(if raw.abs() < 10_000_000_000 {
            raw * 1_000
        } else {
            raw
        });
    }

    let bytes = s.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i32 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let days = days_from_civil(year, month, day)?;

    if bytes.len() == 10 {
        return Some(days * 86_400_000);
    }

    let sep = bytes[10];
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }

    let rest = &s[11..];
    let rbytes = rest.as_bytes();
    if rbytes.len() < 5 || rbytes[2] != b':' {
        return None;
    }
    let hour: u32 = rest.get(0..2)?.parse().ok()?;
    let minute: u32 = rest.get(3..5)?.parse().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }

    let mut pos = 5usize;
    let mut second: u32 = 0;
    if pos < rbytes.len() && rbytes[pos] == b':' {
        if rbytes.len() < pos + 3 {
            return None;
        }
        second = rest.get(pos + 1..pos + 3)?.parse().ok()?;
        if second > 60 {
            return None;
        }
        pos += 3;
    }

    let mut millis: i64 = 0;
    if pos < rbytes.len() && (rbytes[pos] == b'.' || rbytes[pos] == b',') {
        pos += 1;
        let frac_start = pos;
        while pos < rbytes.len() && rbytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = &rest[frac_start..pos];
        if !frac.is_empty() {
            let mut scale = 100i64;
            for b in frac.bytes().take(3) {
                millis += i64::from(b - b'0') * scale;
                scale /= 10;
            }
        }
    }

    let tz = rest[pos..].trim();
    let offset_secs: i64 = if tz.is_empty() || tz.eq_ignore_ascii_case("Z") {
        0
    } else {
        let sign: i64 = match tz.as_bytes().first().copied()? {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let digits = &tz[1..];
        let (oh, om): (i64, i64) = if digits.len() == 5 && digits.as_bytes()[2] == b':' {
            (digits[0..2].parse().ok()?, digits[3..5].parse().ok()?)
        } else if digits.len() == 4 {
            (digits[0..2].parse().ok()?, digits[2..4].parse().ok()?)
        } else if digits.len() == 2 {
            (digits[0..2].parse().ok()?, 0)
        } else {
            return None;
        };
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3_600 + om * 60)
    };

    let secs_of_day = i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second.min(59));
    let total_secs = days * 86_400 + secs_of_day - offset_secs;
    Some(total_secs * 1_000 + millis)
}

/// Return `Some(trimmed)` if `iso` is a valid parseable timestamp, otherwise `None`.
pub fn safe_iso_timestamp(iso: Option<&str>) -> Option<&str> {
    let s = iso?.trim();
    if s.is_empty() {
        return None;
    }
    to_epoch_ms(s).map(|_| s)
}

/// Format a past timestamp relative to `now_ms` (`just now`, `14s ago`, `5m ago`, `2h ago`, `3d ago`).
pub fn format_relative_age(iso: Option<&str>, now_ms: i64) -> String {
    let Some(raw) = iso else {
        return "never".to_string();
    };
    let Some(ts) = to_epoch_ms(raw) else {
        return "never".to_string();
    };
    format_relative_age_ms(ts, now_ms)
}

/// Format an epoch-ms timestamp relative to `now_ms`.
pub fn format_relative_age_ms(ts_ms: i64, now_ms: i64) -> String {
    let diff_ms = now_ms - ts_ms;
    if diff_ms < 0 {
        let ahead_s = (-diff_ms) / 1_000;
        if ahead_s < 5 {
            return "just now".to_string();
        }
        return format!("in {}", format_compact_duration_secs(ahead_s as u64));
    }
    let secs = (diff_ms / 1_000) as u64;
    if secs < 5 {
        "just now".to_string()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3_600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// Format a future scheduled run timestamp as a countdown (`in 12s`, `in 4m`, `in 1h 12m`, `due now`).
pub fn format_countdown(iso: Option<&str>, now_ms: i64) -> Option<String> {
    let ts = to_epoch_ms(iso?)?;
    let diff_ms = ts - now_ms;
    if diff_ms <= 0 {
        return Some("due now".to_string());
    }
    let secs = ((diff_ms + 999) / 1_000) as u64;
    Some(format!("in {}", format_compact_duration_secs(secs)))
}

fn format_compact_duration_secs(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        let m = secs / 60;
        let r = secs % 60;
        if r == 0 || m >= 10 {
            format!("{m}m")
        } else {
            format!("{m}m {r}s")
        }
    } else if secs < 86_400 {
        let h = secs / 3_600;
        let m = (secs % 3_600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        let d = secs / 86_400;
        let h = (secs % 86_400) / 3_600;
        if h == 0 {
            format!("{d}d")
        } else {
            format!("{d}d {h}h")
        }
    }
}

/// Structured concise summary of a Python / runtime error message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedErrorSummary {
    pub headline: String,
    pub detail: String,
    pub line: Option<u32>,
}

/// Parse a raw Deck runtime exception or traceback into a short UI headline + optional line number.
pub fn parse_error_summary(raw: Option<&str>) -> Option<ParsedErrorSummary> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }

    let line_num = extract_line_number(text);
    let non_empty_lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    // Python tracebacks put the actual exception on the final non-empty line.
    let headline_raw = if non_empty_lines
        .first()
        .is_some_and(|l| l.starts_with("Traceback"))
    {
        non_empty_lines.last().copied().unwrap_or(text)
    } else {
        non_empty_lines.first().copied().unwrap_or(text)
    };

    let headline = truncate_chars(headline_raw, 160);
    Some(ParsedErrorSummary {
        headline,
        detail: text.to_string(),
        line: line_num,
    })
}

fn extract_line_number(text: &str) -> Option<u32> {
    // Match `line 42`, `Line 42`, or `:42:` patterns without regex.
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 5 < bytes.len() {
        if (bytes[i] == b'l' || bytes[i] == b'L')
            && bytes[i + 1] == b'i'
            && bytes[i + 2] == b'n'
            && bytes[i + 3] == b'e'
            && bytes[i + 4] == b' '
        {
            let start = i + 5;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start
                && let Ok(n) = text[start..end].parse::<u32>()
            {
                return Some(n);
            }
        }
        i += 1;
    }
    None
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Map low-level `DecksRuntimeState` + pending-review flag to coarse `RuntimeSummaryState`.
pub const fn map_runtime_state_to_summary(
    state: DecksRuntimeState,
    has_pending_review: bool,
    has_active_script: bool,
) -> RuntimeSummaryState {
    match state {
        DecksRuntimeState::Streaming
        | DecksRuntimeState::Starting
        | DecksRuntimeState::ScheduledIdle => RuntimeSummaryState::Live,
        DecksRuntimeState::Paused => RuntimeSummaryState::Paused,
        DecksRuntimeState::WaitingApproval => RuntimeSummaryState::PendingReview,
        DecksRuntimeState::Error => RuntimeSummaryState::Error,
        DecksRuntimeState::Stopped => {
            if has_pending_review && !has_active_script {
                RuntimeSummaryState::PendingReview
            } else if has_active_script {
                RuntimeSummaryState::Stopped
            } else {
                RuntimeSummaryState::Idle
            }
        }
    }
}

/// Derive a fresh `RuntimeSummary` combining the latest `DeckDetail`, live
/// `DeckRuntimeStatus`, and most recent frame timestamp.
pub fn derive_runtime_summary(
    detail: Option<&DeckDetail>,
    live_runtime: Option<&DeckRuntimeStatus>,
    last_frame_at: Option<&str>,
) -> RuntimeSummary {
    let base = detail.map(|d| &d.runtime_summary);
    let rt = live_runtime.or_else(|| detail.map(|d| &d.runtime));

    let has_active_script = rt.and_then(|r| r.active_rev).is_some()
        || detail.and_then(|d| d.active_script.as_ref()).is_some();
    let has_pending_review = rt.and_then(|r| r.pending_rev).is_some()
        || detail.and_then(|d| d.pending_script.as_ref()).is_some();

    let state = match rt {
        Some(r) => map_runtime_state_to_summary(r.state, has_pending_review, has_active_script),
        None => base
            .map(|b| b.state)
            .unwrap_or(RuntimeSummaryState::Idle),
    };

    let interval_secs = base
        .and_then(|b| b.interval_secs)
        .or_else(|| detail.and_then(|d| d.active_script.as_ref()?.interval_secs));
    let cron = base
        .and_then(|b| b.cron.clone())
        .or_else(|| detail.and_then(|d| d.active_script.as_ref()?.schedule_cron.clone()));

    let resolved_last_frame_at = safe_iso_timestamp(last_frame_at)
        .map(str::to_string)
        .or_else(|| rt.and_then(|r| safe_iso_timestamp(r.last_ok_at.as_deref()).map(str::to_string)))
        .or_else(|| {
            base.and_then(|b| safe_iso_timestamp(b.last_frame_at.as_deref()).map(str::to_string))
        });

    let last_error = rt
        .and_then(|r| {
            let msg = r.last_error.as_deref()?.trim();
            if msg.is_empty() {
                return None;
            }
            let parsed = parse_error_summary(Some(msg));
            Some(LastErrorInfo {
                at: r.last_error_at.clone().unwrap_or_default(),
                line: parsed.as_ref().and_then(|p| p.line),
                message: parsed
                    .map(|p| p.headline)
                    .unwrap_or_else(|| msg.to_string()),
            })
        })
        .or_else(|| base.and_then(|b| b.last_error.clone()));

    let next_run_at = base.and_then(|b| b.next_run_at.clone());

    RuntimeSummary {
        cron,
        interval_secs,
        last_error,
        last_frame_at: resolved_last_frame_at,
        next_run_at,
        state,
    }
}

/// Format the concise status pill text in the Deck header bar (`Live · 5m`, `Paused`, `Needs review`, `Error`, etc.).
pub fn format_live_pill_label(
    summary: &RuntimeSummary,
    runtime: Option<&DeckRuntimeStatus>,
    now_ms: i64,
) -> String {
    if let Some(rt) = runtime
        && rt.stale
        && matches!(
            rt.state,
            DecksRuntimeState::Streaming | DecksRuntimeState::ScheduledIdle
        )
    {
        return "Stale".to_string();
    }

    match summary.state {
        RuntimeSummaryState::Live => {
            if let Some(secs) = summary.interval_secs.filter(|&s| s > 0) {
                format!("Live · {}", format_short_interval(Some(secs)))
            } else if let Some(next) = format_countdown(summary.next_run_at.as_deref(), now_ms) {
                format!("Live · {next}")
            } else {
                "Live".to_string()
            }
        }
        RuntimeSummaryState::Paused => "Paused".to_string(),
        RuntimeSummaryState::Stopped => "Stopped".to_string(),
        RuntimeSummaryState::Error => "Error".to_string(),
        RuntimeSummaryState::PendingReview => {
            if runtime.is_some_and(|r| r.state == DecksRuntimeState::WaitingApproval) {
                "Needs approval".to_string()
            } else {
                "Needs review".to_string()
            }
        }
        RuntimeSummaryState::Idle => "Idle".to_string(),
    }
}

/// Format a UTC civil timestamp as RFC 1123 (`Thu, 01 Jan 1970 00:00:00 GMT`), used by OPML `dateCreated`.
pub fn format_rfc1123_utc(epoch_ms: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let dt = epoch_ms_to_civil_utc(epoch_ms);
    let dow = DAYS.get(dt.weekday as usize).copied().unwrap_or("Thu");
    let mon = MONTHS
        .get(dt.month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan");
    format!(
        "{dow}, {:02} {mon} {:04} {:02}:{:02}:{:02} GMT",
        dt.day, dt.year, dt.hour, dt.minute, dt.second
    )
}
