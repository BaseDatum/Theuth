//! Durable terminal history recorder (design 232 §2).
//!
//! Writes scrubbed `raw.log` (compressed to `raw.log.zst` on close), rendered
//! & post-scrubbed `plain.txt`, and actor-attributed `events.jsonl` under
//! `<data_dir>/terminals/<ulid>/`, reporting metadata checkpoints and
//! finalization through [`crate::Journal`].

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use runtime::SessionId;
use tokio::sync::Semaphore;

use crate::osc_segment::CommandSegmenter;
use crate::pty::{Key, Mark, MarkKind};
#[cfg(not(target_os = "ios"))]
use crate::render::{IncrementalRenderer, RenderOptions};
use crate::terminal_history::{
    Actor, OscMarkKind, TerminalEvent, TerminalFinalize, TerminalHistoryConfig, TerminalKind,
    TerminalRecord, TerminalRecordId, TerminalState, events_jsonl_path, plain_txt_path,
    raw_log_path, raw_zst_path, terminal_dir,
};

/// Maximum concurrent background `vt100` plain-text renders across the process (232 §2.5).
const MAX_CONCURRENT_RENDERS: usize = 2;

/// Idle flush timeout for the streaming overlap-scrubber carry buffer (232 §2.4).
pub(crate) const CARRY_IDLE_FLUSH: Duration = Duration::from_millis(250);

/// Idle render trigger interval for active PTYs (232 §2.5).
pub(crate) const RENDER_IDLE_DELAY: Duration = Duration::from_secs(5);

/// Maximum overlap carry buffer cap in bytes (234 §2.4).
const MAX_CARRY_BYTES: usize = 4096;

/// Bounded command channel capacity for the dedicated background writer task (234 §2.4).
const WRITER_CHANNEL_CAP: usize = 512;

/// Scrollback kept inside the background `IncrementalRenderer`.
#[cfg(not(target_os = "ios"))]
const RENDER_SCROLLBACK: usize = 10_000;

static RENDER_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT_RENDERS)));

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Create a directory (and parents) with `0o700` permissions on the leaf on Unix.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Open a file with `0o600` mode on Unix.
fn open_private(path: &Path, create_new: bool, append: bool) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true);
    if create_new {
        opts.create_new(true);
    } else if append {
        opts.create(true).append(true);
    } else {
        opts.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Mapping between raw terminal bytes (which may contain ANSI CSI/OSC/ESC sequences
/// and invalid UTF-8 bytes) and their ANSI-stripped UTF-8 plain-text view.
struct AnsiPlainMap {
    plain: String,
    /// For each byte index in `plain`, the inclusive start byte offset in `raw`.
    raw_starts: Vec<usize>,
    /// For each byte index in `plain`, the exclusive end byte offset in `raw`.
    raw_ends: Vec<usize>,
    /// Complete ANSI escape ranges `[start..end)` in `raw`, in ascending order.
    ansi_ranges: Vec<Range<usize>>,
    /// Raw offset where any trailing incomplete ANSI/UTF-8 sequence begins (`raw.len()` if none).
    complete_raw_end: usize,
}

/// Build an [`AnsiPlainMap`] over `raw`. When `keep_trailing_incomplete` is true
/// (streaming `push`), an incomplete ESC/CSI/OSC or UTF-8 sequence at the very end
/// of `raw` stops the scan so it stays in the carry buffer until completed or flushed.
fn build_ansi_plain_map(raw: &[u8], keep_trailing_incomplete: bool) -> AnsiPlainMap {
    const MAX_CSI_LEN: usize = 256;
    const MAX_OSC_LEN: usize = 4096;

    let mut plain = String::with_capacity(raw.len());
    let mut raw_starts = Vec::with_capacity(raw.len());
    let mut raw_ends = Vec::with_capacity(raw.len());
    let mut ansi_ranges = Vec::new();
    let mut complete_raw_end = raw.len();
    let mut i = 0usize;

    while i < raw.len() {
        let b = raw[i];
        if b == 0x1b {
            if i + 1 >= raw.len() {
                if keep_trailing_incomplete {
                    complete_raw_end = i;
                    break;
                }
                ansi_ranges.push(i..raw.len());
                i = raw.len();
                continue;
            }
            match raw[i + 1] {
                b'[' => {
                    // CSI: ESC [ <param/intermediate 0x20..=0x3f>* <final 0x40..=0x7e>
                    let mut j = i + 2;
                    let limit = raw.len().min(i + MAX_CSI_LEN);
                    while j < limit && (0x20..=0x3f).contains(&raw[j]) {
                        j += 1;
                    }
                    if j < raw.len() && (0x40..=0x7e).contains(&raw[j]) {
                        let end = j + 1;
                        ansi_ranges.push(i..end);
                        i = end;
                    } else if j == raw.len()
                        && keep_trailing_incomplete
                        && (raw.len() - i) < MAX_CSI_LEN
                    {
                        complete_raw_end = i;
                        break;
                    } else {
                        let end = (i + 2).min(raw.len());
                        ansi_ranges.push(i..end);
                        i = end;
                    }
                }
                b']' => {
                    // OSC: ESC ] <payload> (BEL | ESC \)
                    let mut j = i + 2;
                    let limit = raw.len().min(i + MAX_OSC_LEN);
                    let mut found_end = None;
                    let mut incomplete = false;
                    while j < limit {
                        if raw[j] == 0x07 {
                            found_end = Some(j + 1);
                            break;
                        }
                        if raw[j] == 0x1b {
                            if j + 1 >= raw.len() {
                                incomplete = true;
                                break;
                            }
                            if raw[j + 1] == b'\\' {
                                found_end = Some(j + 2);
                                break;
                            }
                            // Aborted OSC by another ESC: consume up to `j`.
                            found_end = Some(j);
                            break;
                        }
                        j += 1;
                    }
                    if let Some(end) = found_end {
                        ansi_ranges.push(i..end);
                        i = end;
                    } else if (incomplete || j == raw.len())
                        && keep_trailing_incomplete
                        && (raw.len() - i) < MAX_OSC_LEN
                    {
                        complete_raw_end = i;
                        break;
                    } else {
                        ansi_ranges.push(i..j);
                        i = j;
                    }
                }
                b'P' | b'X' | b'^' | b'_' => {
                    // DCS / SOS / PM / APC: terminated by ST (ESC \)
                    let mut j = i + 2;
                    let limit = raw.len().min(i + MAX_OSC_LEN);
                    let mut found_end = None;
                    let mut incomplete = false;
                    while j < limit {
                        if raw[j] == 0x1b {
                            if j + 1 >= raw.len() {
                                incomplete = true;
                                break;
                            }
                            if raw[j + 1] == b'\\' {
                                found_end = Some(j + 2);
                                break;
                            }
                        }
                        j += 1;
                    }
                    if let Some(end) = found_end {
                        ansi_ranges.push(i..end);
                        i = end;
                    } else if (incomplete || j == raw.len())
                        && keep_trailing_incomplete
                        && (raw.len() - i) < MAX_OSC_LEN
                    {
                        complete_raw_end = i;
                        break;
                    } else {
                        ansi_ranges.push(i..j);
                        i = j;
                    }
                }
                b'(' | b')' | b'*' | b'+' => {
                    // Charset designation (3 bytes, e.g. ESC ( B).
                    if i + 2 < raw.len() {
                        ansi_ranges.push(i..i + 3);
                        i += 3;
                    } else if keep_trailing_incomplete {
                        complete_raw_end = i;
                        break;
                    } else {
                        ansi_ranges.push(i..raw.len());
                        i = raw.len();
                    }
                }
                _ => {
                    ansi_ranges.push(i..i + 2);
                    i += 2;
                }
            }
            continue;
        }

        if b < 0x80 {
            plain.push(char::from(b));
            raw_starts.push(i);
            raw_ends.push(i + 1);
            i += 1;
            continue;
        }

        let probe_end = raw.len().min(i + 4);
        match std::str::from_utf8(&raw[i..probe_end]) {
            Ok(s) => {
                let ch = s.chars().next().expect("non-empty probe");
                let len = ch.len_utf8();
                plain.push(ch);
                for _ in 0..len {
                    raw_starts.push(i);
                    raw_ends.push(i + len);
                }
                i += len;
            }
            Err(e) => {
                if e.valid_up_to() > 0 {
                    let s = std::str::from_utf8(&raw[i..i + e.valid_up_to()])
                        .expect("valid UTF-8 prefix");
                    let ch = s.chars().next().expect("non-empty valid prefix");
                    let len = ch.len_utf8();
                    plain.push(ch);
                    for _ in 0..len {
                        raw_starts.push(i);
                        raw_ends.push(i + len);
                    }
                    i += len;
                } else if e.error_len().is_none() && keep_trailing_incomplete && raw.len() - i < 4 {
                    complete_raw_end = i;
                    break;
                } else {
                    let bad_len = e.error_len().unwrap_or(1);
                    let repl = '\u{FFFD}';
                    plain.push(repl);
                    for _ in 0..repl.len_utf8() {
                        raw_starts.push(i);
                        raw_ends.push(i + bad_len);
                    }
                    i += bad_len;
                }
            }
        }
    }

    AnsiPlainMap {
        plain,
        raw_starts,
        raw_ends,
        ansi_ranges,
        complete_raw_end,
    }
}

/// Scrub `raw[..raw_limit]` using plain-text secret `spans` (all lying within `raw_limit`),
/// preserving ANSI escape sequences inside redacted spans so terminal state/color is intact
/// while zero secret bytes reach `raw.log`.
fn scrub_raw_prefix(
    raw: &[u8],
    raw_limit: usize,
    map: &AnsiPlainMap,
    spans: &[Range<usize>],
    redact: &dyn Fn(&str) -> Cow<'_, str>,
) -> Vec<u8> {
    if spans.is_empty() {
        return raw[..raw_limit].to_vec();
    }
    let mut out = Vec::with_capacity(raw_limit);
    let mut cursor = 0usize;
    for span in spans {
        if span.is_empty() || span.end > map.plain.len() {
            continue;
        }
        let rs = map.raw_starts[span.start];
        let re = map.raw_ends[span.end - 1].min(raw_limit);
        if rs < cursor || rs >= raw_limit {
            continue;
        }
        out.extend_from_slice(&raw[cursor..rs]);
        let matched_plain = &map.plain[span.clone()];
        let replacement = match redact(matched_plain) {
            Cow::Owned(clean) => clean,
            Cow::Borrowed(_) => "*".repeat(matched_plain.len()),
        };
        out.extend_from_slice(replacement.as_bytes());
        // Preserve any complete ANSI escape sequences that sat inside `[rs..re]`
        // (e.g. `\x1b[32m` splitting a token) without leaking any secret bytes.
        let start_idx = map.ansi_ranges.partition_point(|r| r.end <= rs);
        for ansi in &map.ansi_ranges[start_idx..] {
            if ansi.start >= re {
                break;
            }
            if ansi.start >= rs && ansi.end <= re {
                out.extend_from_slice(&raw[ansi.start..ansi.end]);
            }
        }
        cursor = re;
    }
    if cursor < raw_limit {
        out.extend_from_slice(&raw[cursor..raw_limit]);
    }
    out
}

/// Streaming overlap-window scrubber for durable `raw.log` writes (234 §2.4).
///
/// Holds up to `min(max_literal_len + 3, 4096)` trailing plain-text bytes so a vault
/// secret split across two PTY read chunks — or split across ANSI escape codes or
/// adjacent to invalid UTF-8 bytes — is still detected and replaced before hitting
/// disk. Flushes on idle timeout ([`CARRY_IDLE_FLUSH`]), mark boundary, or EOF/close.
#[derive(Default)]
pub(crate) struct OverlapScrubber {
    carry: Vec<u8>,
    last_push: Option<Instant>,
}

impl OverlapScrubber {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.carry.is_empty()
    }

    pub(crate) fn idle_for(&self) -> Option<Duration> {
        self.last_push.map(|t| t.elapsed())
    }

    /// Push `chunk` using the globally installed [`crate::secrets`] vault.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.push_with(
            chunk,
            crate::secrets::max_literal_len(),
            &crate::secrets::redact_spans,
            &crate::secrets::redact,
        )
    }

    /// Flush all buffered bytes using the globally installed [`crate::secrets`] vault.
    pub(crate) fn flush(&mut self) -> Vec<u8> {
        self.flush_with_spans(&crate::secrets::redact_spans, &crate::secrets::redact)
    }

    /// Injectable version of [`Self::push`] for deterministic unit tests.
    pub(crate) fn push_with(
        &mut self,
        chunk: &[u8],
        max_literal_len: usize,
        redact_spans: &dyn Fn(&str) -> Vec<Range<usize>>,
        redact: &dyn Fn(&str) -> Cow<'_, str>,
    ) -> Vec<u8> {
        if chunk.is_empty() {
            return Vec::new();
        }
        self.last_push = Some(Instant::now());
        let carry_cap = if max_literal_len == 0 {
            0
        } else {
            (max_literal_len.saturating_add(3)).min(MAX_CARRY_BYTES)
        };
        if carry_cap == 0 {
            if self.carry.is_empty() {
                let text = String::from_utf8_lossy(chunk);
                return match redact(&text) {
                    Cow::Owned(clean) => clean.into_bytes(),
                    Cow::Borrowed(_) => chunk.to_vec(),
                };
            }
            self.carry.extend_from_slice(chunk);
            return self.flush_with_spans(redact_spans, redact);
        }

        self.carry.extend_from_slice(chunk);
        let raw_hard_cap =
            (carry_cap.saturating_mul(4)).clamp(MAX_CARRY_BYTES, MAX_CARRY_BYTES * 4);
        let map = build_ansi_plain_map(&self.carry, true);

        if map.plain.len() <= carry_cap {
            // Pure-ANSI flood safeguard: bound raw carry even if no plain bytes arrive.
            if self.carry.len() > raw_hard_cap && map.complete_raw_end > 0 {
                let drain_end = if map.plain.is_empty() {
                    map.complete_raw_end
                } else {
                    map.raw_starts[0]
                };
                if drain_end > 0 {
                    let out = self.carry[..drain_end].to_vec();
                    self.carry.drain(..drain_end);
                    return out;
                }
            }
            return Vec::new();
        }

        let mut plain_cut = map.plain.floor_char_boundary(map.plain.len() - carry_cap);
        let spans = redact_spans(&map.plain);
        // Never split a secret span across `plain_cut` — even when invalid UTF-8 or
        // ANSI escapes are present in `self.carry`. Because `plain.len() - plain_cut >= carry_cap >= max_literal_len + 3`,
        // any secret starting before `plain_cut` is already completely contained within `map.plain`.
        for span in &spans {
            if span.start < plain_cut && span.end > plain_cut {
                if span.start > 0 {
                    plain_cut = span.start;
                } else {
                    plain_cut = span.end.min(map.plain.len());
                }
                break;
            }
        }
        if plain_cut == 0 {
            return Vec::new();
        }

        let raw_cut = if plain_cut < map.plain.len() {
            map.raw_starts[plain_cut]
        } else {
            map.complete_raw_end
        };
        if raw_cut == 0 {
            return Vec::new();
        }

        let prefix_spans: Vec<Range<usize>> =
            spans.into_iter().filter(|s| s.end <= plain_cut).collect();
        let out = scrub_raw_prefix(&self.carry, raw_cut, &map, &prefix_spans, redact);
        self.carry.drain(..raw_cut);
        out
    }

    /// Injectable version of [`Self::flush`] using both span detection (ANSI/UTF-8 aware)
    /// and replacement redaction.
    pub(crate) fn flush_with_spans(
        &mut self,
        redact_spans: &dyn Fn(&str) -> Vec<Range<usize>>,
        redact: &dyn Fn(&str) -> Cow<'_, str>,
    ) -> Vec<u8> {
        if self.carry.is_empty() {
            self.last_push = None;
            return Vec::new();
        }
        let buf = std::mem::take(&mut self.carry);
        self.last_push = None;
        let map = build_ansi_plain_map(&buf, false);
        let spans = redact_spans(&map.plain);
        if !spans.is_empty() {
            return scrub_raw_prefix(&buf, buf.len(), &map, &spans, redact);
        }
        let text = String::from_utf8_lossy(&buf);
        match redact(&text) {
            Cow::Owned(clean) => clean.into_bytes(),
            Cow::Borrowed(_) => buf,
        }
    }

    /// Injectable version of [`Self::flush`] for callers supplying only `redact`.
    #[cfg(test)]
    pub(crate) fn flush_with(&mut self, redact: &dyn Fn(&str) -> Cow<'_, str>) -> Vec<u8> {
        self.flush_with_spans(&|_| Vec::new(), redact)
    }
}

