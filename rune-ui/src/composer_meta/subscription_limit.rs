//! Port of `crates/desktop/ui/src/components/chat/subscription-limit.ts` and
//! `subscriptionProviders` from `crates/desktop/ui/src/lib/onboarding/subscription-value.ts`.

use std::collections::HashSet;

use crate::wire::types::{
    AgentProviderInfo, LimitStatus, LoginInfo, ModelInfo, ProviderLimits, UsageLimits, UsageWindow,
};

use super::money::{CostGlance, ago, when};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LimitTone {
    Ok,
    Warn,
    Limited,
}

impl LimitTone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Limited => "limited",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LimitDisplayMode {
    Used,
    Remaining,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaceTone {
    Muted,
    Amber,
    Red,
}

impl PaceTone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Muted => "muted",
            Self::Amber => "amber",
            Self::Red => "red",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LimitPace {
    /// Clamped used fraction, 0..=1.
    pub used: f64,
    /// Clamped elapsed fraction of the reset window, 0..=1.
    pub elapsed: f64,
    /// Colour tone derived from usage vs elapsed pace.
    pub tone: PaceTone,
    /// Compact percentage label shown beside the bar, e.g. `60%`.
    pub pct_text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LimitGlance {
    pub text: String,
    pub tone: LimitTone,
    pub title: String,
    pub aria_label: String,
    pub window_id: String,
    pub row_id: String,
    /// Present when the binding window has a known duration and future reset time; renders the pace bar.
    pub pace: Option<LimitPace>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgyBucket {
    Gemini,
    ClaudeGpt,
}

/// True when `agent` names an Antigravity (`agy`) harness, local or on a mesh node (`agy@P50`).
pub fn is_agy_harness(agent: Option<&str>) -> bool {
    let Some(agent) = agent else {
        return false;
    };
    let base = agent
        .trim()
        .split('@')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base == "agy"
        || base == "antigravity"
        || base.starts_with("agy-")
        || base.starts_with("agy_")
        || base.starts_with("antigravity-")
        || base.starts_with("antigravity_")
}

/// Which `agy` quota pool `model_id` draws from: Gemini models vs Claude & GPT models.
pub fn agy_bucket_of_model(model_id: Option<&str>) -> Option<AgyBucket> {
    let model_id = model_id?;
    let slug = match model_id.find('/') {
        Some(i) => &model_id[i + 1..],
        None => model_id,
    }
    .trim()
    .to_ascii_lowercase();
    if slug.is_empty() {
        return None;
    }
    if slug.contains("gemini") || slug.contains("orchestrator") {
        return Some(AgyBucket::Gemini);
    }
    if slug.contains("claude")
        || slug.contains("opus")
        || slug.contains("sonnet")
        || slug.contains("haiku")
        || slug.contains("gpt")
        || has_o_series_token(&slug)
    {
        return Some(AgyBucket::ClaudeGpt);
    }
    None
}

fn has_o_series_token(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'o' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'1' | b'3' | b'4') {
            let before_ok = i == 0 || matches!(bytes[i - 1], b'-' | b'_' | b'/');
            let after_ok = i + 2 == bytes.len() || matches!(bytes[i + 2], b'-' | b'_' | b'/');
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

/// Which `agy` quota pool a `UsageWindow` belongs to (`gemini:*` vs `claude_gpt:*`).
pub fn agy_bucket_of_window(w: &UsageWindow) -> Option<AgyBucket> {
    if w.id.starts_with("gemini:") {
        return Some(AgyBucket::Gemini);
    }
    if w.id.starts_with("claude_gpt:") {
        return Some(AgyBucket::ClaudeGpt);
    }
    let lower = w.label.to_ascii_lowercase();
    if lower.contains("gemini") {
        return Some(AgyBucket::Gemini);
    }
    if lower.contains("claude") || lower.contains("gpt") {
        return Some(AgyBucket::ClaudeGpt);
    }
    None
}

fn claude_family_of(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    for fam in ["opus", "sonnet", "haiku"] {
        let mut start = 0;
        while let Some(rel) = lower[start..].find(fam) {
            let idx = start + rel;
            let end = idx + fam.len();
            let before_ok = idx == 0 || !lower.as_bytes()[idx - 1].is_ascii_alphabetic();
            let after_ok = end == lower.len() || !lower.as_bytes()[end].is_ascii_alphabetic();
            if before_ok && after_ok {
                return Some(fam);
            }
            start = idx + 1;
        }
    }
    None
}

fn norm_slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn window_matches_model(w: &UsageWindow, model_id: Option<&str>) -> bool {
    let Some(model_id) = model_id else {
        return true;
    };
    if let Some(win_agy) = agy_bucket_of_window(w) {
        if let Some(model_agy) = agy_bucket_of_model(Some(model_id)) {
            if win_agy != model_agy {
                return false;
            }
        }
        return true;
    }
    if let Some(win_claude) = claude_family_of(&w.id).or_else(|| claude_family_of(&w.label)) {
        if let Some(session_claude) = claude_family_of(model_id) {
            if win_claude != session_claude {
                return false;
            }
        }
    }
    if w.id.ends_with(":primary") || w.id.ends_with(":secondary") {
        if let Some(prefix) = w.label.split(" · ").next().map(str::trim) {
            if !prefix.is_empty() {
                let slug = match model_id.find('/') {
                    Some(i) => &model_id[i + 1..],
                    None => model_id,
                };
                let norm_feature = norm_slug(prefix);
                let norm_model = norm_slug(slug);
                if !norm_feature.is_empty()
                    && !norm_model.is_empty()
                    && !norm_model.contains(&norm_feature)
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Effective window reading at `now_ms`: a passed reset reads as unused (0).
pub fn effective_window(w: &UsageWindow, now_ms: u64) -> UsageWindow {
    if w.resets_at_ms.is_some_and(|r| r <= now_ms) {
        let mut copy = w.clone();
        copy.used_fraction = 0.0;
        copy
    } else {
        w.clone()
    }
}

/// Pick the single most relevant subscription window for `model_id` at `now_ms`.
pub fn pick_relevant_window(
    row: &ProviderLimits,
    model_id: Option<&str>,
    now_ms: u64,
) -> Option<UsageWindow> {
    let candidates: Vec<UsageWindow> = row
        .windows
        .iter()
        .filter(|w| window_matches_model(w, model_id))
        .map(|w| effective_window(w, now_ms))
        .collect();
    if candidates.is_empty() {
        return None;
    }

    if let Some(claim) = row.representative_claim.as_deref().map(str::trim) {
        if !claim.is_empty() {
            if let Some(claimed) = candidates.iter().find(|w| w.id == claim) {
                return Some(claimed.clone());
            }
        }
    }

    let exhausted: Vec<&UsageWindow> = candidates
        .iter()
        .filter(|w| w.used_fraction >= 1.0)
        .collect();
    if !exhausted.is_empty() {
        let mut best = exhausted[0];
        for &w in &exhausted[1..] {
            let a = best.resets_at_ms.map_or(-1i128, i128::from);
            let b = w.resets_at_ms.map_or(-1i128, i128::from);
            if b != a {
                if b > a {
                    best = w;
                }
            } else if w.used_fraction != best.used_fraction {
                if w.used_fraction > best.used_fraction {
                    best = w;
                }
            } else if w.window_secs.unwrap_or(u64::MAX) < best.window_secs.unwrap_or(u64::MAX) {
                best = w;
            }
        }
        return Some(best.clone());
    }

    let mut best = &candidates[0];
    for w in &candidates[1..] {
        if w.used_fraction != best.used_fraction {
            if w.used_fraction > best.used_fraction {
                best = w;
            }
        } else if w.window_secs.unwrap_or(u64::MAX) < best.window_secs.unwrap_or(u64::MAX) {
            best = w;
        }
    }
    Some(best.clone())
}

fn find_number_with_unit(tag: &str, units: &[&str]) -> Option<u64> {
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num: u64 = tag[start..i].parse().ok()?;
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_whitespace() || bytes[j] == b'-') {
                j += 1;
            }
            for unit in units {
                if tag[j..].starts_with(unit) {
                    let after = j + unit.len();
                    if after == bytes.len() || !bytes[after].is_ascii_alphanumeric() {
                        if num > 0 {
                            return Some(num);
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn contains_word(tag: &str, word: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = tag[start..].find(word) {
        let idx = start + rel;
        let end = idx + word.len();
        let before_ok = idx == 0 || !tag.as_bytes()[idx - 1].is_ascii_alphanumeric();
        let after_ok = end == tag.len() || !tag.as_bytes()[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Resolve window duration in seconds from wire `window_secs`, else derive from kind/label.
pub fn resolve_window_secs(w: &UsageWindow) -> Option<u64> {
    if let Some(secs) = w.window_secs {
        if secs > 0 {
            return Some(secs);
        }
    }
    let tag = format!("{} {}", w.id, w.label).to_ascii_lowercase();
    if let Some(n) = find_number_with_unit(&tag, &["days", "day", "d"]) {
        return Some(n * 86_400);
    }
    if let Some(n) = find_number_with_unit(&tag, &["hours", "hour", "hrs", "hr", "h"]) {
        return Some(n * 3_600);
    }
    if let Some(n) = find_number_with_unit(&tag, &["minutes", "minute", "mins", "min", "m"]) {
        return Some(n * 60);
    }
    if tag.contains("five_hour") || tag.contains("five-hour") || tag.contains("five hour") {
        return Some(18_000);
    }
    if tag.contains("seven_day")
        || tag.contains("seven-day")
        || tag.contains("seven day")
        || contains_word(&tag, "week")
        || contains_word(&tag, "weekly")
    {
        return Some(604_800);
    }
    if contains_word(&tag, "daily") {
        return Some(86_400);
    }
    if tag.contains("thirty_day")
        || tag.contains("thirty-day")
        || contains_word(&tag, "month")
        || contains_word(&tag, "monthly")
    {
        return Some(30 * 86_400);
    }
    None
}

/// Elapsed fraction of `w` at `now_ms`: `1 - (resets_at_ms - now) / window_length`, clamped to `[0, 1]`.
pub fn window_elapsed_fraction(w: &UsageWindow, now_ms: u64) -> Option<f64> {
    let window_secs = resolve_window_secs(w)?;
    if window_secs == 0 {
        return None;
    }
    let resets_at = w.resets_at_ms?;
    if resets_at <= now_ms {
        return None;
    }
    let raw = 1.0 - ((resets_at - now_ms) as f64) / ((window_secs as f64) * 1000.0);
    Some(raw.clamp(0.0, 1.0))
}

const PACE_EPS: f64 = 1e-9;

/// Pace colour for usage vs elapsed fraction.
pub fn pace_tone(
    used_fraction: f64,
    elapsed_fraction: f64,
    status: Option<&LimitStatus>,
) -> PaceTone {
    if used_fraction >= 1.0 || matches!(status, Some(LimitStatus::Limited)) {
        return PaceTone::Red;
    }
    if used_fraction > elapsed_fraction + 0.15 + PACE_EPS {
        return PaceTone::Red;
    }
    if used_fraction > elapsed_fraction + PACE_EPS {
        return PaceTone::Amber;
    }
    PaceTone::Muted
}

/// Human-friendly elapsed position inside a window: `day 4 of 7`, `3h 10m of 5h`, `20m of 45m`.
pub fn format_pace_elapsed(elapsed_fraction: f64, window_secs: u64) -> String {
    let clamped = elapsed_fraction.clamp(0.0, 1.0);
    if window_secs >= 2 * 86_400 {
        let total_days = ((window_secs as f64) / 86_400.0).round() as u64;
        let day = ((clamped * total_days as f64).floor() as u64 + 1).clamp(1, total_days.max(1));
        return format!("day {day} of {total_days}");
    }
    if window_secs >= 3_600 {
        let total_mins = ((window_secs as f64) / 60.0).round() as u64;
        let elapsed_mins = ((clamped * total_mins as f64).round() as u64).min(total_mins);
        let eh = elapsed_mins / 60;
        let em = elapsed_mins % 60;
        let elapsed_str = if eh > 0 {
            if em > 0 {
                format!("{eh}h {em}m")
            } else {
                format!("{eh}h")
            }
        } else {
            format!("{em}m")
        };
        let th = total_mins / 60;
        let tm = total_mins % 60;
        let total_str = if tm > 0 {
            format!("{th}h {tm}m")
        } else {
            format!("{th}h")
        };
        return format!("{elapsed_str} of {total_str}");
    }
    let total_mins = (((window_secs as f64) / 60.0).round() as u64).max(1);
    let elapsed_mins = ((clamped * total_mins as f64).round() as u64).min(total_mins);
    format!("{elapsed_mins}m of {total_mins}m")
}

/// Compact span label derived from `window_secs` (`5h`, `7d`, `30d`), with fallback for null `window_secs`.
pub fn window_short_label(w: &UsageWindow) -> String {
    if let Some(secs) = w.window_secs {
        if secs > 0 {
            if secs % 86_400 == 0 {
                return format!("{}d", secs / 86_400);
            }
            if secs >= 86_400 {
                return format!("{}d", ((secs as f64) / 86_400.0).round() as u64);
            }
            if secs % 3_600 == 0 {
                return format!("{}h", secs / 3_600);
            }
            if secs >= 3_600 {
                return format!("{}h", ((secs as f64) / 3_600.0).round() as u64);
            }
            return format!("{}m", ((secs as f64) / 60.0).ceil().max(1.0) as u64);
        }
    }
    let tag = format!("{} {}", w.id, w.label).to_ascii_lowercase();
    if tag.contains("month") {
        return "30d".to_owned();
    }
    if tag.contains("week") || tag.contains("7d") || tag.contains("seven_day") {
        return "7d".to_owned();
    }
    if tag.contains("5h") || tag.contains("5-hour") || tag.contains("five_hour") {
        return "5h".to_owned();
    }
    if tag.contains("day") || tag.contains("daily") || tag.contains("1d") {
        return "1d".to_owned();
    }
    w.label.clone()
}

/// Single-window tooltip line: e.g. `Weekly limit · 60% used · day 4 of 7 · resets Mon 09:00`.
pub fn format_pace_tooltip(w: &UsageWindow, now_ms: u64, mode: LimitDisplayMode) -> String {
    let eff = effective_window(w, now_ms);
    let raw_label = if eff.label.trim().is_empty() {
        window_short_label(&eff)
    } else {
        eff.label.trim().to_owned()
    };
    let name = if raw_label.to_ascii_lowercase().ends_with("limit") {
        raw_label
    } else {
        format!("{raw_label} limit")
    };
    let pct = (eff.used_fraction.max(0.0) * 100.0).round() as u64;
    let mut parts = vec![name, format!("{pct}% used")];
    if let (Some(elapsed), Some(window_secs)) =
        (window_elapsed_fraction(&eff, now_ms), resolve_window_secs(&eff))
    {
        parts.push(format_pace_elapsed(elapsed, window_secs));
    }
    if let Some(resets) = eff.resets_at_ms {
        if resets > now_ms {
            parts.push(format!("resets {}", when(resets, now_ms)));
        }
    } else if mode == LimitDisplayMode::Remaining && eff.used_fraction == 0.0 {
        parts.push("unused".to_owned());
    }
    parts.join(" · ")
}

/// Compute pace bar reading for `w` at `now_ms`, or `None` when the period or future reset is unknown.
pub fn resolve_window_pace(
    w: &UsageWindow,
    now_ms: u64,
    status: Option<&LimitStatus>,
) -> Option<LimitPace> {
    let eff = effective_window(w, now_ms);
    let elapsed = window_elapsed_fraction(&eff, now_ms)?;
    let used = eff.used_fraction.clamp(0.0, 1.0);
    let pct = (eff.used_fraction.max(0.0) * 100.0).round() as u64;
    Some(LimitPace {
        used,
        elapsed,
        tone: pace_tone(eff.used_fraction, elapsed, status),
        pct_text: format!("{pct}%"),
    })
}

/// Visual tone for the glance: limited at >=100% or status limited, warn at >=80% or status warn, else ok.
pub fn limit_tone(used_fraction: f64, status: Option<&LimitStatus>) -> LimitTone {
    if used_fraction >= 1.0 || matches!(status, Some(LimitStatus::Limited)) {
        LimitTone::Limited
    } else if used_fraction >= 0.8 || matches!(status, Some(LimitStatus::Warn)) {
        LimitTone::Warn
    } else {
        LimitTone::Ok
    }
}

/// Format one window for the composer strip: e.g. `5h 42% · 14:20`, `7d 77% left · Mon 10:34`.
pub fn format_limit_glance(
    w: &UsageWindow,
    now_ms: u64,
    status: Option<&LimitStatus>,
    mode: LimitDisplayMode,
) -> String {
    let eff = effective_window(w, now_ms);
    let label = window_short_label(&eff);
    let limited = limit_tone(eff.used_fraction, status) == LimitTone::Limited;
    let head = if limited {
        format!("{label} limited")
    } else if mode == LimitDisplayMode::Remaining {
        let rem = ((1.0 - eff.used_fraction) * 100.0).clamp(0.0, 100.0).round() as u64;
        format!("{label} {rem}% left")
    } else {
        let used = (eff.used_fraction.max(0.0) * 100.0).round() as u64;
        format!("{label} {used}%")
    };
    match eff.resets_at_ms.filter(|&r| r > now_ms) {
        Some(r) => format!("{head} · {}", when(r, now_ms)),
        None => head,
    }
}

/// Tooltip listing every window of `row` with pace info and reset time, plus cached age and estimated cost.
pub fn format_limit_title(
    row: &ProviderLimits,
    now_ms: u64,
    cost: Option<&CostGlance>,
    mode: LimitDisplayMode,
    primary_window_id: Option<&str>,
) -> String {
    let ordered: Vec<&UsageWindow> = match primary_window_id {
        Some(pid) => row
            .windows
            .iter()
            .filter(|w| w.id == pid)
            .chain(row.windows.iter().filter(|w| w.id != pid))
            .collect(),
        None => row.windows.iter().collect(),
    };
    let mut lines: Vec<String> = ordered
        .into_iter()
        .map(|w| format_pace_tooltip(w, now_ms, mode))
        .collect();
    if mode == LimitDisplayMode::Remaining {
        if let Some(obs) = row.observed_at_ms {
            lines.push(format!("Updated {}", ago(obs, now_ms)));
        }
    }
    if let Some(c) = cost {
        lines.push(format!("Estimated cost: {}", c.exact));
    }
    lines.join("\n")
}

/// Resolve the provider id for `model_id` from the catalog, falling back to its `provider/` prefix.
pub fn resolve_model_provider(model_id: Option<&str>, models: &[ModelInfo]) -> Option<String> {
    let model_id = model_id?;
    if let Some(found) = models.iter().find(|m| m.id == model_id) {
        if !found.provider.is_empty() {
            return Some(found.provider.clone());
        }
    }
    let slash = model_id.find('/')?;
    if slash > 0 {
        Some(model_id[..slash].to_owned())
    } else {
        None
    }
}

/// The providers whose usage a subscription pays for: logged in with no API key of their own.
pub fn subscription_providers<'a>(
    logins: &'a [LoginInfo],
    providers: &[AgentProviderInfo],
) -> Vec<&'a LoginInfo> {
    let keyed: HashSet<&str> = providers
        .iter()
        .filter(|p| p.has_key)
        .map(|p| p.name.as_str())
        .collect();
    logins
        .iter()
        .filter(|l| l.logged_in && !keyed.contains(l.name.as_str()))
        .collect()
}

/// Resolve the `LimitsHub` row id for a subscription-routed provider.
pub fn subscription_limit_row_id(
    provider: Option<&str>,
    logins: &[LoginInfo],
    providers: &[AgentProviderInfo],
) -> Option<String> {
    let provider = provider?;
    if provider == "opencode-go" {
        return Some("opencode-go:api_key".to_owned());
    }
    subscription_providers(logins, providers)
        .iter()
        .any(|l| l.name == provider)
        .then(|| format!("{provider}:oauth"))
}

/// Resolve the composer's subscription limit glance, or `None` to fall back to the session price.
#[allow(clippy::too_many_arguments)]
pub fn resolve_subscription_limit(
    agent: Option<&str>,
    model_id: Option<&str>,
    models: &[ModelInfo],
    logins: &[LoginInfo],
    providers: &[AgentProviderInfo],
    limits: Option<&UsageLimits>,
    now_ms: u64,
    cost: Option<&CostGlance>,
) -> Option<LimitGlance> {
    let limits = limits?;
    if is_agy_harness(agent) {
        let row = limits
            .providers
            .iter()
            .find(|r| r.id == "agy:cli" || r.provider == "agy")?;
        let win = pick_relevant_window(row, model_id, now_ms)?;
        let tone = limit_tone(win.used_fraction, None);
        let text = format_limit_glance(&win, now_ms, None, LimitDisplayMode::Remaining);
        let pace = resolve_window_pace(&win, now_ms, None);
        let title = format_limit_title(
            row,
            now_ms,
            cost,
            LimitDisplayMode::Remaining,
            Some(&win.id),
        );
        let bucket_label = match agy_bucket_of_window(&win) {
            Some(AgyBucket::Gemini) => Some("Gemini"),
            Some(AgyBucket::ClaudeGpt) => Some("Claude & GPT"),
            None => None,
        };
        let aria_label = if pace.is_some() {
            format!(
                "{} · {}",
                row.label,
                format_pace_tooltip(&win, now_ms, LimitDisplayMode::Remaining)
            )
        } else if let Some(b) = bucket_label {
            format!("{} · {b} usage limit {text}", row.label)
        } else {
            format!("{} usage limit {text}", row.label)
        };
        return Some(LimitGlance {
            text,
            tone,
            title,
            aria_label,
            window_id: win.id,
            row_id: row.id.clone(),
            pace,
        });
    }

    let provider = resolve_model_provider(model_id, models);
    let row_id = subscription_limit_row_id(provider.as_deref(), logins, providers)?;
    let row = limits.providers.iter().find(|r| r.id == row_id)?;
    let win = pick_relevant_window(row, model_id, now_ms)?;
    let tone = limit_tone(win.used_fraction, Some(&row.status));
    let text = format_limit_glance(&win, now_ms, Some(&row.status), LimitDisplayMode::Used);
    let pace = resolve_window_pace(&win, now_ms, Some(&row.status));
    let title = format_limit_title(row, now_ms, cost, LimitDisplayMode::Used, Some(&win.id));
    let aria_label = if pace.is_some() {
        format!(
            "{} · {}",
            row.label,
            format_pace_tooltip(&win, now_ms, LimitDisplayMode::Used)
        )
    } else {
        format!("{} usage limit {text}", row.label)
    };
    Some(LimitGlance {
        text,
        tone,
        title,
        aria_label,
        window_id: win.id,
        row_id: row.id.clone(),
        pace,
    })
}
