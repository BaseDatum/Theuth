//! Response-header parsers (160 §5.4, recon-limits §3–§4): one response's
//! lower-case headers → rate buckets, usage windows, credits and a 429
//! deadline. Pure; the hub merges the result.

use super::{Balance, RateLimit, UsageWindow};

/// What one response said about its provider's limits.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Parsed {
    pub rates: Vec<RateLimit>,
    pub windows: Vec<UsageWindow>,
    pub balance: Option<Balance>,
    /// Provider-nominated binding window id (Anthropic `representative-claim`).
    pub representative_claim: Option<String>,
    /// The server's `date` header, ms (orders concurrent observations).
    pub date_ms: Option<u64>,
    /// A 429 (or a rejected subscription window): limited until this instant, ms.
    pub limited_until_ms: Option<u64>,
    /// Explicit retry-after / reset deadline from a 429 or rejected window header
    /// (never populated with the synthetic `DEFAULT_429_MS` fallback).
    pub explicit_until_ms: Option<u64>,
}

impl Parsed {
    pub(crate) fn is_empty(&self) -> bool {
        self.rates.is_empty()
            && self.windows.is_empty()
            && self.balance.is_none()
            && self.representative_claim.is_none()
            && self.limited_until_ms.is_none()
            && self.explicit_until_ms.is_none()
    }
}

/// Wait assumed after a 429 that names no reset (Anthropic's spend-cap 429 has none).
const DEFAULT_429_MS: u64 = 60_000;

/// Anthropic API-key buckets: wire infix, row id, label (verified live, recon §4).
const ANTHROPIC_BUCKETS: [(&str, &str, &str); 4] = [
    ("requests", "requests", "Requests / min"),
    ("tokens", "tokens", "Tokens / min"),
    ("input-tokens", "input_tokens", "Input tokens / min"),
    ("output-tokens", "output_tokens", "Output tokens / min"),
];

/// OpenAI-style `x-ratelimit-{limit,remaining,reset}-<suffix>` buckets (OpenAI,
/// Groq, xAI, gateways); `""` is OpenRouter's suffix-less form.
const GENERIC_BUCKETS: [(&str, &str, &str); 4] = [
    ("-requests", "requests", "Requests"),
    ("-tokens", "tokens", "Tokens"),
    ("-project-tokens", "project_tokens", "Project tokens"),
    ("", "requests", "Requests"),
];

/// Parse every known header family. `model` scopes the rate buckets
/// ([`model_group`]); `now_ms` anchors relative resets.
pub(crate) fn parse(model: &str, status: u16, h: &[(String, String)], now_ms: u64) -> Parsed {
    let scope = Some(model_group(model));
    let mut out = Parsed {
        date_ms: get(h, "date").and_then(http_date_ms),
        ..Parsed::default()
    };
    for (wire, id, label) in ANTHROPIC_BUCKETS {
        let p = format!("anthropic-ratelimit-{wire}-");
        if let Some(rate) = bucket(
            h,
            &format!("{p}limit"),
            &format!("{p}remaining"),
            &format!("{p}reset"),
            id,
            label,
            &scope,
            now_ms,
        ) {
            out.rates.push(rate);
        }
    }
    for (suffix, id, label) in GENERIC_BUCKETS {
        if out.rates.iter().any(|r| r.id == id) {
            continue;
        }
        if let Some(rate) = bucket(
            h,
            &format!("x-ratelimit-limit{suffix}"),
            &format!("x-ratelimit-remaining{suffix}"),
            &format!("x-ratelimit-reset{suffix}"),
            id,
            label,
            &scope,
            now_ms,
        ) {
            out.rates.push(rate);
        }
    }
    unified(h, &mut out);
    codex(h, &mut out);
    if status == 429 {
        let retry = get(h, "retry-after-ms")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .map(|ms| now_ms.saturating_add(ms.max(0.0) as u64))
            .or_else(|| get(h, "retry-after").and_then(|v| retry_after_ms(v, now_ms)));
        let exhausted = out
            .rates
            .iter()
            .filter(|r| r.remaining == 0)
            .filter_map(|r| r.resets_at_ms)
            .max();
        let explicit = retry.or(exhausted).or(out.limited_until_ms);
        out.explicit_until_ms = out.explicit_until_ms.max(explicit);
        let until = explicit.unwrap_or(now_ms + DEFAULT_429_MS);
        out.limited_until_ms = Some(until);
    }
    out
}

/// The model class a provider scopes rate limits by (Anthropic: per model
/// family, recon §3.1): `claude-haiku-5-5` → `claude-haiku`; others keep the
/// slug minus a provider prefix, `:effort` and a trailing date.
pub(crate) fn model_group(model: &str) -> String {
    let slug = model.rsplit('/').next().unwrap_or(model);
    let slug = slug.split(':').next().unwrap_or(slug);
    if let Some(rest) = slug.strip_prefix("claude-")
        && let Some(family) = rest
            .split('-')
            .find(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphabetic()))
    {
        return format!("claude-{family}");
    }
    // `-20251001` or `-2024-08-06`.
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if let Some((head, date)) = slug.rsplit_once('-')
        && date.len() == 8
        && digits(date)
    {
        return head.to_owned();
    }
    let b = slug.as_bytes();
    if b.len() > 11 && b[b.len() - 11] == b'-' {
        let tail = &slug[slug.len() - 10..];
        let parts: Vec<&str> = tail.split('-').collect();
        if parts.len() == 3 && parts.iter().all(|p| digits(p)) && parts[0].len() == 4 {
            return slug[..slug.len() - 11].to_owned();
        }
    }
    slug.to_owned()
}

