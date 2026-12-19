//! Human-readable tool summaries, edit diff builder, time/gap formatting, job tail helpers,
//! and injected harness tag parsers.
//! Lane: `session-store`.
//! React source: `crates/desktop/ui/src/lib/{describe,editDiff,diff,injected,time,recency,jobTail}.ts`.

#![allow(dead_code, unused_variables)]

use serde_json::Value;

use crate::session::{Entry, EntryKind};

// ---------------------------------------------------------------------------
// Time, gap labels, and recency (`lib/time.ts`, `lib/recency.ts`)
// ---------------------------------------------------------------------------

/// Minimum gap between adjacent entries that produces a `Row::Gap` divider.
/// Matches `GAP_MS = 3_600_000` (60 min) in `crates/desktop/ui/src/lib/time.ts`.
pub const GAP_MS: u64 = 60 * 60 * 1_000;

const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;

/// Decomposed civil date/time (days-from-civil / civil-from-days, Hinnant).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CivilDateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
}

impl CivilDateTime {
    pub fn from_unix_ms(ms: u64) -> Self {
        Self::from_unix_ms_with_offset(ms, 0)
    }

    pub fn from_unix_ms_local(ms: u64) -> Self {
        let offset_ms = crate::sidebar::session_tree::local_utc_offset_ms();
        Self::from_unix_ms_with_offset(ms, offset_ms)
    }

    fn from_unix_ms_with_offset(ms: u64, offset_ms: i64) -> Self {
        let shifted = (ms as i64).saturating_add(offset_ms);
        let total_secs = shifted.div_euclid(1_000);
        let millis = shifted.rem_euclid(1_000) as u32;
        let days = total_secs.div_euclid(86_400);
        let sod = total_secs.rem_euclid(86_400) as u32;
        let hour = sod / 3_600;
        let minute = (sod % 3_600) / 60;
        let second = sod % 60;
        let (year, month, day) = civil_from_days(days);
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            millis,
        }
    }

    pub fn hhmm(self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    pub fn month_short(self) -> &'static str {
        match self.month {
            1 => "Jan",
            2 => "Feb",
            3 => "Mar",
            4 => "Apr",
            5 => "May",
            6 => "Jun",
            7 => "Jul",
            8 => "Aug",
            9 => "Sep",
            10 => "Oct",
            11 => "Nov",
            12 => "Dec",
            _ => "Jan",
        }
    }

    pub fn same_day(self, other: Self) -> bool {
        self.year == other.year && self.month == other.month && self.day == other.day
    }

    pub fn is_yesterday_of(self, now: Self) -> bool {
        days_from_civil(now.year, now.month, now.day) - days_from_civil(self.year, self.month, self.day) == 1
    }
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y as i32, m as u32, d as u32)
}

/// Parse an RFC 3339 timestamp (`2026-04-12T15:15:00Z`, `...±HH:MM`, or `... .123Z`) into Unix ms.
pub fn parse_rfc3339_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year: i32 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u32 = s[11..13].parse().ok()?;
    let minute: u32 = s[14..16].parse().ok()?;
    let second: u32 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &s[19..];
    let mut millis: u64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        let frac = &after_dot[..digits_len];
        if !frac.is_empty() {
            let mut val: u64 = 0;
            for i in 0..3 {
                let d = frac.as_bytes().get(i).copied().map(|b| (b - b'0') as u64).unwrap_or(0);
                val = val * 10 + d;
            }
            millis = val;
        }
        rest = &after_dot[digits_len..];
    }
    let tz_offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign: i64 = if rest.starts_with('-') { -1 } else { 1 };
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = if rest.as_bytes()[3] == b':' {
            rest[4..6].parse().ok()?
        } else {
            rest[3..5].parse().ok()?
        };
        sign * (oh * 3_600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400
        + i64::from(hour) * 3_600
        + i64::from(minute) * 60
        + i64::from(second)
        - tz_offset_secs;
    if secs < 0 {
        return None;
    }
    Some((secs as u64) * 1_000 + millis)
}

/// Format an instant for compact badges (`15:15`, `Yesterday · 15:15`, `12 Apr · 15:15`, `12 Apr 2025 · 15:15`).
pub fn format_at_ms(at_ms: u64, now_ms: u64) -> String {
    let dt = CivilDateTime::from_unix_ms_local(at_ms);
    let now = CivilDateTime::from_unix_ms_local(now_ms);
    let hhmm = dt.hhmm();
    if dt.same_day(now) {
        return hhmm;
    }
    if dt.is_yesterday_of(now) {
        return format!("Yesterday · {hhmm}");
    }
    if dt.year == now.year {
        return format!("{} {} · {hhmm}", dt.day, dt.month_short());
    }
    format!("{} {} {} · {hhmm}", dt.day, dt.month_short(), dt.year)
}

/// Format a timestamp string (`lib/time.ts` `formatAt`).
pub fn format_at(at: &str, now_ms: u64) -> String {
    match parse_rfc3339_ms(at) {
        Some(ms) => format_at_ms(ms, now_ms),
        None => at.to_owned(),
    }
}

/// Human gap label between two entries (`lib/time.ts` `gapLabel`).
/// Examples: `"1 h 12 min later · 15:15"`, `"Yesterday · 15:15"`, `"12 Apr · 15:15"`.
pub fn gap_label_ms(prev_ms: u64, next_ms: u64, now_ms: u64) -> Option<String> {
    if next_ms <= prev_ms {
        return None;
    }
    let delta = next_ms - prev_ms;
    if delta < GAP_MS {
        return None;
    }
    let prev_dt = CivilDateTime::from_unix_ms_local(prev_ms);
    let next_dt = CivilDateTime::from_unix_ms_local(next_ms);
    if !prev_dt.same_day(next_dt) {
        return Some(format_at_ms(next_ms, now_ms));
    }
    let mins = (delta / MINUTE_MS).max(1);
    let span = if mins < 60 {
        format!("{mins} min later")
    } else {
        let h = mins / 60;
        let m = mins % 60;
        if m == 0 {
            format!("{h} h later")
        } else {
            format!("{h} h {m} min later")
        }
    };
    Some(format!("{span} · {}", next_dt.hhmm()))
}

/// Format a thinking duration (`lib/time.ts` `fmtThought`).
pub fn fmt_thought(ms: u64) -> String {
    let secs = ms / 1_000;
    if secs < 1 {
        return "<1s".to_owned();
    }
    if secs < 60 {
        return format!("{secs}s");
    }
    let m = secs / 60;
    let s = secs % 60;
    if s == 0 {
        format!("{m}m")
    } else {
        format!("{m}m {s}s")
    }
}

