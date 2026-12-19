//! Pure formatting & parsing helpers for live terminals and terminal history.
//!
//! Ports formatting helpers from:
//! - `crates/desktop/ui/src/components/cloud/TerminalHistoryViewer.tsx`
//! - `crates/desktop/ui/src/components/cloud/TerminalsList.tsx`
//! - `crates/desktop/ui/src/components/cloud/NodeTerminal.tsx`

use crate::bg::local_utc_offset_ms;
use crate::wire::types::{JobExit, Key, TerminalKind, TerminalRecord, TerminalState};

use super::HistoryTab;

/// Format a duration in milliseconds (`Xs`, `Xm Ys`, `Xh Ym`).
///
/// Frozen seam signature kept verbatim.
pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1_000;
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    let total_mins = total_secs / 60;
    let secs = total_secs % 60;
    if total_mins < 60 {
        return format!("{total_mins}m {secs}s");
    }
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    format!("{hours}h {mins}m")
}

/// Format elapsed duration between `started_ms` and `ended_ms.unwrap_or(now_ms)`.
pub fn format_duration(started_ms: i64, ended_ms: Option<i64>, now_ms: i64) -> String {
    let end = ended_ms.unwrap_or(now_ms);
    let delta = end.saturating_sub(started_ms).max(0) as u64;
    format_duration_ms(delta)
}

/// Format elapsed seconds (`TerminalInfo.secs`).
pub fn format_secs(secs: u64) -> String {
    format_duration_ms(secs.saturating_mul(1_000))
}

/// Format a byte count (`B`, `KiB`, `MiB`, `GiB`) matching `TerminalHistoryViewer.tsx:formatBytes`.
pub fn format_bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    if n < 1024 * 1024 {
        return format!("{:.1} KiB", n as f64 / 1024.0);
    }
    if n < 1024 * 1024 * 1024 {
        return format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0));
    }
    format!("{:.2} GiB", n as f64 / (1024.0 * 1024.0 * 1024.0))
}

/// Format a unix-ms timestamp as local `HH:MM:SS` without blocking or spawning subprocesses.
pub fn format_clock(ms: i64) -> String {
    let offset_ms = local_utc_offset_ms(ms);
    let local_secs = ms.saturating_add(offset_ms).div_euclid(1_000);
    let sec_of_day = local_secs.rem_euclid(86_400);
    let h = sec_of_day / 3_600;
    let m = (sec_of_day % 3_600) / 60;
    let s = sec_of_day % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Compact relative age label for history lists (`just now`, `4m ago`, `2h ago`, `3d ago`).
pub fn format_relative_age(at_ms: i64, now_ms: i64) -> String {
    let delta_secs = now_ms.saturating_sub(at_ms).max(0) / 1_000;
    if delta_secs < 45 {
        return "just now".to_owned();
    }
    let mins = delta_secs / 60;
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = hours / 24;
    if days < 30 {
        return format!("{days}d ago");
    }
    let months = days / 30;
    format!("{months}mo ago")
}

/// Format a wire [`Key`] for timeline `<kbd>` pills (`TerminalHistoryViewer.tsx:formatKey`).
pub fn format_key(key: &Key) -> String {
    match key {
        Key::Enter => "enter".to_owned(),
        Key::Tab => "tab".to_owned(),
        Key::ShiftTab => "shift+tab".to_owned(),
        Key::Escape => "esc".to_owned(),
        Key::CtrlC => "ctrl+c".to_owned(),
        Key::CtrlD => "ctrl+d".to_owned(),
        Key::CtrlZ => "ctrl+z".to_owned(),
        Key::CtrlL => "ctrl+l".to_owned(),
        Key::Up => "up".to_owned(),
        Key::Down => "down".to_owned(),
        Key::Left => "left".to_owned(),
        Key::Right => "right".to_owned(),
        Key::Home => "home".to_owned(),
        Key::End => "end".to_owned(),
        Key::PageUp => "page_up".to_owned(),
        Key::PageDown => "page_down".to_owned(),
        Key::Insert => "insert".to_owned(),
        Key::Backspace => "backspace".to_owned(),
        Key::Delete => "delete".to_owned(),
        Key::Ctrl(ch) => format!("ctrl+{ch}"),
        Key::Alt(ch) => format!("alt+{ch}"),
        Key::F(n) => format!("F{n}"),
        Key::Paste(text) => format!("paste({} chars)", text.chars().count()),
    }
}

/// Human-readable kind badge label (`TerminalHistoryViewer.tsx:kindLabel`).
pub fn kind_label(kind: TerminalKind) -> &'static str {
    match kind {
        TerminalKind::AgentPty => "Agent PTY",
        TerminalKind::OwnerPty => "Owner terminal",
        TerminalKind::ShellJob => "Shell job",
    }
}