/// One `limit` / `remaining` / `reset` triple; `None` unless both counts parse.
#[allow(clippy::too_many_arguments)]
fn bucket(
    h: &[(String, String)],
    limit: &str,
    remaining: &str,
    reset: &str,
    id: &str,
    label: &str,
    scope: &Option<String>,
    now_ms: u64,
) -> Option<RateLimit> {
    let limit = count(get(h, limit)?)?;
    let remaining = count(get(h, remaining)?)?;
    Some(RateLimit {
        id: id.to_owned(),
        label: label.to_owned(),
        scope: scope.clone(),
        limit,
        remaining,
        resets_at_ms: get(h, reset).and_then(|v| reset_ms(v, now_ms)),
    })
}

/// Anthropic subscription windows: `anthropic-ratelimit-unified-<w>-{utilization,
/// reset,status}`, utilization a fraction, reset epoch seconds (recon §3.2).
fn unified(h: &[(String, String)], out: &mut Parsed) {
    const P: &str = "anthropic-ratelimit-unified-";
    for (name, value) in h {
        let Some(w) = name
            .strip_prefix(P)
            .and_then(|r| r.strip_suffix("-utilization"))
        else {
            continue;
        };
        let Some(used) = value.trim().parse::<f64>().ok().filter(|f| f.is_finite()) else {
            continue;
        };
        let resets_at_ms = get(h, &format!("{P}{w}-reset")).and_then(epoch_ms);
        let (id, label, window_secs) = match w {
            "5h" => ("five_hour".to_owned(), "5-hour".to_owned(), Some(18_000)),
            "7d" => ("seven_day".to_owned(), "Weekly".to_owned(), Some(604_800)),
            other => match other.strip_prefix("7d_") {
                Some(s) => (
                    format!("seven_day_{s}"),
                    format!("Weekly · {s}"),
                    Some(604_800),
                ),
                None => (other.to_owned(), other.to_owned(), None),
            },
        };
        if get(h, &format!("{P}{w}-status")).is_some_and(|s| s.eq_ignore_ascii_case("rejected")) {
            out.limited_until_ms = out.limited_until_ms.max(resets_at_ms);
            out.explicit_until_ms = out.explicit_until_ms.max(resets_at_ms);
        }
        out.windows.push(UsageWindow {
            id,
            label,
            used_fraction: used,
            resets_at_ms,
            window_secs,
            history: Vec::new(),
        });
    }
    if let Some(claim) = get(h, "anthropic-ratelimit-unified-representative-claim")
        .and_then(normalize_unified_claim)
    {
        out.representative_claim = Some(claim);
    }
    if get(h, "anthropic-ratelimit-unified-status")
        .is_some_and(|s| s.eq_ignore_ascii_case("rejected"))
    {
        let reset = get(h, "anthropic-ratelimit-unified-reset").and_then(epoch_ms);
        out.limited_until_ms = out.limited_until_ms.max(reset);
        out.explicit_until_ms = out.explicit_until_ms.max(reset);
    }
}

/// Map an `anthropic-ratelimit-unified-representative-claim` header value to
/// the existing `UsageWindow::id` (`five_hour`, `seven_day`, `seven_day_*`).
fn normalize_unified_claim(raw: &str) -> Option<String> {
    let v = raw.trim().to_ascii_lowercase();
    if v.is_empty() {
        return None;
    }
    match v.as_str() {
        "5h" | "five_hour" => Some("five_hour".to_owned()),
        "7d" | "seven_day" => Some("seven_day".to_owned()),
        other => {
            if let Some(s) = other.strip_prefix("7d_") {
                (!s.is_empty()).then(|| format!("seven_day_{s}"))
            } else if let Some(s) = other.strip_prefix("seven_day_") {
                (!s.is_empty()).then(|| format!("seven_day_{s}"))
            } else {
                Some(other.to_owned())
            }
        }
    }
}

