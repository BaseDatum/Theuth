//! Trim markers: build, render, coarsen (235 §4.2). Pure. Lane B.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::OnceLock;

use chrono::{DateTime, SecondsFormat, Utc};
use genai::chat::{ChatMessage, ChatRole, ContentPart};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::LogConfig;

const TOP_TOOLS: usize = 5;
const TOP_FILES: usize = 5;
const TOP_ERROR_TOOLS: usize = 5;
const TOP_TASKS: usize = 3;
const TOP_DECISIONS: usize = 3;
const USER_SNIPPET_CHARS: usize = 80;
const DECISION_CHARS: usize = 80;
const OUTCOME_CHARS: usize = 100;
const COARSEN_MAX_USERS: usize = 4;

/// Deterministic summary marker for a trimmed turn range (235 §4.2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    /// First `messages.seq` covered by this marker.
    pub from_seq: i64,
    /// Last `messages.seq` covered by this marker.
    pub to_seq: i64,
    /// Earliest timestamp in RFC 3339 UTC, if known.
    pub from_at: Option<String>,
    /// Latest timestamp in RFC 3339 UTC, if known.
    pub to_at: Option<String>,
    /// Number of turns covered by this marker.
    pub turns: u32,
    /// Top tool-call histogram `(tool_name, count)`.
    pub tools: Vec<(String, u32)>,
    /// Top files touched across tool calls in this range.
    pub files: Vec<String>,
    /// Count of tool errors in this range.
    pub errors: u32,
    /// Failing tool names in this range.
    pub error_tools: Vec<String>,
    /// Truncated first-line user prompts (≤ 80 chars each, harness blocks excluded).
    pub users: Vec<String>,
    /// Task ids touched in this range (`task_*` tool `id`/`task` args, `Wake: task <id>` rows).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
    /// Texts of `ledger` `add`/`replace` calls (≤ 80 chars each): what was decided.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    /// Last non-empty line of the last assistant text in the range (≤ 100 chars): the outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// A non-harness user line in this range carried a correction cue ("no,", "don't", "wrong"…).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub corrected: bool,
}

/// Borrowed turn slice handed to [`build`] at a trim boundary.
pub struct MarkerTurn<'a> {
    /// First `messages.seq` in this turn.
    pub from_seq: i64,
    /// Last `messages.seq` in this turn.
    pub to_seq: i64,
    /// Earliest timestamp in this turn.
    pub from_at: Option<DateTime<Utc>>,
    /// Latest timestamp in this turn.
    pub to_at: Option<DateTime<Utc>>,
    /// Verbatim messages belonging to this turn.
    pub messages: &'a [ChatMessage],
}

fn shell_path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Best-effort file path matcher for shell command lines: matches paths
        // with at least one `/` (e.g. `crates/agent/src/foo.rs`, `/etc/hosts`,
        // `./run.sh`) or bare filenames with common source/doc extensions.
        Regex::new(
            r#"(?:^|[\s"'=:(,])((?:\.{0,2}/)?(?:[A-Za-z0-9_.\-]+/)+[A-Za-z0-9_.\-]+|[A-Za-z0-9_.\-]+\.(?:rs|ts|tsx|js|jsx|py|md|toml|json|yaml|yml|sql|sh|txt|html|css|go|c|h|cpp|hpp|lock))"#,
        )
        .expect("valid path regex")
    })
}

fn clean_path(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ':' | ')' | ']'));
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed == "/"
        || trimmed.starts_with('-')
        || trimmed.contains("://")
        || trimmed.starts_with("http:")
        || trimmed.starts_with("https:")
    {
        return None;
    }
    let norm = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if norm.is_empty() || norm.chars().all(|c| c.is_ascii_digit() || c == '/') {
        return None;
    }
    Some(norm.to_owned())
}

fn record_file(files: &mut HashMap<String, (u32, usize)>, next_order: &mut usize, raw: &str) {
    let Some(path) = clean_path(raw) else {
        return;
    };
    let entry = files.entry(path).or_insert_with(|| {
        let ord = *next_order;
        *next_order += 1;
        (0, ord)
    });
    entry.0 = entry.0.saturating_add(1);
}