/// Check Unix `termios` `ECHO` flag on a live PTY master fd (234 §2.4).
///
/// - Returns `Some(true)` when canonical mode is active with `ECHO` disabled
///   (`ICANON && !ECHO`: `sudo`, `ssh`, `stty -echo`, `read -s`, `getpass`).
/// - Returns `Some(false)` when `ECHO` is enabled.
/// - Returns `None` in non-canonical raw mode (`!ICANON && !ECHO`, e.g. bash
///   readline / zsh ZLE / fish / TUI line editors) or when `tcgetattr` fails,
///   so [`TerminalRecorder::record_input`] falls back to the password-prompt
///   heuristic instead of suppressing every interactive shell command.
#[cfg(all(unix, not(target_os = "ios")))]
pub fn termios_echo_off(fd: std::os::unix::io::RawFd) -> Option<bool> {
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `tcgetattr` reads kernel termios flags for a live fd.
    if unsafe { libc::tcgetattr(fd, &mut termios) } == 0 {
        let echo = (termios.c_lflag & libc::ECHO) != 0;
        let icanon = (termios.c_lflag & libc::ICANON) != 0;
        if echo {
            Some(false)
        } else if icanon {
            Some(true)
        } else {
            None
        }
    } else {
        None
    }
}

/// Fallback heuristic used when `tcgetattr` is unavailable (non-Unix / failed ioctl)
/// or in non-canonical raw mode (`!ICANON && !ECHO`) to suppress password-prompt
/// keystrokes (234 §2.4). Handles trailing `*`/`•` mask echoes (`pwfeedback`).
pub fn looks_like_password_prompt(line: &str) -> bool {
    let trimmed = line.trim().trim_end_matches(['*', '•', ' ', '\t']);
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with("passphrase") {
        return true;
    }
    if lower.ends_with(':') {
        for kw in ["password", "passphrase", "pin", "otp", "token"] {
            if contains_word(&lower, kw) {
                return true;
            }
        }
    }
    false
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let idx = start + pos;
        let end = idx + needle.len();
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Scrub text inside [`Key::Paste`] variants before writing `events.jsonl`.
fn scrub_keys(keys: &[Key]) -> Vec<Key> {
    keys.iter()
        .map(|k| match k {
            Key::Paste(s) => Key::Paste(crate::secrets::redact(s).into_owned()),
            other => other.clone(),
        })
        .collect()
}

/// Middle-truncation sentinel for `raw.log` (232 §2.7).
pub fn raw_truncation_sentinel(dropped_bytes: u64) -> String {
    format!(
        "\n\x1b[0m... [theuth: truncated {dropped_bytes} bytes from middle of terminal history] ...\n"
    )
}

/// Middle-truncation sentinel for `plain.txt` and `plain_summary` (232 §2.7).
pub fn plain_truncation_sentinel(dropped_bytes: u64) -> String {
    format!("\n... [theuth: truncated {dropped_bytes} bytes from middle of terminal history] ...\n")
}

/// Truncate a UTF-8 string using the 20% head / 80% tail middle-truncation rule.
pub fn truncate_middle_plain(text: &str, cap_bytes: u64) -> String {
    let cap = cap_bytes as usize;
    if cap == 0 || text.len() <= cap {
        return text.to_owned();
    }
    let head_cap = cap / 5;
    let est_dropped = text.len().saturating_sub(cap) as u64;
    let probe_sentinel = plain_truncation_sentinel(est_dropped);
    if probe_sentinel.len() >= cap {
        let cut = text.floor_char_boundary(cap);
        return text[..cut].to_owned();
    }
    let head_end = text.floor_char_boundary(head_cap);
    let tail_budget = cap.saturating_sub(head_end + probe_sentinel.len());
    let tail_start = text.ceil_char_boundary(text.len().saturating_sub(tail_budget));
    let dropped = tail_start.saturating_sub(head_end) as u64;
    if dropped == 0 {
        return text.to_owned();
    }
    let sentinel = plain_truncation_sentinel(dropped);
    let mut out = String::with_capacity(head_end + sentinel.len() + (text.len() - tail_start));
    out.push_str(&text[..head_end]);
    out.push_str(&sentinel);
    out.push_str(&text[tail_start..]);
    out
}

/// Compact `raw.log` in place using the 20% head / 80% tail rule (232 §2.7).
/// Returns `(new_file_len, raw_head_bytes, cumulative_dropped_bytes)`.
fn compact_raw_log(
    path: &Path,
    cap: u64,
    total_raw_bytes: u64,
    existing_head_bytes: u64,
) -> std::io::Result<(u64, u64, u64)> {
    let meta_len = std::fs::metadata(path)?.len();
    if cap == 0 || meta_len <= cap {
        return Ok((
            meta_len,
            existing_head_bytes,
            total_raw_bytes.saturating_sub(meta_len),
        ));
    }

    let head_target = if existing_head_bytes > 0 {
        existing_head_bytes.min(cap / 5).min(meta_len)
    } else {
        (cap / 5).min(meta_len)
    };
    let est_dropped = total_raw_bytes.saturating_sub(cap).max(meta_len - cap);
    let probe_sentinel = raw_truncation_sentinel(est_dropped);
    let tail_target = cap
        .saturating_sub(head_target)
        .saturating_sub(probe_sentinel.len() as u64);

    let mut src = File::open(path)?;
    let mut head_buf = vec![0u8; head_target as usize];
    src.read_exact(&mut head_buf)?;
    // Walk back from an incomplete trailing UTF-8 sequence when reasonable.
    let head_len = trim_utf8_tail(&head_buf);
    head_buf.truncate(head_len);

    let tail_seek = meta_len.saturating_sub(tail_target).max(head_len as u64);
    src.seek(SeekFrom::Start(tail_seek))?;
    let mut tail_buf = Vec::with_capacity((meta_len - tail_seek) as usize);
    src.read_to_end(&mut tail_buf)?;
    let tail_skip = skip_utf8_lead(&tail_buf);
    let tail_slice = &tail_buf[tail_skip..];

    let kept_logical = head_buf.len() as u64 + tail_slice.len() as u64;
    let dropped = total_raw_bytes.saturating_sub(kept_logical);
    let sentinel = raw_truncation_sentinel(dropped);

    let tmp_path = path.with_extension("log.tmp");
    let mut tmp = open_private(&tmp_path, false, false)?;
    tmp.write_all(&head_buf)?;
    tmp.write_all(sentinel.as_bytes())?;
    tmp.write_all(tail_slice)?;
    tmp.sync_all()?;
    drop(tmp);
    drop(src);
    std::fs::rename(&tmp_path, path)?;

    let new_len = head_buf.len() as u64 + sentinel.len() as u64 + tail_slice.len() as u64;
    Ok((new_len, head_buf.len() as u64, dropped))
}

fn trim_utf8_tail(buf: &[u8]) -> usize {
    let len = buf.len();
    let mut i = len;
    while i > len.saturating_sub(4) && i > 0 && (buf[i - 1] & 0xC0) == 0x80 {
        i -= 1;
    }
    if i > 0 && (buf[i - 1] & 0x80) != 0 {
        let start = i - 1;
        if std::str::from_utf8(&buf[start..len]).is_err() {
            return start;
        }
    }
    len
}

fn skip_utf8_lead(buf: &[u8]) -> usize {
    let mut i = 0;
    while i < buf.len().min(3) && (buf[i] & 0xC0) == 0x80 {
        i += 1;
    }
    i
}

/// Initialization parameters for [`TerminalRecorder::create`].
pub struct RecorderInit {
    /// Engine data directory (`<data_dir>/terminals/<ulid>/`).
    pub data_dir: PathBuf,
    /// `AgentPty`, `OwnerPty`, or `ShellJob`.
    pub kind: TerminalKind,
    /// Local engine id (`""` on a lone engine).
    pub engine: String,
    /// Owning session (`None` for `OwnerPty`).
    pub session_id: Option<SessionId>,
    /// Live job/shell id (`"j3"`, `"main"`, etc.).
    pub job_id: Option<String>,
    /// Originating tool call id, when started by a tool.
    pub call_id: Option<String>,
    /// Optional label (`start.name` or owner terminal name).
    pub name: Option<String>,
    /// Scrubbed command line or login shell program.
    pub command: String,
    /// Initial working directory.
    pub cwd: String,
    /// Spawn time in unix ms.
    pub started_ms: i64,
    /// Initial PTY rows (`None` for `ShellJob`).
    pub rows: Option<u16>,
    /// Initial PTY cols (`None` for `ShellJob`).
    pub cols: Option<u16>,
    /// History configuration (`terminals.history`).
    pub config: TerminalHistoryConfig,
    /// Durability journal seam.
    pub journal: Arc<dyn crate::Journal>,
}

/// Outcome returned by [`TerminalRecorder::finalize`].
#[derive(Clone, Debug)]
pub struct FinalizeOutcome {
    /// Final raw log path (`raw.log.zst` when compressed, else `raw.log`).
    pub final_log_path: PathBuf,
    /// Whether `raw.log` was compressed to `raw.log.zst`.
    pub raw_compressed: bool,
    /// Total on-disk bytes under `<data_dir>/terminals/<id>/`.
    pub disk_bytes: u64,
}

/// Lightweight shared metadata mirrored for non-blocking reads (`initial_record`,
/// `mark_visible_local`, `visibility`). Never held across disk I/O.
struct SharedMeta {
    agent_visible: bool,
    visible_sessions: Vec<SessionId>,
    last_cwd: Option<String>,
    has_shell_integration: bool,
    total_raw_bytes: u64,
    raw_truncated_bytes: u64,
    raw_head_bytes: u64,
}

enum WriteCmd {
    Raw(Vec<u8>),
    FlushCarryIfIdle(Duration),
    FlushCarry,
    Input {
        at_ms: i64,
        actor: Actor,
        text: Option<String>,
        keys: Vec<Key>,
        echo_off: Option<bool>,
    },
    Resize {
        at_ms: i64,
        rows: u16,
        cols: u16,
    },
    Mark {
        at_ms: i64,
        mark: Mark,
    },
    #[cfg(not(target_os = "ios"))]
    CheckpointSnapshot {
        idle: Duration,
        reply: tokio::sync::oneshot::Sender<WriterSnapshot>,
    },
    Finalize {
        exit: Option<String>,
        ended_ms: i64,
        reply: tokio::sync::oneshot::Sender<WriterFinal>,
    },
}

#[cfg(not(target_os = "ios"))]
struct WriterSnapshot {
    total_raw_bytes: u64,
    raw_file_bytes: u64,
    raw_truncated_bytes: u64,
    raw_head_bytes: u64,
    compaction_gen: u64,
    dims: (u16, u16),
    last_cwd: Option<String>,
}

struct WriterFinal {
    total_raw_bytes: u64,
    raw_file_bytes: u64,
    raw_truncated_bytes: u64,
    raw_head_bytes: u64,
    last_cwd: Option<String>,
    has_shell_integration: bool,
    dims: (u16, u16),
    compaction_gen: u64,
    segmenter: CommandSegmenter,
}

/// Buffered printable keystrokes accumulated for one actor until line submit,
/// special key, actor switch, mark, or finalize so secrets typed 1 char at a time
/// are scrubbed as a complete line before hitting `events.jsonl` (234 SHOULD-FIX 3).
struct PendingInputLine {
    at_ms: i64,
    actor: Actor,
    raw_offset: u64,
    text: String,
}

/// Exclusive state owned by the dedicated background writer task (zero mutex
/// contention with PTY ingest or the `Jobs` actor).
struct WriterState {
    id: TerminalRecordId,
    kind: TerminalKind,
    raw_path: PathBuf,
    config: TerminalHistoryConfig,
    journal: Arc<dyn crate::Journal>,
    meta: Arc<Mutex<SharedMeta>>,
    open_files: Arc<AtomicBool>,
    raw_file: Option<File>,
    events_file: Option<File>,
    scrubber: OverlapScrubber,
    total_raw_bytes: u64,
    raw_file_bytes: u64,
    raw_truncated_bytes: u64,
    raw_head_bytes: u64,
    compaction_gen: u64,
    last_cwd: Option<String>,
    has_shell_integration: bool,
    /// Rolling stripped tail (last 512 bytes) used for the password-prompt fallback heuristic.
    prompt_tail: String,
    /// Latched when the password-prompt fallback heuristic triggers in raw mode (e.g.
    /// `*`-echoing `sudo pwfeedback` / `gh auth` / `bw unlock`) and held until newline,
    /// Enter, Ctrl-C/D, Esc, explicit `echo_off == Some(false)`, or `OSC 133 ; A`.
    suppressed_until_newline: bool,
    /// Pending printable input line buffered for per-line secret scrubbing before journaling.
    pending_input: Option<PendingInputLine>,
    /// Latest requested PTY dimensions (rows, cols).
    dims: (u16, u16),
    /// Best-effort OSC 133/7 command segmenter (234 §4.1).
    segmenter: CommandSegmenter,
    /// Approximate cumulative stripped plain-text bytes for command span offsets.
    approx_plain_bytes: u64,
    /// Buffer capturing plain text echoed between `OSC 133 ; B` and `OSC 133 ; C`.
    b_to_c_buf: Option<String>,
}

impl WriterState {
    fn run(
        mut self,
        mut rx: tokio::sync::mpsc::Receiver<WriteCmd>,
        rt_handle: Option<tokio::runtime::Handle>,
    ) {
        while let Some(cmd) = rx.blocking_recv() {
            match cmd {
                WriteCmd::Raw(chunk) => self.handle_raw(&chunk),
                WriteCmd::FlushCarryIfIdle(idle) => self.handle_flush_carry_if_idle(idle),
                WriteCmd::FlushCarry => self.handle_flush_carry(),
                WriteCmd::Input {
                    at_ms,
                    actor,
                    text,
                    keys,
                    echo_off,
                } => self.handle_input(at_ms, actor, text.as_deref(), &keys, echo_off),
                WriteCmd::Resize { at_ms, rows, cols } => self.handle_resize(at_ms, rows, cols),
                WriteCmd::Mark { at_ms, mark } => {
                    if let Some(completed_cmd) = self.handle_mark(at_ms, &mark)
                        && let Some(handle) = &rt_handle
                    {
                        let journal = Arc::clone(&self.journal);
                        handle.spawn(async move {
                            journal.terminal_command(completed_cmd).await;
                        });
                    }
                }
                #[cfg(not(target_os = "ios"))]
                WriteCmd::CheckpointSnapshot { idle, reply } => {
                    self.handle_flush_carry_if_idle(idle);
                    if let Some(f) = self.raw_file.as_mut() {
                        let _ = f.flush();
                    }
                    let _ = reply.send(WriterSnapshot {
                        total_raw_bytes: self.total_raw_bytes,
                        raw_file_bytes: self.raw_file_bytes,
                        raw_truncated_bytes: self.raw_truncated_bytes,
                        raw_head_bytes: self.raw_head_bytes,
                        compaction_gen: self.compaction_gen,
                        dims: self.dims,
                        last_cwd: self.last_cwd.clone(),
                    });
                }
                WriteCmd::Finalize {
                    exit,
                    ended_ms,
                    reply,
                } => {
                    self.flush_pending_input();
                    self.handle_flush_carry();
                    if let Some(exit_str) = exit {
                        let ev = TerminalEvent::Exit {
                            at_ms: ended_ms,
                            exit: exit_str,
                            raw_offset: self.total_raw_bytes,
                        };
                        self.append_event(&ev);
                    }
                    self.close_files();
                    let _ = reply.send(WriterFinal {
                        total_raw_bytes: self.total_raw_bytes,
                        raw_file_bytes: self.raw_file_bytes,
                        raw_truncated_bytes: self.raw_truncated_bytes,
                        raw_head_bytes: self.raw_head_bytes,
                        last_cwd: self.last_cwd.clone(),
                        has_shell_integration: self.has_shell_integration,
                        dims: self.dims,
                        compaction_gen: self.compaction_gen,
                        segmenter: self.segmenter,
                    });
                    return;
                }
            }
        }
        self.flush_pending_input();
        self.close_files();
    }

    fn close_files(&mut self) {
        if let Some(mut f) = self.raw_file.take() {
            let _ = f.flush();
        }
        if let Some(mut f) = self.events_file.take() {
            let _ = f.flush();
        }
        self.open_files.store(false, Ordering::SeqCst);
    }

    fn sync_meta_counts(&self) {
        let mut m = lock(&self.meta);
        m.total_raw_bytes = self.total_raw_bytes;
        m.raw_truncated_bytes = self.raw_truncated_bytes;
        m.raw_head_bytes = self.raw_head_bytes;
    }

    /// Write scrubbed bytes to `raw.log` AND feed their ANSI-stripped plain text to
    /// `approx_plain_bytes`, `segmenter.on_output_chunk`, and `b_to_c_buf` so neither
    /// short commands nor trailing output are starved by the overlap-scrubber carry buffer
    /// (234 SHOULD-FIX 7).
    fn emit_scrubbed_raw(&mut self, emit: &[u8]) {
        if emit.is_empty() {
            return;
        }
        self.write_raw(emit);
        let stripped = strip_ansi_simple(emit);
        if !stripped.is_empty() {
            self.approx_plain_bytes = self
                .approx_plain_bytes
                .saturating_add(stripped.len() as u64);
            if self.segmenter.has_open_command() {
                self.segmenter.on_output_chunk(&stripped);
            }
            if let Some(buf) = self.b_to_c_buf.as_mut()
                && buf.len() < 4096
            {
                let avail = 4096 - buf.len();
                let cut = stripped.floor_char_boundary(avail.min(stripped.len()));
                buf.push_str(&stripped[..cut]);
            }
        }
    }

    fn handle_raw(&mut self, chunk: &[u8]) {
        update_prompt_tail(&mut self.prompt_tail, chunk);
        let emit = self.scrubber.push(chunk);
        self.emit_scrubbed_raw(&emit);
    }

    fn handle_flush_carry_if_idle(&mut self, idle: Duration) {
        if self.scrubber.has_pending() && self.scrubber.idle_for().is_some_and(|d| d >= idle) {
            let emit = self.scrubber.flush();
            self.emit_scrubbed_raw(&emit);
        }
    }

    fn handle_flush_carry(&mut self) {
        let emit = self.scrubber.flush();
        self.emit_scrubbed_raw(&emit);
    }

    fn write_raw(&mut self, bytes: &[u8]) {
        if let Some(file) = self.raw_file.as_mut() {
            if let Err(e) = file.write_all(bytes) {
                tracing::warn!(terminal = %self.id, "raw.log write failed: {e}");
                return;
            }
            self.total_raw_bytes = self.total_raw_bytes.saturating_add(bytes.len() as u64);
            self.raw_file_bytes = self.raw_file_bytes.saturating_add(bytes.len() as u64);

            let cap = self.config.max_bytes_per_terminal;
            if cap > 0 {
                let high_water = cap.saturating_add(cap / 10);
                if self.raw_file_bytes > high_water {
                    let _ = file.flush();
                    self.raw_file = None;
                    match compact_raw_log(
                        &self.raw_path,
                        cap,
                        self.total_raw_bytes,
                        self.raw_head_bytes,
                    ) {
                        Ok((new_len, head_bytes, dropped)) => {
                            self.raw_file_bytes = new_len;
                            self.raw_head_bytes = head_bytes;
                            self.raw_truncated_bytes = dropped;
                            self.compaction_gen = self.compaction_gen.wrapping_add(1);
                        }
                        Err(e) => {
                            tracing::warn!(terminal = %self.id, "raw.log compaction failed: {e}");
                        }
                    }
                    self.raw_file = open_private(&self.raw_path, false, true).ok();
                }
            }
            self.sync_meta_counts();
        }
    }

    fn append_event(&mut self, ev: &TerminalEvent) {
        let Some(file) = self.events_file.as_mut() else {
            return;
        };
        if let Ok(mut line) = serde_json::to_string(ev) {
            line.push('\n');
            if let Err(e) = file.write_all(line.as_bytes()) {
                tracing::warn!(terminal = %self.id, "events.jsonl write failed: {e}");
            }
        }
    }

    fn flush_pending_input(&mut self) {
        let Some(pending) = self.pending_input.take() else {
            return;
        };
        if pending.text.is_empty() {
            return;
        }
        let clean = crate::secrets::redact(&pending.text).into_owned();
        let ev = TerminalEvent::Input {
            at_ms: pending.at_ms,
            actor: pending.actor,
            text: Some(clean.clone()),
            keys: Vec::new(),
            suppressed_echo_off: false,
            raw_offset: pending.raw_offset,
        };
        self.append_event(&ev);
        self.segmenter.on_input(pending.at_ms, Some(&clean), false);
    }

    fn handle_input(
        &mut self,
        at_ms: i64,
        actor: Actor,
        text: Option<&str>,
        keys: &[Key],
        echo_off: Option<bool>,
    ) {
        let has_line_end = text.is_some_and(|t| {
            t.contains('\r') || t.contains('\n') || t.contains('\x03') || t.contains('\x04')
        }) || keys.iter().any(|k| {
            matches!(
                k,
                Key::Enter
                    | Key::Escape
                    | Key::CtrlC
                    | Key::CtrlD
                    | Key::Ctrl('c' | 'C' | 'd' | 'D')
            )
        });

        let suppressed_echo_off = match echo_off {
            Some(true) => true,
            Some(false) => {
                self.suppressed_until_newline = false;
                false
            }
            None => {
                if self.suppressed_until_newline {
                    true
                } else if last_non_empty_line(&self.prompt_tail)
                    .is_some_and(looks_like_password_prompt)
                {
                    self.suppressed_until_newline = true;
                    true
                } else {
                    false
                }
            }
        };

        let raw_offset = self.total_raw_bytes;
        if suppressed_echo_off {
            self.flush_pending_input();
            let ev = TerminalEvent::Input {
                at_ms,
                actor,
                text: None,
                keys: Vec::new(),
                suppressed_echo_off: true,
                raw_offset,
            };
            self.append_event(&ev);
            self.segmenter.on_input(at_ms, None, true);
            if has_line_end {
                self.suppressed_until_newline = false;
            }
            return;
        }

        // ShellJob records its whole command once at spawn time — no line buffering needed.
        if self.kind == TerminalKind::ShellJob {
            let clean_text = text
                .filter(|t| !t.is_empty())
                .map(|t| crate::secrets::redact(t).into_owned());
            let clean_keys = scrub_keys(keys);
            let ev = TerminalEvent::Input {
                at_ms,
                actor,
                text: clean_text.clone(),
                keys: clean_keys,
                suppressed_echo_off: false,
                raw_offset,
            };
            self.append_event(&ev);
            self.segmenter.on_input(at_ms, clean_text.as_deref(), false);
            return;
        }

        // Flush buffered line if actor changed.
        if self
            .pending_input
            .as_ref()
            .is_some_and(|p| p.actor != actor)
        {
            self.flush_pending_input();
        }

        // Keystroke-by-keystroke printable / backspace editing: accumulate in a per-line
        // buffer so vault secrets typed one character at a time are scrubbed as a complete
        // line before hitting `events.jsonl`.
        if text.is_none_or(str::is_empty)
            && keys == [Key::Backspace]
            && let Some(pending) = self.pending_input.as_mut()
            && !pending.text.is_empty()
        {
            pending.text.pop();
            return;
        }

        let is_printable_fragment = keys.is_empty()
            && !has_line_end
            && text.is_some_and(|t| {
                !t.is_empty()
                    && t.chars()
                        .all(|c| !c.is_control() || matches!(c, '\t' | '\x08' | '\x7f'))
            });
        if is_printable_fragment && let Some(t) = text {
            let pending = self.pending_input.get_or_insert_with(|| PendingInputLine {
                at_ms,
                actor,
                raw_offset,
                text: String::new(),
            });
            for ch in t.chars() {
                if matches!(ch, '\x08' | '\x7f') {
                    pending.text.pop();
                } else {
                    pending.text.push(ch);
                }
            }
            if pending.text.len() >= 4096 {
                self.flush_pending_input();
            }
            return;
        }

        // Paste inside an in-progress typed line (without newline): merge into the line
        // buffer so secrets split between typing and pasting are also scrubbed whole.
        if text.is_none_or(str::is_empty)
            && keys.len() == 1
            && let Key::Paste(pasted) = &keys[0]
            && !pasted.contains('\r')
            && !pasted.contains('\n')
            && let Some(pending) = self.pending_input.as_mut()
        {
            pending.text.push_str(pasted);
            if pending.text.len() >= 4096 {
                self.flush_pending_input();
            }
            return;
        }

        // Line-terminating submit (`\r`/`\n` or `Key::Enter`): coalesce with any pending
        // line for this actor, scrub the complete line, and write a single event.
        if has_line_end && (keys.is_empty() || keys == [Key::Enter]) {
            let (ev_at_ms, ev_raw_offset, combined) = match self.pending_input.take() {
                Some(mut pending) => {
                    if let Some(t) = text {
                        pending.text.push_str(t);
                    }
                    (pending.at_ms, pending.raw_offset, Some(pending.text))
                }
                None => (at_ms, raw_offset, text.map(str::to_owned)),
            };
            let clean_text = combined
                .filter(|t| !t.is_empty())
                .map(|t| crate::secrets::redact(&t).into_owned());
            let clean_keys = scrub_keys(keys);
            let ev = TerminalEvent::Input {
                at_ms: ev_at_ms,
                actor,
                text: clean_text.clone(),
                keys: clean_keys,
                suppressed_echo_off: false,
                raw_offset: ev_raw_offset,
            };
            self.append_event(&ev);
            self.segmenter
                .on_input(ev_at_ms, clean_text.as_deref(), false);
            if keys.contains(&Key::Enter) {
                self.segmenter.on_input(at_ms, Some("\n"), false);
            }
            return;
        }

        // Any other special key (Tab, Arrow, Ctrl, standalone Key::Paste, etc.): flush
        // pending typed text first, then emit scrubbed text and scrubbed keys.
        self.flush_pending_input();
        let clean_text = text
            .filter(|t| !t.is_empty())
            .map(|t| crate::secrets::redact(t).into_owned());
        let clean_keys = scrub_keys(keys);
        let ev = TerminalEvent::Input {
            at_ms,
            actor,
            text: clean_text.clone(),
            keys: clean_keys,
            suppressed_echo_off: false,
            raw_offset,
        };
        self.append_event(&ev);
        self.segmenter.on_input(at_ms, clean_text.as_deref(), false);
    }

    fn handle_resize(&mut self, at_ms: i64, rows: u16, cols: u16) {
        self.dims = (rows, cols);
        let ev = TerminalEvent::Resize {
            at_ms,
            rows,
            cols,
            raw_offset: self.total_raw_bytes,
        };
        self.append_event(&ev);
    }

    fn handle_mark(
        &mut self,
        at_ms: i64,
        mark: &Mark,
    ) -> Option<crate::terminal_history::TerminalCommand> {
        self.flush_pending_input();
        // Flush any buffered overlap-scrubber carry before OSC 133 command/prompt
        // boundaries so short command text (`B..C`) and short trailing output (`C..D`)
        // are scrubbed and delivered to `b_to_c_buf` / `segmenter` before closing
        // (234 SHOULD-FIX 7).
        if matches!(
            mark.kind,
            MarkKind::Ready | MarkKind::PromptEnd | MarkKind::Start | MarkKind::End
        ) {
            self.handle_flush_carry();
        }
        if mark.kind == MarkKind::Ready {
            self.suppressed_until_newline = false;
        }
        // `raw_start`/`raw_end` record logical uncompressed offsets in `raw.log`;
        // readers clamp spans when `raw_truncated_bytes > 0`.
        let ev = match mark.kind {
            MarkKind::Ready => TerminalEvent::Mark {
                at_ms,
                kind: OscMarkKind::Ready,
                exit_code: None,
                raw_offset: mark.offset,
            },
            MarkKind::PromptEnd => TerminalEvent::Mark {
                at_ms,
                kind: OscMarkKind::PromptEnd,
                exit_code: None,
                raw_offset: mark.offset,
            },
            MarkKind::Start => {
                self.has_shell_integration = true;
                lock(&self.meta).has_shell_integration = true;
                TerminalEvent::Mark {
                    at_ms,
                    kind: OscMarkKind::Start,
                    exit_code: None,
                    raw_offset: mark.offset,
                }
            }
            MarkKind::End => TerminalEvent::Mark {
                at_ms,
                kind: OscMarkKind::End,
                exit_code: mark.exit,
                raw_offset: mark.offset,
            },
            MarkKind::Cwd => {
                let cwd = mark.cwd.as_ref()?;
                self.last_cwd = Some(cwd.clone());
                lock(&self.meta).last_cwd = Some(cwd.clone());
                TerminalEvent::Cwd {
                    at_ms,
                    cwd: cwd.clone(),
                    raw_offset: mark.offset,
                }
            }
        };
        self.append_event(&ev);
        match mark.kind {
            MarkKind::Cwd => {
                if let Some(cwd) = mark.cwd.as_deref() {
                    self.segmenter.on_cwd(cwd);
                }
                None
            }
            MarkKind::Ready => {
                self.b_to_c_buf = None;
                let plain_off = self.approx_plain_bytes;
                let cwd = self.last_cwd.clone();
                self.segmenter.on_mark(
                    at_ms,
                    OscMarkKind::Ready,
                    None,
                    cwd.as_deref(),
                    mark.offset,
                    plain_off,
                    None,
                )
            }
            MarkKind::PromptEnd => {
                self.b_to_c_buf = Some(String::new());
                let plain_off = self.approx_plain_bytes;
                let cwd = self.last_cwd.clone();
                self.segmenter.on_mark(
                    at_ms,
                    OscMarkKind::PromptEnd,
                    None,
                    cwd.as_deref(),
                    mark.offset,
                    plain_off,
                    None,
                )
            }
            MarkKind::Start => {
                let b_slice = self.b_to_c_buf.take();
                let plain_off = self.approx_plain_bytes;
                let cwd = self.last_cwd.clone();
                let cmd = self.segmenter.on_mark(
                    at_ms,
                    OscMarkKind::Start,
                    None,
                    cwd.as_deref(),
                    mark.offset,
                    plain_off,
                    b_slice.as_deref(),
                );
                self.has_shell_integration = self.segmenter.has_shell_integration();
                lock(&self.meta).has_shell_integration = self.has_shell_integration;
                cmd
            }
            MarkKind::End => {
                self.b_to_c_buf = None;
                let plain_off = self.approx_plain_bytes;
                let cwd = self.last_cwd.clone();
                self.segmenter.on_mark(
                    at_ms,
                    OscMarkKind::End,
                    mark.exit,
                    cwd.as_deref(),
                    mark.offset,
                    plain_off,
                    None,
                )
            }
        }
    }
}

#[cfg(not(target_os = "ios"))]
struct RenderState {
    renderer: Option<IncrementalRenderer>,
    rendered_file_offset: u64,
    rendered_logical_bytes: u64,
    rendered_compaction_gen: u64,
    rendered_dims: (u16, u16),
}

/// Active recorder for one non-cell terminal (agent PTY, owner terminal, or `shell()` job).
pub struct TerminalRecorder {
    id: TerminalRecordId,
    data_dir: PathBuf,
    dir: PathBuf,
    raw_path: PathBuf,
    zst_path: PathBuf,
    plain_path: PathBuf,
    events_path: PathBuf,
    kind: TerminalKind,
    engine: String,
    session_id: Option<SessionId>,
    job_id: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    command: String,
    cwd: String,
    started_ms: i64,
    initial_rows: Option<u16>,
    initial_cols: Option<u16>,
    config: TerminalHistoryConfig,
    journal: Arc<dyn crate::Journal>,
    meta: Arc<Mutex<SharedMeta>>,
    open_files: Arc<AtomicBool>,
    writer_tx: tokio::sync::mpsc::Sender<WriteCmd>,
    dropped_bytes: AtomicU64,
    dropped_events: AtomicU64,
    dropped_warned: AtomicBool,
    #[cfg(not(target_os = "ios"))]
    render_state: tokio::sync::Mutex<RenderState>,
    finalized: AtomicBool,
}

impl TerminalRecorder {
    /// Mint a new [`TerminalRecordId`], create `<data_dir>/terminals/<ulid>/` (`0700`),
    /// open `raw.log` and `events.jsonl` (`0600`), and spawn the dedicated background
    /// blocking writer task so PTY ingest never blocks on disk I/O or compaction.
    pub fn create(init: RecorderInit) -> anyhow::Result<Arc<Self>> {
        Self::create_inner(init, WRITER_CHANNEL_CAP, None)
    }

    fn create_inner(
        init: RecorderInit,
        channel_cap: usize,
        start_gate: Option<Arc<Mutex<()>>>,
    ) -> anyhow::Result<Arc<Self>> {
        let id = TerminalRecordId::generate();
        let dir = terminal_dir(&init.data_dir, &id);
        create_private_dir(&dir)?;
        let raw_path = raw_log_path(&init.data_dir, &id);
        let zst_path = raw_zst_path(&init.data_dir, &id);
        let plain_path = plain_txt_path(&init.data_dir, &id);
        let events_path = events_jsonl_path(&init.data_dir, &id);

        let raw_file = open_private(&raw_path, true, false)?;
        let events_file = open_private(&events_path, false, true)?;

        let (agent_visible, visible_sessions) = match init.kind {
            TerminalKind::OwnerPty => (false, Vec::new()),
            TerminalKind::AgentPty | TerminalKind::ShellJob => {
                (true, init.session_id.into_iter().collect())
            }
        };
        let dims = (init.rows.unwrap_or(40), init.cols.unwrap_or(120));
        #[cfg(not(target_os = "ios"))]
        let renderer = (init.kind != TerminalKind::ShellJob).then(|| {
            IncrementalRenderer::new(RenderOptions {
                cols: dims.1,
                rows: dims.0,
                scrollback: RENDER_SCROLLBACK,
                head_cap: init.config.max_plain_bytes_per_terminal as usize,
                drop_alt_screen: true,
            })
        });

        let segmenter = CommandSegmenter::new(id.clone(), init.cwd.clone());
        let meta = Arc::new(Mutex::new(SharedMeta {
            agent_visible,
            visible_sessions,
            last_cwd: None,
            has_shell_integration: false,
            total_raw_bytes: 0,
            raw_truncated_bytes: 0,
            raw_head_bytes: 0,
        }));
        let open_files = Arc::new(AtomicBool::new(true));
        let (writer_tx, writer_rx) = tokio::sync::mpsc::channel(channel_cap.max(1));

        let writer = WriterState {
            id: id.clone(),
            kind: init.kind,
            raw_path: raw_path.clone(),
            config: init.config.clone(),
            journal: Arc::clone(&init.journal),
            meta: Arc::clone(&meta),
            open_files: Arc::clone(&open_files),
            raw_file: Some(raw_file),
            events_file: Some(events_file),
            scrubber: OverlapScrubber::new(),
            total_raw_bytes: 0,
            raw_file_bytes: 0,
            raw_truncated_bytes: 0,
            raw_head_bytes: 0,
            compaction_gen: 0,
            last_cwd: None,
            has_shell_integration: false,
            prompt_tail: String::new(),
            suppressed_until_newline: false,
            pending_input: None,
            dims,
            segmenter,
            approx_plain_bytes: 0,
            b_to_c_buf: None,
        };

        let rt_handle = tokio::runtime::Handle::try_current().ok();
        if let Some(handle) = &rt_handle {
            let writer_rt = handle.clone();
            handle.spawn_blocking(move || {
                if let Some(gate) = start_gate {
                    let _g = lock(&gate);
                }
                writer.run(writer_rx, Some(writer_rt));
            });
        } else {
            let thread_name = format!("tlog-{}", &id.as_str()[..8]);
            std::thread::Builder::new()
                .name(thread_name)
                .spawn(move || {
                    if let Some(gate) = start_gate {
                        let _g = lock(&gate);
                    }
                    writer.run(writer_rx, None);
                })?;
        }

        Ok(Arc::new(Self {
            id,
            data_dir: init.data_dir,
            dir,
            raw_path,
            zst_path,
            plain_path,
            events_path,
            kind: init.kind,
            engine: init.engine,
            session_id: init.session_id,
            job_id: init.job_id,
            call_id: init.call_id,
            name: init.name,
            command: init.command,
            cwd: init.cwd,
            started_ms: init.started_ms,
            initial_rows: init.rows,
            initial_cols: init.cols,
            config: init.config,
            journal: init.journal,
            meta,
            open_files,
            writer_tx,
            dropped_bytes: AtomicU64::new(0),
            dropped_events: AtomicU64::new(0),
            dropped_warned: AtomicBool::new(false),
            #[cfg(not(target_os = "ios"))]
            render_state: tokio::sync::Mutex::new(RenderState {
                renderer,
                rendered_file_offset: 0,
                rendered_logical_bytes: 0,
                rendered_compaction_gen: 0,
                rendered_dims: dims,
            }),
            finalized: AtomicBool::new(false),
        }))
    }

    /// This terminal's canonical ULID.
    pub fn id(&self) -> &TerminalRecordId {
        &self.id
    }

    /// Directory `<data_dir>/terminals/<ulid>/`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path to `raw.log`.
    pub fn raw_path(&self) -> &Path {
        &self.raw_path
    }

    /// Path to `raw.log.zst`.
    pub fn zst_path(&self) -> &Path {
        &self.zst_path
    }

    /// Path to `plain.txt`.
    pub fn plain_path(&self) -> &Path {
        &self.plain_path
    }

    /// Path to `events.jsonl`.
    pub fn events_path(&self) -> &Path {
        &self.events_path
    }

    /// Data directory root.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Checkpoint interval from config.
    pub fn checkpoint_interval(&self) -> Duration {
        Duration::from_secs(self.config.checkpoint_secs.max(1))
    }

    /// Cumulative bytes dropped because the bounded background writer channel was full.
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes.load(Ordering::Relaxed)
    }

    /// Cumulative control/input/resize/mark events dropped because the writer channel was full.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Whether the recorder currently holds any open file descriptor (`raw.log` or `events.jsonl`).
    pub fn has_open_files(&self) -> bool {
        self.open_files.load(Ordering::SeqCst)
    }

    /// Build the initial `Running` [`TerminalRecord`] snapshot and upsert it to the journal.
    pub async fn upsert_initial(&self) {
        let rec = self.initial_record();
        self.journal.terminal_upsert(rec).await;
    }

    /// Build a [`TerminalRecord`] reflecting the current state.
    pub fn initial_record(&self) -> TerminalRecord {
        let st = lock(&self.meta);
        TerminalRecord {
            id: self.id.clone(),
            kind: self.kind,
            engine: self.engine.clone(),
            opener: TerminalRecord::derive_opener(self.kind, self.session_id, &self.engine),
            session_id: self.session_id,
            job_id: self.job_id.clone(),
            call_id: self.call_id.clone(),
            name: self.name.clone(),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            last_cwd: st.last_cwd.clone(),
            state: TerminalState::Running,
            exit: None,
            exit_code: None,
            started_ms: self.started_ms,
            ended_ms: None,
            rows: self.initial_rows,
            cols: self.initial_cols,
            agent_visible: st.agent_visible,
            visible_sessions: st.visible_sessions.clone(),
            pinned: false,
            has_shell_integration: st.has_shell_integration,
            total_raw_bytes: st.total_raw_bytes,
            total_plain_bytes: 0,
            raw_truncated_bytes: st.raw_truncated_bytes,
            raw_head_bytes: st.raw_head_bytes,
            raw_compressed: false,
            disk_bytes: 0,
            plain_summary: String::new(),
            updated_ms: self.started_ms,
        }
    }

    /// Mark an owner terminal agent-visible for `session`, returning `true` if
    /// visibility or the deduplicated session list changed.
    pub fn mark_visible_local(&self, session: SessionId) -> bool {
        let mut st = lock(&self.meta);
        let mut changed = false;
        if !st.agent_visible {
            st.agent_visible = true;
            changed = true;
        }
        if !st.visible_sessions.contains(&session) {
            st.visible_sessions.push(session);
            changed = true;
        }
        changed
    }

    /// Current `(agent_visible, visible_sessions)` snapshot (useful for tests/diagnostics).
    pub fn visibility(&self) -> (bool, Vec<SessionId>) {
        let st = lock(&self.meta);
        (st.agent_visible, st.visible_sessions.clone())
    }

    /// Mark visible and notify [`crate::Journal::terminal_mark_visible`].
    pub async fn mark_visible(&self, session: SessionId) {
        if self.mark_visible_local(session) {
            self.journal
                .terminal_mark_visible(self.id.clone(), session)
                .await;
        }
    }

    fn note_drop(&self, bytes: u64, is_event: bool, reason: &str) {
        if bytes > 0 {
            self.dropped_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
        if is_event {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
        if !self.dropped_warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                terminal = %self.id,
                dropped_bytes = self.dropped_bytes(),
                dropped_events = self.dropped_events(),
                "terminal recorder background writer saturated ({reason}); dropping records to keep PTY non-blocking"
            );
        }
    }

    /// Enqueue raw terminal output bytes for the background overlap scrubber and `raw.log` writer.
    /// Never blocks PTY ingest; increments [`Self::dropped_bytes`] if the writer channel is full.
    pub fn push_raw(&self, chunk: &[u8]) {
        if chunk.is_empty() || self.finalized.load(Ordering::SeqCst) {
            return;
        }
        if let Err(e) = self.writer_tx.try_send(WriteCmd::Raw(chunk.to_vec())) {
            self.note_drop(chunk.len() as u64, false, &e.to_string());
        }
    }

    /// Request the background writer to flush its overlap carry buffer if idle for at least `idle`.
    pub fn flush_carry_if_idle(&self, idle: Duration) {
        if self.finalized.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.writer_tx.try_send(WriteCmd::FlushCarryIfIdle(idle));
    }

    /// Request the background writer to unconditionally flush its overlap carry buffer.
    pub fn flush_carry(&self) {
        if self.finalized.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.writer_tx.try_send(WriteCmd::FlushCarry);
    }

    /// Record an input event with actor attribution and echo-off suppression (234 §2.4, §2.6).
    /// Non-blocking: enqueues onto the background writer channel.
    pub fn record_input(
        &self,
        actor: Actor,
        text: Option<&str>,
        keys: &[Key],
        echo_off: Option<bool>,
    ) {
        if self.finalized.load(Ordering::SeqCst) {
            return;
        }
        let byte_len = text.map_or(0, str::len) as u64;
        let cmd = WriteCmd::Input {
            at_ms: chrono::Utc::now().timestamp_millis(),
            actor,
            text: text.map(str::to_owned),
            keys: keys.to_vec(),
            echo_off,
        };
        if let Err(e) = self.writer_tx.try_send(cmd) {
            self.note_drop(byte_len, true, &e.to_string());
        }
    }

    /// Record a terminal resize event (non-blocking).
    pub fn record_resize(&self, rows: u16, cols: u16) {
        if self.finalized.load(Ordering::SeqCst) {
            return;
        }
        let cmd = WriteCmd::Resize {
            at_ms: chrono::Utc::now().timestamp_millis(),
            rows,
            cols,
        };
        if let Err(e) = self.writer_tx.try_send(cmd) {
            self.note_drop(0, true, &e.to_string());
        }
    }

    /// Record an OSC 133 (`A`/`B`/`C`/`D`) or OSC 7 (`Cwd`) mark scanned from PTY output (non-blocking).
    pub fn record_mark(&self, mark: &Mark) {
        if self.finalized.load(Ordering::SeqCst) {
            return;
        }
        let cmd = WriteCmd::Mark {
            at_ms: chrono::Utc::now().timestamp_millis(),
            mark: mark.clone(),
        };
        if let Err(e) = self.writer_tx.try_send(cmd) {
            self.note_drop(0, true, &e.to_string());
        }
    }

    /// Run an async incremental `plain.txt` render checkpoint if new raw bytes
    /// have arrived since the last render (234 §2.5).
    #[cfg(not(target_os = "ios"))]
    pub async fn checkpoint_if_dirty(&self) {
        if self.finalized.load(Ordering::SeqCst) || self.kind == TerminalKind::ShellJob {
            return;
        }
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if self
            .writer_tx
            .try_send(WriteCmd::CheckpointSnapshot {
                idle: CARRY_IDLE_FLUSH,
                reply: reply_tx,
            })
            .is_err()
        {
            return;
        }
        let Ok(snap) = reply_rx.await else {
            return;
        };
        let WriterSnapshot {
            total_raw_bytes: total_raw,
            raw_file_bytes: file_bytes,
            raw_truncated_bytes: truncated_bytes,
            raw_head_bytes: head_bytes,
            compaction_gen,
            dims,
            last_cwd,
        } = snap;
        let Ok(mut rstate) = self.render_state.try_lock() else {
            return;
        };
        if total_raw <= rstate.rendered_logical_bytes
            && compaction_gen == rstate.rendered_compaction_gen
        {
            return;
        }
        let Ok(_permit) = Arc::clone(&RENDER_SEMAPHORE).acquire_owned().await else {
            return;
        };
        let raw_path = self.raw_path.clone();
        let plain_path = self.plain_path.clone();
        let max_plain = self.config.max_plain_bytes_per_terminal;
        let summary_bytes = self.config.summary_bytes;
        let mut renderer = rstate.renderer.take().unwrap_or_else(|| {
            IncrementalRenderer::new(RenderOptions {
                cols: dims.1,
                rows: dims.0,
                scrollback: RENDER_SCROLLBACK,
                head_cap: max_plain as usize,
                drop_alt_screen: true,
            })
        });
        let prev_offset = rstate.rendered_file_offset;
        let reset = compaction_gen != rstate.rendered_compaction_gen;
        let prev_dims = rstate.rendered_dims;

        let res = tokio::task::spawn_blocking(move || {
            let _permit = _permit;
            if reset {
                renderer = IncrementalRenderer::new(RenderOptions {
                    cols: dims.1,
                    rows: dims.0,
                    scrollback: RENDER_SCROLLBACK,
                    head_cap: max_plain as usize,
                    drop_alt_screen: true,
                });
            } else if dims != prev_dims {
                renderer.resize(dims.0, dims.1);
            }
            let read_from = if reset { 0 } else { prev_offset };
            let (delta, new_offset) = read_delta(&raw_path, read_from, file_bytes)?;
            if !delta.is_empty() {
                renderer.process(&delta);
            }
            let rendered = renderer.snapshot(|f, p| (f, p));
            let scrubbed = crate::secrets::redact(&rendered.text);
            let total_plain_bytes = scrubbed.len() as u64;
            let capped_plain = truncate_middle_plain(&scrubbed, max_plain);
            write_atomic_private(&plain_path, capped_plain.as_bytes())?;
            let summary = truncate_middle_plain(&capped_plain, summary_bytes);
            Ok::<_, std::io::Error>((renderer, new_offset, total_plain_bytes, summary))
        })
        .await;

        match res {
            Ok(Ok((renderer, new_offset, total_plain_bytes, summary))) => {
                rstate.renderer = Some(renderer);
                rstate.rendered_file_offset = new_offset;
                rstate.rendered_logical_bytes = total_raw;
                rstate.rendered_compaction_gen = compaction_gen;
                rstate.rendered_dims = dims;
                drop(rstate);
                self.journal
                    .terminal_checkpoint(
                        self.id.clone(),
                        summary,
                        total_raw,
                        total_plain_bytes,
                        truncated_bytes,
                        head_bytes,
                        last_cwd,
                        self.plain_path.clone(),
                    )
                    .await;
            }
            Ok(Err(e)) => {
                tracing::debug!(terminal = %self.id, "checkpoint render skipped: {e}");
            }
            Err(e) => {
                tracing::warn!(terminal = %self.id, "checkpoint render task panicked: {e}");
            }
        }
    }

    /// Finalize the terminal on exit/close/loss: drain the background writer,
    /// flush carry, append `Exit`, close file descriptors, apply final middle
    /// truncation, render & post-scrub `plain.txt`, compress `raw.log` → `raw.log.zst`,
    /// and call [`Journal::terminal_finalize`].
    pub async fn finalize(
        &self,
        state: TerminalState,
        exit: Option<String>,
        exit_code: Option<i32>,
    ) -> FinalizeOutcome {
        if self.finalized.swap(true, Ordering::SeqCst) {
            let compressed = self.zst_path.exists();
            return FinalizeOutcome {
                final_log_path: if compressed {
                    self.zst_path.clone()
                } else {
                    self.raw_path.clone()
                },
                raw_compressed: compressed,
                disk_bytes: dir_disk_bytes(&self.dir),
            };
        }
        let ended_ms = chrono::Utc::now().timestamp_millis();

        // Drain the background writer, flush carry buffer, write Exit event, and close FDs.
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let writer_final = if self
            .writer_tx
            .send(WriteCmd::Finalize {
                exit: exit.clone(),
                ended_ms,
                reply: reply_tx,
            })
            .await
            .is_ok()
        {
            reply_rx.await.ok()
        } else {
            None
        };

        let (
            total_raw_bytes,
            mut raw_file_bytes,
            mut raw_truncated_bytes,
            mut raw_head_bytes,
            last_cwd,
            has_shell_integration,
            dims,
            compaction_gen,
            mut segmenter_opt,
        ) = match writer_final {
            Some(wf) => (
                wf.total_raw_bytes,
                wf.raw_file_bytes,
                wf.raw_truncated_bytes,
                wf.raw_head_bytes,
                wf.last_cwd,
                wf.has_shell_integration,
                wf.dims,
                wf.compaction_gen,
                Some(wf.segmenter),
            ),
            None => {
                let st = lock(&self.meta);
                let file_len = std::fs::metadata(&self.raw_path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                (
                    st.total_raw_bytes,
                    file_len,
                    st.raw_truncated_bytes,
                    st.raw_head_bytes,
                    st.last_cwd.clone(),
                    st.has_shell_integration,
                    (
                        self.initial_rows.unwrap_or(40),
                        self.initial_cols.unwrap_or(120),
                    ),
                    0,
                    None,
                )
            }
        };

        let cap = self.config.max_bytes_per_terminal;
        let max_plain = self.config.max_plain_bytes_per_terminal;
        let summary_bytes = self.config.summary_bytes;
        let zstd_level = self.config.zstd_level.clamp(1, 19);
        let kind = self.kind;
        let raw_path = self.raw_path.clone();
        let zst_path = self.zst_path.clone();
        let plain_path = self.plain_path.clone();
        let dir = self.dir.clone();

        #[cfg(not(target_os = "ios"))]
        let (renderer_opt, prev_offset, prev_gen, prev_dims) = {
            let mut rstate = self.render_state.lock().await;
            (
                rstate.renderer.take(),
                rstate.rendered_file_offset,
                rstate.rendered_compaction_gen,
                rstate.rendered_dims,
            )
        };

        let _permit = Arc::clone(&RENDER_SEMAPHORE).acquire_owned().await.ok();

        let work = tokio::task::spawn_blocking(move || {
            let _permit = _permit;
            // Final middle truncation if raw.log is above cap.
            let mut truncated_now = false;
            if cap > 0
                && raw_file_bytes > cap
                && let Ok((new_len, head_bytes, dropped)) =
                    compact_raw_log(&raw_path, cap, total_raw_bytes, raw_head_bytes)
            {
                raw_file_bytes = new_len;
                raw_head_bytes = head_bytes;
                raw_truncated_bytes = dropped;
                truncated_now = true;
            }

            // Final plain.txt render + post-render scrub.
            let plain_raw = if kind == TerminalKind::ShellJob {
                render_shell_job_plain(&raw_path, max_plain)
            } else {
                #[cfg(not(target_os = "ios"))]
                {
                    render_pty_final_plain(
                        &raw_path,
                        renderer_opt,
                        prev_offset,
                        truncated_now || compaction_gen != prev_gen,
                        prev_dims,
                        dims,
                        raw_file_bytes,
                        max_plain,
                    )
                }
                #[cfg(target_os = "ios")]
                {
                    let _ = (truncated_now, dims, compaction_gen);
                    render_shell_job_plain(&raw_path, max_plain)
                }
            };
            let scrubbed_plain = crate::secrets::redact(&plain_raw);
            let total_plain_bytes = scrubbed_plain.len() as u64;
            let capped_plain = truncate_middle_plain(&scrubbed_plain, max_plain);
            if let Err(e) = write_atomic_private(&plain_path, capped_plain.as_bytes()) {
                tracing::warn!("plain.txt write failed: {e}");
            }
            let plain_summary = truncate_middle_plain(&capped_plain, summary_bytes);

            // Compress raw.log -> raw.log.zst atomically, then unlink raw.log.
            let raw_compressed = match compress_raw_to_zst(&raw_path, &zst_path, zstd_level) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("raw.log zstd compression failed: {e}");
                    false
                }
            };
            let disk_bytes = dir_disk_bytes(&dir);

            (
                raw_truncated_bytes,
                raw_head_bytes,
                total_plain_bytes,
                plain_summary,
                raw_compressed,
                disk_bytes,
            )
        })
        .await;

        let (
            raw_truncated_bytes,
            raw_head_bytes,
            total_plain_bytes,
            plain_summary,
            raw_compressed,
            disk_bytes,
        ) = match work {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(terminal = %self.id, "finalize task panicked: {e}");
                (
                    raw_truncated_bytes,
                    raw_head_bytes,
                    0,
                    String::new(),
                    false,
                    dir_disk_bytes(&self.dir),
                )
            }
        };

        let (exit_cmd, has_shell_integration) = if let Some(seg) = segmenter_opt.as_mut() {
            let cmd = seg.on_exit(ended_ms, exit_code, total_raw_bytes, total_plain_bytes, "");
            (cmd, has_shell_integration || seg.has_shell_integration())
        } else {
            (None, has_shell_integration)
        };
        if let Some(cmd) = exit_cmd {
            self.journal.terminal_command(cmd).await;
        }

        let fin = TerminalFinalize {
            id: self.id.clone(),
            state,
            exit,
            exit_code,
            ended_ms,
            last_cwd,
            has_shell_integration,
            total_raw_bytes,
            total_plain_bytes,
            raw_truncated_bytes,
            raw_head_bytes,
            raw_compressed,
            disk_bytes,
            plain_summary,
            plain_path: self.plain_path.clone(),
        };
        self.journal.terminal_finalize(fin).await;

        FinalizeOutcome {
            final_log_path: if raw_compressed {
                self.zst_path.clone()
            } else {
                self.raw_path.clone()
            },
            raw_compressed,
            disk_bytes,
        }
    }
}