/// Codex subscription headers (codex-rs `rate_limits.rs`): `x-<id>-{primary,
/// secondary}-{used-percent,window-minutes,reset-at}` (`<id>` = `codex` or an
/// extra metered feature) and `x-codex-credits-*`.
fn codex(h: &[(String, String)], out: &mut Parsed) {
    for (name, value) in h {
        let Some(rest) = name.strip_prefix("x-") else {
            continue;
        };
        let Some((limit_id, slot)) = ["primary", "secondary"].iter().find_map(|slot| {
            rest.strip_suffix(&format!("-{slot}-used-percent"))
                .map(|id| (id, *slot))
        }) else {
            continue;
        };
        let Some(pct) = value.trim().parse::<f64>().ok().filter(|f| f.is_finite()) else {
            continue;
        };
        let p = format!("x-{limit_id}-{slot}-");
        let window_secs = get(h, &format!("{p}window-minutes"))
            .and_then(count)
            .map(|m| m.saturating_mul(60));
        let span = window_label(window_secs);
        let (id, label) = if limit_id == "codex" {
            (slot.to_owned(), span)
        } else {
            let name = get(h, &format!("x-{limit_id}-limit-name")).unwrap_or(limit_id);
            (format!("{limit_id}:{slot}"), format!("{name} · {span}"))
        };
        out.windows.push(UsageWindow {
            id,
            label,
            used_fraction: pct / 100.0,
            resets_at_ms: get(h, &format!("{p}reset-at")).and_then(epoch_ms),
            window_secs,
            history: Vec::new(),
        });
    }
    let has = get(h, "x-codex-credits-has-credits").map(truthy);
    let unlimited = get(h, "x-codex-credits-unlimited").is_some_and(truthy);
    let balance = get(h, "x-codex-credits-balance").and_then(|b| b.trim().parse::<f64>().ok());
    if has == Some(true) || unlimited || balance.is_some() {
        out.balance = Some(Balance {
            label: if unlimited {
                "Credits · unlimited"
            } else {
                "Credits"
            }
            .to_owned(),
            currency: "credits".to_owned(),
            remaining: balance,
            limit: None,
            used: None,
        });
    }
}

/// `5-hour`, `Weekly`, `Daily`, `30-day`, `90-minute` … from a window length.
pub(crate) fn window_label(secs: Option<u64>) -> String {
    match secs {
        Some(18_000) => "5-hour".to_owned(),
        Some(604_800) => "Weekly".to_owned(),
        Some(86_400) => "Daily".to_owned(),
        Some(s) if s > 0 && s % 86_400 == 0 => format!("{}-day", s / 86_400),
        Some(s) if s > 0 && s % 3_600 == 0 => format!("{}-hour", s / 3_600),
        Some(s) if s > 0 => format!("{}-minute", s.div_ceil(60)),
        _ => "Window".to_owned(),
    }
}

/// First header named `name` (names are lower-case).
fn get<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn truthy(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes")
}

/// A non-negative integer count (`"45000"`, `"1.2e4"` tolerated).
fn count(v: &str) -> Option<u64> {
    let v = v.trim();
    v.parse::<u64>().ok().or_else(|| {
        v.parse::<f64>()
            .ok()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f as u64)
    })
}

/// A bucket reset in any of the forms providers use: RFC 3339 (Anthropic),
/// a Go duration (`6m0s`, `1.5s`, `20ms` — OpenAI/Groq), or a bare number
/// (epoch ms, epoch s, else seconds from now).
pub(crate) fn reset_ms(v: &str, now_ms: u64) -> Option<u64> {
    let v = v.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(v) {
        return u64::try_from(t.timestamp_millis()).ok();
    }
    if let Ok(n) = v.parse::<f64>() {
        if !n.is_finite() || n < 0.0 {
            return None;
        }
        return Some(if n >= 1e12 {
            n as u64
        } else if n >= 1e9 {
            (n * 1000.0) as u64
        } else {
            now_ms.saturating_add((n * 1000.0) as u64)
        });
    }
    go_duration_ms(v).map(|d| now_ms.saturating_add(d))
}

/// `retry-after`: delay seconds or an HTTP date (RFC 7231 / RFC 2822).
pub fn retry_after_ms(v: &str, now_ms: u64) -> Option<u64> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    match v.parse::<f64>() {
        Ok(s) if s.is_finite() && s >= 0.0 => {
            Some(now_ms.saturating_add((s * 1000.0).round() as u64))
        }
        _ => http_date_ms(v),
    }
}

/// Epoch seconds (Codex `reset-at`, Anthropic unified resets).
fn epoch_ms(v: &str) -> Option<u64> {
    v.trim()
        .parse::<f64>()
        .ok()
        .filter(|f| f.is_finite() && *f > 0.0)
        .map(|s| (s * 1000.0) as u64)
}

/// RFC 2822 / HTTP-date (`date`, `retry-after`, e.g. `Wed, 21 Oct 2015 07:28:00 GMT`).
pub fn http_date_ms(v: &str) -> Option<u64> {
    let v = v.trim();
    chrono::DateTime::parse_from_rfc2822(v)
        .ok()
        .or_else(|| {
            v.strip_suffix(" UTC")
                .map(|head| format!("{head} GMT"))
                .and_then(|s| chrono::DateTime::parse_from_rfc2822(&s).ok())
        })
        .and_then(|t| u64::try_from(t.timestamp_millis()).ok())
}

