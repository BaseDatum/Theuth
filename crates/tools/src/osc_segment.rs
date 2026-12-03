//! Best-effort OSC 133 (`A`/`B`/`C`/`D`) + OSC 7 command segmentation state
//! machine with input-timeline fallback (design doc 232 §4.1).
//!
//! Fed marks from `scan_marks` (`A` Ready, `B` PromptEnd, `C` Start, `D` End),
//! OSC 7 cwd updates, actor-attributed input events, and terminal exit.
//!
//! - When at least one `OSC 133 ; C` mark arrives, `has_shell_integration()`
//!   becomes `true` and each command produces a [`TerminalCommand`] row with
//!   scrubbed `command_text` and bounded scrubbed `output_preview` (<= 2048 B).
//! - When `B` (PromptEnd) is absent or empty, `command_text` falls back to the
//!   last non-suppressed line typed via [`CommandSegmenter::on_input`].
//! - When a shell emits zero `C` marks, `has_shell_integration()` stays `false`
//!   and callers fall back cleanly to the scrubbed [`InputTimelineEntry`] log
//!   (or persisted `events.jsonl`).

/// 232-MIRROR(L4): local mirror of §1 types from `crates/tools/src/terminal_history.rs`
/// until L1 + L2 merge and expose `crate::terminal_history`. Integrator replaces
/// `pub use mirror::{...};` with `pub use crate::terminal_history::{...};` and
/// deletes `mod mirror`.
pub mod mirror {
    use std::fmt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};

    /// 26-char uppercase Crockford Base32 ULID: `^[0-9A-HJKMNP-TV-Z]{26}$`.
    #[derive(
        Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        JsonSchema,
    )]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    #[serde(transparent)]
    pub struct TerminalRecordId(pub String);

    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static LAST_SEQ: AtomicU64 = AtomicU64::new(0);

    impl TerminalRecordId {
        /// Mint a fresh, monotonic Crockford Base32 ULID.
        pub fn generate() -> Self {
            const B32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
                & ((1u64 << 48) - 1);

            let prev = LAST_MS.load(Ordering::Relaxed);
            let ts = now_ms.max(prev);
            let rand_lo: u128 = if ts == prev {
                let seq = LAST_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                ((uuid::Uuid::new_v4().as_u128() & 0xFFFF_FFFF) << 48) | (seq as u128)
            } else {
                LAST_MS.store(ts, Ordering::Relaxed);
                let r = uuid::Uuid::new_v4().as_u128() & ((1u128 << 80) - 1);
                LAST_SEQ.store((r & 0xFFFF_FFFF_FFFF) as u64, Ordering::Relaxed);
                r
            };
            let n: u128 = ((ts as u128) << 80) | (rand_lo & ((1u128 << 80) - 1));
            let s: String = (0..26)
                .rev()
                .map(|i| char::from(B32[((n >> (i * 5)) & 31) as usize]))
                .collect();
            Self(s)
        }

        /// Validate and wrap a 26-char Crockford Base32 ULID.
        pub fn parse(s: &str) -> Result<Self, String> {
            if s.len() != 26 {
                return Err(format!("invalid terminal record id `{s}`: expected 26 chars"));
            }
            if !s
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'T' | b'V'..=b'Z'))
            {
                return Err(format!("invalid terminal record id `{s}`: invalid Crockford Base32"));
            }
            Ok(Self(s.to_owned()))
        }

        /// Underlying ULID string slice.
        pub fn as_str(&self) -> &str {
            &self.0
        }

        /// Canonical deep-link URI: `theuth://terminals/<ulid>`.
        pub fn href(&self) -> String {
            format!("theuth://terminals/{}", self.0)
        }
    }

    impl fmt::Display for TerminalRecordId {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    /// OSC 133 mark kind mirrored on `TerminalEvent::Mark`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    #[serde(rename_all = "snake_case")]
    pub enum OscMarkKind {
        /// OSC 133 ; A (prompt start).
        Ready,
        /// OSC 133 ; B (prompt end / command input start).
        PromptEnd,
        /// OSC 133 ; C (command execution start / output start).
        Start,
        /// OSC 133 ; D[;exit] (command finished).
        End,
    }

    /// One segmented command inside a terminal (`terminal_commands` table).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    pub struct TerminalCommand {
        /// 26-char Crockford Base32 ULID primary key (single-column PK for `replica::attach`).
        pub id: String,
        /// Owning terminal record id.
        pub terminal_id: TerminalRecordId,
        /// 1-based command sequence number within this terminal.
        pub seq: u32,
        /// Scrubbed command text (between OSC 133 B and C, or fallback input line); `None` if unavailable.
        pub command_text: Option<String>,
        /// Working directory when the command ran (from OSC 7 or terminal `last_cwd`).
        pub cwd: Option<String>,
        /// Exit code from `OSC 133 ; D ; <code>`; `None` while running or if interrupted without D.
        pub exit_code: Option<i32>,
        /// Command start timestamp (unix ms).
        pub started_ms: i64,
        /// Command end timestamp (unix ms), if finished.
        pub ended_ms: Option<i64>,
        /// Start byte offset in `raw.log` (uncompressed logical offsets).
        pub raw_start: u64,
        /// End byte offset in `raw.log`, if finished.
        pub raw_end: Option<u64>,
        /// Start byte offset in `plain.txt`.
        pub plain_start: u64,
        /// End byte offset in `plain.txt`, if finished.
        pub plain_end: Option<u64>,
        /// Bounded scrubbed output preview (<= 2048 bytes, head+tail), replicated across the mesh.
        pub output_preview: String,
    }
}