/// Format a human duration in seconds (`lib/injected.ts` `humanSecs`).
pub fn human_secs(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    let m = secs / 60;
    let s = secs % 60;
    if m < 60 {
        return if s == 0 { format!("{m}m") } else { format!("{m}m {s}s") };
    }
    let h = m / 60;
    let rm = m % 60;
    if rm == 0 {
        format!("{h}h")
    } else {
        format!("{h}h {rm}m")
    }
}

/// Parse `<time at="...">body` prefix (`lib/time.ts` `splitTime`).
pub fn split_time(text: &str) -> (Option<String>, &str) {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("<time ") {
        if let Some(close) = rest.find('>') {
            let header = &rest[..close];
            let body = rest[close + 1..].trim_start_matches(['\r', '\n']);
            if let Some(at) = attr_value(header, "at") {
                return (Some(at), body);
            }
        }
    }
    (None, text)
}

/// Recency bucket (`lib/recency.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecencyBucket {
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
}

pub fn recency_bucket(at_ms: u64, now_ms: u64) -> RecencyBucket {
    let dt = CivilDateTime::from_unix_ms(at_ms);
    let now = CivilDateTime::from_unix_ms(now_ms);
    if dt.same_day(now) {
        return RecencyBucket::Today;
    }
    if dt.is_yesterday_of(now) {
        return RecencyBucket::Yesterday;
    }
    let delta_days = days_from_civil(now.year, now.month, now.day) - days_from_civil(dt.year, dt.month, dt.day);
    if (0..=7).contains(&delta_days) {
        RecencyBucket::ThisWeek
    } else {
        RecencyBucket::Earlier
    }
}

// ---------------------------------------------------------------------------
// Job tail helpers (`lib/jobTail.ts`)
// ---------------------------------------------------------------------------

pub const JOB_LINES: usize = 80;

/// Append a streaming chunk to a bounded ring of lines for a running shell job (`lib/jobTail.ts`).
pub fn push_job_chunk(prev: &mut Vec<String>, chunk: &str, max_lines: usize) {
    if chunk.is_empty() {
        return;
    }
    let normalized = chunk.replace("\r\n", "\n");
    let parts: Vec<&str> = normalized.split('\n').collect();
    if prev.is_empty() {
        prev.push(String::new());
    }
    if let Some(first) = parts.first() {
        let applied = apply_cr(prev.last().map(|s| s.as_str()).unwrap_or(""), first);
        if let Some(last) = prev.last_mut() {
            *last = applied;
        }
    }
    for part in parts.iter().skip(1) {
        prev.push(apply_cr("", part));
    }
    let cap = max_lines.max(1);
    if prev.len() > cap {
        let drop_n = prev.len() - cap;
        prev.drain(0..drop_n);
    }
}

fn apply_cr(base: &str, chunk: &str) -> String {
    if let Some(idx) = chunk.rfind('\r') {
        chunk[idx + 1..].to_owned()
    } else {
        let mut s = String::with_capacity(base.len() + chunk.len());
        s.push_str(base);
        s.push_str(chunk);
        s
    }
}

/// Tail lines for compact rendering.
pub fn tail_rows(lines: &[String], limit: usize) -> &[String] {
    if lines.len() <= limit {
        lines
    } else {
        &lines[lines.len() - limit..]
    }
}

// ---------------------------------------------------------------------------
// Tool description & entry preview (`lib/describe.ts`)
// ---------------------------------------------------------------------------

/// Concise one-line summary for a tool call (`lib/describe.ts` `describe`).
/// Frozen seam signature.
pub fn describe_tool(name: &str, input: &Value) -> String {
    let obj = input.as_object();
    let str_field = |k: &str| -> Option<&str> {
        obj.and_then(|m| m.get(k)).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
    };
    let int_field = |k: &str| -> Option<i64> {
        obj.and_then(|m| m.get(k)).and_then(|v| v.as_i64())
    };

    match name {
        "shell" | "run_command" => {
            if let Some(cmd) = str_field("command").or_else(|| str_field("cmd")) {
                return one_line(cmd, 120);
            }
        }
        "start" => {
            let label = str_field("name").or_else(|| str_field("command"));
            if let Some(l) = label {
                return one_line(l, 120);
            }
        }
        "read_file" | "read" | "view_file" => {
            if let Some(p) = str_field("path").or_else(|| str_field("file_path")) {
                let base = short_path(p);
                return match (int_field("offset").or_else(|| int_field("start_line")), int_field("limit").or_else(|| int_field("end_line"))) {
                    (Some(a), Some(b)) => format!("{base} ({a}..{b})"),
                    (Some(a), None) => format!("{base}:{a}"),
                    _ => base,
                };
            }
        }
        "write_file" | "write" | "create_file" => {
            if let Some(p) = str_field("path").or_else(|| str_field("file_path")) {
                return short_path(p);
            }
        }
        "edit_file" | "edit" | "patch_file" | "replace_file_content" | "multi_edit" => {
            if let Some(p) = str_field("path").or_else(|| str_field("file_path")) {
                return short_path(p);
            }
        }
        "delete_file" | "remove_file" => {
            if let Some(p) = str_field("path") {
                return short_path(p);
            }
        }
        "grep" | "search" | "ripgrep" | "code_find" | "code_refs" => {
            if let Some(q) = str_field("pattern").or_else(|| str_field("query")).or_else(|| str_field("symbol")) {
                if let Some(p) = str_field("path") {
                    return format!("{} in {}", one_line(q, 80), short_path(p));
                }
                return one_line(q, 100);
            }
        }
        "glob" | "find_files" | "ls" | "list_dir" => {
            if let Some(p) = str_field("pattern").or_else(|| str_field("path")) {
                return one_line(p, 100);
            }
        }
        "search_web" | "web_search" => {
            if let Some(q) = str_field("query").or_else(|| str_field("q")) {
                return one_line(q, 100);
            }
        }
        "fetch_url" | "read_url" | "scrape_url" | "crawl" | "map_site" | "browser_open" | "page_preview" => {
            if let Some(u) = str_field("url") {
                return one_line(u, 100);
            }
        }
        "browser_click" | "browser_type" | "browser_fill" | "browser_select" | "browser_show_element" => {
            if let Some(sel) = str_field("selector").or_else(|| str_field("text")).or_else(|| str_field("ref")) {
                return one_line(sel, 100);
            }
        }
        "python" | "theuth_python" | "exec_python" | "cell" => {
            if let Some(code) = str_field("code").or_else(|| str_field("source")) {
                return first_meaningful_line(code, 100);
            }
        }
        "show" | "show_file" | "show_note" | "show_diff" | "show_web" | "show_view" | "show_deck" => {
            if let Some(t) = str_field("title")
                .or_else(|| str_field("name"))
                .or_else(|| str_field("path"))
                .or_else(|| str_field("url"))
            {
                return one_line(t, 100);
            }
        }
        "spawn_subagent" => {
            if let Some(n) = str_field("name").or_else(|| str_field("title")).or_else(|| str_field("task")) {
                return one_line(n, 100);
            }
        }
        "send_message" | "peer_message" => {
            if let Some(to) = str_field("to").or_else(|| str_field("recipient")).or_else(|| str_field("peer")) {
                if let Some(msg) = str_field("message").or_else(|| str_field("text")) {
                    return format!("to {to}: {}", one_line(msg, 80));
                }
                return format!("to {to}");
            }
        }
        "remind_me_in" => {
            if let Some(msg) = str_field("message") {
                return one_line(msg, 100);
            }
        }
        "share_publish" => {
            return describe_share_publish(input);
        }
        "doc_create" | "doc_read" | "doc_insert" | "doc_replace" => {
            if let Some(t) = str_field("title").or_else(|| str_field("doc")).or_else(|| str_field("id")) {
                return one_line(t, 100);
            }
        }
        "secret_request" | "secret_show" => {
            if let Some(n) = str_field("title").or_else(|| str_field("name")) {
                return one_line(n, 100);
            }
        }
        "ask_user" => {
            if let Some(qs) = obj.and_then(|m| m.get("questions")).and_then(|v| v.as_array()) {
                if let Some(first_q) = qs.first().and_then(|q| q.get("question")).and_then(|v| v.as_str()) {
                    return one_line(first_q, 100);
                }
                return format!("{} question{}", qs.len(), if qs.len() == 1 { "" } else { "s" });
            }
        }
        "todo" | "todo_write" => {
            if let Some(items) = obj.and_then(|m| m.get("items")).and_then(|v| v.as_array()) {
                return format!("{} item{}", items.len(), if items.len() == 1 { "" } else { "s" });
            }
        }
        _ => {}
    }

    // Generic fallback: first informative string field, else compact key=val pairs.
    if let Some(map) = obj {
        for key in ["path", "file", "url", "query", "command", "title", "name", "id", "target", "text", "message"] {
            if let Some(v) = map.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                return one_line(v, 100);
            }
        }
        let mut parts = Vec::new();
        for (k, v) in map.iter().take(3) {
            let rendered = match v {
                Value::String(s) => one_line(s, 40),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            parts.push(format!("{k}={rendered}"));
        }
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }
    name.to_owned()
}