fn read_delta(path: &Path, from: u64, limit: u64) -> std::io::Result<(Vec<u8>, u64)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len().min(limit);
    if from >= len {
        return Ok((Vec::new(), len));
    }
    f.seek(SeekFrom::Start(from))?;
    let to_read = (len - from) as usize;
    let mut buf = Vec::with_capacity(to_read);
    f.take(len - from).read_to_end(&mut buf)?;
    let next = from + buf.len() as u64;
    Ok((buf, next))
}

#[cfg(not(target_os = "ios"))]
#[allow(clippy::too_many_arguments)]
fn render_pty_final_plain(
    raw_path: &Path,
    renderer_opt: Option<IncrementalRenderer>,
    prev_offset: u64,
    reset: bool,
    prev_dims: (u16, u16),
    dims: (u16, u16),
    file_bytes: u64,
    max_plain: u64,
) -> String {
    let opts = RenderOptions {
        cols: dims.1,
        rows: dims.0,
        scrollback: RENDER_SCROLLBACK,
        head_cap: max_plain as usize,
        drop_alt_screen: true,
    };
    let mut renderer = if reset {
        IncrementalRenderer::new(opts)
    } else {
        let mut r = renderer_opt.unwrap_or_else(|| IncrementalRenderer::new(opts));
        if dims != prev_dims {
            r.resize(dims.0, dims.1);
        }
        r
    };
    let read_from = if reset { 0 } else { prev_offset };
    if let Ok((delta, _)) = read_delta(raw_path, read_from, file_bytes.max(u64::MAX / 2))
        && !delta.is_empty()
    {
        renderer.process(&delta);
    }
    renderer.finish(|f, p| (f, p)).text
}