pub use mirror::{OscMarkKind, TerminalCommand, TerminalRecordId};

/// Maximum UTF-8 byte length of replicated `TerminalCommand::output_preview`
/// (contract §1: `<= 2048 bytes, head+tail`).
pub const MAX_OUTPUT_PREVIEW_BYTES: usize = 2048;

/// Maximum UTF-8 byte length of `TerminalCommand::command_text`.
const MAX_COMMAND_TEXT_BYTES: usize = 4096;

/// Maximum entries retained in the in-memory unmarked input-timeline fallback.
const MAX_TIMELINE_ENTRIES: usize = 512;

/// Maximum bytes kept in the active prompt line-editing buffer.
const MAX_PENDING_INPUT_BYTES: usize = 4096;

/// Sentinel inserted between head and tail when `output_preview` is truncated.
const PREVIEW_TRUNC_SENTINEL: &str = "\n... [truncated] ...\n";

/// One scrubbed entry in the unmarked input-timeline fallback when a shell
/// produces no OSC 133 marks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputTimelineEntry {
    /// Timestamp when the input line was submitted (unix ms).
    pub at_ms: i64,
    /// Scrubbed input line; always `None` when `suppressed_echo_off == true`.
    pub text: Option<String>,
    /// True when input occurred with termios ECHO disabled (text omitted).
    pub suppressed_echo_off: bool,
    /// Tracked working directory when input occurred, if known.
    pub cwd: Option<String>,
}

/// Internal state of an active command opened by `OSC 133 ; C`.
#[derive(Clone, Debug)]
struct OpenCommand {
    id: String,
    seq: u32,
    command_text: Option<String>,
    cwd: Option<String>,
    started_ms: i64,
    raw_start: u64,
    plain_start: u64,
    output_head: String,
    output_tail: String,
    output_truncated: bool,
}

impl OpenCommand {
    fn push_output(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        const HEAD_CAP: usize = 512;
        const TAIL_CAP: usize = 1536;

        if !self.output_truncated {
            if self.output_head.len() + chunk.len() <= MAX_OUTPUT_PREVIEW_BYTES {
                self.output_head.push_str(chunk);
                return;
            }
            // Transition into head + tail ring.
            self.output_truncated = true;
            let combined = format!("{}{}", self.output_head, chunk);
            self.output_head = take_head_utf8(&combined, HEAD_CAP).to_owned();
            self.output_tail = take_tail_utf8(&combined, TAIL_CAP).to_owned();
        } else {
            self.output_tail.push_str(chunk);
            if self.output_tail.len() > TAIL_CAP {
                self.output_tail = take_tail_utf8(&self.output_tail, TAIL_CAP).to_owned();
            }
        }
    }