/// Multi-line description for expanded tool headers (`lib/describe.ts` `describeLines`).
pub fn describe_lines(name: &str, args: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let primary = describe_tool(name, args);
    if !primary.is_empty() {
        lines.push(primary);
    }
    if let Some(obj) = args.as_object() {
        if let Some(cwd) = obj.get("cwd").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            lines.push(format!("cwd: {}", short_path(cwd)));
        }
        if let Some(env) = obj.get("env").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            lines.push(format!("env: {env}"));
        }
    }
    lines
}

/// Extract primary code body when a tool carries code (`lib/describe.ts` `codeDetails`).
pub fn code_details(name: &str, args: &Value) -> Option<String> {
    let obj = args.as_object()?;
    match name {
        "python" | "theuth_python" | "exec_python" | "cell" => {
            obj.get("code").or_else(|| obj.get("source")).and_then(|v| v.as_str()).map(str::to_owned)
        }
        "shell" | "start" => obj.get("command").and_then(|v| v.as_str()).map(str::to_owned),
        "browser_eval" => obj.get("expression").or_else(|| obj.get("code")).and_then(|v| v.as_str()).map(str::to_owned),
        _ => None,
    }
}

/// Concise first meaningful line of a tool's output (`lib/describe.ts` `resultLine`).
pub fn result_line(output: &str, max: usize) -> String {
    for line in output.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return truncate_chars(trimmed, max);
        }
    }
    String::new()
}

/// Summary for `share_publish` tool calls (`lib/describe.ts` `describeSharePublish`).
pub fn describe_share_publish(args: &Value) -> String {
    let obj = args.as_object();
    let title = obj.and_then(|m| m.get("title")).and_then(|v| v.as_str()).unwrap_or("");
    let path = obj.and_then(|m| m.get("path")).and_then(|v| v.as_str()).unwrap_or("");
    let slug = obj.and_then(|m| m.get("slug")).and_then(|v| v.as_str()).unwrap_or("");
    if !title.is_empty() {
        one_line(title, 80)
    } else if !slug.is_empty() {
        one_line(slug, 80)
    } else if !path.is_empty() {
        short_path(path)
    } else {
        "publish share".to_owned()
    }
}