/// Parse a `retry-after` value embedded in error text (e.g. `retry-after: 30` or
/// `retry-after: Wed, 21 Oct 2015 07:28:00 GMT`).
pub fn parse_text_retry_after_ms(text: &str, now_ms: u64) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    for needle in [
        "retry-after-ms:",
        "retry-after-ms=",
        "retry-after:",
        "retry-after=",
    ] {
        let mut search_from = 0;
        while let Some(pos) = lower[search_from..].find(needle) {
            let start = search_from + pos + needle.len();
            let tail = text[start..].trim_start();
            let candidate = tail
                .split([')', ']', '}', ';', '\n', '\r'])
                .next()
                .unwrap_or(tail)
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if needle.starts_with("retry-after-ms") {
                if let Ok(ms) = candidate.parse::<f64>()
                    && ms.is_finite()
                    && ms >= 0.0
                {
                    return Some(now_ms.saturating_add(ms.round() as u64));
                }
            } else if let Some(ts) = retry_after_ms(candidate, now_ms) {
                return Some(ts);
            } else {
                // Leading numeric token (`retry-after: 30s` or `retry-after: 30 seconds`)
                let first = candidate
                    .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                    .next()
                    .unwrap_or("");
                if !first.is_empty()
                    && let Ok(s) = first.parse::<f64>()
                    && s.is_finite()
                    && s >= 0.0
                {
                    return Some(now_ms.saturating_add((s * 1000.0).round() as u64));
                }
            }
            search_from = start;
        }
    }
    None
}

/// Parse a human-readable duration such as `3h 12m`, `3h12m`, `45m`, `2 hours 15 minutes`,
/// `1d 2h 30m`, `30s`, `90 seconds` into milliseconds.
pub fn parse_human_duration_ms(s: &str) -> Option<u64> {
    let mut rest = s.trim_start();
    let mut total_ms: f64 = 0.0;
    let mut matched = false;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if let Some(after_and) = rest
            .strip_prefix("and")
            .or_else(|| rest.strip_prefix("AND"))
            && after_and.starts_with(|c: char| c.is_ascii_whitespace())
        {
            rest = after_and.trim_start();
        }
        let n_end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if n_end == 0 {
            break;
        }
        let Ok(n) = rest[..n_end].parse::<f64>() else {
            break;
        };
        if !n.is_finite() || n < 0.0 {
            break;
        }
        let after_num = rest[n_end..].trim_start();
        let u_end = after_num
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after_num.len());
        if u_end == 0 {
            break;
        }
        let unit = after_num[..u_end].to_ascii_lowercase();
        let scale = match unit.as_str() {
            "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => 1.0,
            "s" | "sec" | "secs" | "second" | "seconds" => 1_000.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
            "d" | "day" | "days" => 86_400_000.0,
            _ => break,
        };
        total_ms += n * scale;
        matched = true;
        rest = &after_num[u_end..];
    }
    matched.then_some(total_ms.round() as u64)
}

/// Parse a reset timestamp from provider error text:
/// - relative durations: `"resets in 3h 12m"`, `"reset in 45m"`, `"try again in 2 hours"`,
///   `"retry in 30s"`;
/// - explicit timestamps after `"try again at"`, `"resets at"`, `"reset at"`, `"resets"`,
///   `"available at"` (RFC 3339, HTTP date / RFC 2822, `YYYY-MM-DD HH:MM[:SS] [UTC|GMT]`,
///   or a clock time like `4pm`, `4:30pm`, `16:30`, `4pm (UTC)`);
/// - embedded `retry-after: <seconds|HTTP-date>`.
pub fn parse_text_reset_ms(text: &str, now_ms: u64) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    // 1. Relative phrases ("resets in 3h 12m", "try again in 45 minutes", ...).
    for needle in [
        "resets in ",
        "reset in ",
        "try again in ",
        "retry in ",
        "retry after ",
        "wait ",
    ] {
        let mut search_from = 0;
        while let Some(pos) = lower[search_from..].find(needle) {
            let start = search_from + pos + needle.len();
            if let Some(dur_ms) = parse_human_duration_ms(&text[start..]) {
                return Some(now_ms.saturating_add(dur_ms));
            }
            search_from = start;
        }
    }
    // 2. Absolute phrases ("try again at ...", "resets at ...", "resets 4pm ...").
    for needle in [
        "try again at ",
        "resets at ",
        "reset at ",
        "available at ",
        "resets ",
    ] {
        let mut search_from = 0;
        while let Some(pos) = lower[search_from..].find(needle) {
            let start = search_from + pos + needle.len();
            let tail = text[start..].trim_start();
            // Skip "resets in ..." already handled above.
            if needle == "resets " && tail.to_ascii_lowercase().starts_with("in ") {
                search_from = start;
                continue;
            }
            if let Some(ts) = parse_absolute_at_ms(tail, now_ms) {
                return Some(ts);
            }
            search_from = start;
        }
    }
    // 3. Embedded retry-after header text.
    parse_text_retry_after_ms(text, now_ms)
}