/// Fast path for non-PTY `ShellJob` logs (234 §2.5): skips `vt100` when output
/// contains no `\r` (stripping any ANSI/OSC escapes directly so bare `\n` lines
/// never stair-step); when `\r` is present, normalizes bare `\n` -> `\r\n` and
/// renders through `crate::render::render`.
fn render_shell_job_plain(raw_path: &Path, max_plain: u64) -> String {
    let Ok(bytes) = std::fs::read(raw_path) else {
        return String::new();
    };
    if !bytes.contains(&0x1b) && !bytes.contains(&b'\r') {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    if !bytes.contains(&b'\r') {
        return strip_ansi_simple(&bytes);
    }
    let mut normalized = Vec::with_capacity(bytes.len() + 64);
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            normalized.push(b'\r');
        }
        normalized.push(b);
    }
    let opts = crate::render::RenderOptions {
        cols: 120,
        rows: 40,
        scrollback: 10_000,
        head_cap: max_plain as usize,
        drop_alt_screen: true,
    };
    let mut text = crate::render::render(&normalized, &opts).text;
    if bytes.ends_with(b"\n") && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("txt.tmp");
    let mut f = open_private(&tmp, false, false)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// Stream-compress `raw.log` → `raw.log.zst.tmp`, sync, atomic rename to