/// Short preview text for ruler ticks, search results, and jump chips.
/// Frozen seam signature.
pub fn entry_preview(entry: &Entry) -> String {
    if entry.removed {
        return "Removed from context".to_owned();
    }
    match &entry.kind {
        EntryKind::User { text, attachments, .. } => {
            let line = first_meaningful_line(text, 96);
            if !line.is_empty() {
                line
            } else if !attachments.is_empty() {
                format!("{} attachment{}", attachments.len(), if attachments.len() == 1 { "" } else { "s" })
            } else {
                "User message".to_owned()
            }
        }
        EntryKind::Assistant { text, .. } => {
            let line = first_meaningful_line(text, 96);
            if line.is_empty() { "Assistant".to_owned() } else { line }
        }
        EntryKind::Reasoning { text, duration_ms, .. } => {
            if let Some(ms) = duration_ms {
                format!("Thought for {}", fmt_thought(*ms))
            } else {
                let line = first_meaningful_line(text, 80);
                if line.is_empty() { "Thinking".to_owned() } else { line }
            }
        }
        EntryKind::Tool { name, input, .. } => {
            let desc = describe_tool(name, input);
            if desc == *name {
                name.clone()
            } else {
                format!("{name}: {}", truncate_chars(&desc, 80))
            }
        }
        EntryKind::Peer { sender, text, .. } => {
            format!("{sender}: {}", first_meaningful_line(text, 80))
        }
        EntryKind::Engine { text, .. } => first_meaningful_line(text, 96),
        EntryKind::Desk { title, summary, .. } => {
            if !title.is_empty() {
                one_line(title, 96)
            } else {
                one_line(summary, 96)
            }
        }
        EntryKind::Wake { reason, .. } => one_line(reason, 96),
        EntryKind::StreamStart { label, .. } => format!("Stream {label} started"),
        EntryKind::Resume { reason, .. } => format!("Resumed: {}", one_line(reason, 80)),
        EntryKind::Lost { title, reason, .. } => format!("{title}: {}", one_line(reason, 80)),
        EntryKind::Child { title, status, .. } => format!("{title} ({status})"),
        EntryKind::Autoresearch { status, iteration, detail, .. } => {
            format!("Study #{iteration} {status}: {}", one_line(detail, 70))
        }
        EntryKind::Moved { from_host, to_host } => format!("Moved {from_host} → {to_host}"),
        EntryKind::EngineRestart { version, reason } => match (version, reason) {
            (Some(v), _) => format!("Engine restarted ({v})"),
            (None, Some(r)) => format!("Engine restarted: {}", one_line(r, 70)),
            (None, None) => "Engine restarted".to_owned(),
        },
        EntryKind::ContactInbox { from, subject, .. } => format!("{from}: {}", one_line(subject, 80)),
        EntryKind::ContactMessage { from, text, .. } => format!("{from}: {}", first_meaningful_line(text, 80)),
        EntryKind::File { name, status, .. } => format!("{name} ({status})"),
        EntryKind::CellResult { lang, status, .. } => format!("{lang} cell ({status})"),
        EntryKind::ParentView { title, note, .. } => {
            if !title.is_empty() { one_line(title, 96) } else { one_line(note, 96) }
        }
        EntryKind::Vision { caption, .. } => {
            let line = first_meaningful_line(caption, 96);
            if line.is_empty() { "Vision inspection".to_owned() } else { line }
        }
        EntryKind::Info { text, .. } => first_meaningful_line(text, 96),
        EntryKind::Error { message, .. } => format!("Error: {}", first_meaningful_line(message, 88)),
        EntryKind::Compacted { before_tokens, after_tokens, .. } => {
            format!("Compacted ({before_tokens} → {after_tokens} tok)")
        }
        EntryKind::Interrupted { reason } => match reason {
            Some(r) if !r.is_empty() => format!("Interrupted: {}", one_line(r, 80)),
            _ => "Interrupted".to_owned(),
        },
        EntryKind::Advisory { text, .. } => format!("Advisory: {}", first_meaningful_line(text, 84)),
        EntryKind::SiblingNote { from_stream, text } => {
            format!("{from_stream}: {}", first_meaningful_line(text, 84))
        }
        EntryKind::StreamDone { stream_id, summary } => match summary {
            Some(s) if !s.is_empty() => format!("{stream_id} done: {}", one_line(s, 76)),
            _ => format!("{stream_id} done"),
        },
    }
}

pub fn one_line(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    truncate_chars(&out, max_chars)
}

pub fn first_meaningful_line(s: &str, max_chars: usize) -> String {
    for line in s.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("```") {
            return one_line(trimmed, max_chars);
        }
    }
    one_line(s, max_chars)
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = s.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(c) => out.push(c),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

pub fn short_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = trimmed.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 3 {
        trimmed.to_owned()
    } else {
        format!("…/{}", parts[parts.len() - 3..].join("/"))
    }
}

// ---------------------------------------------------------------------------
// Edit diff builder (`lib/diff.ts`, `lib/editDiff.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    Context,
    Add,
    Del,
    Hunk,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordRun {
    pub text: String,
    pub changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitRow {
    pub left: Option<DiffLine>,
    pub right: Option<DiffLine>,
    pub left_runs: Vec<WordRun>,
    pub right_runs: Vec<WordRun>,
}

/// Simple LCS line diff (`lib/diff.ts` `diffLines`), capped for very large files.
pub fn diff_lines(old_text: &str, new_text: &str) -> Vec<DiffLine> {
    let a: Vec<&str> = if old_text.is_empty() { Vec::new() } else { old_text.lines().collect() };
    let b: Vec<&str> = if new_text.is_empty() { Vec::new() } else { new_text.lines().collect() };

    if a.len().saturating_mul(b.len()) > 200_000 {
        let mut out = Vec::with_capacity(a.len() + b.len());
        for (i, line) in a.iter().enumerate() {
            out.push(DiffLine {
                kind: DiffKind::Del,
                text: (*line).to_owned(),
                old_line: Some((i + 1) as u32),
                new_line: None,
            });
        }
        for (j, line) in b.iter().enumerate() {
            out.push(DiffLine {
                kind: DiffKind::Add,
                text: (*line).to_owned(),
                old_line: None,
                new_line: Some((j + 1) as u32),
            });
        }
        return out;
    }

    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            if a[i] == b[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut out = Vec::new();
    let mut i = 0;
    let mut j = 0;
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(DiffLine {
                kind: DiffKind::Context,
                text: a[i].to_owned(),
                old_line: Some((i + 1) as u32),
                new_line: Some((j + 1) as u32),
            });
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(DiffLine {
                kind: DiffKind::Del,
                text: a[i].to_owned(),
                old_line: Some((i + 1) as u32),
                new_line: None,
            });
            i += 1;
        } else {
            out.push(DiffLine {
                kind: DiffKind::Add,
                text: b[j].to_owned(),
                old_line: None,
                new_line: Some((j + 1) as u32),
            });
            j += 1;
        }
    }
    while i < n {
        out.push(DiffLine {
            kind: DiffKind::Del,
            text: a[i].to_owned(),
            old_line: Some((i + 1) as u32),
            new_line: None,
        });
        i += 1;
    }
    while j < m {
        out.push(DiffLine {
            kind: DiffKind::Add,
            text: b[j].to_owned(),
            old_line: None,
            new_line: Some((j + 1) as u32),
        });
        j += 1;
    }
    out
}