fn extract_files_from_args(
    args: &serde_json::Value,
    files: &mut HashMap<String, (u32, usize)>,
    next_order: &mut usize,
) {
    let Some(obj) = args.as_object() else {
        return;
    };

    let mut found_explicit = false;
    for key in ["path", "file", "file_path", "filepath"] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            record_file(files, next_order, s);
            found_explicit = true;
        }
    }
    if let Some(arr) = obj.get("paths").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                record_file(files, next_order, s);
                found_explicit = true;
            }
        }
    }

    // Extract best-effort paths from shell commands (`command` / `cmd`).
    let mut found_in_cmd = false;
    for key in ["command", "cmd", "script"] {
        if let Some(cmd) = obj.get(key).and_then(|v| v.as_str()) {
            for caps in shell_path_regex().captures_iter(cmd) {
                if let Some(m) = caps.get(1) {
                    let s = m.as_str();
                    // Skip URLs whose path portion matched after `://`.
                    let before = &cmd[..m.start()];
                    if before.ends_with("://") || before.ends_with(":/") {
                        continue;
                    }
                    record_file(files, next_order, s);
                    found_in_cmd = true;
                }
            }
        }
    }

    if !found_explicit
        && !found_in_cmd
        && let Some(cwd) = obj.get("cwd").and_then(|v| v.as_str())
    {
        record_file(files, next_order, cwd);
    }
}

fn is_harness_block(raw: &str, stripped: &str) -> bool {
    if stripped.is_empty() {
        return true;
    }
    if crate::endless_ext::memory_note(raw).is_some()
        || crate::endless_ext::ledger_note(raw).is_some()
        || crate::endless_ext::input_note(raw).is_some()
    {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "<time ",
        "<knowledge>",
        "<knowledge ",
        "<log_hits>",
        "<log_hits ",
        "<recall>",
        "<ledger>",
        "<ledger_snapshot>",
        "<memory>",
        "<tools>",
        "<vision_observation>",
        "<message from=",
        "<reminder",
        "<skill ",
        "<contact_inbox",
        "<todo",
        "<nudge",
        "<stream>",
        "<stream ",
        "Wake:",
    ];
    PREFIXES.iter().any(|p| stripped.starts_with(p)) || crate::context::injected(raw).is_some()
}

/// The user's own words of one text part (clock stamp stripped, whitespace collapsed); `None`
/// for a harness block.
fn user_text(raw: &str) -> Option<String> {
    let stripped = crate::clock::strip(raw).trim();
    if is_harness_block(raw, stripped) {
        return None;
    }
    let collapsed: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

/// `s` cut to at most `max` chars (on char boundaries), the last one `…` when it was cut.
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.contains(&item) {
        list.push(item);
    }
}

fn wake_task_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"Wake: task ([A-Za-z0-9][A-Za-z0-9_.\-]*)").expect("valid wake regex")
    })
}

/// Cues of an owner correcting the agent, matched on a word start in the lowercased line.
fn has_correction_cue(text: &str) -> bool {
    const CUES: &[&str] = &[
        "no,",
        "don't",
        "do not",
        "stop",
        "wrong",
        "instead",
        "not what i",
    ];
    let lower = text.to_lowercase().replace('\u{2019}', "'");
    CUES.iter().any(|cue| {
        lower.match_indices(cue).any(|(i, _)| {
            lower[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric())
        })
    })
}

fn last_line(text: &str) -> Option<String> {
    text.lines()
        .map(collapse)
        .rfind(|l| !l.is_empty())
        .map(|l| truncate_chars(&l, OUTCOME_CHARS))
}

fn is_tool_error(content: &str) -> bool {
    content.starts_with("ERROR:")
}

fn rank_counts(map: HashMap<String, u32>, top: usize) -> Vec<(String, u32)> {
    let mut items: Vec<(String, u32)> = map.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items.truncate(top);
    items
}

fn rank_files(map: HashMap<String, (u32, usize)>, top: usize) -> Vec<String> {
    let mut items: Vec<(String, u32, usize)> = map
        .into_iter()
        .map(|(path, (count, ord))| (path, count, ord))
        .collect();
    items.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    items.truncate(top);
    items.into_iter().map(|(path, _, _)| path).collect()
}