/// Parse an absolute timestamp or next-occurrence clock time at the start of `s`.
fn parse_absolute_at_ms(s: &str, now_ms: u64) -> Option<u64> {
    let s = s.trim_start();
    // Clip to sentence/clause boundary without cutting RFC 2822 commas or RFC 3339 colons.
    let clause = s
        .split(['\n', '\r', ';'])
        .next()
        .unwrap_or(s)
        .trim()
        .trim_end_matches(['.', ')', ']', '}']);

    // a) RFC 3339 token at start (`2026-12-09T17:00:00Z` or `+00:00`).
    let first_tok = clause
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches([',', '.', ')', ']', '}']);
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(first_tok) {
        return u64::try_from(dt.timestamp_millis()).ok();
    }

    // b) HTTP date / RFC 2822 (`Wed, 09 Dec 2026 17:00:00 GMT`).
    if let Some(ts) = http_date_ms(clause) {
        return Some(ts);
    }
    // RFC 2822 prefix before trailing text (typically 6 whitespace tokens).
    let toks: Vec<&str> = clause.split_whitespace().collect();
    if toks.len() >= 6 {
        let prefix = toks[..6]
            .join(" ")
            .trim_end_matches(['.', ')', ']', '}'])
            .to_owned();
        if let Some(ts) = http_date_ms(&prefix) {
            return Some(ts);
        }
    }

    // c) `YYYY-MM-DD HH:MM[:SS] [UTC|GMT|Z]`.
    if toks.len() >= 2 {
        let pair = format!(
            "{} {}",
            toks[0],
            toks[1].trim_end_matches(['.', ',', ')', ']', '}', 'Z', 'z'])
        );
        for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
            if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(&pair, fmt) {
                return u64::try_from(naive.and_utc().timestamp_millis()).ok();
            }
        }
    }

    // d) Clock time (`4pm`, `4:30pm`, `4:30 PM`, `16:30`, `16:30 UTC`, `4pm (UTC)`).
    parse_clock_time_ms(clause, now_ms)
}

/// Parse a time-of-day like `4pm`, `4:30pm`, `4:30 PM`, `16:30` into the next
/// UTC occurrence strictly after `now_ms`.
fn parse_clock_time_ms(clause: &str, now_ms: u64) -> Option<u64> {
    use chrono::{Datelike, TimeZone, Timelike};

    let mut toks = clause.split_whitespace();
    let t0 = toks.next()?.trim_end_matches(['.', ',', ')', ']', '}']);
    let t1 = toks
        .next()
        .map(|s| s.trim_end_matches(['.', ',', ')', ']', '}']));

    let lower0 = t0.to_ascii_lowercase();
    let (time_part, ampm): (&str, Option<&str>) = if let Some(h) = lower0.strip_suffix("am") {
        (h, Some("am"))
    } else if let Some(h) = lower0.strip_suffix("pm") {
        (h, Some("pm"))
    } else if let Some(next) = t1 {
        let l1 = next.to_ascii_lowercase();
        if l1 == "am" || l1 == "pm" {
            (lower0.as_str(), Some(if l1 == "am" { "am" } else { "pm" }))
        } else {
            (lower0.as_str(), None)
        }
    } else {
        (lower0.as_str(), None)
    };

    let (mut hour, minute): (u32, u32) = if let Some((h, m)) = time_part.split_once(':') {
        let h: u32 = h.parse().ok()?;
        let m: u32 = m.parse().ok()?;
        if m >= 60 {
            return None;
        }
        (h, m)
    } else if ampm.is_some() {
        (time_part.parse().ok()?, 0)
    } else {
        // Bare integer with no `:` and no am/pm is too ambiguous.
        return None;
    };

    match ampm {
        Some("am") => {
            if hour == 0 || hour > 12 {
                return None;
            }
            if hour == 12 {
                hour = 0;
            }
        }
        Some("pm") => {
            if hour == 0 || hour > 12 {
                return None;
            }
            if hour < 12 {
                hour += 12;
            }
        }
        None => {
            if hour >= 24 {
                return None;
            }
        }
        _ => return None,
    }

    let now_dt =
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(i64::try_from(now_ms).ok()?)?;
    let today = chrono::Utc
        .with_ymd_and_hms(now_dt.year(), now_dt.month(), now_dt.day(), hour, minute, 0)
        .single()?;
    let target = if today > now_dt
        || (today == now_dt && now_dt.second() == 0 && now_dt.nanosecond() == 0)
    {
        if today > now_dt {
            today
        } else {
            today + chrono::Duration::days(1)
        }
    } else {
        today + chrono::Duration::days(1)
    };
    u64::try_from(target.timestamp_millis()).ok()
}