/// Parse a unified diff (`@@ -a,b +c,d @@`) into `DiffLine` rows (`lib/editDiff.ts` `parseUnified`).
pub fn parse_unified(text: &str) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let mut old_ln: u32 = 1;
    let mut new_ln: u32 = 1;
    let mut in_hunk = false;

    for raw in text.lines() {
        if raw.starts_with("--- ") || raw.starts_with("+++ ") || raw.starts_with("diff ") || raw.starts_with("index ") {
            continue;
        }
        if raw.starts_with("@@ ") {
            if let Some((o, n)) = parse_hunk_header(raw) {
                old_ln = o;
                new_ln = n;
            }
            in_hunk = true;
            out.push(DiffLine {
                kind: DiffKind::Hunk,
                text: raw.to_owned(),
                old_line: None,
                new_line: None,
            });
            continue;
        }
        if !in_hunk {
            continue;
        }
        if let Some(body) = raw.strip_prefix('+') {
            out.push(DiffLine {
                kind: DiffKind::Add,
                text: body.to_owned(),
                old_line: None,
                new_line: Some(new_ln),
            });
            new_ln += 1;
        } else if let Some(body) = raw.strip_prefix('-') {
            out.push(DiffLine {
                kind: DiffKind::Del,
                text: body.to_owned(),
                old_line: Some(old_ln),
                new_line: None,
            });
            old_ln += 1;
        } else if let Some(body) = raw.strip_prefix(' ') {
            out.push(DiffLine {
                kind: DiffKind::Context,
                text: body.to_owned(),
                old_line: Some(old_ln),
                new_line: Some(new_ln),
            });
            old_ln += 1;
            new_ln += 1;
        }
    }
    out
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32)> {
    let minus_pos = line.find('-')?;
    let rest = &line[minus_pos + 1..];
    let old_digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let plus_pos = rest.find('+')?;
    let after_plus = &rest[plus_pos + 1..];
    let new_digits: String = after_plus.chars().take_while(|c| c.is_ascii_digit()).collect();
    Some((old_digits.parse().ok()?, new_digits.parse().ok()?))
}

/// Build a diff from an array of `(old, new)` edit pairs (`lib/editDiff.ts` `pairsDiff`).
pub fn pairs_diff(pairs: &[(&str, &str)]) -> Vec<DiffLine> {
    let mut out = Vec::new();
    for (idx, (old_s, new_s)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push(DiffLine {
                kind: DiffKind::Hunk,
                text: format!("@@ edit {} @@", idx + 1),
                old_line: None,
                new_line: None,
            });
        }
        out.extend(diff_lines(old_s, new_s));
    }
    out
}

/// Extract a structured diff for `edit` / `write_file` / `patch_file` tool calls (`lib/editDiff.ts` `toolDiff`).
pub fn tool_diff(name: &str, args: &Value, output: Option<&str>) -> Option<Vec<DiffLine>> {
    if let Some(out) = output {
        let parsed = parse_unified(out);
        if !parsed.is_empty() {
            return Some(parsed);
        }
    }
    let obj = args.as_object()?;
    if let (Some(old_s), Some(new_s)) = (
        obj.get("old_string").or_else(|| obj.get("old_text")).or_else(|| obj.get("target")).and_then(|v| v.as_str()),
        obj.get("new_string").or_else(|| obj.get("new_text")).or_else(|| obj.get("replacement")).and_then(|v| v.as_str()),
    ) {
        return Some(diff_lines(old_s, new_s));
    }
    if let Some(edits) = obj.get("edits").and_then(|v| v.as_array()) {
        let mut pairs = Vec::new();
        for e in edits {
            if let (Some(o), Some(n)) = (
                e.get("old_string").or_else(|| e.get("old_text")).and_then(|v| v.as_str()),
                e.get("new_string").or_else(|| e.get("new_text")).and_then(|v| v.as_str()),
            ) {
                pairs.push((o, n));
            }
        }
        if !pairs.is_empty() {
            return Some(pairs_diff(&pairs));
        }
    }
    if matches!(name, "write_file" | "write" | "create_file") {
        if let Some(content) = obj.get("content").and_then(|v| v.as_str()) {
            return Some(diff_lines("", content));
        }
    }
    None
}

/// Inline word-level change runs for a del/add pair (`lib/editDiff.ts` `wordChanges`).
pub fn word_changes(old_line: &str, new_line: &str) -> (Vec<WordRun>, Vec<WordRun>) {
    let a = split_tokens(old_line);
    let b = split_tokens(new_line);
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix + prefix < a.len()
        && suffix + prefix < b.len()
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let build = |toks: &[&str]| -> Vec<WordRun> {
        let mut runs = Vec::new();
        if prefix > 0 {
            runs.push(WordRun {
                text: toks[..prefix].concat(),
                changed: false,
            });
        }
        let mid_end = toks.len().saturating_sub(suffix);
        if mid_end > prefix {
            runs.push(WordRun {
                text: toks[prefix..mid_end].concat(),
                changed: true,
            });
        }
        if suffix > 0 {
            runs.push(WordRun {
                text: toks[mid_end..].concat(),
                changed: false,
            });
        }
        runs
    };
    (build(&a), build(&b))
}

fn split_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev_class: Option<u8> = None;
    for (idx, ch) in s.char_indices() {
        let cls = if ch.is_whitespace() {
            0
        } else if ch.is_alphanumeric() || ch == '_' {
            1
        } else {
            2
        };
        if let Some(pc) = prev_class {
            if pc != cls {
                out.push(&s[start..idx]);
                start = idx;
            }
        }
        prev_class = Some(cls);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Pair unified diff lines into side-by-side split rows (`lib/editDiff.ts` `splitRows`).
pub fn split_rows(lines: &[DiffLine]) -> Vec<SplitRow> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        match lines[i].kind {
            DiffKind::Context | DiffKind::Hunk => {
                out.push(SplitRow {
                    left: Some(lines[i].clone()),
                    right: Some(lines[i].clone()),
                    left_runs: Vec::new(),
                    right_runs: Vec::new(),
                });
                i += 1;
            }
            DiffKind::Del => {
                let mut dels = Vec::new();
                while i < lines.len() && lines[i].kind == DiffKind::Del {
                    dels.push(lines[i].clone());
                    i += 1;
                }
                let mut adds = Vec::new();
                while i < lines.len() && lines[i].kind == DiffKind::Add {
                    adds.push(lines[i].clone());
                    i += 1;
                }
                let n = dels.len().max(adds.len());
                for k in 0..n {
                    let l = dels.get(k).cloned();
                    let r = adds.get(k).cloned();
                    let (lr, rr) = match (&l, &r) {
                        (Some(dl), Some(al)) => word_changes(&dl.text, &al.text),
                        _ => (Vec::new(), Vec::new()),
                    };
                    out.push(SplitRow {
                        left: l,
                        right: r,
                        left_runs: lr,
                        right_runs: rr,
                    });
                }
            }
            DiffKind::Add => {
                out.push(SplitRow {
                    left: None,
                    right: Some(lines[i].clone()),
                    left_runs: Vec::new(),
                    right_runs: Vec::new(),
                });
                i += 1;
            }
        }
    }
    out
}