fn fmt_rfc3339(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// One marker per `cfg.marker_turns` turns, in order.
pub fn build(turns: &[MarkerTurn<'_>], cfg: &LogConfig) -> Vec<Marker> {
    if turns.is_empty() {
        return Vec::new();
    }
    let chunk_size = cfg.marker_turns.max(1) as usize;
    let mut out = Vec::with_capacity(turns.len().div_ceil(chunk_size));

    for chunk in turns.chunks(chunk_size) {
        let from_seq = chunk.first().map_or(0, |t| t.from_seq);
        let to_seq = chunk.last().map_or(from_seq, |t| t.to_seq);
        let from_at = chunk
            .iter()
            .filter_map(|t| t.from_at)
            .min()
            .map(fmt_rfc3339);
        let to_at = chunk.iter().filter_map(|t| t.to_at).max().map(fmt_rfc3339);

        let mut tool_counts: HashMap<String, u32> = HashMap::new();
        let mut call_to_tool: HashMap<String, String> = HashMap::new();
        let mut file_counts: HashMap<String, (u32, usize)> = HashMap::new();
        let mut next_file_ord = 0usize;
        let mut errors = 0u32;
        let mut error_tool_counts: HashMap<String, u32> = HashMap::new();
        let mut users: Vec<String> = Vec::new();
        let mut tasks: Vec<String> = Vec::new();
        let mut decisions: Vec<String> = Vec::new();
        let mut outcome: Option<String> = None;
        let mut corrected = false;

        for turn in chunk {
            for msg in turn.messages {
                for part in msg.content.iter() {
                    match (part, &msg.role) {
                        (ContentPart::Text(t), ChatRole::User) => {
                            for caps in wake_task_regex().captures_iter(t) {
                                let id = caps[1].trim_end_matches('.').to_owned();
                                push_unique(&mut tasks, id);
                            }
                            if let Some(full) = user_text(t) {
                                corrected |= has_correction_cue(&full);
                                users.push(truncate_chars(&full, USER_SNIPPET_CHARS));
                            }
                        }
                        (ContentPart::Text(t), ChatRole::Assistant) => {
                            if let Some(line) = last_line(t) {
                                outcome = Some(line);
                            }
                        }
                        (ContentPart::ToolCall(c), _) => {
                            *tool_counts.entry(c.fn_name.clone()).or_insert(0) += 1;
                            if c.fn_name.starts_with("task_") {
                                for key in ["id", "task"] {
                                    if let Some(id) =
                                        c.fn_arguments.get(key).and_then(|v| v.as_str())
                                    {
                                        push_unique(&mut tasks, id.trim().to_owned());
                                    }
                                }
                            }
                            if c.fn_name == "ledger"
                                && matches!(
                                    c.fn_arguments.get("op").and_then(|v| v.as_str()),
                                    Some("add" | "replace")
                                )
                                && let Some(text) =
                                    c.fn_arguments.get("text").and_then(|v| v.as_str())
                            {
                                let text = collapse(text);
                                if !text.is_empty() {
                                    push_unique(
                                        &mut decisions,
                                        truncate_chars(&text, DECISION_CHARS),
                                    );
                                }
                            }
                            call_to_tool.insert(c.call_id.clone(), c.fn_name.clone());
                            extract_files_from_args(
                                &c.fn_arguments,
                                &mut file_counts,
                                &mut next_file_ord,
                            );
                        }
                        (ContentPart::ToolResponse(r), _) if is_tool_error(&r.content) => {
                            errors = errors.saturating_add(1);
                            if let Some(tool) = call_to_tool.get(&r.call_id) {
                                *error_tool_counts.entry(tool.clone()).or_insert(0) += 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let tools = rank_counts(tool_counts, TOP_TOOLS);
        let files = rank_files(file_counts, TOP_FILES);
        let error_tools = rank_counts(error_tool_counts, TOP_ERROR_TOOLS)
            .into_iter()
            .map(|(name, _)| name)
            .collect();

        out.push(Marker {
            from_seq,
            to_seq,
            from_at,
            to_at,
            turns: chunk.len() as u32,
            tools,
            files,
            errors,
            error_tools,
            users,
            tasks: tasks.into_iter().take(TOP_TASKS).collect(),
            decisions: decisions.into_iter().take(TOP_DECISIONS).collect(),
            outcome,
            corrected,
        });
    }

    out
}

fn format_time_range(from_at: Option<&str>, to_at: Option<&str>) -> Option<String> {
    let parse = |s: &str| {
        DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    };
    match (from_at, to_at) {
        (Some(a), Some(b)) => match (parse(a), parse(b)) {
            (Some(da), Some(db)) => {
                let d_a = da.format("%Y-%m-%d").to_string();
                let d_b = db.format("%Y-%m-%d").to_string();
                let t_a = da.format("%H:%M").to_string();
                let t_b = db.format("%H:%M").to_string();
                if d_a == d_b {
                    if t_a == t_b {
                        Some(format!("{d_a} {t_a}"))
                    } else {
                        Some(format!("{d_a} {t_a}–{t_b}"))
                    }
                } else {
                    Some(format!("{d_a} {t_a}–{d_b} {t_b}"))
                }
            }
            _ if a == b => Some(a.to_owned()),
            _ => Some(format!("{a}–{b}")),
        },
        (Some(a), None) => Some(
            parse(a)
                .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| a.to_owned()),
        ),
        (None, Some(b)) => Some(
            parse(b)
                .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| b.to_owned()),
        ),
        (None, None) => None,
    }
}

fn escape_marker_text(s: &str) -> String {
    s.replace('<', "&lt;").replace('"', "'")
}

/// `<log seq="a-b" at="…" turns="n">user: "…" · corrected · tasks: … · decided: "…" · outcome: "…" · errors: … · tools: … · files: …</log>`, ≤ cfg.marker_bytes (the tail is cut first).
pub fn render(m: &Marker, cfg: &LogConfig) -> String {
    let max_bytes = cfg.marker_bytes as usize;
    let mut open = format!("<log seq=\"{}-{}\"", m.from_seq, m.to_seq);
    if let Some(at) = format_time_range(m.from_at.as_deref(), m.to_at.as_deref()) {
        let _ = write!(open, " at=\"{}\"", escape_marker_text(&at));
    }
    let _ = write!(open, " turns=\"{}\">", m.turns);
    let close = "</log>";

    // What was asked, touched, decided and concluded comes first; tools and files are last so the
    // byte cap cuts them before anything else.
    let mut sections: Vec<String> = Vec::new();
    if !m.users.is_empty() {
        let list = m
            .users
            .iter()
            .map(|u| format!("\"{}\"", escape_marker_text(u)))
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(format!("user: {list}"));
    }
    if m.corrected {
        sections.push("corrected".to_owned());
    }
    if !m.tasks.is_empty() {
        let list = m
            .tasks
            .iter()
            .map(|t| escape_marker_text(t))
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(format!("tasks: {list}"));
    }
    if !m.decisions.is_empty() {
        let list = m
            .decisions
            .iter()
            .map(|d| format!("\"{}\"", escape_marker_text(d)))
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(format!("decided: {list}"));
    }
    if let Some(outcome) = &m.outcome {
        sections.push(format!("outcome: \"{}\"", escape_marker_text(outcome)));
    }
    if m.errors > 0 {
        if m.error_tools.is_empty() {
            sections.push(format!("errors: {}", m.errors));
        } else {
            let list = m
                .error_tools
                .iter()
                .map(|t| escape_marker_text(t))
                .collect::<Vec<_>>()
                .join(", ");
            sections.push(format!("errors: {} ({list})", m.errors));
        }
    }
    if !m.tools.is_empty() {
        let list = m
            .tools
            .iter()
            .map(|(name, count)| format!("{}×{count}", escape_marker_text(name)))
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(format!("tools: {list}"));
    }
    if !m.files.is_empty() {
        let list = m
            .files
            .iter()
            .map(|f| escape_marker_text(f))
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(format!("files: {list}"));
    }

    let body = sections.join(" · ");
    let full = format!("{open}{body}{close}");
    if full.len() <= max_bytes {
        return full;
    }

    let overhead = open.len() + close.len();
    if overhead >= max_bytes {
        let cut = full.floor_char_boundary(max_bytes);
        return full[..cut].to_owned();
    }

    let budget = max_bytes - overhead;
    let trimmed_body = if budget >= 3 {
        let cut = body.floor_char_boundary(budget - 3);
        format!("{}…", &body[..cut])
    } else {
        let cut = body.floor_char_boundary(budget);
        body[..cut].to_owned()
    };
    format!("{open}{trimmed_body}{close}")
}

fn merge_chunk(chunk: &[Marker]) -> Marker {
    let from_seq = chunk.first().map_or(0, |m| m.from_seq);
    let to_seq = chunk.last().map_or(from_seq, |m| m.to_seq);
    let from_at = chunk.iter().find_map(|m| m.from_at.clone());
    let to_at = chunk.iter().rev().find_map(|m| m.to_at.clone());
    let turns = chunk
        .iter()
        .fold(0u32, |acc, m| acc.saturating_add(m.turns));

    let mut tool_counts: HashMap<String, u32> = HashMap::new();
    let mut file_counts: HashMap<String, (u32, usize)> = HashMap::new();
    let mut next_file_ord = 0usize;
    let mut errors = 0u32;
    let mut error_tool_counts: HashMap<String, u32> = HashMap::new();
    let mut seen_users: HashSet<String> = HashSet::new();
    let mut users: Vec<String> = Vec::new();
    let mut tasks: Vec<String> = Vec::new();
    let mut decisions: Vec<String> = Vec::new();

    for m in chunk {
        for t in &m.tasks {
            push_unique(&mut tasks, t.clone());
        }
        for d in &m.decisions {
            push_unique(&mut decisions, d.clone());
        }
        for (name, count) in &m.tools {
            *tool_counts.entry(name.clone()).or_insert(0) += *count;
        }
        for file in &m.files {
            let entry = file_counts.entry(file.clone()).or_insert_with(|| {
                let ord = next_file_ord;
                next_file_ord += 1;
                (0, ord)
            });
            entry.0 = entry.0.saturating_add(1);
        }
        errors = errors.saturating_add(m.errors);
        for et in &m.error_tools {
            *error_tool_counts.entry(et.clone()).or_insert(0) += 1;
        }
        for u in &m.users {
            if users.len() < COARSEN_MAX_USERS && seen_users.insert(u.clone()) {
                users.push(u.clone());
            }
        }
    }

    Marker {
        from_seq,
        to_seq,
        from_at,
        to_at,
        turns,
        tools: rank_counts(tool_counts, TOP_TOOLS),
        files: rank_files(file_counts, TOP_FILES),
        errors,
        error_tools: rank_counts(error_tool_counts, TOP_ERROR_TOOLS)
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
        users,
        tasks: tasks.into_iter().take(TOP_TASKS).collect(),
        decisions: decisions.into_iter().take(TOP_DECISIONS).collect(),
        outcome: chunk.iter().rev().find_map(|m| m.outcome.clone()),
        corrected: chunk.iter().any(|m| m.corrected),
    }
}

/// Merge the oldest half into markers covering `factor` (4) times the turns each; newest half untouched.
pub fn coarsen(ms: &[Marker], factor: usize) -> Vec<Marker> {
    if ms.len() < 2 || factor <= 1 {
        return ms.to_vec();
    }
    let half = ms.len() / 2;
    let (oldest, newest) = ms.split_at(half);
    let mut out = Vec::with_capacity(oldest.len().div_ceil(factor) + newest.len());
    for chunk in oldest.chunks(factor) {
        out.push(merge_chunk(chunk));
    }
    out.extend(newest.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use genai::chat::{MessageContent, ToolCall, ToolResponse};
    use serde_json::json;

    fn dt(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 3, h, m, 0).unwrap()
    }

    #[test]
    fn old_shape_marker_json_deserializes_with_defaults() {
        // A marker stored before `tasks`/`decisions`/`outcome`/`corrected` existed.
        let old = r#"{"from_seq":1,"to_seq":9,"from_at":null,"to_at":null,"turns":2,
            "tools":[["shell",3]],"files":["a.rs"],"errors":0,"error_tools":[],
            "users":["hi"]}"#;
        let m: Marker = serde_json::from_str(old).expect("old-shape marker parses");
        assert_eq!((m.from_seq, m.to_seq, m.turns), (1, 9, 2));
        assert_eq!(m.users, vec!["hi".to_string()]);
        assert!(m.tasks.is_empty());
        assert!(m.decisions.is_empty());
        assert_eq!(m.outcome, None);
        assert!(!m.corrected);
    }

    #[test]
    fn build_and_render_golden_and_byte_cap() {
        let msgs1 = vec![
            ChatMessage::user("<time now=\"2026-12-03 08:41 +00:00 (Thu)\"/>\nkeep the markers"),
            ChatMessage::user("<knowledge>ignored harness block</knowledge>"),
            ChatMessage::user("<time now=\"2026-12-03 08:41 +00:00 (Thu)\"/>"),
            ChatMessage::assistant(MessageContent::from_parts(vec![
                ContentPart::ToolCall(ToolCall {
                    call_id: "c1".into(),
                    fn_name: "read_file".into(),
                    fn_arguments: json!({"path": "crates/agent/src/endless/pump.rs"}),
                    thought_signatures: None,
                }),
                ContentPart::ToolCall(ToolCall {
                    call_id: "c2".into(),
                    fn_name: "shell".into(),
                    fn_arguments: json!({"command": "cargo test && cat docs/design/235-log-mode.md"}),
                    thought_signatures: None,
                }),
            ])),
            ChatMessage::from(vec![
                ToolResponse::new("c1", "ok"),
                ToolResponse::new("c2", "ERROR: test failed"),
            ]),
        ];
        let msgs2 = vec![
            ChatMessage::user("second turn request"),
            ChatMessage::assistant(MessageContent::from_parts(vec![ContentPart::ToolCall(
                ToolCall {
                    call_id: "c3".into(),
                    fn_name: "shell".into(),
                    fn_arguments: json!({"cwd": "crates/agent"}),
                    thought_signatures: None,
                },
            )])),
            ChatMessage::from(vec![ToolResponse::new("c3", "passed")]),
        ];

        let turns = vec![
            MarkerTurn {
                from_seq: 10,
                to_seq: 14,
                from_at: Some(dt(8, 41)),
                to_at: Some(dt(8, 45)),
                messages: &msgs1,
            },
            MarkerTurn {
                from_seq: 15,
                to_seq: 18,
                from_at: Some(dt(8, 50)),
                to_at: Some(dt(9, 2)),
                messages: &msgs2,
            },
        ];

        let cfg = LogConfig {
            marker_turns: 8,
            marker_bytes: 300,
            ..LogConfig::default()
        };
        let built = build(&turns, &cfg);
        assert_eq!(built.len(), 1);
        let m = &built[0];
        assert_eq!(m.from_seq, 10);
        assert_eq!(m.to_seq, 18);
        assert_eq!(m.turns, 2);
        assert_eq!(
            m.tools,
            vec![("shell".to_owned(), 2), ("read_file".to_owned(), 1)]
        );
        assert_eq!(
            m.files,
            vec![
                "crates/agent/src/endless/pump.rs".to_owned(),
                "docs/design/235-log-mode.md".to_owned(),
                "crates/agent".to_owned(),
            ]
        );
        assert_eq!(m.errors, 1);
        assert_eq!(m.error_tools, vec!["shell".to_owned()]);
        assert_eq!(
            m.users,
            vec![
                "keep the markers".to_owned(),
                "second turn request".to_owned()
            ]
        );

        let rendered = render(m, &cfg);
        assert_eq!(
            rendered,
            "<log seq=\"10-18\" at=\"2026-12-03 08:41–09:02\" turns=\"2\">\
             user: \"keep the markers\", \"second turn request\" · \
             errors: 1 (shell) · \
             tools: shell×2, read_file×1 · \
             files: crates/agent/src/endless/pump.rs, docs/design/235-log-mode.md, crates/agent</log>"
        );
        assert!(rendered.len() <= 300);

        // Strict byte cap keeps closing tag intact.
        let tight = LogConfig {
            marker_bytes: 120,
            ..cfg
        };
        let capped = render(m, &tight);
        assert!(capped.len() <= 120, "len={} text={capped}", capped.len());
        assert!(capped.starts_with("<log seq=\"10-18\""), "{capped}");
        assert!(capped.ends_with("</log>"), "{capped}");
    }

    #[test]
    fn coarsen_merges_oldest_half_and_preserves_newest_half() {
        let mk = |i: i64| Marker {
            from_seq: i * 10,
            to_seq: i * 10 + 9,
            from_at: Some(fmt_rfc3339(dt(8, i as u32))),
            to_at: Some(fmt_rfc3339(dt(8, i as u32 + 1))),
            turns: 8,
            tools: vec![("shell".into(), 2), (format!("tool{i}"), 1)],
            files: vec!["src/main.rs".into(), format!("src/f{i}.rs")],
            errors: u32::from(i % 2 == 0),
            error_tools: if i % 2 == 0 {
                vec!["shell".into()]
            } else {
                vec![]
            },
            users: vec![format!("prompt {i}")],
            ..Marker::default()
        };

        let markers: Vec<Marker> = (0..8).map(mk).collect();
        let out = coarsen(&markers, 4);
        assert_eq!(out.len(), 5);

        // Oldest 4 markers merged into 1
        assert_eq!(out[0].from_seq, 0);
        assert_eq!(out[0].to_seq, 39);
        assert_eq!(out[0].turns, 32);
        assert_eq!(out[0].tools[0], ("shell".to_owned(), 8));
        assert_eq!(out[0].files[0], "src/main.rs");
        assert_eq!(out[0].errors, 2);
        assert_eq!(out[0].error_tools, vec!["shell".to_owned()]);
        assert_eq!(out[0].users.len(), 4);

        // Newest 4 markers untouched
        assert_eq!(&out[1..], &markers[4..]);
    }

    #[test]
    fn user_snippet_truncates_at_80_chars() {
        let long = "a".repeat(100);
        let msgs = vec![ChatMessage::user(long)];
        let turns = vec![MarkerTurn {
            from_seq: 0,
            to_seq: 0,
            from_at: None,
            to_at: None,
            messages: &msgs,
        }];
        let built = build(&turns, &LogConfig::default());
        assert_eq!(built[0].users.len(), 1);
        assert_eq!(built[0].users[0].chars().count(), 80);
        assert!(built[0].users[0].ends_with('…'));
    }

    fn one_turn<'a>(msgs: &'a [ChatMessage]) -> Vec<MarkerTurn<'a>> {
        vec![MarkerTurn {
            from_seq: 1,
            to_seq: 9,
            from_at: Some(dt(10, 0)),
            to_at: Some(dt(10, 5)),
            messages: msgs,
        }]
    }

    fn tool_call(id: &str, name: &str, args: serde_json::Value) -> ContentPart {
        ContentPart::ToolCall(ToolCall {
            call_id: id.into(),
            fn_name: name.into(),
            fn_arguments: args,
            thought_signatures: None,
        })
    }

    fn wide_cfg() -> LogConfig {
        LogConfig {
            marker_turns: 8,
            marker_bytes: 1_000,
            ..LogConfig::default()
        }
    }

    #[test]
    fn build_captures_tasks_ledger_ops_and_assistant_outcome() {
        let msgs = vec![
            ChatMessage::user("please ship the routing fix"),
            ChatMessage::assistant(MessageContent::from_parts(vec![
                ContentPart::Text("Looking at it now.\n\nShipped the fix at abc123.".into()),
                tool_call("c1", "task_get", json!({"id": "01a2589c-d5b8"})),
                tool_call("c2", "task_note", json!({"id": "t-2", "text": "n"})),
                tool_call(
                    "c3",
                    "ledger",
                    json!({"section": "decisions", "op": "add", "text": "use an FTS phrase for  hyphenated tokens"}),
                ),
                tool_call("c4", "ledger", json!({"op": "list"})),
                tool_call(
                    "c5",
                    "ledger",
                    json!({"section": "decisions", "op": "replace", "id": "L1", "text": "keep backticks on substring"}),
                ),
            ])),
            ChatMessage::user("no, instead keep the old name"),
            ChatMessage::user("Wake: task t-9 \u{2014} Fix CI. Reason: assigned. Do not switch."),
        ];
        let built = build(&one_turn(&msgs), &wide_cfg());
        let rendered = render(&built[0], &wide_cfg());
        assert!(
            rendered.contains(
                "user: \"please ship the routing fix\", \"no, instead keep the old name\""
            ),
            "{rendered}"
        );
        assert!(rendered.contains("corrected"), "{rendered}");
        assert!(
            rendered.contains("tasks: t-9, 01a2589c-d5b8, t-2")
                || rendered.contains("tasks: 01a2589c-d5b8, t-2, t-9"),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "decided: \"use an FTS phrase for hyphenated tokens\", \"keep backticks on substring\""
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains("outcome: \"Shipped the fix at abc123.\""),
            "{rendered}"
        );
        // The wake row is a harness block, never an ask; `ledger list` is not a decision.
        assert!(!rendered.contains("Wake:"), "{rendered}");
        assert!(!rendered.contains("list"), "{rendered}");
        let at = |needle: &str| rendered.find(needle).unwrap();
        assert!(at("user:") < at("tasks:") && at("tasks:") < at("decided:"));
        assert!(at("decided:") < at("outcome:") && at("outcome:") < at("tools:"));
    }

    #[test]
    fn render_preserves_user_and_outcome_under_byte_cap() {
        let paths: Vec<String> = (0..5)
            .map(|i| format!("crates/agent/src/very/long/module/path/number{i}/file_name_{i}.rs"))
            .collect();
        let msgs = vec![
            ChatMessage::user("make the markers say what was asked"),
            ChatMessage::assistant(MessageContent::from_parts(vec![
                ContentPart::Text("Markers now carry the outcome.".into()),
                tool_call("a", "read_file", json!({"path": paths[0]})),
                tool_call("b", "edit", json!({"path": paths[1]})),
                tool_call("c", "shell", json!({"path": paths[2]})),
                tool_call("d", "grep", json!({"path": paths[3]})),
                tool_call("e", "write_file", json!({"path": paths[4]})),
            ])),
        ];
        let cfg = LogConfig {
            marker_turns: 8,
            marker_bytes: 300,
            ..LogConfig::default()
        };
        let built = build(&one_turn(&msgs), &cfg);
        let rendered = render(&built[0], &cfg);
        assert!(rendered.len() <= 300, "len={} {rendered}", rendered.len());
        assert!(rendered.ends_with("</log>"), "{rendered}");
        assert!(
            rendered.contains("user: \"make the markers say what was asked\""),
            "{rendered}"
        );
        assert!(
            rendered.contains("outcome: \"Markers now carry the outcome.\""),
            "{rendered}"
        );
        // Tools and files are the tail: the cap cuts them, never the ask or the outcome.
        assert!(!rendered.contains(&paths[4]), "{rendered}");
    }

    #[test]
    fn wake_only_range_shows_task_id() {
        let msgs = vec![ChatMessage::user(
            "<stream>\nYou are parallel stream `s1`.\n</stream>\n\nWake: task 01a2589c-d5b8 \u{2014} Fix the marker. Reason: assigned. Do not switch.",
        )];
        let built = build(&one_turn(&msgs), &wide_cfg());
        let rendered = render(&built[0], &wide_cfg());
        assert!(rendered.contains("tasks: 01a2589c-d5b8"), "{rendered}");
        assert!(!rendered.contains("user:"), "{rendered}");
        assert!(!rendered.contains("stream"), "{rendered}");
    }

    #[test]
    fn multibyte_outcome_and_ask_truncate_on_char_boundaries() {
        let ask = "café ".repeat(40);
        let outcome = "日本語のまとめ。".repeat(30);
        let msgs = vec![
            ChatMessage::user(ask),
            ChatMessage::assistant(MessageContent::from_parts(vec![ContentPart::Text(
                format!("first line\n{outcome}"),
            )])),
        ];
        let built = build(&one_turn(&msgs), &wide_cfg());
        let rendered = render(&built[0], &wide_cfg());
        let o = rendered
            .split("outcome: \"")
            .nth(1)
            .and_then(|r| r.split('"').next())
            .unwrap_or_else(|| panic!("{rendered}"));
        assert_eq!(o.chars().count(), 100, "{rendered}");
        assert!(o.ends_with('…'));
        assert!(!rendered.contains("first line"), "{rendered}");
        // Every cap, down to the minimum, cuts on a char boundary and keeps the tag closed.
        for bytes in 120..=240 {
            let cfg = LogConfig {
                marker_bytes: bytes,
                ..wide_cfg()
            };
            let capped = render(&built[0], &cfg);
            assert!(capped.len() <= bytes as usize, "{bytes}: {capped}");
            assert!(capped.ends_with("</log>"), "{bytes}: {capped}");
        }
    }
}