    fn buffered_preview(&self) -> String {
        if !self.output_truncated {
            bounded_preview(&self.output_head)
        } else {
            let combined = format!(
                "{}{}{}",
                self.output_head, PREVIEW_TRUNC_SENTINEL, self.output_tail
            );
            bounded_preview(&combined)
        }
    }
}

/// Per-terminal OSC 133/7 command segmentation state machine (design 232 §4.1).
#[derive(Clone, Debug)]
pub struct CommandSegmenter {
    terminal_id: TerminalRecordId,
    current_cwd: String,
    next_seq: u32,
    has_shell_integration: bool,
    open: Option<OpenCommand>,
    /// Prompt line buffer being edited since the last `A` / command end.
    editing_line: String,
    /// Most recent line submitted via Enter (`\r` / `\n`) before `C` arrived.
    last_submitted_line: Option<String>,
    /// Set if termios ECHO was off during the current prompt input (prevents
    /// secret leakage into `command_text`).
    suppressed_since_prompt: bool,
    /// Last `B` (PromptEnd) offsets observed in the current prompt.
    b_raw_offset: Option<u64>,
    b_plain_offset: Option<u64>,
    /// Bounded scrubbed input timeline for unmarked-shell fallback.
    timeline: Vec<InputTimelineEntry>,
}

impl CommandSegmenter {
    /// Create a fresh segmenter for `terminal_id` starting in `initial_cwd`.
    pub fn new(terminal_id: TerminalRecordId, initial_cwd: String) -> Self {
        Self {
            terminal_id,
            current_cwd: initial_cwd,
            next_seq: 0,
            has_shell_integration: false,
            open: None,
            editing_line: String::new(),
            last_submitted_line: None,
            suppressed_since_prompt: false,
            b_raw_offset: None,
            b_plain_offset: None,
            timeline: Vec::new(),
        }
    }

    /// Update the tracked working directory (e.g. from standalone `OSC 7`).
    pub fn on_cwd(&mut self, cwd: &str) {
        let trimmed = cwd.trim();
        if !trimmed.is_empty() {
            self.current_cwd = trimmed.to_owned();
        }
    }

    /// Most recently tracked working directory.
    pub fn current_cwd(&self) -> &str {
        &self.current_cwd
    }

    /// True once at least one `OSC 133 ; C` mark has segmented a command.
    pub fn has_shell_integration(&self) -> bool {
        self.has_shell_integration
    }

    /// True if a command opened by `OSC 133 ; C` is currently running.
    pub fn has_open_command(&self) -> bool {
        self.open.is_some()
    }

    /// Byte offsets recorded at the most recent `OSC 133 ; B` mark for the
    /// active prompt, if any.
    pub fn prompt_end_offsets(&self) -> Option<(u64, u64)> {
        Some((self.b_raw_offset?, self.b_plain_offset?))
    }

    /// Scrubbed input-event timeline for graceful fallback when
    /// `!has_shell_integration()`.
    pub fn input_timeline(&self) -> &[InputTimelineEntry] {
        &self.timeline
    }

    /// Feed incremental rendered plain-text output while a command is running
    /// so `output_preview` can be built even when `on_mark(End)` receives
    /// `plain_slice_since_b: None`.
    pub fn on_output_chunk(&mut self, text: &str) {
        if let Some(open) = self.open.as_mut() {
            open.push_output(text);
        }
    }