/// Count `(added, removed)` lines in a diff (`lib/editDiff.ts` `marksOf`).
pub fn marks_of(lines: &[DiffLine]) -> (usize, usize) {
    let mut add = 0;
    let mut del = 0;
    for l in lines {
        match l.kind {
            DiffKind::Add => add += 1,
            DiffKind::Del => del += 1,
            _ => {}
        }
    }
    (add, del)
}

// ---------------------------------------------------------------------------
// Injected harness message classifier & parsers (`lib/injected.ts`)
// ---------------------------------------------------------------------------

/// Classification of harness-injected user rows (`crates/desktop/ui/src/lib/injected.ts`).
#[derive(Clone, Debug, PartialEq)]
pub enum InjectedKind {
    User {
        text: String,
    },
    Peer {
        origin_id: String,
        sender: String,
        sender_kind: String,
        text: String,
        files: Vec<String>,
    },
    Engine {
        text: String,
        level: String,
    },
    Desk {
        title: String,
        summary: String,
        meta: Value,
    },
    Wake {
        reason: String,
        schedule: Option<String>,
    },
    StreamStart {
        stream_id: String,
        label: String,
        model: Option<String>,
    },
    Resume {
        reason: String,
        turn_id: Option<String>,
    },
    Lost {
        child_id: String,
        title: String,
        reason: String,
    },
    Child {
        child_id: String,
        title: String,
        status: String,
        summary: Option<String>,
    },
    Autoresearch {
        status: String,
        iteration: u32,
        metric: Option<String>,
        detail: String,
    },
    Moved {
        from_host: String,
        to_host: String,
    },
    EngineRestart {
        version: Option<String>,
        reason: Option<String>,
    },
    ContactInbox {
        from: String,
        subject: String,
        preview: String,
        mail_id: String,
    },
    ContactMessage {
        from: String,
        text: String,
        direction: String,
        files: Vec<String>,
    },
    File {
        transfer_id: String,
        name: String,
        size: u64,
        mime: Option<String>,
        status: String,
    },
    ParentView {
        parent_session: String,
        title: String,
        note: String,
    },
    SiblingNote {
        from_stream: String,
        text: String,
    },
    StreamDone {
        stream_id: String,
        summary: Option<String>,
    },
}

/// Extract an XML-like attribute `key="value"` or `key='value'` from a tag header.
pub fn attr_value(header: &str, key: &str) -> Option<String> {
    let bytes = header.as_bytes();
    let kbytes = key.as_bytes();
    let mut pos = 0;
    while pos + kbytes.len() + 2 <= bytes.len() {
        if let Some(rel) = header[pos..].find(key) {
            let start = pos + rel;
            let boundary_ok = start == 0
                || bytes[start - 1].is_ascii_whitespace()
                || bytes[start - 1] == b'<';
            let after_key = start + kbytes.len();
            if boundary_ok && after_key < bytes.len() && bytes[after_key] == b'=' {
                let quote = *bytes.get(after_key + 1)?;
                if quote == b'"' || quote == b'\'' {
                    let val_start = after_key + 2;
                    if let Some(end_rel) = header[val_start..].find(quote as char) {
                        return Some(header[val_start..val_start + end_rel].to_owned());
                    }
                }
            }
            pos = start + kbytes.len();
        } else {
            break;
        }
    }
    None
}

/// Unwrap `<tag attrs>body</tag>` returning `(attrs, body)` if the entire trimmed string matches.
pub fn unwrap_tag<'a>(text: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let trimmed = text.trim();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    if !trimmed.starts_with(&open) {
        return None;
    }
    let after_open = &trimmed[open.len()..];
    // Tag name must end on whitespace, `>`, or `/`.
    let next = after_open.as_bytes().first().copied()?;
    if next != b'>' && next != b'/' && !next.is_ascii_whitespace() {
        return None;
    }
    let gt = after_open.find('>')?;
    let header = &after_open[..gt];
    if header.ends_with('/') {
        // Self-closing `<tag .../>`
        let rest = after_open[gt + 1..].trim();
        if rest.is_empty() {
            return Some((header.trim_end_matches('/').trim(), ""));
        }
        return None;
    }
    let rest = &after_open[gt + 1..];
    if let Some(body) = rest.strip_suffix(&close) {
        return Some((header.trim(), body.trim()));
    }
    None
}

/// Split leading `<tag ...>...</tag>` prefix from remaining body text (`lib/injected.ts` `splitLeading`).
pub fn split_leading<'a>(text: &'a str, tag: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let trimmed = text.trim_start();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    if !trimmed.starts_with(&open) {
        return None;
    }
    let after_open = &trimmed[open.len()..];
    let next = after_open.as_bytes().first().copied()?;
    if next != b'>' && next != b'/' && !next.is_ascii_whitespace() {
        return None;
    }
    let gt = after_open.find('>')?;
    let header = &after_open[..gt];
    if header.ends_with('/') {
        let tail = after_open[gt + 1..].trim();
        return Some((header.trim_end_matches('/').trim(), "", tail));
    }
    let after_gt = &after_open[gt + 1..];
    let close_pos = after_gt.find(&close)?;
    let inner = after_gt[..close_pos].trim();
    let tail = after_gt[close_pos + close.len()..].trim();
    Some((header.trim(), inner, tail))
}

/// Parse `<sibling sN> ...` or `<stream sN done> ...` notes (`lib/injected.ts` `parseStreamNote`).
pub fn parse_stream_note(text: &str) -> Option<InjectedKind> {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("<sibling ") {
        if let Some(gt) = rest.find('>') {
            let from_stream = rest[..gt].trim().to_owned();
            let body = rest[gt + 1..].trim();
            let body = body.strip_suffix("</sibling>").unwrap_or(body).trim().to_owned();
            return Some(InjectedKind::SiblingNote {
                from_stream,
                text: body,
            });
        }
    }
    if let Some(rest) = t.strip_prefix("<stream ") {
        if let Some(gt) = rest.find('>') {
            let header = rest[..gt].trim();
            let body = rest[gt + 1..].trim();
            let body = body.strip_suffix("</stream>").unwrap_or(body).trim();
            if let Some(stream_id) = header.strip_suffix(" done") {
                return Some(InjectedKind::StreamDone {
                    stream_id: stream_id.trim().to_owned(),
                    summary: if body.is_empty() { None } else { Some(body.to_owned()) },
                });
            }
            return Some(InjectedKind::StreamStart {
                stream_id: attr_value(header, "id").unwrap_or_else(|| header.to_owned()),
                label: attr_value(header, "label").unwrap_or_else(|| header.to_owned()),
                model: attr_value(header, "model"),
            });
        }
    }
    None
}