/// `raw.log.zst`, then unlink `raw.log` (232 §2.7).
pub fn compress_raw_to_zst(raw_path: &Path, zst_path: &Path, level: i32) -> std::io::Result<()> {
    let mut src = File::open(raw_path)?;
    let tmp_path = zst_path.with_extension("zst.tmp");
    let out = open_private(&tmp_path, false, false)?;
    let mut enc = zstd::stream::Encoder::new(out, level.clamp(1, 19))?;
    std::io::copy(&mut src, &mut enc)?;
    let out = enc.finish()?;
    out.sync_all()?;
    drop(out);
    drop(src);
    std::fs::rename(&tmp_path, zst_path)?;
    std::fs::remove_file(raw_path)?;
    Ok(())
}

/// Decompress `raw.log.zst` to bytes (helper for tests and diagnostics).
pub fn decompress_zst(zst_path: &Path) -> std::io::Result<Vec<u8>> {
    let f = File::open(zst_path)?;
    let mut dec = zstd::stream::Decoder::new(f)?;
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

/// Sum file sizes directly under `dir`.
pub fn dir_disk_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Keep a small stripped tail of recent output for the password-prompt fallback.
fn update_prompt_tail(tail: &mut String, chunk: &[u8]) {
    const CAP: usize = 512;
    let stripped = strip_ansi_simple(chunk);
    tail.push_str(&stripped);
    if tail.len() > CAP {
        let cut = tail.ceil_char_boundary(tail.len() - CAP);
        tail.drain(..cut);
    }
}

fn strip_ansi_simple(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            match bytes.get(i) {
                Some(b'[') => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    i += 1;
                }
                Some(b']') => {
                    i += 1;
                    while i < bytes.len()
                        && bytes[i] != 0x07
                        && !(bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\'))
                    {
                        i += 1;
                    }
                    i += if bytes.get(i) == Some(&0x1b) { 2 } else { 1 };
                }
                Some(_) => i += 1,
                None => {}
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn last_non_empty_line(s: &str) -> Option<&str> {
    s.rsplit(['\n', '\r']).find(|l| !l.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::{Secrets, test_override};
    use crate::terminal_history::TerminalCommand;

    #[derive(Clone, Debug)]
    #[allow(dead_code)]
    enum SpyCall {
        Upsert(Box<TerminalRecord>),
        MarkVisible(TerminalRecordId, SessionId),
        Command(TerminalCommand),
        Checkpoint {
            id: TerminalRecordId,
            plain_summary: String,
        },
        Finalize(TerminalFinalize),
    }

    #[derive(Default)]
    struct SpyJournal {
        calls: Mutex<Vec<SpyCall>>,
    }

    impl SpyJournal {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
    }

    impl crate::Journal for SpyJournal {
        fn call_started(&self, _: SessionId, _: &str) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn call_finished(
            &self,
            _: SessionId,
            _: &str,
            _: &crate::ToolOutput,
        ) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn question(&self, _: crate::QuestionRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn wait(
            &self,
            _: Option<crate::WaitRow>,
            _: SessionId,
            _: &str,
        ) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn job(&self, _: crate::JobRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn pty_screen(&self, _: crate::PtyScreenRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn terminal_upsert(&self, record: TerminalRecord) -> futures::future::BoxFuture<'_, ()> {
            lock(&self.calls).push(SpyCall::Upsert(Box::new(record)));
            Box::pin(async {})
        }
        fn terminal_mark_visible(
            &self,
            id: TerminalRecordId,
            session: SessionId,
        ) -> futures::future::BoxFuture<'_, ()> {
            lock(&self.calls).push(SpyCall::MarkVisible(id, session));
            Box::pin(async {})
        }
        fn terminal_command(&self, cmd: TerminalCommand) -> futures::future::BoxFuture<'_, ()> {
            lock(&self.calls).push(SpyCall::Command(cmd));
            Box::pin(async {})
        }
        fn terminal_checkpoint(
            &self,
            id: TerminalRecordId,
            plain_summary: String,
            _: u64,
            _: u64,
            _: u64,
            _: u64,
            _: Option<String>,
            _: PathBuf,
        ) -> futures::future::BoxFuture<'_, ()> {
            lock(&self.calls).push(SpyCall::Checkpoint { id, plain_summary });
            Box::pin(async {})
        }
        fn terminal_finalize(&self, fin: TerminalFinalize) -> futures::future::BoxFuture<'_, ()> {
            lock(&self.calls).push(SpyCall::Finalize(fin));
            Box::pin(async {})
        }
    }

    struct FakeVault {
        secret: String,
    }

    impl Secrets for FakeVault {
        fn expand(&self, _: &mut serde_json::Value) -> Result<usize, String> {
            Ok(0)
        }
        fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
            if text.contains(&self.secret) {
                Cow::Owned(text.replace(&self.secret, "{{secret:TEST}}"))
            } else {
                Cow::Borrowed(text)
            }
        }
        fn redact_value(&self, _: &mut serde_json::Value) {}
        fn redact_spans(&self, text: &str) -> Vec<Range<usize>> {
            let mut spans = Vec::new();
            let mut pos = 0;
            while let Some(at) = text[pos..].find(&self.secret) {
                let start = pos + at;
                let end = start + self.secret.len();
                spans.push(start..end);
                pos = end;
            }
            spans
        }
        fn max_literal_len(&self) -> usize {
            self.secret.len()
        }
    }

    fn make_init(dir: &Path, kind: TerminalKind, cfg: TerminalHistoryConfig) -> RecorderInit {
        let session = (kind != TerminalKind::OwnerPty).then(SessionId::new);
        RecorderInit {
            data_dir: dir.to_path_buf(),
            kind,
            engine: String::new(),
            session_id: session,
            job_id: Some("j1".into()),
            call_id: None,
            name: None,
            command: "bash".into(),
            cwd: "/tmp".into(),
            started_ms: chrono::Utc::now().timestamp_millis(),
            rows: (kind != TerminalKind::ShellJob).then_some(24),
            cols: (kind != TerminalKind::ShellJob).then_some(80),
            config: cfg,
            journal: Arc::new(crate::NoopJournal),
        }
    }

    #[test]
    fn overlap_scrubber_catches_split_chunk_secret() {
        let secret = "sk-live-9876543210";
        let vault = FakeVault {
            secret: secret.into(),
        };
        let mut sc = OverlapScrubber::new();
        let mut out = Vec::new();
        out.extend(sc.push_with(
            b"prefix sk-live-",
            vault.max_literal_len(),
            &|s| vault.redact_spans(s),
            &|s| vault.redact(s),
        ));
        out.extend(sc.push_with(
            b"9876543210 suffix and plenty of padding bytes past carry window",
            vault.max_literal_len(),
            &|s| vault.redact_spans(s),
            &|s| vault.redact(s),
        ));
        out.extend(sc.flush_with(&|s| vault.redact(s)));
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains(secret), "{text:?}");
        assert!(text.contains("{{secret:TEST}}"), "{text:?}");
        assert!(
            text.starts_with("prefix {{secret:TEST}} suffix"),
            "{text:?}"
        );
    }

    #[tokio::test]
    async fn post_render_scrub_catches_ansi_split_secret_and_compresses_zst() {
        let secret = "sk-live-9876543210";
        let _guard = test_override(Arc::new(FakeVault {
            secret: secret.into(),
        }));
        let spy = SpyJournal::new();
        let dir = crate::test_dir("tlog-ansi-secret");
        let mut init = make_init(
            dir.path(),
            TerminalKind::AgentPty,
            TerminalHistoryConfig::default(),
        );
        init.journal = Arc::clone(&spy) as Arc<dyn crate::Journal>;
        let rec = TerminalRecorder::create(init).unwrap();
        rec.upsert_initial().await;
        // Secret split by an SGR color code evades raw-byte scrubbing, caught post-render.
        rec.push_raw(b"token: sk-live-\x1b[32m9876543210\x1b[0m\r\n");
        let outcome = rec
            .finalize(TerminalState::Settled, Some("exited 0".into()), Some(0))
            .await;

        assert!(outcome.raw_compressed);
        assert!(rec.zst_path().is_file());
        assert!(!rec.raw_path().exists());
        let plain = std::fs::read_to_string(rec.plain_path()).unwrap();
        assert!(!plain.contains(secret), "{plain:?}");
        assert!(plain.contains("token: {{secret:TEST}}"), "{plain:?}");

        // zstd round-trip succeeds, ANSI stream is preserved, and raw.log.zst itself
        // does NOT contain the ANSI-split secret (SHOULD-FIX 2).
        let decompressed = decompress_zst(rec.zst_path()).unwrap();
        let raw_text = String::from_utf8_lossy(&decompressed);
        assert!(
            raw_text.contains("\x1b[32m"),
            "raw.log.zst preserves ANSI stream: {raw_text:?}"
        );
        assert!(
            !raw_text.contains("sk-live-") && !raw_text.contains("9876543210"),
            "ANSI-split secret leaked into raw.log.zst: {raw_text:?}"
        );
        assert!(
            raw_text.contains("{{secret:TEST}}"),
            "expected placeholder in raw.log.zst: {raw_text:?}"
        );

        // Journal finalize carried scrubbed plain_summary and raw_compressed = true.
        let calls = lock(&spy.calls).clone();
        let fin = calls.iter().find_map(|c| match c {
            SpyCall::Finalize(f) if f.id == *rec.id() => Some(f.clone()),
            _ => None,
        });
        let fin = fin.expect("finalize journal call");
        assert!(fin.raw_compressed);
        assert!(!fin.plain_summary.contains(secret));
        assert!(fin.plain_summary.contains("{{secret:TEST}}"));
        assert!(fin.disk_bytes > 0);
    }

    #[tokio::test]
    async fn middle_truncation_keeps_20_head_and_80_tail_with_sentinel() {
        let _secrets = crate::secrets::test_secrets_read();
        let dir = crate::test_dir("tlog-trunc");
        let cfg = TerminalHistoryConfig {
            max_bytes_per_terminal: 1000,
            max_plain_bytes_per_terminal: 1000,
            ..Default::default()
        };
        let rec =
            TerminalRecorder::create(make_init(dir.path(), TerminalKind::ShellJob, cfg)).unwrap();
        let mut payload = String::from("HEAD_BANNER_START\n");
        for i in 0..200 {
            payload.push_str(&format!("middle-line-{i:04}-padding-content\n"));
        }
        payload.push_str("TAIL_MARKER_END\n");
        rec.push_raw(payload.as_bytes());
        let outcome = rec
            .finalize(TerminalState::Settled, Some("exited 0".into()), Some(0))
            .await;
        assert!(outcome.raw_compressed);

        let raw = String::from_utf8(decompress_zst(rec.zst_path()).unwrap()).unwrap();
        assert!(raw.starts_with("HEAD_BANNER_START\n"), "{raw:?}");
        assert!(raw.ends_with("TAIL_MARKER_END\n"), "{raw:?}");
        assert!(
            raw.contains("... [theuth: truncated ")
                && raw.contains(" bytes from middle of terminal history] ..."),
            "{raw:?}"
        );
        assert!(raw.len() <= 1100, "len={}", raw.len());

        let plain = std::fs::read_to_string(rec.plain_path()).unwrap();
        assert!(plain.starts_with("HEAD_BANNER_START\n"), "{plain:?}");
        assert!(plain.ends_with("TAIL_MARKER_END\n"), "{plain:?}");
        assert!(!plain.contains('\x1b'));
    }

    #[tokio::test]
    async fn alt_screen_dropped_from_plain_preserved_in_raw_zst() {
        let _secrets = crate::secrets::test_secrets_read();
        let dir = crate::test_dir("tlog-alt");
        let rec = TerminalRecorder::create(make_init(
            dir.path(),
            TerminalKind::AgentPty,
            TerminalHistoryConfig::default(),
        ))
        .unwrap();
        rec.push_raw(b"normal before\r\n");
        rec.push_raw(b"\x1b[?1049h\x1b[2J\x1b[HVIM_SECRET_BUFFER\r\n");
        let outcome = rec
            .finalize(TerminalState::Settled, Some("exited 0".into()), Some(0))
            .await;
        assert!(outcome.raw_compressed);

        let plain = std::fs::read_to_string(rec.plain_path()).unwrap();
        assert!(plain.contains("normal before"), "{plain:?}");
        assert!(!plain.contains("VIM_SECRET_BUFFER"), "{plain:?}");
        assert!(
            plain.contains("[alternate screen active: 80x24]"),
            "{plain:?}"
        );

        let raw = String::from_utf8_lossy(&decompress_zst(rec.zst_path()).unwrap()).into_owned();
        assert!(raw.contains("VIM_SECRET_BUFFER"), "{raw:?}");
    }

    #[tokio::test]
    async fn echo_off_and_password_prompt_suppress_input_in_events_jsonl() {
        let _secrets = crate::secrets::test_secrets_read();
        let dir = crate::test_dir("tlog-echo");
        let rec = TerminalRecorder::create(make_init(
            dir.path(),
            TerminalKind::OwnerPty,
            TerminalHistoryConfig::default(),
        ))
        .unwrap();

        // Explicit termios echo-off: password text and keys must never hit events.jsonl.
        rec.record_input(
            Actor::Owner,
            Some("hunter2-secret-pw"),
            &[Key::Enter],
            Some(true),
        );
        // Fallback password-prompt heuristic when tcgetattr is unavailable (None).
        rec.push_raw(b"[sudo] password for sky: ");
        rec.record_input(Actor::Owner, Some("sudo-secret-pw"), &[Key::Enter], None);
        // Normal echo-on input IS recorded.
        rec.record_input(Actor::Owner, Some("ls -la"), &[Key::Enter], Some(false));

        rec.finalize(TerminalState::Settled, Some("exited 0".into()), Some(0))
            .await;

        let raw_events = std::fs::read_to_string(rec.events_path()).unwrap();
        assert!(!raw_events.contains("hunter2-secret-pw"), "{raw_events}");
        assert!(!raw_events.contains("sudo-secret-pw"), "{raw_events}");
        assert!(raw_events.contains("ls -la"), "{raw_events}");

        let events: Vec<TerminalEvent> = raw_events
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events.len(), 4); // 3 inputs + 1 exit
        match &events[0] {
            TerminalEvent::Input {
                text,
                keys,
                suppressed_echo_off,
                ..
            } => {
                assert!(*suppressed_echo_off);
                assert!(text.is_none());
                assert!(keys.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }
        match &events[1] {
            TerminalEvent::Input {
                text,
                keys,
                suppressed_echo_off,
                ..
            } => {
                assert!(*suppressed_echo_off);
                assert!(text.is_none());
                assert!(keys.is_empty());
            }
            other => panic!("unexpected {other:?}"),
        }
        match &events[2] {
            TerminalEvent::Input {
                text,
                keys,
                suppressed_echo_off,
                ..
            } => {
                assert!(!*suppressed_echo_off);
                assert_eq!(text.as_deref(), Some("ls -la"));
                assert_eq!(keys, &[Key::Enter]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn password_prompt_heuristic_cases() {
        assert!(looks_like_password_prompt("[sudo] password for sky:"));
        assert!(looks_like_password_prompt("Password: "));
        assert!(looks_like_password_prompt(
            "Enter passphrase for key '/home/u/.ssh/id_ed25519':"
        ));
        assert!(looks_like_password_prompt("Enter PIN:"));
        assert!(looks_like_password_prompt("OTP:"));
        assert!(looks_like_password_prompt("GitHub token:"));
        assert!(!looks_like_password_prompt("sky@host:~$ "));
        assert!(!looks_like_password_prompt("echo password"));
    }

    #[cfg(unix)]
    #[test]
    fn permissions_are_0700_dir_and_0600_files() {
        let _secrets = crate::secrets::test_secrets_read();
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir("tlog-perms");
        let rec = TerminalRecorder::create(make_init(
            dir.path(),
            TerminalKind::ShellJob,
            TerminalHistoryConfig::default(),
        ))
        .unwrap();
        let dmode = std::fs::metadata(rec.dir()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dmode, 0o700);
        let rmode = std::fs::metadata(rec.raw_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(rmode, 0o600);
        let emode = std::fs::metadata(rec.events_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(emode, 0o600);
    }

    #[test]
    fn osc_133_b_prompt_end_mark_parsed() {
        let mut carry = Vec::new();
        let bytes = b"\x1b]133;A\x07$ \x1b]133;B\x07ls\x1b]133;C\x07ok\x1b]133;D;0\x07\x1b]7;file://host/tmp/dir\x07";
        let marks = crate::jobs::scan_marks(&mut carry, 0, bytes);
        assert_eq!(marks.len(), 5, "{marks:?}");
        assert_eq!(marks[0].kind, MarkKind::Ready);
        assert_eq!(marks[1].kind, MarkKind::PromptEnd);
        assert_eq!(marks[2].kind, MarkKind::Start);
        assert_eq!(marks[3].kind, MarkKind::End);
        assert_eq!(marks[3].exit, Some(0));
        assert_eq!(marks[4].kind, MarkKind::Cwd);
        assert_eq!(marks[4].cwd.as_deref(), Some("/tmp/dir"));
    }

    #[cfg(not(target_os = "ios"))]
    fn list_terminal_dirs(data_dir: &Path) -> Vec<PathBuf> {
        let root = data_dir.join("terminals");
        let Ok(rd) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        rd.flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| TerminalRecordId::parse(n).is_ok())
            })
            .collect()
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn cell_kernel_strict_exclusion_creates_zero_dirs_and_zero_journal_calls() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::jobs::tests::fixture;
        use crate::pty::{StartArgs, StartPty};

        let spy = SpyJournal::new();
        let fx = fixture(Duration::from_secs(3), Duration::from_secs(60)).await;
        fx.jobs
            .ask(crate::InstallJournal(
                Arc::clone(&spy) as Arc<dyn crate::Journal>
            ))
            .await
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let out = fx
            .jobs
            .ask(StartPty {
                session: fx.session,
                call_id: String::new(),
                args: StartArgs {
                    command: "sh (user cell kernel)".into(),
                    name: Some("cell:bash".into()),
                    cwd: None,
                    env: None,
                    ready: None,
                    idle_secs: None,
                },
                cwd: fx.dir.clone(),
                ready_timeout: Duration::from_secs(5),
                idle_after: None,
                root: fx.dir.clone(),
                activity: None,
                pty_shell: None,
                program: Some((
                    PathBuf::from("/bin/sh"),
                    vec!["-c".into(), "echo cell-hi".into()],
                )),
                cell: Some(tx),
            })
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        // Wait for settlement.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fx
            .jobs
            .ask(crate::jobs::LocalJobIds(fx.session))
            .await
            .unwrap()
            .is_empty()
        {
            assert!(Instant::now() < deadline, "cell kernel did not exit");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            list_terminal_dirs(&fx.dir).is_empty(),
            "cell kernel must create 0 dirs under terminals/"
        );
        let calls = lock(&spy.calls).clone();
        let any_for_session = calls.iter().any(|c| match c {
            SpyCall::Upsert(r) => r.session_id == Some(fx.session),
            _ => false,
        });
        assert!(
            !any_for_session,
            "cell kernel must make 0 terminal journal calls"
        );
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn owner_agent_and_shell_job_all_record_and_quiet_excluded() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::jobs::tests::{fixture, settled};
        use crate::pty::{
            OpenOwnerTerminal, OwnerTerminalInput, OwnerTerminalResize, StartArgs, StartTool,
        };
        use crate::shell::{ShellArgs, ShellTool};
        use crate::{Tool, ToolCx};

        let spy = SpyJournal::new();
        let fx = fixture(Duration::from_secs(5), Duration::from_secs(60)).await;
        fx.jobs
            .ask(crate::InstallJournal(
                Arc::clone(&spy) as Arc<dyn crate::Journal>
            ))
            .await
            .unwrap();
        let cx_normal = ToolCx {
            session: fx.session,
            call_id: "call-1".into(),
            quiet: false,
            resources: crate::SessionResources::durable_arc(&fx.dir),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let mut cx_quiet = cx_normal.clone();
        cx_quiet.quiet = true;

        // 1. Quiet shell() must create 0 terminal dirs.
        let shell_tool = ShellTool::new(fx.jobs.clone(), false);
        let qout = Tool::call(
            &shell_tool,
            ShellArgs {
                command: "echo quiet-probe".into(),
                cwd: None,
                timeout_secs: None,
                env: None,
            },
            cx_quiet,
        )
        .await
        .unwrap();
        assert!(!qout.is_error);
        assert!(list_terminal_dirs(&fx.dir).is_empty());

        // 2. Non-quiet shell() creates ShellJob terminal history.
        let sout = Tool::call(
            &shell_tool,
            ShellArgs {
                command: "echo shell-recorded".into(),
                cwd: None,
                timeout_secs: None,
                env: None,
            },
            cx_normal.clone(),
        )
        .await
        .unwrap();
        assert!(!sout.is_error);
        let j1 = settled(&fx, Duration::from_secs(5)).await;
        let tid_shell = TerminalRecordId::parse(j1.terminal_id.as_deref().unwrap()).unwrap();
        assert!(raw_zst_path(&fx.dir, &tid_shell).is_file());
        assert!(plain_txt_path(&fx.dir, &tid_shell).is_file());
        assert!(events_jsonl_path(&fx.dir, &tid_shell).is_file());
        let shell_plain = std::fs::read_to_string(plain_txt_path(&fx.dir, &tid_shell)).unwrap();
        assert!(shell_plain.contains("shell-recorded"), "{shell_plain:?}");
        let shell_events = std::fs::read_to_string(events_jsonl_path(&fx.dir, &tid_shell)).unwrap();
        assert!(shell_events.contains("shell-recorded"), "{shell_events}");
        assert!(
            shell_events.contains("\"kind\":\"session\""),
            "{shell_events}"
        );

        // 3. AgentPty (`start()`) records history + OSC 133/7 marks.
        let start_tool = StartTool::new(
            fx.jobs.clone(),
            shell_tool.shells(),
            Duration::from_secs(5),
            Arc::new(std::sync::atomic::AtomicU64::new(60)),
            None,
        );
        let pout = Tool::call(
            &start_tool,
            StartArgs {
                command: r#"printf '\033]133;A\007\033]133;B\007\033]133;C\007agent-pty-ok\n\033]133;D;0\007\033]7;file://localhost/tmp\007'"#.into(),
                name: Some("agent-test".into()),
                cwd: None,
                env: None,
                ready: None,
                idle_secs: None,
            },
            cx_normal,
        )
        .await
        .unwrap();
        assert!(!pout.is_error, "{}", pout.content);
        let jobs_list = fx.jobs.ask(crate::ListJobs(fx.session)).await.unwrap();
        let pty_view = jobs_list
            .iter()
            .find(|j| j.name.as_deref() == Some("agent-test"))
            .unwrap();
        let tid_agent = TerminalRecordId::parse(pty_view.terminal_id.as_deref().unwrap()).unwrap();
        assert!(raw_zst_path(&fx.dir, &tid_agent).is_file());
        let agent_events = std::fs::read_to_string(events_jsonl_path(&fx.dir, &tid_agent)).unwrap();
        assert!(
            agent_events.contains("\"kind\":\"prompt_end\""),
            "{agent_events}"
        );
        assert!(agent_events.contains("\"type\":\"cwd\""), "{agent_events}");

        // 4. OwnerPty records history with Owner actor, Resize, and initial agent_visible == false.
        fx.jobs
            .ask(OpenOwnerTerminal {
                id: Some("own-rec".into()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(Vec::new()),
                cwd: Some(fx.dir.clone()),
                cols: 80,
                rows: 24,
                name: Some("my-shell".into()),
            })
            .await
            .unwrap();
        fx.jobs
            .ask(OwnerTerminalResize {
                id: "own-rec".into(),
                rows: 30,
                cols: 100,
            })
            .await
            .unwrap();
        fx.jobs
            .ask(OwnerTerminalInput {
                id: "own-rec".into(),
                text: Some("echo owner-hello; exit".into()),
                keys: vec![Key::Enter],
            })
            .await
            .unwrap();

        let owner_rec = {
            let calls = lock(&spy.calls).clone();
            calls
                .into_iter()
                .find_map(|c| match c {
                    SpyCall::Upsert(r) if r.job_id.as_deref() == Some("own-rec") => Some(r),
                    _ => None,
                })
                .expect("owner upsert")
        };
        assert_eq!(owner_rec.kind, TerminalKind::OwnerPty);
        assert!(!owner_rec.agent_visible);
        assert!(owner_rec.visible_sessions.is_empty());

        let deadline = Instant::now() + Duration::from_secs(5);
        while !raw_zst_path(&fx.dir, &owner_rec.id).is_file() {
            assert!(Instant::now() < deadline, "owner terminal did not finalize");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let owner_plain = std::fs::read_to_string(plain_txt_path(&fx.dir, &owner_rec.id)).unwrap();
        assert!(owner_plain.contains("owner-hello"), "{owner_plain:?}");
        let owner_events =
            std::fs::read_to_string(events_jsonl_path(&fx.dir, &owner_rec.id)).unwrap();
        assert!(
            owner_events.contains("\"kind\":\"owner\""),
            "{owner_events}"
        );
        assert!(
            owner_events.contains("\"type\":\"resize\""),
            "{owner_events}"
        );
        assert!(owner_events.contains("\"type\":\"exit\""), "{owner_events}");
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn owner_pty_agent_visible_triggered_by_attach_send_wait_and_screen() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::jobs::tests::fixture;
        use crate::pty::{
            AttachWatcher, OpenOwnerTerminal, Screen, SendArgs, SendInput, Wait, WaitArgs,
        };

        let spy = SpyJournal::new();
        let fx = fixture(Duration::from_secs(5), Duration::from_secs(60)).await;
        fx.jobs
            .ask(crate::InstallJournal(
                Arc::clone(&spy) as Arc<dyn crate::Journal>
            ))
            .await
            .unwrap();

        let open = |id: &str| OpenOwnerTerminal {
            id: Some(id.into()),
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(Vec::new()),
            cwd: Some(fx.dir.clone()),
            cols: 80,
            rows: 24,
            name: None,
        };
        for name in ["own-attach", "own-send", "own-wait", "own-screen"] {
            fx.jobs.ask(open(name)).await.unwrap();
        }
        let tid_of = |job_id: &str| -> TerminalRecordId {
            lock(&spy.calls)
                .iter()
                .find_map(|c| match c {
                    SpyCall::Upsert(r) if r.job_id.as_deref() == Some(job_id) => {
                        assert!(!r.agent_visible, "{job_id} must start private");
                        Some(r.id.clone())
                    }
                    _ => None,
                })
                .expect("upsert")
        };
        let t_attach = tid_of("own-attach");
        let t_send = tid_of("own-send");
        let t_wait = tid_of("own-wait");
        let t_screen = tid_of("own-screen");

        let s_attach = SessionId::new();
        let s_send = SessionId::new();
        let s_wait = SessionId::new();
        let s_screen = SessionId::new();

        // 1. AttachWatcher (also covers show_pty)
        fx.jobs
            .ask(AttachWatcher {
                id: "own-attach".into(),
                engine: None,
                session: s_attach,
                session_engine: None,
                arm_idle: true,
            })
            .await
            .unwrap();

        // 2. SendInput
        fx.jobs
            .ask(SendInput {
                session: s_send,
                session_engine: None,
                args: SendArgs {
                    id: "own-send".into(),
                    engine: None,
                    text: Some("echo hi".into()),
                    enter: Some(true),
                    keys: None,
                    signal: None,
                },
                activity: None,
            })
            .await
            .unwrap();

        // 3. Wait (quick timeout is fine; touch triggers visibility immediately)
        fx.jobs
            .ask(Wait {
                session: s_wait,
                session_engine: None,
                call_id: String::new(),
                args: WaitArgs {
                    id: "own-wait".into(),
                    engine: None,
                    pattern: Some("NEVER_MATCH_12345".into()),
                    timeout: Some(1),
                },
                activity: None,
            })
            .await
            .unwrap();

        // 4. Screen
        fx.jobs
            .ask(Screen {
                session: s_screen,
                id: "own-screen".into(),
                engine: None,
            })
            .await
            .unwrap();

        let calls = lock(&spy.calls).clone();
        let has_mark = |tid: &TerminalRecordId, sess: SessionId| {
            calls
                .iter()
                .any(|c| matches!(c, SpyCall::MarkVisible(id, s) if id == tid && *s == sess))
        };
        assert!(
            has_mark(&t_attach, s_attach),
            "AttachWatcher must mark visible"
        );
        assert!(has_mark(&t_send, s_send), "SendInput must mark visible");
        assert!(has_mark(&t_wait, s_wait), "Wait must mark visible");
        assert!(has_mark(&t_screen, s_screen), "Screen must mark visible");

        // Verify SendInput recorded Actor::Session in own-send's events.jsonl
        // (poll briefly because the background writer flushes asynchronously).
        let send_events_path = events_jsonl_path(&fx.dir, &t_send);
        let deadline = Instant::now() + Duration::from_secs(2);
        let send_events = loop {
            let text = std::fs::read_to_string(&send_events_path).unwrap_or_default();
            if text.contains(&s_send.to_string()) && text.contains("echo hi") {
                break text;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for SendInput event in events.jsonl: {text:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(send_events.contains(&s_send.to_string()), "{send_events}");
        assert!(send_events.contains("echo hi"), "{send_events}");
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    #[tokio::test]
    async fn real_pty_termios_echo_off_suppresses_password_in_events_jsonl() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::jobs::tests::fixture;
        use crate::pty::{OpenOwnerTerminal, OwnerTerminalInput};

        let spy = SpyJournal::new();
        let fx = fixture(Duration::from_secs(5), Duration::from_secs(60)).await;
        fx.jobs
            .ask(crate::InstallJournal(
                Arc::clone(&spy) as Arc<dyn crate::Journal>
            ))
            .await
            .unwrap();
        fx.jobs
            .ask(OpenOwnerTerminal {
                id: Some("own-pw".into()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(vec![
                    "-c".into(),
                    r#"stty -echo; printf 'READY_NO_ECHO\n'; read pw; stty echo; printf 'LEN=%s\n' "${#pw}""#.into(),
                ]),
                cwd: Some(fx.dir.clone()),
                cols: 80,
                rows: 24,
                name: None,
            })
            .await
            .unwrap();
        let tid = lock(&spy.calls)
            .iter()
            .find_map(|c| match c {
                SpyCall::Upsert(r) if r.job_id.as_deref() == Some("own-pw") => Some(r.id.clone()),
                _ => None,
            })
            .expect("owner upsert");

        // Wait until the child has disabled ECHO and printed READY_NO_ECHO.
        let raw_p = raw_log_path(&fx.dir, &tid);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&raw_p).is_ok_and(|s| s.contains("READY_NO_ECHO")) {
            assert!(Instant::now() < deadline, "pty never printed READY_NO_ECHO");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Small settle so `stty -echo` is guaranteed active in kernel termios.
        tokio::time::sleep(Duration::from_millis(50)).await;

        fx.jobs
            .ask(OwnerTerminalInput {
                id: "own-pw".into(),
                text: Some("TopSecretRealPtyPass!".into()),
                keys: vec![Key::Enter],
            })
            .await
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !raw_zst_path(&fx.dir, &tid).is_file() {
            assert!(Instant::now() < deadline, "own-pw did not exit");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let events_raw = std::fs::read_to_string(events_jsonl_path(&fx.dir, &tid)).unwrap();
        assert!(
            !events_raw.contains("TopSecretRealPtyPass!"),
            "password leaked to events.jsonl: {events_raw}"
        );
        let events: Vec<TerminalEvent> = events_raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(
            events.iter().any(|e| matches!(
                e,
                TerminalEvent::Input {
                    suppressed_echo_off: true,
                    text: None,
                    keys,
                    ..
                } if keys.is_empty()
            )),
            "expected suppressed_echo_off Input event: {events:?}"
        );
        let plain = std::fs::read_to_string(plain_txt_path(&fx.dir, &tid)).unwrap();
        assert!(plain.contains("LEN=21"), "{plain:?}");
        assert!(!plain.contains("TopSecretRealPtyPass!"), "{plain:?}");
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn close_sessions_preserves_terminal_history_and_removes_cell_dir() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::jobs::tests::fixture;
        use crate::pty::{StartArgs, StartPty};

        let fx = fixture(Duration::from_millis(100), Duration::from_secs(60)).await;
        // Start a non-cell AgentPty (recorded under terminals/<ulid>/).
        let _ = fx
            .jobs
            .ask(StartPty {
                session: fx.session,
                call_id: String::new(),
                args: StartArgs {
                    command: "sleep 30".into(),
                    name: Some("keep-me".into()),
                    cwd: None,
                    env: None,
                    ready: None,
                    idle_secs: None,
                },
                cwd: fx.dir.clone(),
                ready_timeout: Duration::from_secs(5),
                idle_after: None,
                root: fx.dir.clone(),
                activity: None,
                pty_shell: None,
                program: None,
                cell: None,
            })
            .await
            .unwrap();
        // Start a cell kernel (under jobs/<session>/j2.cell.log).
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let _ = fx
            .jobs
            .ask(StartPty {
                session: fx.session,
                call_id: String::new(),
                args: StartArgs {
                    command: "sh (user cell kernel)".into(),
                    name: Some("cell:sh".into()),
                    cwd: None,
                    env: None,
                    ready: None,
                    idle_secs: None,
                },
                cwd: fx.dir.clone(),
                ready_timeout: Duration::from_secs(5),
                idle_after: None,
                root: fx.dir.clone(),
                activity: None,
                pty_shell: None,
                program: Some((
                    PathBuf::from("/bin/sh"),
                    vec!["-c".into(), "sleep 30".into()],
                )),
                cell: Some(tx),
            })
            .await
            .unwrap();

        let term_dirs = list_terminal_dirs(&fx.dir);
        assert_eq!(
            term_dirs.len(),
            1,
            "only non-cell PTY creates a terminal dir"
        );
        let cell_dir = fx.dir.join("jobs").join(fx.session.to_string());
        assert!(cell_dir.is_dir());

        let ack = fx
            .jobs
            .ask(crate::CloseSessions {
                sessions: vec![fx.session],
                cancel: tokio_util::sync::CancellationToken::new(),
            })
            .await
            .unwrap();
        assert!(ack.ok, "{ack:?}");
        assert!(
            term_dirs[0].is_dir(),
            "terminal history dir must survive CloseSessions"
        );
        assert!(
            !cell_dir.exists(),
            "cell kernel dir must be removed by CloseSessions"
        );
    }

    /// 234 BLOCKER 2: a stalled/slow background writer must never block PTY ingest
    /// (`push_raw`) or the `Jobs` actor (`record_input`, `record_resize`, `record_mark`),
    /// and must count dropped bytes/events when the bounded channel fills up.
    #[tokio::test]
    async fn stalled_background_writer_never_blocks_and_counts_dropped_bytes() {
        let _secrets = crate::secrets::test_secrets_read();
        let dir = crate::test_dir("tlog-nonblocking");
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let rec = TerminalRecorder::create_inner(
            make_init(
                dir.path(),
                TerminalKind::AgentPty,
                TerminalHistoryConfig::default(),
            ),
            4,
            Some(Arc::clone(&gate)),
        )
        .unwrap();

        let started = Instant::now();
        // Push far more chunks + events than channel_cap (4) while the writer is completely blocked.
        for _ in 0..32 {
            rec.push_raw(b"0123456789abcdef");
        }
        rec.record_input(
            Actor::Owner,
            Some("hello world"),
            &[Key::Enter],
            Some(false),
        );
        rec.record_resize(40, 120);
        rec.record_mark(&Mark {
            kind: MarkKind::Ready,
            exit: None,
            offset: 0,
            cwd: None,
        });
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(200),
            "recorder calls blocked on stalled writer: {elapsed:?}"
        );
        assert!(
            rec.dropped_bytes() > 0,
            "expected dropped_bytes > 0 when bounded channel saturated"
        );
        assert!(
            rec.dropped_events() > 0,
            "expected dropped_events > 0 when bounded channel saturated"
        );

        // Release the writer gate and ensure finalize drains cleanly and closes all files.
        drop(held);
        let outcome = rec
            .finalize(TerminalState::Settled, Some("exited 0".into()), Some(0))
            .await;
        assert!(outcome.raw_compressed);
        assert!(!rec.has_open_files());
    }

    /// 234 SHOULD-FIX 1: invalid UTF-8 bytes in the carry buffer must NEVER cause a secret
    /// straddling `cut` (even on a single large chunk > `carry_cap * 2`) to leak unredacted.
    #[test]
    fn overlap_scrubber_invalid_utf8_does_not_leak_straddling_secret() {
        let secret = "sk-live-9876543210";
        let vault = FakeVault {
            secret: secret.into(),
        };
        let carry_cap = secret.len() + 3;
        // Construct a single chunk > carry_cap * 2 with leading invalid UTF-8 bytes and
        // a secret positioned to straddle `plain.len() - carry_cap`.
        let mut chunk = vec![0xff, 0xfe, b' '];
        chunk.extend_from_slice(&vec![b'a'; carry_cap * 2]);
        chunk.extend_from_slice(secret.as_bytes());
        // Tail of length `carry_cap - 6` puts the secret squarely across `plain.len() - carry_cap`.
        chunk.extend_from_slice(&vec![b'z'; carry_cap - 6]);

        let mut sc = OverlapScrubber::new();
        let mut out = Vec::new();
        out.extend(sc.push_with(
            &chunk,
            vault.max_literal_len(),
            &|s| vault.redact_spans(s),
            &|s| vault.redact(s),
        ));
        out.extend(sc.flush_with_spans(&|s| vault.redact_spans(s), &|s| vault.redact(s)));

        let lossy = String::from_utf8_lossy(&out);
        assert!(
            !lossy.contains("sk-live-") && !lossy.contains("9876543210"),
            "straddling secret leaked with invalid UTF-8: {lossy:?}"
        );
        assert!(
            lossy.contains("{{secret:TEST}}"),
            "expected redacted placeholder: {lossy:?}"
        );
        // Untouched raw invalid UTF-8 prefix bytes outside the secret stay intact.
        assert_eq!(&out[..2], &[0xff, 0xfe]);
    }

    /// 234 SHOULD-FIX 2: ANSI-split secrets (SGR/CSI or OSC injected mid-token, even split
    /// across multiple PTY read chunks) must be scrubbed in `raw.log` while preserving ANSI codes.
    #[test]
    fn overlap_scrubber_scrubs_ansi_split_secrets_across_chunks() {
        let secret = "sk-live-9876543210";
        let vault = FakeVault {
            secret: secret.into(),
        };
        let mut sc = OverlapScrubber::new();
        let mut out = Vec::new();

        // Split across both chunks AND SGR color codes + OSC sequence.
        let chunks: &[&[u8]] = &[
            b"begin sk-li",
            b"\x1b[32mve-9876",
            b"\x1b[1;31m543210\x1b[0m middle ",
            b"sk-live-\x1b]0;title\x079876543210 trailing padding bytes beyond carry window",
        ];
        for c in chunks {
            out.extend(sc.push_with(
                c,
                vault.max_literal_len(),
                &|s| vault.redact_spans(s),
                &|s| vault.redact(s),
            ));
        }
        out.extend(sc.flush_with_spans(&|s| vault.redact_spans(s), &|s| vault.redact(s)));

        let text = String::from_utf8_lossy(&out);
        assert!(
            !text.contains("sk-li") && !text.contains("9876") && !text.contains("543210"),
            "ANSI-split secret leaked into raw output: {text:?}"
        );
        assert_eq!(
            text.matches("{{secret:TEST}}").count(),
            2,
            "expected both ANSI-split secrets redacted: {text:?}"
        );
        assert!(
            text.contains("\x1b[32m"),
            "SGR sequence preserved: {text:?}"
        );
        assert!(text.contains("\x1b[0m"), "SGR reset preserved: {text:?}");
    }

    /// 234 SHOULD-FIX 3 (tools parts):
    /// 1. `Key::Paste` is scrubbed on write to `events.jsonl`.
    /// 2. Raw-mode `*`-echoing password prompts latch suppression until newline/Enter.
    /// 3. Keystroke-by-keystroke interactive input is buffered and scrubbed per line.
    #[tokio::test]
    async fn input_journal_scrubs_paste_star_echo_prompts_and_char_by_char_secrets() {
        let secret = "sk-live-9876543210";
        let _guard = test_override(Arc::new(FakeVault {
            secret: secret.into(),
        }));
        let dir = crate::test_dir("tlog-sf3-input");
        let rec = TerminalRecorder::create(make_init(
            dir.path(),
            TerminalKind::OwnerPty,
            TerminalHistoryConfig::default(),
        ))
        .unwrap();

        // 1. Standalone Key::Paste with a vault secret must be scrubbed on write.
        rec.record_input(
            Actor::Owner,
            None,
            &[Key::Paste(format!("export API_KEY={secret}"))],
            Some(false),
        );

        // 2. Raw-mode `*`-echoing password prompt (`echo_off == None` + `*` echoed after each char).
        assert!(looks_like_password_prompt("Password: ***"));
        assert!(!looks_like_password_prompt("echo password ***"));
        rec.push_raw(b"Password: ");
        for ch in ["p", "a", "s", "s", "w", "o", "r", "d", "9", "9"] {
            rec.record_input(Actor::Owner, Some(ch), &[], None);
            rec.push_raw(b"*");
        }
        rec.record_input(Actor::Owner, None, &[Key::Enter], None);
        rec.push_raw(b"\r\n$ ");

        // 3. After Enter resets the latch, normal keystroke-by-keystroke typing of a vault secret
        //    (including a backspace typo) is buffered and scrubbed as a complete line.
        let typed = "echo sk-live-9876x\x7f543210";
        for ch in typed.chars() {
            let s = ch.to_string();
            rec.record_input(Actor::Owner, Some(&s), &[], None);
        }
        rec.record_input(Actor::Owner, None, &[Key::Enter], None);

        rec.finalize(TerminalState::Settled, Some("exited 0".into()), Some(0))
            .await;

        let raw_events = std::fs::read_to_string(rec.events_path()).unwrap();
        assert!(
            !raw_events.contains(secret),
            "vault secret leaked into events.jsonl: {raw_events}"
        );
        assert!(
            !raw_events.contains("password99") && !raw_events.contains("\"text\":\"a\""),
            "raw-mode *-echo password leaked into events.jsonl: {raw_events}"
        );
        let events: Vec<TerminalEvent> = raw_events
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        // Check Paste event scrubbed.
        assert!(
            events.iter().any(|e| matches!(
                e,
                TerminalEvent::Input { keys, suppressed_echo_off: false, .. }
                if keys == &[Key::Paste("export API_KEY={{secret:TEST}}".into())]
            )),
            "expected scrubbed Key::Paste event: {events:?}"
        );

        // Check char-by-char line buffered & scrubbed as one line.
        assert!(
            events.iter().any(|e| matches!(
                e,
                TerminalEvent::Input { text: Some(t), keys, suppressed_echo_off: false, .. }
                if t == "echo {{secret:TEST}}" && keys == &[Key::Enter]
            )),
            "expected coalesced scrubbed typed line: {events:?}"
        );

        // Check every password keystroke was suppressed.
        let suppressed_count = events
            .iter()
            .filter(|e| matches!(e, TerminalEvent::Input { suppressed_echo_off: true, text: None, keys, .. } if keys.is_empty()))
            .count();
        assert_eq!(
            suppressed_count, 11,
            "10 password chars + Enter must all be suppressed: {events:?}"
        );
    }

    /// 234 SHOULD-FIX 7: when vault secrets are installed (`max_literal_len > 0`),
    /// `OverlapScrubber`'s carry window must NOT starve `CommandSegmenter`, `b_to_c_buf`,
    /// or `approx_plain_bytes` on short commands/outputs.
    #[tokio::test]
    async fn overlap_scrubber_carry_does_not_starve_command_segmenter() {
        // 32-byte secret -> carry_cap = 35 bytes (much larger than "ls" and "ok\n").
        let _guard = test_override(Arc::new(FakeVault {
            secret: "sk-live-0123456789abcdef01234567".into(),
        }));
        let spy = SpyJournal::new();
        let dir = crate::test_dir("tlog-sf7-segmenter");
        let mut init = make_init(
            dir.path(),
            TerminalKind::AgentPty,
            TerminalHistoryConfig::default(),
        );
        init.journal = Arc::clone(&spy) as Arc<dyn crate::Journal>;
        let rec = TerminalRecorder::create(init).unwrap();

        // Command 1: separate chunks much shorter than carry_cap (35 B).
        rec.record_mark(&Mark {
            kind: MarkKind::Ready,
            exit: None,
            offset: 0,
            cwd: None,
        });
        rec.push_raw(b"$ ");
        rec.record_mark(&Mark {
            kind: MarkKind::PromptEnd,
            exit: None,
            offset: 2,
            cwd: None,
        });
        rec.push_raw(b"ls");
        rec.record_mark(&Mark {
            kind: MarkKind::Start,
            exit: None,
            offset: 4,
            cwd: None,
        });
        rec.push_raw(b"ok\n");
        rec.record_mark(&Mark {
            kind: MarkKind::End,
            exit: Some(0),
            offset: 7,
            cwd: None,
        });

        // Command 2: combined single chunk pushed through `Log::push` (interleaved marks + raw).
        let mut log = crate::jobs::Log::new_recorded(Arc::clone(&rec), true);
        log.push(b"\x1b]133;A\x07$ \x1b]133;B\x07pwd\x1b]133;C\x07/tmp\n\x1b]133;D;0\x07");

        rec.finalize(TerminalState::Settled, Some("exited 0".into()), Some(0))
            .await;

        // Wait briefly for spawned `journal.terminal_command` tasks to land.
        let deadline = Instant::now() + Duration::from_secs(2);
        let cmds = loop {
            let found: Vec<TerminalCommand> = lock(&spy.calls)
                .iter()
                .filter_map(|c| match c {
                    SpyCall::Command(cmd) => Some(cmd.clone()),
                    _ => None,
                })
                .collect();
            if found.len() >= 2 {
                break found;
            }
            assert!(
                Instant::now() < deadline,
                "expected 2 segmented commands, got {found:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };

        assert_eq!(cmds[0].command_text.as_deref(), Some("ls"), "{:?}", cmds[0]);
        assert_eq!(cmds[0].output_preview, "ok\n", "{:?}", cmds[0]);
        assert!(
            cmds[0].plain_end.unwrap_or(0) > cmds[0].plain_start,
            "plain span should advance: {:?}",
            cmds[0]
        );
        assert_eq!(
            cmds[1].command_text.as_deref(),
            Some("pwd"),
            "{:?}",
            cmds[1]
        );
        assert_eq!(cmds[1].output_preview, "/tmp\n", "{:?}", cmds[1]);
        assert!(
            cmds[1].plain_end.unwrap_or(0) > cmds[1].plain_start,
            "plain span should advance: {:?}",
            cmds[1]
        );
    }
}
