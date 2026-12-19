//! Pure terminal composer model & command history state.
//!
//! Ports `crates/desktop/ui/src/components/cloud/terminal-composer-model.ts` in full,
//! plus interactive command history (`↑` / `↓`) for the terminal composer.

use crate::wire::types::{CreateSessionOptions, Retention, SessionKind, SessionSummary};

/// Metadata hint embedded in `[attached terminal …]` message prefixes so the model knows which
/// tools can inspect or drive the terminal (`terminal-composer-model.ts:TERMINAL_COMPOSER_META`).
pub const TERMINAL_COMPOSER_META: &str =
    "you can read, send input, or wait on this terminal with terminal_read / terminal_send / terminal_wait";

/// Input history buffer with Up/Down navigation (`↑`/`↓`) and saved in-progress draft.
///
/// Keeps frozen fields `pub entries: Vec<String>` and `pub cursor: Option<usize>` verbatim.
#[derive(Clone, Debug, Default)]
pub struct ComposerHistory {
    pub entries: Vec<String>,
    pub cursor: Option<usize>,
    /// Unsubmitted draft text saved when the user first presses `↑` into history.
    pub saved_draft: String,
}

impl ComposerHistory {
    /// Record a submitted entry (skipping blanks and consecutive duplicates) and reset navigation.
    pub fn push(&mut self, entry: String) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            self.reset();
            return;
        }
        if self.entries.last().map(String::as_str) != Some(trimmed) {
            self.entries.push(trimmed.to_owned());
            if self.entries.len() > 200 {
                let overflow = self.entries.len() - 200;
                self.entries.drain(0..overflow);
            }
        }
        self.reset();
    }

    /// Navigate backward (`↑`) through history. Returns the text to load into the composer,
    /// or `None` if history is empty or already at the oldest entry.
    pub fn prev(&mut self, current_text: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let next_idx = match self.cursor {
            None => {
                self.saved_draft = current_text.to_owned();
                self.entries.len() - 1
            }
            Some(0) => return None,
            Some(idx) => idx - 1,
        };
        self.cursor = Some(next_idx);
        self.entries.get(next_idx).cloned()
    }

    /// Navigate forward (`↓`) toward newer entries and eventually back to the saved draft.
    pub fn next(&mut self) -> Option<String> {
        let idx = self.cursor?;
        if idx + 1 < self.entries.len() {
            let next_idx = idx + 1;
            self.cursor = Some(next_idx);
            self.entries.get(next_idx).cloned()
        } else {
            self.cursor = None;
            let draft = std::mem::take(&mut self.saved_draft);
            Some(draft)
        }
    }

    /// Clear cursor and saved draft after manual edit or submission.
    pub fn reset(&mut self) {
        self.cursor = None;
        self.saved_draft.clear();
    }
}

/// Terminal attachment reference passed into [`with_terminal_attachment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalComposerRef {
    pub id: String,
    pub title: String,
    pub meta: String,
}

/// Stable terminal reference string that sessions use (`shell` or `shell@engine`).
pub fn terminal_attachment_id(engine: &str, shell: &str) -> String {
    let trimmed_engine = engine.trim();
    if trimmed_engine.is_empty() || trimmed_engine == "local" {
        shell.to_owned()
    } else {
        format!("{shell}@{trimmed_engine}")
    }
}