/// Strip inline `<file .../>` tags from text and return `(clean_text, file_names)`.
pub fn without_file_notes(text: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut files = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("<file ") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(end) = after.find("/>") {
            let tag = &after[..end + 2];
            if let Some(name) = attr_value(tag, "name").or_else(|| attr_value(tag, "path")) {
                files.push(name);
            }
            rest = &after[end + 2..];
            continue;
        }
        if let Some(end) = after.find("</file>") {
            let tag = &after[..end + 7];
            if let Some(name) = attr_value(tag, "name").or_else(|| attr_value(tag, "path")) {
                files.push(name);
            }
            rest = &after[end + 7..];
            continue;
        }
        out.push_str("<file ");
        rest = &after[6..];
    }
    out.push_str(rest);
    (out.trim().to_owned(), files)
}

/// Known engine notice phrases (`lib/injected.ts` `ENGINE_NOTICES`).
pub fn is_engine_notice(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("[engine]")
        || t.starts_with("<engine_notice")
        || t.starts_with("<system_notice")
        || t.starts_with("<context_notice")
}

/// Known harness notes (`lib/injected.ts` `HARNESS_NOTES`).
pub fn is_harness_note(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("<harness_note")
        || t.starts_with("<session_note")
        || t.starts_with("<turn_note")
}