    /// Record actor input for both missing-`B` command-text fallback and the
    /// unmarked input-event timeline.
    ///
    /// When `suppressed_echo_off == true`, `text` is NEVER retained; any
    /// pending prompt buffer is cleared and marked suppressed so passwords
    /// cannot leak into `command_text` or `input_timeline()`.
    pub fn on_input(&mut self, at_ms: i64, text: Option<&str>, suppressed_echo_off: bool) {
        if suppressed_echo_off {
            self.suppressed_since_prompt = true;
            self.editing_line.clear();
            self.last_submitted_line = None;
            self.push_timeline(InputTimelineEntry {
                at_ms,
                text: None,
                suppressed_echo_off: true,
                cwd: self.cwd_opt(),
            });
            return;
        }

        let Some(raw_text) = text else {
            return;
        };
        if raw_text.is_empty() {
            return;
        }

        for ch in raw_text.chars() {
            match ch {
                '\r' | '\n' => {
                    let line = self.editing_line.trim().to_owned();
                    self.editing_line.clear();
                    if !line.is_empty() {
                        let scrubbed = scrub_command_text(&line);
                        if let Some(ref cmd) = scrubbed {
                            self.push_timeline(InputTimelineEntry {
                                at_ms,
                                text: Some(cmd.clone()),
                                suppressed_echo_off: false,
                                cwd: self.cwd_opt(),
                            });
                        }
                        self.last_submitted_line = scrubbed;
                    }
                }
                '\x08' | '\x7f' => {
                    // Backspace / DEL.
                    self.editing_line.pop();
                }
                '\x03' | '\x15' => {
                    // Ctrl-C / Ctrl-U clears the current prompt line.
                    self.editing_line.clear();
                }
                c if c.is_control() && c != '\t' => {}
                c => {
                    if self.editing_line.len() + c.len_utf8() <= MAX_PENDING_INPUT_BYTES {
                        self.editing_line.push(c);
                    }
                }
            }
        }
    }

    /// Process one OSC 133 mark (`Ready`/`PromptEnd`/`Start`/`End`).
    ///
    /// Returns `Some(TerminalCommand)` whenever a command finishes (normal `D`,
    /// interrupted command closed by a subsequent `A` or `C`).
    ///
    /// Parameter usage of `plain_slice_since_b`:
    /// - On [`OscMarkKind::Start`] (`C`): plain text between `B` and `C`, used
    ///   as primary source for `command_text` (falling back to `on_input`).
    /// - On [`OscMarkKind::End`] (`D`) or [`OscMarkKind::Ready`] (`A`) when an
    ///   open command is being finalized: optional command output plain-text
    ///   slice used to build bounded scrubbed `output_preview` (falls back to
    ///   chunks fed via [`Self::on_output_chunk`]).
    #[allow(clippy::too_many_arguments)]
    pub fn on_mark(
        &mut self,
        at_ms: i64,
        kind: OscMarkKind,
        exit_code: Option<i32>,
        cwd: Option<&str>,
        raw_offset: u64,
        plain_offset: u64,
        plain_slice_since_b: Option<&str>,
    ) -> Option<TerminalCommand> {
        // For `Ready`/`PromptEnd`/`Start`, update tracked cwd before opening
        // a new command; for `End`, preserve the open command's start cwd and
        // update `current_cwd` for subsequent commands.
        if kind != OscMarkKind::End
            && let Some(c) = cwd
        {
            self.on_cwd(c);
        }

        let finished = match kind {
            OscMarkKind::Ready => {
                // `A`: if a prior command was open without `D` (e.g. Ctrl-C),
                // finalize it with `exit_code = None`.
                let closed = self.close_open(
                    at_ms,
                    None,
                    raw_offset,
                    plain_offset,
                    plain_slice_since_b,
                );
                self.reset_prompt_state();
                closed
            }
            OscMarkKind::PromptEnd => {
                // `B`: mark start of user command input.
                self.b_raw_offset = Some(raw_offset);
                self.b_plain_offset = Some(plain_offset);
                None
            }
            OscMarkKind::Start => {
                // `C`: open a new command (closing any dangling open command first).
                let closed = self.close_open(at_ms, None, raw_offset, plain_offset, None);

                self.has_shell_integration = true;
                let command_text = self.extract_command_text(plain_slice_since_b);
                self.next_seq = self.next_seq.saturating_add(1);
                self.open = Some(OpenCommand {
                    id: TerminalRecordId::generate().0,
                    seq: self.next_seq,
                    command_text,
                    cwd: self.cwd_opt(),
                    started_ms: at_ms,
                    raw_start: raw_offset,
                    plain_start: plain_offset,
                    output_head: String::new(),
                    output_tail: String::new(),
                    output_truncated: false,
                });
                self.reset_prompt_state();
                closed
            }
            OscMarkKind::End => {
                // `D[;exit]`: close the currently open command, if any.
                let closed = self.close_open(
                    at_ms,
                    exit_code,
                    raw_offset,
                    plain_offset,
                    plain_slice_since_b,
                );
                if let Some(c) = cwd {
                    self.on_cwd(c);
                }
                closed
            }
        };

        finished
    }