/// Case-insensitive comparison for terminal attachment IDs (`sameTerminalAttachmentId`).
pub fn same_terminal_attachment_id(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Build the attachment ref for a live terminal (`terminalComposerRef`).
pub fn terminal_composer_ref(engine: &str, shell: &str, title: &str) -> TerminalComposerRef {
    let id = terminal_attachment_id(engine, shell);
    let trimmed_title = title.trim();
    TerminalComposerRef {
        id: id.clone(),
        title: if trimmed_title.is_empty() {
            id
        } else {
            trimmed_title.to_owned()
        },
        meta: TERMINAL_COMPOSER_META.to_owned(),
    }
}

fn sanitize_bracket_field(value: &str) -> String {
    value
        .replace(['[', ']'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Prepend `[attached terminal <id> | <title> | <meta>]` unless the message already starts with an
/// attachment for the same terminal id (`withTerminalAttachment`).
pub fn with_terminal_attachment(text: &str, r: &TerminalComposerRef) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if has_terminal_attachment_prefix(trimmed, &r.id) {
        return trimmed.to_owned();
    }
    let id = sanitize_bracket_field(&r.id);
    let title = sanitize_bracket_field(&r.title);
    let meta = sanitize_bracket_field(&r.meta);
    let mut parts = vec![format!("attached terminal {id}")];
    if !title.is_empty() && title != id {
        parts.push(title);
    }
    if !meta.is_empty() {
        parts.push(meta);
    }
    format!("[{}]\n{trimmed}", parts.join(" | "))
}

fn has_terminal_attachment_prefix(trimmed: &str, id: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("[attached terminal ") else {
        return false;
    };
    let Some(close) = rest.find(']') else {
        return false;
    };
    let header = &rest[..close];
    let first_field = header.split('|').next().unwrap_or(header).trim();
    same_terminal_attachment_id(first_field, id)
}

/// Resolve the effective engine id for a target (`"local"` or `""` maps to `self_engine`).
pub fn normalize_engine(target_engine: &str, self_engine: &str) -> String {
    let target = target_engine.trim();
    if target.is_empty() || target == "local" {
        self_engine.trim().to_owned()
    } else {
        target.to_owned()
    }
}

/// True when `session` runs on `target_engine` (`isSessionOnEngine`).
pub fn is_session_on_engine(
    session: &SessionSummary,
    target_engine: &str,
    self_engine: &str,
) -> bool {
    let normalized = normalize_engine(target_engine, self_engine);
    if normalized.is_empty() || normalized == self_engine.trim() {
        session.here || session.owner.is_empty() || session.owner == self_engine.trim()
    } else {
        session.owner == normalized
    }
}

/// Filter root, non-archived, non-desk chat sessions running on `target_engine`
/// (`sessionsForEngine`), sorted newest-updated first.
pub fn sessions_for_engine<'a>(
    sessions: &'a [SessionSummary],
    target_engine: &str,
    self_engine: &str,
) -> Vec<&'a SessionSummary> {
    let mut out: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| {
            s.parent.is_none()
                && s.archived_at.is_none()
                && s.desk.is_none()
                && matches!(s.kind, SessionKind::Chat | SessionKind::Observed)
                && is_session_on_engine(s, target_engine, self_engine)
        })
        .collect();
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    out
}

/// Input placeholder matching `terminalComposerPlaceholder` in `terminal-composer-model.ts`.
pub fn terminal_composer_placeholder(session_title: Option<&str>, machine_name: &str) -> String {
    match session_title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(title) => format!("Message {title} about this terminal…"),
        None => {
            let machine = machine_name.trim();
            if machine.is_empty() {
                "Ask about this terminal…".to_owned()
            } else {
                format!("Start a session on {machine} about this terminal…")
            }
        }
    }
}

/// Build `CreateSessionOptions` for creating a new session bound to this terminal's engine and cwd
/// (`createSessionOptionsForTerminal`).
pub fn create_session_options_for_terminal(
    engine: &str,
    self_engine: &str,
    cwd: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    harness: Option<&str>,
) -> CreateSessionOptions {
    let target = normalize_engine(engine, self_engine);
    let remote_engine = if target.is_empty() || target == self_engine.trim() {
        None
    } else {
        Some(target)
    };
    CreateSessionOptions {
        engine: remote_engine,
        cwd: cwd
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        model: model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        effort: effort
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        harness: harness
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        retention: Some(Retention::Durable),
        ..CreateSessionOptions::default()
    }
}