/// Status badge label for a [`TerminalRecord`].
pub fn state_badge_label(record: &TerminalRecord) -> String {
    match record.state {
        TerminalState::Running => "running".to_owned(),
        TerminalState::Lost => "lost".to_owned(),
        TerminalState::Settled => record
            .exit
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("settled")
            .to_owned(),
    }
}

/// Format a [`JobExit`] identically to the engine's `to_string()` spelling.
pub fn exit_text(exit: &JobExit) -> String {
    match exit {
        JobExit::Exited(code) => format!("exited {code}"),
        JobExit::Timeout => "timeout".to_owned(),
        JobExit::Killed => "killed".to_owned(),
        JobExit::Lost => "lost".to_owned(),
    }
}

/// Map engine RPC error codes to user-friendly terminal launch errors (`TerminalsList.tsx:formatError`).
pub fn format_terminal_error(code: Option<i64>, message: &str, node_name: &str) -> String {
    match code {
        Some(-32010) => format!("{node_name} is offline or unreachable."),
        Some(-32012) => format!("{node_name} didn't answer in time."),
        Some(-32011) => format!("{node_name} isn't in this mesh."),
        Some(-32601) => {
            format!("{node_name}'s engine is too old for remote terminals — update it.")
        }
        _ => {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                format!("Could not open terminal on {node_name}.")
            } else {
                trimmed.to_owned()
            }
        }
    }
}

/// Parsed URL fragment (`#commands`, `#timeline`, `#events`, `#cmd-3`, `#L42`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedTerminalHash {
    pub tab: Option<HistoryTab>,
    pub command_seq: Option<u32>,
    pub line: Option<u32>,
}

/// Parse a URL hash fragment on `/terminals/:id` matching `TerminalHistoryViewer.tsx`.
pub fn parse_terminal_hash(raw: &str) -> ParsedTerminalHash {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.is_empty() {
        return ParsedTerminalHash::default();
    }
    if trimmed.eq_ignore_ascii_case("commands") {
        return ParsedTerminalHash {
            tab: Some(HistoryTab::Commands),
            ..Default::default()
        };
    }
    if trimmed.eq_ignore_ascii_case("timeline") || trimmed.eq_ignore_ascii_case("events") {
        return ParsedTerminalHash {
            tab: Some(HistoryTab::Timeline),
            ..Default::default()
        };
    }
    if trimmed.eq_ignore_ascii_case("transcript") {
        return ParsedTerminalHash {
            tab: Some(HistoryTab::Transcript),
            ..Default::default()
        };
    }
    if let Some(rest) = trimmed
        .strip_prefix("cmd-")
        .or_else(|| trimmed.strip_prefix("CMD-"))
        && let Ok(seq) = rest.parse::<u32>()
        && seq > 0
    {
        return ParsedTerminalHash {
            tab: Some(HistoryTab::Commands),
            command_seq: Some(seq),
            line: None,
        };
    }
    if let Some(rest) = trimmed
        .strip_prefix('L')
        .or_else(|| trimmed.strip_prefix('l'))
        && let Ok(line) = rest.parse::<u32>()
        && line > 0
    {
        return ParsedTerminalHash {
            tab: Some(HistoryTab::Transcript),
            command_seq: None,
            line: Some(line),
        };
    }
    ParsedTerminalHash::default()
}

/// Return a compact one-line display title for a [`TerminalRecord`].
pub fn record_display_title(record: &TerminalRecord) -> String {
    if let Some(name) = record.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_owned();
    }
    let cmd = record.command.trim();
    if !cmd.is_empty() {
        return cmd.to_owned();
    }
    record.id.clone()
}