    /// Finalize any still-open command when the terminal process exits.
    pub fn on_exit(
        &mut self,
        at_ms: i64,
        exit_code: Option<i32>,
        raw_offset: u64,
        plain_offset: u64,
        output_tail: &str,
    ) -> Option<TerminalCommand> {
        let slice = (!output_tail.is_empty()).then_some(output_tail);
        self.close_open(at_ms, exit_code, raw_offset, plain_offset, slice)
    }

    fn cwd_opt(&self) -> Option<String> {
        (!self.current_cwd.is_empty()).then(|| self.current_cwd.clone())
    }

    fn reset_prompt_state(&mut self) {
        self.editing_line.clear();
        self.last_submitted_line = None;
        self.suppressed_since_prompt = false;
        self.b_raw_offset = None;
        self.b_plain_offset = None;
    }

    fn extract_command_text(&self, plain_slice_since_b: Option<&str>) -> Option<String> {
        if self.suppressed_since_prompt {
            return None;
        }
        if let Some(slice) = plain_slice_since_b
            && let Some(cmd) = scrub_command_text(slice)
        {
            return Some(cmd);
        }
        if let Some(ref submitted) = self.last_submitted_line {
            return Some(submitted.clone());
        }
        scrub_command_text(&self.editing_line)
    }

    fn close_open(
        &mut self,
        at_ms: i64,
        exit_code: Option<i32>,
        raw_offset: u64,
        plain_offset: u64,
        explicit_output: Option<&str>,
    ) -> Option<TerminalCommand> {
        let open = self.open.take()?;
        let output_preview = match explicit_output {
            Some(s) => bounded_preview(s),
            None => open.buffered_preview(),
        };
        Some(TerminalCommand {
            id: open.id,
            terminal_id: self.terminal_id.clone(),
            seq: open.seq,
            command_text: open.command_text,
            cwd: open.cwd,
            exit_code,
            started_ms: open.started_ms,
            ended_ms: Some(at_ms),
            raw_start: open.raw_start,
            raw_end: Some(raw_offset.max(open.raw_start)),
            plain_start: open.plain_start,
            plain_end: Some(plain_offset.max(open.plain_start)),
            output_preview,
        })
    }

    fn push_timeline(&mut self, entry: InputTimelineEntry) {
        if self.timeline.len() >= MAX_TIMELINE_ENTRIES {
            self.timeline.remove(0);
        }
        self.timeline.push(entry);
    }
}

/// Trim, redact through `tools::secrets::redact`, and cap a command string.
fn scrub_command_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let redacted = crate::secrets::redact(trimmed);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(take_head_utf8(trimmed, MAX_COMMAND_TEXT_BYTES).to_owned())
}

/// Scrub `text` through `tools::secrets::redact` and bound to
/// [`MAX_OUTPUT_PREVIEW_BYTES`] (<= 2048 bytes, 25% head + 75% tail).
pub fn bounded_preview(text: &str) -> String {
    let redacted = crate::secrets::redact(text);
    let trimmed = redacted.trim_matches('\0');
    if trimmed.len() <= MAX_OUTPUT_PREVIEW_BYTES {
        return trimmed.to_owned();
    }
    let budget = MAX_OUTPUT_PREVIEW_BYTES.saturating_sub(PREVIEW_TRUNC_SENTINEL.len());
    let head_cap = budget / 4;
    let tail_cap = budget - head_cap;
    let head = take_head_utf8(trimmed, head_cap);
    let tail = take_tail_utf8(trimmed, tail_cap);
    let mut out = String::with_capacity(head.len() + PREVIEW_TRUNC_SENTINEL.len() + tail.len());
    out.push_str(head);
    out.push_str(PREVIEW_TRUNC_SENTINEL);
    out.push_str(tail);
    out
}

