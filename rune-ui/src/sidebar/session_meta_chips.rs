//! Second-line metadata chips rendered on 2-row `SessionItem`s (project, context mode,
//! relative last-active age, non-default runtime/harness).
//!
//! Ports `crates/desktop/ui/src/components/sidebar/SessionMetaChips.tsx` and
//! `shortModel` from `components/sidebar/harnessGlyph.tsx`.
//! Owned by the `sidebar-item` lane.

use rune::{El, row, text};

use crate::app::State;
use crate::composer_meta::money::{ago, now_ms};
use crate::new_chat::pickers::is_harness_session;
use crate::new_chat::pickers::project_style::{color_for, render_project_glyph};
use crate::sidebar::session_tree::is_session_running;
use crate::theme::{Tok, text_px, weight};
use crate::wire::types::{MemoryMode, SessionSummary};

const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;
const WEEK_MS: u64 = 7 * DAY_MS;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Compact label for a session's context / memory mode (`SessionSummary.memory`).
pub fn context_mode_label(memory: MemoryMode) -> &'static str {
    match memory {
        MemoryMode::Endless => "Fractal",
        MemoryMode::Log => "Log",
        MemoryMode::Epochs => "Epochs",
    }
}

/// Pick the session's last-active ISO timestamp from `SessionSummary` fields.
pub fn last_active_iso_for<'a>(sess: &'a SessionSummary, running: bool) -> Option<&'a str> {
    let non_empty = |s: &'a str| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    };
    let updated = non_empty(&sess.updated_at);
    let finished = sess.finished_at.as_deref().and_then(non_empty);
    let created = non_empty(&sess.created_at);
    if running {
        updated.or(finished).or(created)
    } else {
        finished.or(updated).or(created)
    }
}