/// A Go `time.Duration` string: `2m59.56s`, `6m0s`, `1.5s`, `20ms`, `1h`.
pub(crate) fn go_duration_ms(v: &str) -> Option<u64> {
    let mut rest = v.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total = 0.0_f64;
    while !rest.is_empty() {
        let n_end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let n: f64 = rest[..n_end].parse().ok()?;
        rest = &rest[n_end..];
        let (scale, len) = [
            ("ms", 1.0),
            ("us", 0.001),
            ("µs", 0.001),
            ("ns", 0.000_001),
            ("h", 3_600_000.0),
            ("m", 60_000.0),
            ("s", 1_000.0),
        ]
        .iter()
        .find(|(u, _)| rest.starts_with(u))
        .map(|(u, s)| (*s, u.len()))?;
        total += n * scale;
        rest = &rest[len..];
    }
    Some(total.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    const NOW: u64 = 1_793_629_470_000; // 2026-11-02T14:24:30Z

    /// The 26-header 200 captured live (recon §4), relevant names verbatim.
    fn anthropic_live() -> Vec<(String, String)> {
        h(&[
            ("date", "Mon, 02 Nov 2026 14:24:34 GMT"),
            ("anthropic-ratelimit-requests-limit", "45000"),
            ("anthropic-ratelimit-requests-remaining", "44999"),
            ("anthropic-ratelimit-requests-reset", "2026-11-02T14:24:35Z"),
            ("anthropic-ratelimit-tokens-limit", "12000000"),
            ("anthropic-ratelimit-tokens-remaining", "12000000"),
            ("anthropic-ratelimit-tokens-reset", "2026-11-02T14:24:36Z"),
            ("anthropic-ratelimit-input-tokens-limit", "10000000"),
            ("anthropic-ratelimit-input-tokens-remaining", "10000000"),
            (
                "anthropic-ratelimit-input-tokens-reset",
                "2026-11-02T14:24:36Z",
            ),
            ("anthropic-ratelimit-output-tokens-limit", "2000000"),
            ("anthropic-ratelimit-output-tokens-remaining", "2000000"),
            (
                "anthropic-ratelimit-output-tokens-reset",
                "2026-11-02T14:24:36Z",
            ),
            (
                "anthropic-organization-id",
                "00000000-0000-0000-0000-000000000000",
            ),
            ("request-id", "req_x"),
        ])
    }

    #[test]
    fn anthropic_api_key_buckets_scope_by_model_group() {
        let p = parse("claude-haiku-5-5", 200, &anthropic_live(), NOW);
        assert_eq!(p.rates.len(), 4, "requests, tokens, input, output");
        let req = &p.rates[0];
        assert_eq!(
            (req.id.as_str(), req.limit, req.remaining),
            ("requests", 45_000, 44_999)
        );
        assert_eq!(req.scope.as_deref(), Some("claude-haiku"));
        assert_eq!(req.resets_at_ms, Some(1_793_629_475_000));
        assert_eq!(p.rates[3].id, "output_tokens");
        assert_eq!(p.date_ms, Some(1_793_629_474_000));
        assert!(p.windows.is_empty() && p.limited_until_ms.is_none());
    }

    #[test]
    fn a_429_is_limited_until_retry_after_else_the_exhausted_reset_else_a_minute() {
        let mut hs = anthropic_live();
        hs.push(("retry-after".into(), "17".into()));
        assert_eq!(
            parse("claude-opus-5-5", 429, &hs, NOW).limited_until_ms,
            Some(NOW + 17_000)
        );
        let mut hs = anthropic_live();
        hs.retain(|(k, _)| k != "anthropic-ratelimit-output-tokens-remaining");
        hs.push((
            "anthropic-ratelimit-output-tokens-remaining".into(),
            "0".into(),
        ));
        assert_eq!(
            parse("claude-opus-5-5", 429, &hs, NOW).limited_until_ms,
            Some(1_793_629_476_000),
            "no retry-after: the empty bucket's reset"
        );
        assert_eq!(
            parse("m", 429, &[], NOW).limited_until_ms,
            Some(NOW + 60_000),
            "the spend-cap 429 names no reset"
        );
        assert_eq!(
            parse("m", 200, &anthropic_live(), NOW).limited_until_ms,
            None
        );
    }

    #[test]
    fn anthropic_unified_windows_are_fractions_with_epoch_resets() {
        // claude-code issue #12829 dump (recon §3.2).
        let hs = h(&[
            ("anthropic-ratelimit-unified-status", "allowed"),
            ("anthropic-ratelimit-unified-5h-status", "allowed"),
            ("anthropic-ratelimit-unified-5h-reset", "1764554400"),
            (
                "anthropic-ratelimit-unified-5h-utilization",
                "0.018416969696969696",
            ),
            ("anthropic-ratelimit-unified-7d-status", "allowed"),
            ("anthropic-ratelimit-unified-7d-reset", "1764615600"),
            (
                "anthropic-ratelimit-unified-7d-utilization",
                "0.7370692663445869",
            ),
            ("anthropic-ratelimit-unified-7d_oi-status", "rejected"),
            ("anthropic-ratelimit-unified-7d_oi-reset", "1764615700"),
            ("anthropic-ratelimit-unified-7d_oi-utilization", "1.0"),
            (
                "anthropic-ratelimit-unified-representative-claim",
                "five_hour",
            ),
        ]);
        let p = parse("claude-opus-5-5", 200, &hs, NOW);
        let ids: Vec<_> = p.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["five_hour", "seven_day", "seven_day_oi"]);
        assert!((p.windows[1].used_fraction - 0.737).abs() < 1e-3);
        assert_eq!(p.windows[0].resets_at_ms, Some(1_764_554_400_000));
        assert_eq!(p.windows[0].window_secs, Some(18_000));
        assert_eq!(p.windows[2].label, "Weekly · oi");
        assert_eq!(
            p.limited_until_ms,
            Some(1_764_615_700_000),
            "a rejected window limits until its reset"
        );
        assert_eq!(p.representative_claim.as_deref(), Some("five_hour"));
    }

    #[test]
    fn anthropic_representative_claim_maps_window_ids() {
        for (raw, expected) in [
            ("five_hour", Some("five_hour")),
            ("5h", Some("five_hour")),
            ("seven_day", Some("seven_day")),
            ("7d", Some("seven_day")),
            ("seven_day_sonnet", Some("seven_day_sonnet")),
            ("7d_opus", Some("seven_day_opus")),
            ("  SEVEN_DAY_OI  ", Some("seven_day_oi")),
            ("", None),
            ("   ", None),
        ] {
            let hs = h(&[("anthropic-ratelimit-unified-representative-claim", raw)]);
            let p = parse("claude-opus-5-5", 200, &hs, NOW);
            assert_eq!(p.representative_claim.as_deref(), expected, "raw={raw:?}");
        }
    }

    #[test]
    fn codex_windows_extra_features_and_credits() {
        let hs = h(&[
            ("x-codex-primary-used-percent", "42.5"),
            ("x-codex-primary-window-minutes", "300"),
            ("x-codex-primary-reset-at", "1793640000"),
            ("x-codex-secondary-used-percent", "80"),
            ("x-codex-secondary-window-minutes", "10080"),
            ("x-codex-secondary-reset-at", "1794000000"),
            ("x-codex-other-primary-used-percent", "5"),
            ("x-codex-other-primary-window-minutes", "60"),
            ("x-codex-other-limit-name", "GPT-6 Pro"),
            ("x-codex-credits-has-credits", "true"),
            ("x-codex-credits-unlimited", "false"),
            ("x-codex-credits-balance", "12.5"),
        ]);
        let p = parse("gpt-6.1-sol", 200, &hs, NOW);
        let got: Vec<_> = p
            .windows
            .iter()
            .map(|w| (w.id.as_str(), w.label.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("primary", "5-hour"),
                ("secondary", "Weekly"),
                ("codex-other:primary", "GPT-6 Pro · 1-hour")
            ]
        );
        assert!((p.windows[0].used_fraction - 0.425).abs() < 1e-9);
        assert_eq!(p.windows[1].resets_at_ms, Some(1_794_000_000_000));
        assert_eq!(p.windows[1].window_secs, Some(604_800));
        let b = p.balance.expect("credits");
        assert_eq!((b.label.as_str(), b.remaining), ("Credits", Some(12.5)));
    }

    #[test]
    fn generic_x_ratelimit_durations_and_project_tokens() {
        let hs = h(&[
            ("x-ratelimit-limit-requests", "60"),
            ("x-ratelimit-remaining-requests", "59"),
            ("x-ratelimit-reset-requests", "1s"),
            ("x-ratelimit-limit-tokens", "150000"),
            ("x-ratelimit-remaining-tokens", "149984"),
            ("x-ratelimit-reset-tokens", "6m0s"),
            ("x-ratelimit-limit-project-tokens", "60000"),
            ("x-ratelimit-remaining-project-tokens", "57000"),
            ("x-ratelimit-reset-project-tokens", "20ms"),
        ]);
        let p = parse("openai/gpt-4o-2024-08-06", 200, &hs, NOW);
        let got: Vec<_> = p
            .rates
            .iter()
            .map(|r| (r.id.as_str(), r.remaining, r.resets_at_ms.map(|t| t - NOW)))
            .collect();
        assert_eq!(
            got,
            [
                ("requests", 59, Some(1_000)),
                ("tokens", 149_984, Some(360_000)),
                ("project_tokens", 57_000, Some(20))
            ]
        );
        assert_eq!(p.rates[0].scope.as_deref(), Some("gpt-4o"));
    }

    #[test]
    fn go_durations() {
        assert_eq!(go_duration_ms("6m0s"), Some(360_000));
        assert_eq!(go_duration_ms("1.5s"), Some(1_500));
        assert_eq!(go_duration_ms("20ms"), Some(20));
        assert_eq!(go_duration_ms("2m59.56s"), Some(179_560));
        assert_eq!(go_duration_ms("1h"), Some(3_600_000));
        assert_eq!(go_duration_ms("soon"), None);
        assert_eq!(go_duration_ms("5x"), None);
    }

    #[test]
    fn model_groups() {
        assert_eq!(model_group("claude-haiku-5-5"), "claude-haiku");
        assert_eq!(model_group("anthropic/claude-opus-5-5"), "claude-opus");
        assert_eq!(model_group("claude-3-5-haiku-20241022"), "claude-haiku");
        assert_eq!(model_group("claude-haiku-4-5-20251001"), "claude-haiku");
        assert_eq!(model_group("gpt-6.1-sol:high"), "gpt-6.1-sol");
        assert_eq!(model_group("openai/gpt-4o-2024-08-06"), "gpt-4o");
        assert_eq!(model_group("llama-3.3-70b"), "llama-3.3-70b");
    }

    #[test]
    fn empty_headers_parse_to_nothing() {
        assert!(parse("m", 200, &h(&[("date", "x"), ("server", "cf")]), NOW).is_empty());
    }

    /// Review 160-LIM #1: absurd server numbers saturate instead of
    /// overflowing (a debug panic inside genai's `poll_next` kills the call).
    #[test]
    fn absurd_numbers_saturate_without_panicking() {
        let far = |p: Parsed| p.limited_until_ms.unwrap();
        for (name, value) in [
            ("retry-after-ms", "inf"),
            ("retry-after-ms", "1e300"),
            ("retry-after", "1e30"),
        ] {
            let p = parse("m", 429, &h(&[(name, value)]), NOW);
            assert_eq!(far(p), u64::MAX, "{name}: {value}");
        }
        let p = parse(
            "m",
            200,
            &h(&[
                ("x-ratelimit-limit-requests", "10"),
                ("x-ratelimit-remaining-requests", "1"),
                ("x-ratelimit-reset-requests", "99999999999999999999h"),
                ("x-ratelimit-limit-tokens", "10"),
                ("x-ratelimit-remaining-tokens", "1"),
                ("x-ratelimit-reset-tokens", "999999999"),
                ("x-codex-primary-used-percent", "10"),
                ("x-codex-primary-window-minutes", "18446744073709551615"),
            ]),
            u64::MAX - 1,
        );
        assert!(
            p.rates.iter().all(|r| r.resets_at_ms == Some(u64::MAX)),
            "{p:?}"
        );
        assert_eq!(p.windows[0].window_secs, Some(u64::MAX));
    }

    /// `resets in 3h 12m` and the other relative / absolute reset phrases.
    #[test]
    fn parse_text_reset_resets_in_3h_12m_and_try_again_at() {
        let msg = "429 OpenCode Go usage limit reached (5-hour, resets in 3h 12m)";
        assert_eq!(
            parse_text_reset_ms(msg, NOW),
            Some(NOW + (3 * 3600 + 12 * 60) * 1000)
        );
        assert_eq!(
            parse_text_reset_ms("usage limit resets in 45m", NOW),
            Some(NOW + 45 * 60 * 1000)
        );
        assert_eq!(
            parse_text_reset_ms("quota resets in 1h 2m 5s", NOW),
            Some(NOW + (3600 + 120 + 5) * 1000)
        );
        assert_eq!(
            parse_text_reset_ms("try again in 2 hours and 15 minutes", NOW),
            Some(NOW + (2 * 3600 + 15 * 60) * 1000)
        );
        assert_eq!(
            parse_text_reset_ms("429 quota exceeded, try again at 2026-11-02T17:36:30Z", NOW),
            Some(1_793_640_990_000)
        );
        assert_eq!(
            parse_text_reset_ms(
                "429 usage limit, try again at Mon, 02 Nov 2026 17:36:30 GMT",
                NOW
            ),
            Some(1_793_640_990_000)
        );
        // NOW is 2026-11-02T14:24:30Z -> "resets 4pm (UTC)" = 2026-11-02T16:00:00Z.
        assert_eq!(
            parse_text_reset_ms("Claude AI usage limit reached · resets 4pm (UTC)", NOW),
            Some(1_793_635_200_000)
        );
    }

    /// `retry-after: <seconds>` as a header value, embedded in text, and via `parse`.
    #[test]
    fn parse_retry_after_seconds() {
        assert_eq!(retry_after_ms("30", NOW), Some(NOW + 30_000));
        assert_eq!(retry_after_ms("12.5", NOW), Some(NOW + 12_500));
        assert_eq!(
            parse_text_retry_after_ms("429 Too Many Requests (retry-after: 30)", NOW),
            Some(NOW + 30_000)
        );
        let parsed = parse("m", 429, &h(&[("retry-after", "30")]), NOW);
        assert_eq!(parsed.limited_until_ms, Some(NOW + 30_000));
        assert_eq!(parsed.explicit_until_ms, Some(NOW + 30_000));
        // A bare 429 keeps the synthetic 60 s display fallback on `limited_until_ms`
        // while `explicit_until_ms` stays `None`.
        let bare = parse("m", 429, &[], NOW);
        assert_eq!(bare.limited_until_ms, Some(NOW + DEFAULT_429_MS));
        assert_eq!(bare.explicit_until_ms, None);
    }

    /// `retry-after: <HTTP-date>` (IMF-fixdate) as a header value, in text, and via `parse`.
    #[test]
    fn parse_retry_after_http_date() {
        let http_date = "Mon, 02 Nov 2026 14:25:00 GMT"; // NOW + 30 s
        assert_eq!(retry_after_ms(http_date, NOW), Some(NOW + 30_000));
        assert_eq!(
            parse_text_retry_after_ms(&format!("429 retry-after: {http_date}"), NOW),
            Some(NOW + 30_000)
        );
        let parsed = parse("m", 429, &h(&[("retry-after", http_date)]), NOW);
        assert_eq!(parsed.limited_until_ms, Some(NOW + 30_000));
        assert_eq!(parsed.explicit_until_ms, Some(NOW + 30_000));
    }
}