fn take_head_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn take_tail_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;

    #[test]
    fn osc_segment_full_a_b_c_d_lifecycle_and_cwd() {
        let tid = TerminalRecordId::generate();
        let mut seg = CommandSegmenter::new(tid.clone(), "/Users/alice".into());
        assert!(!seg.has_shell_integration());

        // Prompt 1: A -> B -> C -> D(0)
        assert!(
            seg.on_mark(1000, OscMarkKind::Ready, None, Some("/Users/alice/proj"), 10, 5, None)
                .is_none()
        );
        assert!(
            seg.on_mark(1010, OscMarkKind::PromptEnd, None, None, 25, 15, None)
                .is_none()
        );
        assert_eq!(seg.prompt_end_offsets(), Some((25, 15)));
        assert!(
            seg.on_mark(
                1050,
                OscMarkKind::Start,
                None,
                None,
                40,
                28,
                Some("  cargo test --lib \r\n"),
            )
            .is_none()
        );
        assert!(seg.has_shell_integration());
        assert!(seg.has_open_command());

        let cmd1 = seg
            .on_mark(
                2000,
                OscMarkKind::End,
                Some(0),
                Some("/Users/alice/other"),
                500,
                300,
                Some("test result: ok. 12 passed"),
            )
            .expect("command 1 finalized");

        assert!(TerminalRecordId::parse(&cmd1.id).is_ok());
        assert_eq!(cmd1.terminal_id, tid);
        assert_eq!(cmd1.seq, 1);
        assert_eq!(cmd1.command_text.as_deref(), Some("cargo test --lib"));
        assert_eq!(cmd1.cwd.as_deref(), Some("/Users/alice/proj"));
        assert_eq!(cmd1.exit_code, Some(0));
        assert_eq!(cmd1.started_ms, 1050);
        assert_eq!(cmd1.ended_ms, Some(2000));
        assert_eq!((cmd1.raw_start, cmd1.raw_end), (40, Some(500)));
        assert_eq!((cmd1.plain_start, cmd1.plain_end), (28, Some(300)));
        assert_eq!(cmd1.output_preview, "test result: ok. 12 passed");

        // Cwd updated on D applies to the NEXT command.
        assert_eq!(seg.current_cwd(), "/Users/alice/other");
        assert!(!seg.has_open_command());

        // Stray D with no open command (e.g. empty Enter in Bash 4.4+) is ignored.
        assert!(
            seg.on_mark(2010, OscMarkKind::End, Some(0), None, 510, 305, None)
                .is_none()
        );
    }

    #[test]
    fn osc_segment_missing_b_falls_back_to_input_with_line_editing() {
        let tid = TerminalRecordId::generate();
        let mut seg = CommandSegmenter::new(tid, "/tmp".into());

        seg.on_mark(100, OscMarkKind::Ready, None, None, 0, 0, None);
        // Simulate typing `echo wrx<BS>ong` then Ctrl-U then `ls -la\r`.
        seg.on_input(110, Some("echo wrx\x7fong\x15"), false);
        seg.on_input(120, Some("ls -l"), false);
        seg.on_input(130, Some("a\r"), false);

        // Shell emits C without B (`plain_slice_since_b: None`).
        assert!(
            seg.on_mark(140, OscMarkKind::Start, None, None, 20, 10, None)
                .is_none()
        );
        seg.on_output_chunk("file1.rs\nfile2.rs\n");
        let cmd = seg
            .on_mark(200, OscMarkKind::End, Some(0), None, 80, 40, None)
            .expect("command finalized");
        assert_eq!(cmd.seq, 1);
        assert_eq!(cmd.command_text.as_deref(), Some("ls -la"));
        assert_eq!(cmd.output_preview, "file1.rs\nfile2.rs\n");
    }

    #[test]
    fn osc_segment_ctrl_c_missing_d_finalizes_on_next_ready_with_none_exit() {
        let tid = TerminalRecordId::generate();
        let mut seg = CommandSegmenter::new(tid, "/work".into());

        seg.on_mark(10, OscMarkKind::Ready, None, None, 0, 0, None);
        seg.on_mark(20, OscMarkKind::PromptEnd, None, None, 5, 5, None);
        seg.on_mark(30, OscMarkKind::Start, None, None, 15, 15, Some("sleep 999"));
        seg.on_output_chunk("^C\n");

        // Next prompt A arrives without D!
        let interrupted = seg
            .on_mark(500, OscMarkKind::Ready, None, None, 40, 20, None)
            .expect("interrupted command finalized on A");
        assert_eq!(interrupted.seq, 1);
        assert_eq!(interrupted.command_text.as_deref(), Some("sleep 999"));
        assert_eq!(interrupted.exit_code, None);
        assert_eq!(interrupted.ended_ms, Some(500));
        assert_eq!(interrupted.output_preview, "^C\n");
        assert!(!seg.has_open_command());
    }

    #[test]
    fn osc_segment_on_exit_closes_open_command_and_bounds_preview() {
        let tid = TerminalRecordId::generate();
        let mut seg = CommandSegmenter::new(tid, "/work".into());

        seg.on_mark(10, OscMarkKind::Start, None, None, 0, 0, Some("big-dump"));
        let big = format!("HEAD_MARKER:{}:TAIL_MARKER", "x".repeat(5000));
        let cmd = seg
            .on_exit(999, Some(137), 6000, 5024, &big)
            .expect("open command closed on exit");
        assert_eq!(cmd.exit_code, Some(137));
        assert_eq!(cmd.ended_ms, Some(999));
        assert!(
            cmd.output_preview.len() <= MAX_OUTPUT_PREVIEW_BYTES,
            "preview len {} > {}",
            cmd.output_preview.len(),
            MAX_OUTPUT_PREVIEW_BYTES
        );
        assert!(cmd.output_preview.starts_with("HEAD_MARKER:"));
        assert!(cmd.output_preview.ends_with(":TAIL_MARKER"));
        assert!(cmd.output_preview.contains("... [truncated] ..."));
    }

    #[test]
    fn osc_segment_unmarked_shell_stays_false_and_keeps_input_timeline() {
        let tid = TerminalRecordId::generate();
        let mut seg = CommandSegmenter::new(tid, "/home/bob".into());

        seg.on_input(100, Some("git status\r"), false);
        seg.on_input(200, Some("supersecretpassword\r"), true);
        seg.on_cwd("/home/bob/repo");
        seg.on_input(300, Some("cargo check\n"), false);

        assert!(!seg.has_shell_integration());
        assert!(seg.on_exit(400, Some(0), 100, 50, "done").is_none());

        let tl = seg.input_timeline();
        assert_eq!(tl.len(), 3);
        assert_eq!(tl[0].text.as_deref(), Some("git status"));
        assert!(!tl[0].suppressed_echo_off);
        assert_eq!(tl[1].text, None);
        assert!(tl[1].suppressed_echo_off);
        assert_eq!(tl[2].text.as_deref(), Some("cargo check"));
        assert_eq!(tl[2].cwd.as_deref(), Some("/home/bob/repo"));
    }

    #[test]
    fn osc_segment_echo_off_suppresses_command_text_even_with_b_mark() {
        let tid = TerminalRecordId::generate();
        let mut seg = CommandSegmenter::new(tid, "/tmp".into());

        seg.on_mark(10, OscMarkKind::Ready, None, None, 0, 0, None);
        seg.on_mark(20, OscMarkKind::PromptEnd, None, None, 5, 5, None);
        seg.on_input(30, Some("secret-token\r"), true);
        seg.on_mark(
            40,
            OscMarkKind::Start,
            None,
            None,
            20,
            10,
            Some("secret-token"),
        );
        let cmd = seg
            .on_mark(50, OscMarkKind::End, Some(0), None, 30, 15, Some("ok"))
            .unwrap();
        assert_eq!(cmd.command_text, None);
    }
}