/// Parse an RFC-3339 / ISO-8601 timestamp (`YYYY-MM-DD[T| ]HH:MM:SS[.frac][Z|±HH:MM]`)
/// into Unix epoch milliseconds. Returns `None` if unparseable or before 1970.
pub fn parse_iso_ms(iso: &str) -> Option<u64> {
    let s = iso.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let year: i32 = s.get(0..4)?.parse().ok()?;
    if bytes.get(4) != Some(&b'-') {
        return None;
    }
    let month: u32 = s.get(5..7)?.parse().ok()?;
    if bytes.get(7) != Some(&b'-') {
        return None;
    }
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut hour: i64 = 0;
    let mut minute: i64 = 0;
    let mut second: i64 = 0;
    let mut millis: i64 = 0;
    let mut tz_offset_secs: i64 = 0;

    if bytes.len() > 10 {
        let sep = bytes[10];
        if sep != b'T' && sep != b't' && sep != b' ' {
            return None;
        }
        let rest = s.get(11..)?;
        if rest.len() < 5 {
            return None;
        }
        hour = rest.get(0..2)?.parse().ok()?;
        if rest.as_bytes().get(2) != Some(&b':') {
            return None;
        }
        minute = rest.get(3..5)?.parse().ok()?;
        let mut idx = 5;
        if rest.as_bytes().get(idx) == Some(&b':') {
            idx += 1;
            second = rest.get(idx..idx + 2)?.parse().ok()?;
            idx += 2;
        }
        if rest.as_bytes().get(idx) == Some(&b'.') {
            idx += 1;
            let start = idx;
            while idx < rest.len() && rest.as_bytes()[idx].is_ascii_digit() {
                idx += 1;
            }
            let frac = &rest[start..idx];
            if !frac.is_empty() {
                let mut val: i64 = 0;
                for i in 0..3 {
                    let digit = frac
                        .as_bytes()
                        .get(i)
                        .map(|b| (b - b'0') as i64)
                        .unwrap_or(0);
                    val = val * 10 + digit;
                }
                millis = val;
            }
        }
        if idx < rest.len() {
            let tz = &rest[idx..];
            if tz == "Z" || tz == "z" {
                tz_offset_secs = 0;
            } else if let Some(sign) = tz.as_bytes().first().copied()
                && (sign == b'+' || sign == b'-')
            {
                let tz_body = &tz[1..];
                let (th, tm): (i64, i64) = if tz_body.len() >= 5 && tz_body.as_bytes()[2] == b':' {
                    (tz_body[0..2].parse().ok()?, tz_body[3..5].parse().ok()?)
                } else if tz_body.len() >= 4 {
                    (tz_body[0..2].parse().ok()?, tz_body[2..4].parse().ok()?)
                } else if tz_body.len() >= 2 {
                    (tz_body[0..2].parse().ok()?, 0)
                } else {
                    return None;
                };
                let secs = th * 3600 + tm * 60;
                tz_offset_secs = if sign == b'+' { secs } else { -secs };
            }
        }
    }

    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?
        .checked_sub(tz_offset_secs)?;
    if total_secs < 0 {
        return None;
    }
    let total_ms = total_secs.checked_mul(1000)?.checked_add(millis)?;
    u64::try_from(total_ms).ok()
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil algorithm: returns `(year, month 1..=12, day 1..=31)`.
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

/// Compact relative timestamp for sidebar metadata chips:
/// `< 1m` → `"now"`, `< 1h` → `"3m"`, `< 24h` → `"2h"`, `< 7d` → weekday (`"Mon"`),
/// older same year → `"Dec 1"`, older prior year → `"Dec 2025"`.
pub fn format_relative_last_active(ts_ms: u64, now: u64) -> String {
    let diff = now.saturating_sub(ts_ms);
    if diff < MINUTE_MS {
        return "now".to_owned();
    }
    if diff < HOUR_MS {
        return format!("{}m", diff / MINUTE_MS);
    }
    if diff < DAY_MS {
        return format!("{}h", diff / HOUR_MS);
    }

    let offset_ms = crate::sidebar::session_tree::local_utc_offset_ms();
    let local_ts = (ts_ms as i64).saturating_add(offset_ms);
    let local_now = (now as i64).saturating_add(offset_ms);
    let days = local_ts.div_euclid(DAY_MS as i64);
    if diff < WEEK_MS {
        // 1970-01-01 was Thursday (index 4 in Sun=0..Sat=6).
        let weekday = (days + 4).rem_euclid(7) as usize;
        return WEEKDAYS[weekday].to_owned();
    }

    let (year, month, day) = civil_from_days(days);
    let (now_year, _, _) = civil_from_days(local_now.div_euclid(DAY_MS as i64));
    let month_str = MONTHS
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan");
    if year == now_year {
        format!("{month_str} {day}")
    } else {
        format!("{month_str} {year}")
    }
}

/// Port of `shortModel` from `components/sidebar/harnessGlyph.tsx`:
/// no provider path, no date or `-latest` suffix, `claude-` dropped, `5-5`-style versions
/// dotted, `deepseek` → `ds`, lower case.
pub fn short_model(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    let after_slash = match lower.rfind('/') {
        Some(idx) => &lower[idx + 1..],
        None => lower.as_str(),
    };
    let mut s = match after_slash.find('@') {
        Some(idx) => &after_slash[..idx],
        None => after_slash,
    };

    // Strip trailing `-latest`, `-YYYY-MM-DD`, or `-YYYYMMDD`.
    if let Some(stripped) = s.strip_suffix("-latest") {
        s = stripped;
    } else if s.len() > 11 && is_dash_iso_date(&s[s.len() - 11..]) {
        s = &s[..s.len() - 11];
    } else if s.len() > 9 && is_dash_compact_date(&s[s.len() - 9..]) {
        s = &s[..s.len() - 9];
    }

    if let Some(stripped) = s.strip_prefix("claude-") {
        s = stripped;
    }

    let owned = if let Some(rest) = s.strip_prefix("deepseek") {
        format!("ds{rest}")
    } else {
        s.to_owned()
    };

    // Replace `(^|-)(\d+)-(\d)(?=$|-)` with `$1$2.$3`.
    let parts: Vec<&str> = owned.split('-').collect();
    let mut out = String::with_capacity(owned.len());
    let mut i = 0;
    while i < parts.len() {
        if !out.is_empty() {
            out.push('-');
        }
        let cur = parts[i];
        if i + 1 < parts.len()
            && !cur.is_empty()
            && cur.bytes().all(|b| b.is_ascii_digit())
            && parts[i + 1].len() == 1
            && parts[i + 1].as_bytes()[0].is_ascii_digit()
        {
            out.push_str(cur);
            out.push('.');
            out.push_str(parts[i + 1]);
            i += 2;
        } else {
            out.push_str(cur);
            i += 1;
        }
    }
    out
}

fn is_dash_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 11
        && b[0] == b'-'
        && b[1..5].iter().all(u8::is_ascii_digit)
        && b[5] == b'-'
        && b[6..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'-'
        && b[9..11].iter().all(u8::is_ascii_digit)
}

fn is_dash_compact_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 9 && b[0] == b'-' && b[1..9].iter().all(u8::is_ascii_digit)
}