/// Classify a stored or live user row's text into the appropriate `InjectedKind` (`lib/injected.ts` `classify`).
pub fn classify_injected(raw: &str) -> InjectedKind {
    let (_at, body) = split_time(raw);
    let t = body.trim();
    if t.is_empty() {
        return InjectedKind::User { text: String::new() };
    }

    // 1. Stream sibling / stream done / stream start notes.
    if let Some(sn) = parse_stream_note(t) {
        return sn;
    }

    // 2. Peer / subagent / parent / job / reminder messages.
    if let Some((hdr, inner)) = unwrap_tag(t, "peer_message")
        .or_else(|| unwrap_tag(t, "subagent_message"))
        .or_else(|| unwrap_tag(t, "message_from"))
    {
        let sender = attr_value(hdr, "from")
            .or_else(|| attr_value(hdr, "sender"))
            .or_else(|| attr_value(hdr, "name"))
            .unwrap_or_else(|| "peer".to_owned());
        let origin_id = attr_value(hdr, "id").unwrap_or_default();
        let sender_kind = attr_value(hdr, "kind").unwrap_or_else(|| {
            if sender == "parent" {
                "parent".to_owned()
            } else {
                "peer".to_owned()
            }
        });
        let (clean, files) = without_file_notes(inner);
        return InjectedKind::Peer {
            origin_id,
            sender,
            sender_kind,
            text: clean,
            files,
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "job_result") {
        let id = attr_value(hdr, "id").unwrap_or_else(|| "job".to_owned());
        let tool = attr_value(hdr, "tool");
        let sender = match tool {
            Some(tn) if !tn.is_empty() => format!("job {id} ({tn})"),
            _ => format!("job {id}"),
        };
        return InjectedKind::Peer {
            origin_id: id,
            sender,
            sender_kind: "job".to_owned(),
            text: inner.to_owned(),
            files: Vec::new(),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "job_idle") {
        let id = attr_value(hdr, "id").unwrap_or_else(|| "job".to_owned());
        return InjectedKind::Peer {
            origin_id: id.clone(),
            sender: format!("{id} · idle"),
            sender_kind: "job".to_owned(),
            text: inner.to_owned(),
            files: Vec::new(),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "reminder") {
        let id = attr_value(hdr, "id").unwrap_or_default();
        let sender = if id.is_empty() {
            "Reminder".to_owned()
        } else {
            format!("Reminder {id}")
        };
        return InjectedKind::Peer {
            origin_id: id,
            sender,
            sender_kind: "reminder".to_owned(),
            text: inner.to_owned(),
            files: Vec::new(),
        };
    }

    // 3. Contact inbox / contact messages.
    if let Some((hdr, inner)) = unwrap_tag(t, "contact_inbox") {
        return InjectedKind::ContactInbox {
            from: attr_value(hdr, "from").unwrap_or_else(|| "Contact".to_owned()),
            subject: attr_value(hdr, "subject").unwrap_or_default(),
            preview: inner.to_owned(),
            mail_id: attr_value(hdr, "id").unwrap_or_default(),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "contact_message") {
        let (clean, files) = without_file_notes(inner);
        return InjectedKind::ContactMessage {
            from: attr_value(hdr, "from").unwrap_or_else(|| "Contact".to_owned()),
            text: clean,
            direction: attr_value(hdr, "direction").unwrap_or_else(|| "in".to_owned()),
            files,
        };
    }

    // 4. Desk / Wake / Schedule.
    if let Some((hdr, inner)) = unwrap_tag(t, "desk_wake")
        .or_else(|| unwrap_tag(t, "wake"))
        .or_else(|| unwrap_tag(t, "schedule_wake"))
    {
        return InjectedKind::Wake {
            reason: if inner.is_empty() {
                attr_value(hdr, "reason").unwrap_or_else(|| "Scheduled wake".to_owned())
            } else {
                inner.to_owned()
            },
            schedule: attr_value(hdr, "schedule").or_else(|| attr_value(hdr, "name")),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "desk_brief")
        .or_else(|| unwrap_tag(t, "desk_context"))
        .or_else(|| unwrap_tag(t, "desk"))
    {
        return InjectedKind::Desk {
            title: attr_value(hdr, "title").unwrap_or_else(|| "Desk".to_owned()),
            summary: inner.to_owned(),
            meta: serde_json::json!({ "header": hdr }),
        };
    }

    // 5. Resume / Lost / Child / Autoresearch.
    if let Some((hdr, inner)) = unwrap_tag(t, "turn_resumed").or_else(|| unwrap_tag(t, "resume")) {
        return InjectedKind::Resume {
            reason: if inner.is_empty() {
                attr_value(hdr, "reason").unwrap_or_else(|| "Resumed".to_owned())
            } else {
                inner.to_owned()
            },
            turn_id: attr_value(hdr, "turn"),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "child_lost").or_else(|| unwrap_tag(t, "subagent_lost")) {
        return InjectedKind::Lost {
            child_id: attr_value(hdr, "id").or_else(|| attr_value(hdr, "child")).unwrap_or_default(),
            title: attr_value(hdr, "name").or_else(|| attr_value(hdr, "title")).unwrap_or_else(|| "Subagent".to_owned()),
            reason: if inner.is_empty() {
                attr_value(hdr, "reason").unwrap_or_else(|| "Lost".to_owned())
            } else {
                inner.to_owned()
            },
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "child_done")
        .or_else(|| unwrap_tag(t, "subagent_result"))
        .or_else(|| unwrap_tag(t, "child_status"))
    {
        return InjectedKind::Child {
            child_id: attr_value(hdr, "id").or_else(|| attr_value(hdr, "child")).unwrap_or_default(),
            title: attr_value(hdr, "name").or_else(|| attr_value(hdr, "title")).unwrap_or_else(|| "Subagent".to_owned()),
            status: attr_value(hdr, "status").unwrap_or_else(|| "done".to_owned()),
            summary: if inner.is_empty() { None } else { Some(inner.to_owned()) },
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "autoresearch").or_else(|| unwrap_tag(t, "study_update")) {
        let iteration = attr_value(hdr, "iteration")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        return InjectedKind::Autoresearch {
            status: attr_value(hdr, "status").unwrap_or_else(|| "running".to_owned()),
            iteration,
            metric: attr_value(hdr, "metric"),
            detail: inner.to_owned(),
        };
    }

    // 6. Session moved / Engine restart.
    if let Some((hdr, _)) = unwrap_tag(t, "session_moved") {
        return InjectedKind::Moved {
            from_host: attr_value(hdr, "from").unwrap_or_default(),
            to_host: attr_value(hdr, "to").unwrap_or_default(),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "engine_restart").or_else(|| unwrap_tag(t, "restart")) {
        return InjectedKind::EngineRestart {
            version: attr_value(hdr, "version"),
            reason: if inner.is_empty() {
                attr_value(hdr, "reason")
            } else {
                Some(inner.to_owned())
            },
        };
    }

    // 7. Parent view / Broadcast / File notice / Engine notices.
    if let Some((hdr, inner)) = unwrap_tag(t, "parent_view") {
        return InjectedKind::ParentView {
            parent_session: attr_value(hdr, "session").or_else(|| attr_value(hdr, "parent")).unwrap_or_default(),
            title: attr_value(hdr, "title").unwrap_or_else(|| "Parent context".to_owned()),
            note: inner.to_owned(),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "file_received").or_else(|| unwrap_tag(t, "file_transfer")) {
        return InjectedKind::File {
            transfer_id: attr_value(hdr, "id").unwrap_or_default(),
            name: attr_value(hdr, "name").unwrap_or_else(|| inner.to_owned()),
            size: attr_value(hdr, "size").and_then(|s| s.parse().ok()).unwrap_or(0),
            mime: attr_value(hdr, "mime"),
            status: attr_value(hdr, "status").unwrap_or_else(|| "received".to_owned()),
        };
    }

    if let Some((hdr, inner)) = unwrap_tag(t, "engine_notice")
        .or_else(|| unwrap_tag(t, "system_notice"))
        .or_else(|| unwrap_tag(t, "context_notice"))
        .or_else(|| unwrap_tag(t, "harness_note"))
    {
        return InjectedKind::Engine {
            text: if inner.is_empty() { t.to_owned() } else { inner.to_owned() },
            level: attr_value(hdr, "level").unwrap_or_else(|| "info".to_owned()),
        };
    }

    if is_engine_notice(t) || is_harness_note(t) {
        return InjectedKind::Engine {
            text: t.to_owned(),
            level: "info".to_owned(),
        };
    }

    // 8. Spoken / voice note / broadcast wrapper: unwrap cleanly to user text.
    if let Some((_hdr, inner)) = unwrap_tag(t, "spoken")
        .or_else(|| unwrap_tag(t, "voice_note"))
        .or_else(|| unwrap_tag(t, "broadcast"))
    {
        return InjectedKind::User {
            text: inner.to_owned(),
        };
    }

    InjectedKind::User { text: body.to_owned() }
}

/// Convert an `InjectedKind` into an `EntryKind`.
pub fn injected_to_entry_kind(
    kind: InjectedKind,
    attachments: Vec<crate::session::AttachmentRef>,
    channel: Option<String>,
) -> EntryKind {
    match kind {
        InjectedKind::User { text } => EntryKind::User {
            text,
            attachments,
            channel,
            edited: false,
        },
        InjectedKind::Peer {
            origin_id,
            sender,
            sender_kind,
            text,
            files,
        } => EntryKind::Peer {
            origin_id,
            sender,
            sender_kind,
            text,
            guest: false,
            files,
        },
        InjectedKind::Engine { text, level } => EntryKind::Engine { text, level },
        InjectedKind::Desk { title, summary, meta } => EntryKind::Desk { title, summary, meta },
        InjectedKind::Wake { reason, schedule } => EntryKind::Wake { reason, schedule },
        InjectedKind::StreamStart {
            stream_id,
            label,
            model,
        } => EntryKind::StreamStart {
            stream_id,
            label,
            model,
        },
        InjectedKind::Resume { reason, turn_id } => EntryKind::Resume { reason, turn_id },
        InjectedKind::Lost {
            child_id,
            title,
            reason,
        } => EntryKind::Lost {
            child_id,
            title,
            reason,
        },
        InjectedKind::Child {
            child_id,
            title,
            status,
            summary,
        } => EntryKind::Child {
            child_id,
            title,
            status,
            summary,
        },
        InjectedKind::Autoresearch {
            status,
            iteration,
            metric,
            detail,
        } => EntryKind::Autoresearch {
            status,
            iteration,
            metric,
            detail,
        },
        InjectedKind::Moved { from_host, to_host } => EntryKind::Moved { from_host, to_host },
        InjectedKind::EngineRestart { version, reason } => {
            EntryKind::EngineRestart { version, reason }
        }
        InjectedKind::ContactInbox {
            from,
            subject,
            preview,
            mail_id,
        } => EntryKind::ContactInbox {
            from,
            subject,
            preview,
            mail_id,
        },
        InjectedKind::ContactMessage {
            from,
            text,
            direction,
            files,
        } => EntryKind::ContactMessage {
            from,
            text,
            direction,
            files,
        },
        InjectedKind::File {
            transfer_id,
            name,
            size,
            mime,
            status,
        } => EntryKind::File {
            transfer_id,
            name,
            size,
            mime,
            status,
        },
        InjectedKind::ParentView {
            parent_session,
            title,
            note,
        } => EntryKind::ParentView {
            parent_session,
            title,
            note,
        },
        InjectedKind::SiblingNote { from_stream, text } => {
            EntryKind::SiblingNote { from_stream, text }
        }
        InjectedKind::StreamDone { stream_id, summary } => {
            EntryKind::StreamDone { stream_id, summary }
        }
    }
}