/// Non-default runtime chip label + tooltip (`nonDefaultRuntimeChip` in `SessionMetaChips.tsx`):
/// external ACP harness sessions show their harness name; native sessions show their shortened
/// model only when the engine's `default_model` is known and differs.
fn non_default_runtime_chip(
    agent: Option<&str>,
    model: &str,
    harness_model: Option<&str>,
    default_model: Option<&str>,
) -> Option<(String, String)> {
    if is_harness_session(agent) {
        let harness = agent?.trim();
        if harness.is_empty() {
            return None;
        }
        let title = match harness_model.map(str::trim).filter(|m| !m.is_empty()) {
            Some(hm) => format!("{harness} · {hm}"),
            None => harness.to_owned(),
        };
        return Some((harness.to_owned(), title));
    }
    let m = model.trim();
    let def = default_model.map(str::trim).filter(|d| !d.is_empty())?;
    if m.is_empty() || m == def {
        return None;
    }
    let short = short_model(m);
    let label = if short.is_empty() {
        m.to_owned()
    } else {
        short
    };
    Some((label, m.to_owned()))
}

/// Base styling for each `h-[18px]` metadata chip (`META_CHIP` in `SessionMetaChips.tsx`).
fn meta_chip_box(t: Tok) -> El {
    row()
        .h(18.0)
        .items_center()
        .gap(4.0)
        .px(6.0)
        .radius(4.0)
        .border(1.0, t.border_subtle)
        .fill(t.background.alpha(0.5))
}

/// Render the `h-[18px]` metadata chip strip beneath a 2-row session title.
/// Returns `None` when no chips apply.
pub fn session_meta_chips(
    s: &State,
    t: Tok,
    sess: &SessionSummary,
    hide_project: bool,
) -> Option<El> {
    let chip_style = text_px(10.0, 14.0, weight::NORMAL);
    let chip_tnum_style = chip_style.clone().features("'tnum' 1");

    let mut strip = row().w_full().min_w(0.0).items_center().gap(4.0).clip_x();
    let mut count = 0usize;

    // 1. Project chip (hidden when the row is already nested beneath its project header).
    if !hide_project
        && let Some(project) = sess
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
    {
        let style = s.pickers.project_styles.get(project);
        let icon_name = style.and_then(|st| st.icon.as_deref());
        let icon_color = color_for(style.and_then(|st| st.color.as_deref()), &t);
        let project_chip = meta_chip_box(t)
            .min_w(0.0)
            .shrink()
            .help(project)
            .child(render_project_glyph(icon_name, 10.0, icon_color))
            .child(
                text(project)
                    .font(chip_style.clone())
                    .color(t.fg_tertiary)
                    .min_w(0.0)
                    .shrink()
                    .truncate(),
            );
        strip = strip.child(project_chip);
        count += 1;
    }

    // 2. Context mode chip (`Epochs` / `Fractal` / `Log`).
    let context_label = context_mode_label(sess.memory);
    let context_chip = meta_chip_box(t)
        .help(format!("Context mode: {context_label}"))
        .child(
            text(context_label)
                .font(chip_style.clone())
                .color(t.fg_tertiary),
        );
    strip = strip.child(context_chip);
    count += 1;

    // 3. Relative last-active age chip (`tabular-nums`).
    let running = is_session_running(sess, &s.sidebar.store.activities, &s.sidebar.store.pending);
    let now = if s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        now_ms()
    };
    if let Some(iso) = last_active_iso_for(sess, running)
        && let Some(ts_ms) = parse_iso_ms(iso)
    {
        let rel = format_relative_last_active(ts_ms, now);
        if !rel.is_empty() {
            let tip = ago(ts_ms, now);
            let age_chip = meta_chip_box(t)
                .help(tip)
                .child(text(rel).font(chip_tnum_style).color(t.fg_tertiary));
            strip = strip.child(age_chip);
            count += 1;
        }
    }

    // 4. Non-default runtime chip (external harness or non-default model).
    if let Some((label, title)) = non_default_runtime_chip(
        sess.agent.as_deref(),
        &sess.model,
        sess.harness_model.as_deref(),
        s.meta.default_model.as_deref(),
    ) {
        let runtime_chip = meta_chip_box(t)
            .min_w(0.0)
            .shrink()
            .help(title)
            .child(
                text(label)
                    .font(chip_style)
                    .color(t.fg_tertiary)
                    .min_w(0.0)
                    .shrink()
                    .truncate(),
            );
        strip = strip.child(runtime_chip);
        count += 1;
    }

    if count == 0 { None } else { Some(strip) }
}
