//! Cell run/kernel store, grammar/fence/unit parsers, line-run guard, and live `subscribe_events`
//! cell reducer (`cell_run`, `cell_stop`, `cell_output`, `cell_kernel_*`, etc.).
//! Lane: `session-cells`.
//! React sources: `crates/desktop/ui/src/components/cells/{store,grammar,fences,units,line-run,view,open-as-note}.ts`
//! and `crates/desktop/ui/src/lib/code-copy.ts`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{ImageLimits, Pixels, SvgRasterOptions, Tx};

use crate::app::State;
use crate::session::cells::CellRunState;
use crate::wire::methods::{
    CellAsk, CellAttach, CellDetach, CellEnvRefresh, CellInput, CellInterpreters, CellKernelClose,
    CellKernelRestart, CellLatest, CellLive, CellOutput, CellOutputFile, CellPromote,
    CellReplyNoteGet, CellReplyNoteSet, CellResize, CellRun, CellRunAll, CellRunGet, CellRuns,
    CellState, CellStop, DocCreate,
};
use crate::wire::types::{
    self, CellEvent, CellRef, CellsKernelId, CellsKernelIdInput, CellsRunMode, CellsRunState,
    CellsScope, ExitStatus, Interpreter, KernelPhase, KernelSpec, KernelState, NoteKey, PassEnd,
    PromoteOutcome, RunGet, Severity, ShellKind, StateReply,
};
use crate::wire::{Event, IntOrString};

// ============================================================================
// Pure-Rust SHA-256, Crockford ULID, and Base64 (zero extra crate dependencies)
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Lowercase 64-hex SHA-256 digest matching `grammar.ts::digest` (`cell_run`'s `seen` parameter).
pub fn digest(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let bytes = normalized.as_bytes();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);

    let mut msg = Vec::with_capacity(((bytes.len() + 9 + 63) / 64) * 64);
    msg.extend_from_slice(bytes);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
static ULID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Mint a Crockford Base32 ULID prefixed with `prefix` (`"r_"` for runs, `"p_"` for passes).
pub fn mint_id(prefix: &str) -> String {
    let mut ts = crate::composer_meta::money::now_ms();
    let seq = ULID_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand_lo = ts.wrapping_mul(6364136223846793005).wrapping_add(seq ^ 0x9e3779b97f4a7c15);
    let mut rand_hi = seq.wrapping_mul(0xbf58476d1ce4e5b9) ^ (ts.rotate_left(17));

    let mut chars = [b'0'; 26];
    for i in (0..10).rev() {
        chars[i] = CROCKFORD[(ts & 31) as usize];
        ts >>= 5;
    }
    for i in 10..18 {
        chars[i] = CROCKFORD[(rand_hi & 31) as usize];
        rand_hi >>= 5;
    }
    for i in 18..26 {
        chars[i] = CROCKFORD[(rand_lo & 31) as usize];
        rand_lo >>= 5;
    }

    let mut out = String::with_capacity(prefix.len() + 26);
    out.push_str(prefix);
    out.push_str(std::str::from_utf8(&chars).unwrap_or("00000000000000000000000000"));
    out
}

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard Base64 encoder (used for `cell_input`).
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(B64_ENC[((n >> 18) & 63) as usize] as char);
        out.push(B64_ENC[((n >> 12) & 63) as usize] as char);
        out.push(B64_ENC[((n >> 6) & 63) as usize] as char);
        out.push(B64_ENC[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(B64_ENC[((n >> 18) & 63) as usize] as char);
        out.push(B64_ENC[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(B64_ENC[((n >> 18) & 63) as usize] as char);
        out.push(B64_ENC[((n >> 12) & 63) as usize] as char);
        out.push(B64_ENC[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

/// Standard + URL-safe Base64 decoder ignoring ASCII whitespace (used for image outputs).
pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    let mut buf = [0u8; 4];
    let mut len = 0usize;
    let mut pad = 0usize;
    for b in cleaned {
        if b == b'=' {
            buf[len] = 0;
            len += 1;
            pad += 1;
        } else {
            buf[len] = val(b)?;
            len += 1;
        }
        if len == 4 {
            let n = ((buf[0] as u32) << 18)
                | ((buf[1] as u32) << 12)
                | ((buf[2] as u32) << 6)
                | (buf[3] as u32);
            out.push(((n >> 16) & 0xff) as u8);
            if pad < 2 {
                out.push(((n >> 8) & 0xff) as u8);
            }
            if pad == 0 {
                out.push((n & 0xff) as u8);
            }
            len = 0;
            pad = 0;
        }
    }
    if len == 2 {
        let n = ((buf[0] as u32) << 18) | ((buf[1] as u32) << 12);
        out.push(((n >> 16) & 0xff) as u8);
    } else if len == 3 {
        let n = ((buf[0] as u32) << 18) | ((buf[1] as u32) << 12) | ((buf[2] as u32) << 6);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
    } else if len == 1 {
        return None;
    }
    Some(out)
}

// ============================================================================
// Grammar parser (`grammar.ts`)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Bash,
    Zsh,
    Sh,
    Pwsh,
    Python,
    Monty,
}

impl Lang {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Sh => "sh",
            Self::Pwsh => "pwsh",
            Self::Python => "python",
            Self::Monty => "monty",
        }
    }

    pub fn is_shell(self) -> bool {
        matches!(self, Self::Bash | Self::Zsh | Self::Sh | Self::Pwsh)
    }

    pub fn syntax_name(self) -> &'static str {
        match self {
            Self::Bash | Self::Zsh | Self::Sh => "bash",
            Self::Pwsh => "powershell",
            Self::Python | Self::Monty => "python",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Sh => "sh",
            Self::Pwsh => "pwsh",
            Self::Python => "py",
            Self::Monty => "monty",
        }
    }
}

pub fn lang_of(token: &str) -> Option<Lang> {
    let first = token.trim().split_whitespace().next().unwrap_or("");
    match first.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "shellscript" => Some(Lang::Bash),
        "zsh" => Some(Lang::Zsh),
        "sh" => Some(Lang::Sh),
        "pwsh" | "powershell" => Some(Lang::Pwsh),
        "python" | "py" | "python3" => Some(Lang::Python),
        "monty" => Some(Lang::Monty),
        _ => None,
    }
}

pub fn short_label(lang: &str) -> String {
    if let Some(l) = lang_of(lang) {
        return l.short_label().to_string();
    }
    let t = lang.trim().to_ascii_lowercase();
    if t.is_empty() {
        "code".to_string()
    } else {
        t
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PythonChoice {
    Auto,
    Monty,
    Path(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderLine {
    pub line: usize,
    pub key: String,
    pub raw: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CellOptions {
    pub title: Option<String>,
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub python: Option<PythonChoice>,
    pub after: Option<String>,
    pub env: Vec<String>,
    pub expect: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub danger: bool,
    pub private: bool,
    pub folded: bool,
    pub raw_header_lines: Vec<String>,
    pub headers: Vec<HeaderLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellSpec {
    pub lang: Lang,
    pub options: CellOptions,
    pub code: String,
    pub header_lines: usize,
    pub shebang: Option<String>,
}

/// Parse a `#|` duration value like `30s`, `2m`, `500ms`, `1h`.
pub fn parse_duration(raw: &str) -> Option<u64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(v) = s.strip_suffix("ms") {
        v.trim().parse::<u64>().ok()
    } else if let Some(v) = s.strip_suffix('s') {
        v.trim().parse::<f64>().ok().map(|n| (n * 1000.0) as u64)
    } else if let Some(v) = s.strip_suffix('m') {
        v.trim().parse::<f64>().ok().map(|n| (n * 60_000.0) as u64)
    } else if let Some(v) = s.strip_suffix('h') {
        v.trim().parse::<f64>().ok().map(|n| (n * 3_600_000.0) as u64)
    } else {
        s.parse::<u64>().ok().map(|n| n * 1000)
    }
}

fn parse_bool(raw: &str) -> bool {
    let s = raw.trim().to_ascii_lowercase();
    s.is_empty() || matches!(s.as_str(), "true" | "yes" | "1" | "on")
}

/// Port of `grammar.ts::cellOf(lang, body)`.
///
/// A fence is a runnable cell iff its info-string language is a known runnable language
/// (`bash`/`zsh`/`sh`/`pwsh`/`python`/`monty`) AND the body starts (optionally after leading
/// blank lines and a `#!` shebang) with at least one `#|` (or `//|`) header directive line.
pub fn cell_of(lang: &str, body: &str) -> Option<CellSpec> {
    let parsed_lang = lang_of(lang)?;
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let mut idx = 0usize;
    let mut shebang = None;
    while idx < lines.len() {
        let line = lines[idx];
        if line.trim().is_empty() {
            idx += 1;
            continue;
        }
        if shebang.is_none() && line.starts_with("#!") {
            shebang = Some(line.to_string());
            idx += 1;
            continue;
        }
        break;
    }

    let mut options = CellOptions::default();
    let mut saw_header = false;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim_start();
        let rest = if let Some(r) = trimmed.strip_prefix("#|") {
            Some(r)
        } else {
            trimmed.strip_prefix("//|")
        };

        if let Some(directive) = rest {
            saw_header = true;
            options.raw_header_lines.push(line.to_string());
            let d = directive.trim();
            if let Some((k, v)) = d.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                options.headers.push(HeaderLine {
                    line: idx + 1,
                    key: key.clone(),
                    raw: val.to_string(),
                });
                match key.as_str() {
                    "title" | "label" => {
                        if !val.is_empty() {
                            options.title = Some(val.to_string());
                        }
                    }
                    "name" => {
                        if !val.is_empty() {
                            options.name = Some(val.to_string());
                        }
                    }
                    "cwd" | "dir" => {
                        if !val.is_empty() {
                            options.cwd = Some(val.to_string());
                        }
                    }
                    "python" | "interpreter" => match val.to_ascii_lowercase().as_str() {
                        "auto" | "" => options.python = Some(PythonChoice::Auto),
                        "monty" => options.python = Some(PythonChoice::Monty),
                        _ => options.python = Some(PythonChoice::Path(val.to_string())),
                    },
                    "after" => {
                        if !val.is_empty() {
                            options.after = Some(val.to_string());
                        }
                    }
                    "env" => {
                        for part in val.split(|c: char| c == ',' || c.is_whitespace()) {
                            let p = part.trim();
                            if !p.is_empty() {
                                options.env.push(p.to_string());
                            }
                        }
                    }
                    "expect" => {
                        if !val.is_empty() {
                            options.expect.push(val.to_string());
                        }
                    }
                    "timeout" => {
                        options.timeout_ms = parse_duration(val);
                    }
                    "danger" | "destructive" => {
                        options.danger = parse_bool(val);
                    }
                    "private" => {
                        options.private = parse_bool(val);
                    }
                    "folded" | "fold" | "collapsed" => {
                        options.folded = parse_bool(val);
                    }
                    "cell" | "run" | "runnable" => {
                        // Bare `#| cell` or `#| run: true` marker.
                    }
                    _ => {}
                }
            } else if !d.is_empty() {
                let flag = d.to_ascii_lowercase();
                options.headers.push(HeaderLine {
                    line: idx + 1,
                    key: flag.clone(),
                    raw: String::new(),
                });
                match flag.as_str() {
                    "danger" | "destructive" => options.danger = true,
                    "private" => options.private = true,
                    "folded" | "fold" | "collapsed" => options.folded = true,
                    _ => {}
                }
            }
            idx += 1;
        } else if saw_header && trimmed.is_empty() {
            // Single blank separator line after header belongs to header span.
            idx += 1;
            break;
        } else {
            break;
        }
    }

    if !saw_header {
        return None;
    }

    let mut code_lines = Vec::new();
    if let Some(sb) = &shebang {
        code_lines.push(sb.as_str());
    }
    code_lines.extend_from_slice(&lines[idx..]);
    let code = trim_blank_tail(&code_lines.join("\n"));

    Some(CellSpec {
        lang: parsed_lang,
        options,
        code,
        header_lines: idx,
        shebang,
    })
}

/// Remove trailing blank lines while keeping at least one line.
pub fn trim_blank_tail(text: &str) -> String {
    let mut lines: Vec<&str> = text.split('\n').collect();
    while lines.len() > 1 && lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

// ============================================================================
// Fence scanner (`fences.ts`)
// ============================================================================

#[derive(Clone, Debug)]
pub struct ReplyCell {
    pub ordinal: u32,
    pub lang: String,
    pub raw_body: String,
    pub body_key: String,
    pub spec: CellSpec,
}

#[derive(Clone, Debug)]
pub struct PlainFence {
    pub fence_index: u32,
    pub lang: String,
    pub raw_body: String,
    pub body_key: String,
}

pub fn body_key(lang: &str, body: &str) -> String {
    format!("{}:{}", lang.trim(), digest(body))
}

/// Scan markdown text for fenced code blocks, extracting all runnable `#|` cells in order.
pub fn reply_cells(markdown: &str) -> Vec<ReplyCell> {
    let mut out = Vec::new();
    let mut ordinal = 0u32;
    for (lang, body) in scan_fences(markdown) {
        if let Some(spec) = cell_of(&lang, &body) {
            ordinal += 1;
            out.push(ReplyCell {
                ordinal,
                body_key: body_key(&lang, &body),
                lang,
                raw_body: body,
                spec,
            });
        }
    }
    out
}

/// Scan markdown text for non-cell plain code fences.
pub fn plain_fences(markdown: &str) -> Vec<PlainFence> {
    let mut out = Vec::new();
    for (idx, (lang, body)) in scan_fences(markdown).into_iter().enumerate() {
        if cell_of(&lang, &body).is_none() {
            out.push(PlainFence {
                fence_index: idx as u32,
                body_key: body_key(&lang, &body),
                lang,
                raw_body: body,
            });
        }
    }
    out
}

fn scan_fences(markdown: &str) -> Vec<(String, String)> {
    let mut fences = Vec::new();
    let mut in_fence: Option<(char, usize, String, Vec<String>)> = None;
    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim_start();
        if let Some((ch, count, lang, mut body)) = in_fence.take() {
            let closing_run = trimmed.chars().take_while(|&c| c == ch).count();
            if closing_run >= count && trimmed[closing_run..].trim().is_empty() {
                fences.push((lang, body.join("\n")));
            } else {
                body.push(raw_line.to_string());
                in_fence = Some((ch, count, lang, body));
            }
        } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let ch = trimmed.chars().next().unwrap_or('`');
            let count = trimmed.chars().take_while(|&c| c == ch).count();
            let info = trimmed[count..].trim();
            let lang = info.split_whitespace().next().unwrap_or("").to_string();
            in_fence = Some((ch, count, lang, Vec::new()));
        }
    }
    fences
}

// ============================================================================
// Command unit splitter (`units.ts`) — for line-run & LineConfirm
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandUnit {
    /// 1-based start line (code body, header excluded).
    pub start_line: usize,
    /// 1-based inclusive end line.
    pub end_line: usize,
    /// Byte offset start in code body.
    pub from: usize,
    /// Byte offset exclusive end in code body.
    pub to: usize,
    /// First non-empty line label.
    pub text: String,
}

/// Split a cell's code body into executable logical units (handles backslash continuations,
/// pipes, indented Python blocks, and comment-only skips).
pub fn command_units(code: &str, lang: Lang) -> Vec<CommandUnit> {
    let lines: Vec<&str> = code.split('\n').collect();
    let mut line_offsets = Vec::with_capacity(lines.len() + 1);
    let mut pos = 0usize;
    for l in &lines {
        line_offsets.push(pos);
        pos += l.len() + 1;
    }
    line_offsets.push(code.len());

    let mut units = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i;

        if lang.is_shell() {
            while end + 1 < lines.len() {
                let cur = lines[end].trim_end();
                if cur.ends_with('\\') || cur.ends_with('|') || cur.ends_with("&&") || cur.ends_with("||") {
                    end += 1;
                } else {
                    break;
                }
            }
        } else {
            // Python / Monty: group indented block lines with their header line.
            let base_indent = lines[start].len() - lines[start].trim_start().len();
            if lines[start].trim_end().ends_with(':') {
                while end + 1 < lines.len() {
                    let next = lines[end + 1];
                    if next.trim().is_empty() {
                        end += 1;
                        continue;
                    }
                    let next_indent = next.len() - next.trim_start().len();
                    if next_indent > base_indent {
                        end += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        let from = line_offsets[start];
        let to = (line_offsets[end] + lines[end].len()).min(code.len());
        let text = code[from..to].trim().to_string();
        units.push(CommandUnit {
            start_line: start + 1,
            end_line: end + 1,
            from,
            to,
            text,
        });
        i = end + 1;
    }
    units
}

pub fn unit_of(code: &str, lang: Lang, line_1based: usize) -> Option<CommandUnit> {
    command_units(code, lang)
        .into_iter()
        .find(|u| line_1based >= u.start_line && line_1based <= u.end_line)
}

pub fn unit_label(code: &str, lang: Lang, line_1based: usize) -> String {
    if let Some(u) = unit_of(code, lang, line_1based) {
        let first = u.text.lines().next().unwrap_or("").trim();
        if u.end_line > u.start_line {
            format!("L{}–{}: {}", u.start_line, u.end_line, first)
        } else {
            format!("L{}: {}", u.start_line, first)
        }
    } else {
        let line = code
            .lines()
            .nth(line_1based.saturating_sub(1))
            .unwrap_or("")
            .trim();
        format!("L{line_1based}: {line}")
    }
}

pub fn unit_mode(code: &str, lang: Lang, line_1based: usize) -> CellsRunMode {
    if let Some(u) = unit_of(code, lang, line_1based) {
        if u.end_line > u.start_line {
            return CellsRunMode::Selection {
                from: u.from as u32,
                to: u.to as u32,
            };
        }
    }
    CellsRunMode::Line {
        line: line_1based as u32,
    }
}

// ============================================================================
// Line-run guard & confirmation state (`line-run.ts`)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineMarkKind {
    Ran,
    Failed,
    Queued,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMarkEntry {
    pub kind: LineMarkKind,
    pub until_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateWarningEntry {
    pub message: String,
    pub until_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineGuard {
    Allowed,
    Disabled,
    GateBlocked,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveAsk {
    pub cell_key: String,
    pub line: usize,
    pub label: String,
    pub command: String,
    pub mode: CellsRunMode,
    pub skip_next: bool,
}

pub fn line_guard(view: CellViewState) -> LineGuard {
    match view {
        CellViewState::Invalid | CellViewState::Superseded => LineGuard::Disabled,
        CellViewState::Disarmed => LineGuard::GateBlocked,
        _ => LineGuard::Allowed,
    }
}

pub fn past_gate(view: CellViewState) -> bool {
    view == CellViewState::Disarmed
}

// ============================================================================
// View-model derivation (`view.ts`) & Copy helpers (`code-copy.ts`)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellViewState {
    Invalid,
    Running,
    Queued,
    Done,
    Failed,
    Stopped,
    Lost,
    Superseded,
    Stale,
    Edited,
    Armed,
    Disarmed,
    Ready,
}

impl CellViewState {
    pub fn from_status_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "running" => Self::Running,
            "queued" => Self::Queued,
            "done" | "ok" | "success" => Self::Done,
            "failed" | "error" | "timeout" | "killed" => Self::Failed,
            "stopped" | "cancelled" => Self::Stopped,
            "lost" => Self::Lost,
            "invalid" => Self::Invalid,
            "superseded" => Self::Superseded,
            "stale" => Self::Stale,
            "edited" => Self::Edited,
            "armed" => Self::Armed,
            "disarmed" => Self::Disarmed,
            _ => Self::Ready,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Running => "running",
            Self::Queued => "queued",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Lost => "lost",
            Self::Superseded => "superseded",
            Self::Stale => "stale",
            Self::Edited => "edited",
            Self::Armed => "armed",
            Self::Disarmed => "disarmed",
            Self::Ready => "ready",
        }
    }
}

pub fn view_of(
    engine: Option<&types::CellState>,
    run: Option<&types::CellRun>,
    fixture_run: Option<&CellRunState>,
    edited: bool,
) -> CellViewState {
    if let Some(st) = engine {
        if st.problems.iter().any(|p| p.severity == Severity::Error) {
            return CellViewState::Invalid;
        }
        if st.superseded_by.is_some() {
            return CellViewState::Superseded;
        }
    }
    if let Some(r) = run {
        match r.state {
            CellsRunState::Running => return CellViewState::Running,
            CellsRunState::Queued => return CellViewState::Queued,
            CellsRunState::Done => {
                if edited {
                    return CellViewState::Edited;
                }
                if engine.is_some_and(|st| st.stale) {
                    return CellViewState::Stale;
                }
                return CellViewState::Done;
            }
            CellsRunState::Failed | CellsRunState::Timeout | CellsRunState::Killed => {
                return CellViewState::Failed;
            }
            CellsRunState::Stopped | CellsRunState::Cancelled => return CellViewState::Stopped,
            CellsRunState::Lost => return CellViewState::Lost,
        }
    }
    if let Some(fr) = fixture_run {
        let st = CellViewState::from_status_str(&fr.status);
        if st != CellViewState::Ready {
            return st;
        }
    }
    if edited {
        return CellViewState::Edited;
    }
    if let Some(st) = engine {
        if st.stale {
            return CellViewState::Stale;
        }
        if st.disarmed.is_some() {
            return CellViewState::Disarmed;
        }
        if st.armed.is_some() {
            return CellViewState::Armed;
        }
    }
    CellViewState::Ready
}

pub fn title_of(spec: Option<&CellSpec>, lang: &str, key: &str) -> String {
    if let Some(sp) = spec {
        if let Some(t) = &sp.options.title {
            return t.clone();
        }
        if let Some(n) = &sp.options.name {
            return n.clone();
        }
        return sp.lang.as_str().to_string();
    }
    let clean = lang.trim();
    if !clean.is_empty() {
        clean.to_string()
    } else {
        key.to_string()
    }
}

pub fn label_of(cell: &CellRef) -> String {
    match cell {
        CellRef::Chat { ordinal, .. } => format!("Cell {ordinal}"),
        CellRef::Note { key, .. } => match key {
            NoteKey::Name { value } => value.clone(),
            NoteKey::Block { value } => format!("Block {}", &value[..value.len().min(6)]),
        },
    }
}

pub fn interpreter_text(interp: &Interpreter) -> String {
    let mut parts = Vec::new();
    if !interp.source.is_empty() {
        parts.push(interp.source.clone());
    }
    if let Some(ver) = &interp.version {
        if !ver.is_empty() {
            parts.push(ver.clone());
        }
    }
    if parts.is_empty() {
        format!("{:?}", interp.kind).to_ascii_lowercase()
    } else {
        parts.join(" ")
    }
}

pub fn kernel_name(k: &KernelState) -> String {
    if k.id.instance > 0 {
        format!("{} #{}", k.label, k.id.instance + 1)
    } else {
        k.label.clone()
    }
}

pub fn live_kernels(kernels: &[KernelState]) -> Vec<&KernelState> {
    kernels
        .iter()
        .filter(|k| !matches!(k.phase, KernelPhase::Closed))
        .collect()
}

pub fn pill_text(k: &KernelState) -> String {
    let family = match &k.id.spec {
        KernelSpec::Shell { kind, .. } => match kind {
            ShellKind::Bash => "bash",
            ShellKind::Zsh => "zsh",
            ShellKind::Sh => "sh",
            ShellKind::Pwsh => "pwsh",
        },
        KernelSpec::Python { .. } => "python",
        KernelSpec::Monty => "monty",
    };
    let phase = match k.phase {
        KernelPhase::Ready => "idle",
        KernelPhase::Busy => "busy",
        KernelPhase::Starting => "starting",
        KernelPhase::Dead => "dead",
        KernelPhase::Closed => "closed",
    };
    format!("{family} · {} · {phase}", kernel_name(k))
}

pub fn pass_line(pass: &PassEnd) -> Option<String> {
    let stop = pass.stopped.as_ref()?;
    let at = pass.ran + if stop.before { 1 } else { 0 };
    Some(format!(
        "Run all stopped {} \"{}\" ({}/{}): {}",
        if stop.before { "before" } else { "at" },
        label_of(&stop.cell),
        at,
        pass.total,
        stop.why
    ))
}

/// Format elapsed seconds as `m:ss` (e.g. `0:04`, `1:12`).
pub fn clock(secs: u64) -> String {
    let m = secs / 60;
    let s = secs % 60;
    format!("{m}:{s:02}")
}

/// Format duration in seconds cleanly (`42ms`, `1.2s`, `1m 14s`).
pub fn duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0ms".to_string();
    }
    if secs < 1.0 {
        format!("{}ms", (secs * 1000.0).round() as u64)
    } else if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total = secs.round() as u64;
        format!("{}m {}s", total / 60, total % 60)
    }
}

pub fn exit_text(exit: &ExitStatus) -> String {
    match exit {
        ExitStatus::Code { value } => format!("exit {value}"),
        ExitStatus::Signal { value } => format!("signal {value}"),
    }
}

pub fn middle_ellipsis(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    let keep = max_chars - 1;
    let left = keep / 2;
    let right = keep - left;
    let mut out = String::with_capacity(text.len());
    for c in &chars[..left] {
        out.push(*c);
    }
    out.push('…');
    for c in &chars[chars.len() - right..] {
        out.push(*c);
    }
    out
}

/// Port of `code-copy.ts::copyText`: drops `#|` header lines (keeping shebang) and strips leading
/// `$ ` prompts only when every non-blank line begins with `$ `.
pub fn copy_text(lang: &str, code: &str) -> String {
    let normalized = code.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();
    if let Some(spec) = cell_of(lang, code) {
        let mut kept: Vec<&str> = lines[..spec.header_lines.min(lines.len())]
            .iter()
            .copied()
            .filter(|l| l.starts_with("#!"))
            .collect();
        if spec.header_lines < lines.len() {
            kept.extend_from_slice(&lines[spec.header_lines..]);
        }
        lines = kept;
    }
    while lines.len() > 1 && lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let non_blank: Vec<&str> = lines.iter().copied().filter(|l| !l.trim().is_empty()).collect();
    let prompted = !non_blank.is_empty() && non_blank.iter().all(|l| l.starts_with("$ "));
    if prompted {
        lines
            .into_iter()
            .map(|l| l.strip_prefix("$ ").unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        lines.join("\n")
    }
}

pub fn copy_line(line: &str) -> &str {
    line.strip_prefix("$ ").unwrap_or(line)
}

// ============================================================================
// Store data structures (`store.ts`)
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct ScopeSlice {
    pub states: BTreeMap<String, types::CellState>,
    pub kernels: Vec<KernelState>,
    pub pass: Option<PassEnd>,
    pub live_runs: BTreeMap<String, types::CellRun>,
    pub history: Vec<types::CellRun>,
    pub latest_doc_rows: Vec<types::CellLatest>,
    pub registered_refs: Vec<CellRef>,
    pub loading: bool,
    pub loaded: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RunOutputCache {
    pub data: Option<RunGet>,
    pub full_text: Option<String>,
    pub full_next_offset: Option<u64>,
    pub full_total_bytes: u64,
    pub loading: bool,
    pub loading_more: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
pub enum OutputFileCache {
    Loading,
    Ready {
        width: u32,
        height: u32,
        pixels: Pixels,
    },
    Failed(String),
}

impl std::fmt::Debug for OutputFileCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loading => f.write_str("OutputFileCache::Loading"),
            Self::Ready { width, height, .. } => {
                write!(f, "OutputFileCache::Ready({width}x{height})")
            }
            Self::Failed(e) => write!(f, "OutputFileCache::Failed({e:?})"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct InterpretersCache {
    pub items: Vec<Interpreter>,
    pub loading: bool,
    pub loaded: bool,
    pub error: Option<String>,
}

// ============================================================================
// Scope / ref key helpers
// ============================================================================

pub fn session_scope(session_id: &str) -> CellsScope {
    CellsScope::Session {
        id: session_id.to_string(),
    }
}

pub fn doc_scope(doc_id: &str) -> CellsScope {
    CellsScope::Doc {
        id: doc_id.to_string(),
    }
}

pub fn scope_key(scope: &CellsScope) -> String {
    match scope {
        CellsScope::Session { id } => format!("session:{id}"),
        CellsScope::Doc { id } => format!("doc:{id}"),
    }
}

pub fn ref_key(cell: &CellRef) -> String {
    match cell {
        CellRef::Chat {
            session,
            entry,
            ordinal,
        } => format!("chat:{session}:{entry}:{ordinal}"),
        CellRef::Note { doc, key } => match key {
            NoteKey::Name { value } => format!("note:{doc}:name:{value}"),
            NoteKey::Block { value } => format!("note:{doc}:block:{value}"),
        },
    }
}

/// Build a canonical `CellRef::Chat` from the transcript fence `key` and `session_id`.
///
/// Transcript markdown renderers typically key fences as `"<entry_id>:cell:<ordinal>"` or
/// `"<entry_id>:<ordinal>"` or `"cell-<n>"`. We parse entry/ordinal cleanly when present and fall
/// back to `(key, 1)` so RPCs always have a deterministic `CellRef`.
pub fn chat_cell_ref(session_id: &str, key: &str) -> CellRef {
    let parts: Vec<&str> = key.split(':').collect();
    if parts.len() >= 2 {
        if let Ok(ord) = parts.last().unwrap_or(&"").parse::<u32>() {
            let entry = parts[..parts.len() - 1].join(":");
            if !entry.is_empty() && ord > 0 {
                return CellRef::Chat {
                    session: session_id.to_string(),
                    entry,
                    ordinal: ord,
                };
            }
        }
    }
    CellRef::Chat {
        session: session_id.to_string(),
        entry: key.to_string(),
        ordinal: 1,
    }
}

pub fn scope_of_cell(cell: &CellRef) -> CellsScope {
    match cell {
        CellRef::Chat { session, .. } => session_scope(session),
        CellRef::Note { doc, .. } => doc_scope(doc),
    }
}

pub fn kernel_id_input(id: &CellsKernelId) -> CellsKernelIdInput {
    CellsKernelIdInput {
        instance: Some(id.instance),
        scope: id.scope.clone(),
        spec: id.spec.clone(),
    }
}

// ============================================================================
// Sync between rich `scopes` and frozen `runs` / `kernels` seams
// ============================================================================

fn run_state_str(st: CellsRunState) -> &'static str {
    match st {
        CellsRunState::Queued => "queued",
        CellsRunState::Running => "running",
        CellsRunState::Done => "done",
        CellsRunState::Failed => "failed",
        CellsRunState::Stopped => "stopped",
        CellsRunState::Timeout => "timeout",
        CellsRunState::Killed => "killed",
        CellsRunState::Lost => "lost",
        CellsRunState::Cancelled => "cancelled",
    }
}

fn lang_of_kernel_spec(spec: &KernelSpec) -> &'static str {
    match spec {
        KernelSpec::Shell { kind, .. } => match kind {
            ShellKind::Bash => "bash",
            ShellKind::Zsh => "zsh",
            ShellKind::Sh => "sh",
            ShellKind::Pwsh => "pwsh",
        },
        KernelSpec::Python { .. } => "python",
        KernelSpec::Monty => "monty",
    }
}

fn sync_run_into_frozen(s: &mut State, run: &types::CellRun, key_override: Option<&str>) {
    let rk = key_override
        .map(str::to_string)
        .unwrap_or_else(|| ref_key(&run.cell));
    let existing = s.session.cells.runs.get(&rk).cloned().unwrap_or_default();
    let entry = CellRunState {
        run_id: run.id.clone(),
        lang: lang_of_kernel_spec(&run.kernel.spec).to_string(),
        status: run_state_str(run.state).to_string(),
        ansi_output: existing.ansi_output,
        outputs: existing.outputs,
        duration_ms: run.secs.map(|v| (v * 1000.0).round() as u64),
    };
    s.session.cells.runs.insert(rk, entry);
}

fn sync_kernels_into_frozen(s: &mut State, kernels: &[KernelState]) {
    for k in kernels {
        let lang = lang_of_kernel_spec(&k.id.spec);
        let phase = match k.phase {
            KernelPhase::Ready => "ready",
            KernelPhase::Busy => "busy",
            KernelPhase::Starting => "starting",
            KernelPhase::Dead => "dead",
            KernelPhase::Closed => "closed",
        };
        if matches!(k.phase, KernelPhase::Closed) {
            s.session.cells.kernels.remove(lang);
        } else {
            s.session
                .cells
                .kernels
                .insert(lang.to_string(), phase.to_string());
        }
    }
}

// ============================================================================
// Lifecycle & Event Reducer
// ============================================================================

/// Hydrate active/live runs via `CellLive` once the app is ready.
pub fn start(s: &mut State) {
    s.rpc.call::<CellLive>((), |s, res, _tx| {
        if let Ok(runs) = res {
            for run in runs {
                let sk = scope_key(&scope_of_cell(&run.cell));
                let rk = ref_key(&run.cell);
                let run_id = run.id.clone();
                let slice = s.session.cells.scopes.entry(sk).or_default();
                slice.live_runs.insert(rk.clone(), run.clone());
                sync_run_into_frozen(s, &run, Some(&rk));
                fetch_run_output(s, run_id);
            }
        }
    });
}

/// Handle `Event::CellsEvents` and `Event::DocumentCellLatest`.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    match ev {
        Event::CellsEvents(cell_ev) => match cell_ev {
            CellEvent::RunQueued { run, scope } | CellEvent::RunStarted { run, scope } => {
                let run_id = run.clone();
                let sc = scope.clone();
                refresh_scope(s, sc);
                fetch_run_output(s, run_id);
            }
            CellEvent::RunFinished { run, scope } => {
                let run_id = run.clone();
                let sc = scope.clone();
                s.session.cells.stopped_at_ms.remove(&run_id);
                crate::session::cells::live_terminal::mark_run_finished(s, &run_id);
                refresh_scope(s, sc);
                fetch_run_output_force(s, run_id);
            }
            CellEvent::KernelChanged { kernel } => {
                refresh_scope(s, kernel.scope.clone());
            }
            CellEvent::CellsChanged { scope } => {
                refresh_scope(s, scope.clone());
            }
        },
        Event::DocumentCellLatest(changed) => {
            fetch_latest(s, changed.doc.clone());
        }
        _ => {}
    }
}

// ============================================================================
// RPC Actions (all 21 Cell* RPCs + DocCreate)
// ============================================================================

pub fn refresh_scope(s: &mut State, scope: CellsScope) {
    let sk = scope_key(&scope);
    let refs = s
        .session
        .cells
        .scopes
        .get(&sk)
        .map(|sl| sl.registered_refs.clone())
        .unwrap_or_default();
    let slice = s.session.cells.scopes.entry(sk.clone()).or_default();
    slice.loading = true;

    s.rpc.call::<CellState>((scope, refs), move |s, res, _tx| {
        {
            let slice = s.session.cells.scopes.entry(sk.clone()).or_default();
            slice.loading = false;
            slice.loaded = true;
        }
        if let Ok(StateReply {
            cells,
            kernels,
            pass,
        }) = res
        {
            {
                let slice = s.session.cells.scopes.entry(sk.clone()).or_default();
                slice.kernels = kernels.clone();
                slice.pass = pass;
            }
            let mut to_fetch = Vec::new();
            for st in cells {
                let rk = ref_key(&st.cell);
                if let Some(latest) = st.latest.clone() {
                    let is_terminal = !matches!(
                        latest.state,
                        CellsRunState::Queued | CellsRunState::Running
                    );
                    if is_terminal {
                        crate::session::cells::live_terminal::mark_run_finished(s, &latest.id);
                    }
                    let need_fetch = !s.session.cells.run_outputs.contains_key(&latest.id)
                        || (is_terminal
                            && s.session
                                .cells
                                .run_outputs
                                .get(&latest.id)
                                .and_then(|c| c.data.as_ref())
                                .is_some_and(|d| {
                                    matches!(
                                        d.run.state,
                                        CellsRunState::Queued | CellsRunState::Running
                                    )
                                }));
                    if need_fetch {
                        to_fetch.push((latest.id.clone(), is_terminal));
                    }
                    {
                        let slice = s.session.cells.scopes.entry(sk.clone()).or_default();
                        slice.live_runs.insert(rk.clone(), latest.clone());
                    }
                    sync_run_into_frozen(s, &latest, Some(&rk));
                }
                let slice = s.session.cells.scopes.entry(sk.clone()).or_default();
                slice.states.insert(rk, st);
            }
            sync_kernels_into_frozen(s, &kernels);
            for (rid, force) in to_fetch {
                if force {
                    fetch_run_output_force(s, rid);
                } else {
                    fetch_run_output(s, rid);
                }
            }
        }
    });
}

pub fn register_and_refresh(s: &mut State, scope: CellsScope, refs: Vec<CellRef>) {
    let sk = scope_key(&scope);
    let need_refresh = {
        let slice = s.session.cells.scopes.entry(sk).or_default();
        let mut existing: BTreeSet<String> = slice.registered_refs.iter().map(ref_key).collect();
        let mut added = false;
        for r in refs {
            let rk = ref_key(&r);
            if existing.insert(rk) {
                slice.registered_refs.push(r);
                added = true;
            }
        }
        added || !slice.loaded
    };
    if need_refresh {
        refresh_scope(s, scope);
    }
}

/// Execute a cell, line, or selection via `CellRun` with default PTY dimensions (`30×100`).
pub fn run_cell(
    s: &mut State,
    cell_key: String,
    cell: CellRef,
    source_text: &str,
    mode: CellsRunMode,
    edited: Option<String>,
    confirmed: Option<bool>,
) {
    run_cell_with_size(
        s,
        cell_key,
        cell,
        source_text,
        mode,
        edited,
        confirmed,
        Some(crate::session::cells::live_terminal::CELL_ROWS),
        Some(crate::session::cells::live_terminal::CELL_COLS),
    );
}

/// Execute a cell, line, or selection via `CellRun` with an explicit initial PTY grid size.
#[allow(clippy::too_many_arguments)]
pub fn run_cell_with_size(
    s: &mut State,
    cell_key: String,
    cell: CellRef,
    source_text: &str,
    mode: CellsRunMode,
    edited: Option<String>,
    confirmed: Option<bool>,
    rows: Option<u16>,
    cols: Option<u16>,
) {
    let seen = digest(source_text);
    let run_id = mint_id("r_");
    let scope = scope_of_cell(&cell);
    let rk = ref_key(&cell);
    let line_mark_line = match &mode {
        CellsRunMode::Line { line } => Some(*line as usize),
        _ => None,
    };
    let (clamped_rows, clamped_cols) = crate::session::cells::live_terminal::clamp_pty_size(
        rows.unwrap_or(crate::session::cells::live_terminal::CELL_ROWS),
        cols.unwrap_or(crate::session::cells::live_terminal::CELL_COLS),
    );

    // Detach any prior live terminal for this cell and reveal output on re-run.
    crate::session::cells::live_terminal::detach_cell(s, &cell_key);
    s.session
        .cells
        .set_disclosure(format!("{cell_key}:hide-out"), false);

    // Optimistically reflect queued/running status on the frozen map for immediate responsiveness.
    s.session.cells.cell_errors.remove(&cell_key);
    s.session.cells.advisory_confirm.remove(&cell_key);
    s.session.cells.picked_run.remove(&cell_key);
    if let Some(fr) = s.session.cells.runs.get_mut(&cell_key) {
        fr.run_id = run_id.clone();
        fr.status = "running".to_string();
        fr.ansi_output.clear();
        fr.outputs.clear();
        fr.duration_ms = None;
    } else {
        s.session.cells.runs.insert(
            cell_key.clone(),
            CellRunState {
                run_id: run_id.clone(),
                lang: String::new(),
                status: "running".to_string(),
                ansi_output: String::new(),
                outputs: Vec::new(),
                duration_ms: None,
            },
        );
    }

    if let Some(line) = line_mark_line {
        let now = crate::composer_meta::money::now_ms();
        s.session.cells.line_marks.insert(
            format!("{cell_key}:{line}"),
            LineMarkEntry {
                kind: LineMarkKind::Queued,
                until_ms: now.saturating_add(1_500),
            },
        );
    }

    s.rpc.call::<CellRun>(
        (
            cell,
            seen,
            mode,
            run_id,
            edited,
            None,
            confirmed,
            Some(clamped_rows),
            Some(clamped_cols),
        ),
        move |s, res, _tx| match res {
            Ok(run) => {
                let sk = scope_key(&scope);
                let rid = run.id.clone();
                let is_failed = matches!(
                    run.state,
                    CellsRunState::Failed | CellsRunState::Timeout | CellsRunState::Killed
                );
                let is_terminal = !matches!(
                    run.state,
                    CellsRunState::Queued | CellsRunState::Running
                );
                let is_live_shell = run.state == CellsRunState::Running
                    && matches!(run.kernel.spec, KernelSpec::Shell { .. });
                let slice = s.session.cells.scopes.entry(sk).or_default();
                slice.live_runs.insert(rk.clone(), run.clone());
                sync_run_into_frozen(s, &run, Some(&cell_key));
                sync_run_into_frozen(s, &run, Some(&rk));
                if let Some(line) = line_mark_line {
                    let now = crate::composer_meta::money::now_ms();
                    s.session.cells.line_marks.insert(
                        format!("{cell_key}:{line}"),
                        LineMarkEntry {
                            kind: if is_failed {
                                LineMarkKind::Failed
                            } else {
                                LineMarkKind::Ran
                            },
                            until_ms: now.saturating_add(1_500),
                        },
                    );
                }
                if is_terminal {
                    crate::session::cells::live_terminal::mark_run_finished(s, &rid);
                    fetch_run_output_force(s, rid);
                } else if !is_live_shell {
                    fetch_run_output(s, rid);
                }
                refresh_scope(s, scope);
            }
            Err(err) => {
                crate::session::cells::live_terminal::detach_cell(s, &cell_key);
                s.session
                    .cells
                    .cell_errors
                    .insert(cell_key.clone(), err.message.clone());
                if let Some(fr) = s.session.cells.runs.get_mut(&cell_key) {
                    fr.status = "failed".to_string();
                }
                if let Some(line) = line_mark_line {
                    let now = crate::composer_meta::money::now_ms();
                    s.session.cells.line_marks.insert(
                        format!("{cell_key}:{line}"),
                        LineMarkEntry {
                            kind: LineMarkKind::Failed,
                            until_ms: now.saturating_add(1_500),
                        },
                    );
                }
                s.new_chat.status_notice = Some(format!("Cell run failed: {}", err.message));
            }
        },
    );
}

/// Stop or force-kill a running cell via `CellStop`.
pub fn stop_cell(s: &mut State, run_id: String, kill: bool) {
    if !kill {
        let now = crate::composer_meta::money::now_ms();
        s.session
            .cells
            .stopped_at_ms
            .entry(run_id.clone())
            .or_insert(now);
    }
    let rid = run_id.clone();
    s.rpc.call::<CellStop>((run_id, kill), move |s, res, _tx| {
        if let Err(err) = res {
            s.new_chat.status_notice = Some(format!("Stop cell failed: {}", err.message));
        } else {
            fetch_run_output_force(s, rid);
        }
    });
}

/// Answer an active `input()` / `getpass()` prompt via `CellInput` (Base64 encoded UTF-8 + `\n`).
pub fn send_input(s: &mut State, run_id: String, text: String) {
    let mut payload = text;
    if !payload.ends_with('\n') {
        payload.push('\n');
    }
    let encoded = base64_encode(payload.as_bytes());
    if let Some(ed) = s.session.cells.input_edits.get_mut(&run_id) {
        ed.clear();
    }
    let rid = run_id.clone();
    s.rpc
        .call::<CellInput>((run_id, encoded), move |s, res, _tx| {
            if let Err(err) = res {
                s.new_chat.status_notice = Some(format!("Cell input failed: {}", err.message));
            } else {
                fetch_run_output(s, rid);
            }
        });
}

/// Write raw interactive PTY bytes (keystrokes, arrows, escape sequences, paste) via `CellInput`.
///
/// Never appends a newline; fired in strict FIFO order on the RPC writer channel.
pub fn send_pty_bytes(s: &mut State, run_id: String, bytes: &[u8]) {
    if run_id.is_empty() || bytes.is_empty() {
        return;
    }
    let encoded = base64_encode(bytes);
    s.rpc.fire::<CellInput>((run_id, encoded));
}

/// Share a cell run with the agent via `CellAsk`.
pub fn ask_cell(s: &mut State, run_id: String) {
    let rid = run_id.clone();
    s.session.cells.asked_runs.insert(rid.clone());
    s.rpc.call::<CellAsk>((run_id,), move |s, res, _tx| match res {
        Ok(()) => {
            s.new_chat.status_notice = Some("Sent cell output to theuth".to_string());
        }
        Err(err) => {
            s.session.cells.asked_runs.remove(&rid);
            s.new_chat.status_notice = Some(format!("Ask failed: {}", err.message));
        }
    });
}

/// Fetch structured outputs and run metadata via `CellRunGet` (coalesced while already in-flight).
pub fn fetch_run_output(s: &mut State, run_id: String) {
    fetch_run_output_inner(s, run_id, false);
}

/// Force a fresh `CellRunGet` after a run finishes so final outputs replace any mid-run snapshot.
pub fn fetch_run_output_force(s: &mut State, run_id: String) {
    fetch_run_output_inner(s, run_id, true);
}

fn fetch_run_output_inner(s: &mut State, run_id: String, force: bool) {
    let entry = s
        .session
        .cells
        .run_outputs
        .entry(run_id.clone())
        .or_default();
    if entry.loading && !force {
        return;
    }
    entry.loading = true;
    entry.error = None;

    let rid = run_id.clone();
    s.rpc.call::<CellRunGet>((run_id,), move |s, res, _tx| {
        let cache = s.session.cells.run_outputs.entry(rid.clone()).or_default();
        cache.loading = false;
        match res {
            Ok(got) => {
                // Mirror stream ANSI text and JSON outputs into frozen `runs` map as well.
                let mut ansi = String::new();
                let mut json_outputs = Vec::with_capacity(got.outputs.len());
                for o in &got.outputs {
                    if let types::CellOutput::Stream { text, .. } = o {
                        ansi.push_str(text);
                    }
                    if let Ok(v) = serde_json::to_value(o) {
                        json_outputs.push(v);
                    }
                }
                let rk = ref_key(&got.run.cell);
                let run_clone = got.run.clone();
                let is_terminal = !matches!(
                    run_clone.state,
                    CellsRunState::Queued | CellsRunState::Running
                );
                cache.data = Some(got);

                // Update frozen map entries matching either `rk` or `run_id`.
                let mut updated_any = false;
                for fr in s.session.cells.runs.values_mut() {
                    if fr.run_id == rid {
                        fr.status = run_state_str(run_clone.state).to_string();
                        fr.duration_ms = run_clone.secs.map(|v| (v * 1000.0).round() as u64);
                        if !ansi.is_empty() {
                            fr.ansi_output = ansi.clone();
                        }
                        if !json_outputs.is_empty() {
                            fr.outputs = json_outputs.clone();
                        }
                        updated_any = true;
                    }
                }
                if !updated_any {
                    s.session.cells.runs.insert(
                        rk,
                        CellRunState {
                            run_id: rid.clone(),
                            lang: lang_of_kernel_spec(&run_clone.kernel.spec).to_string(),
                            status: run_state_str(run_clone.state).to_string(),
                            ansi_output: ansi,
                            outputs: json_outputs,
                            duration_ms: run_clone.secs.map(|v| (v * 1000.0).round() as u64),
                        },
                    );
                }

                // Once final transcript data has arrived for a finished run, retire any lingering
                // live terminal buffer so the transition to static output is seamless.
                if is_terminal {
                    crate::session::cells::live_terminal::cleanup_finished(s, &rid);
                }
            }
            Err(err) => {
                cache.error = Some(err.message);
            }
        }
    });
}

/// Paginate full output text via `CellOutput` (`"Show all"` / `"Load more"`).
pub fn fetch_full_output(s: &mut State, run_id: String, offset: u64) {
    let entry = s
        .session
        .cells
        .run_outputs
        .entry(run_id.clone())
        .or_default();
    if entry.loading_more {
        return;
    }
    entry.loading_more = true;
    let rid = run_id.clone();

    s.rpc
        .call::<CellOutput>((run_id, offset, 65_536, true), move |s, res, _tx| {
            let cache = s.session.cells.run_outputs.entry(rid.clone()).or_default();
            cache.loading_more = false;
            match res {
                Ok(page) => {
                    if offset == 0 {
                        cache.full_text = Some(page.text);
                    } else {
                        cache
                            .full_text
                            .get_or_insert_with(String::new)
                            .push_str(&page.text);
                    }
                    cache.full_next_offset = page.next;
                    cache.full_total_bytes = page.total;
                }
                Err(err) => {
                    cache.error = Some(err.message);
                }
            }
        });
}

/// Fetch an externalized output image (`img-N.png` / `.svg`) via `CellOutputFile`, decoding into
/// cached GPU `Pixels`.
pub fn fetch_output_file(s: &mut State, run_id: String, name: String, mime: String) {
    let cache_key = format!("{run_id}/{name}");
    if s.session.cells.output_files.contains_key(&cache_key) {
        return;
    }
    s.session
        .cells
        .output_files
        .insert(cache_key.clone(), OutputFileCache::Loading);

    s.rpc
        .call::<CellOutputFile>((run_id, name), move |s, res, _tx| match res {
            Ok(b64) => {
                let decoded = decode_image_from_b64(&b64, &mime);
                s.session.cells.output_files.insert(cache_key, decoded);
            }
            Err(err) => {
                s.session
                    .cells
                    .output_files
                    .insert(cache_key, OutputFileCache::Failed(err.message));
            }
        });
}

/// Decode base64-encoded raster or SVG bytes into `OutputFileCache`.
pub fn decode_image_from_b64(b64: &str, mime: &str) -> OutputFileCache {
    let bytes = if mime.contains("svg") && b64.trim_start().starts_with('<') {
        b64.as_bytes().to_vec()
    } else {
        match base64_decode(b64) {
            Some(b) => b,
            None => return OutputFileCache::Failed("Invalid base64 image payload".to_string()),
        }
    };
    decode_image_bytes(&bytes, mime)
}

/// Decode raw raster or SVG bytes into `OutputFileCache`.
pub fn decode_image_bytes(bytes: &[u8], mime: &str) -> OutputFileCache {
    if mime.contains("svg") {
        let opts = SvgRasterOptions::new(1600);
        match rune::svg_rgba_with_options(bytes, &opts) {
            Ok((w, h, rgba)) => OutputFileCache::Ready {
                width: w,
                height: h,
                pixels: Pixels::from_rgba(w, h, rgba),
            },
            Err(e) => OutputFileCache::Failed(format!("SVG decode failed: {e}")),
        }
    } else {
        match rune::raster_rgba_contain(bytes, 1600, 1600, ImageLimits::new()) {
            Ok((w, h, rgba)) => OutputFileCache::Ready {
                width: w,
                height: h,
                pixels: Pixels::from_rgba(w, h, rgba),
            },
            Err(e) => OutputFileCache::Failed(format!("Image decode failed: {e}")),
        }
    }
}

/// Fetch run history for a scope via `CellRuns`.
pub fn fetch_runs_history(s: &mut State, scope: CellsScope, limit: u32) {
    let sk = scope_key(&scope);
    s.rpc
        .call::<CellRuns>((scope, limit), move |s, res, _tx| {
            if let Ok(runs) = res {
                let slice = s.session.cells.scopes.entry(sk).or_default();
                slice.history = runs;
            }
        });
}

/// Fetch available interpreters for a working directory via `CellInterpreters`.
pub fn fetch_interpreters(s: &mut State, cwd: String, engine: Option<String>) {
    let key = format!("{}|{}", cwd, engine.as_deref().unwrap_or(""));
    let cache = s
        .session
        .cells
        .interpreters
        .entry(key.clone())
        .or_default();
    if cache.loading {
        return;
    }
    cache.loading = true;
    cache.error = None;

    s.rpc
        .call::<CellInterpreters>((cwd, engine), move |s, res, _tx| {
            let cache = s.session.cells.interpreters.entry(key).or_default();
            cache.loading = false;
            cache.loaded = true;
            match res {
                Ok(items) => cache.items = items,
                Err(err) => cache.error = Some(err.message),
            }
        });
}

/// Restart a live kernel via `CellKernelRestart`.
pub fn restart_kernel(s: &mut State, kernel: CellsKernelId) {
    let scope = kernel.scope.clone();
    let input = kernel_id_input(&kernel);
    s.rpc
        .call::<CellKernelRestart>((input,), move |s, res, _tx| match res {
            Ok(()) => {
                s.new_chat.status_notice = Some("Kernel restarted".to_string());
                refresh_scope(s, scope);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Kernel restart failed: {}", err.message));
            }
        });
}

/// Close a live kernel via `CellKernelClose`.
pub fn close_kernel(s: &mut State, kernel: CellsKernelId) {
    let scope = kernel.scope.clone();
    let input = kernel_id_input(&kernel);
    s.rpc
        .call::<CellKernelClose>((input,), move |s, res, _tx| match res {
            Ok(()) => {
                s.new_chat.status_notice = Some("Kernel closed".to_string());
                refresh_scope(s, scope);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Kernel close failed: {}", err.message));
            }
        });
}

/// Refresh the captured shell login environment via `CellEnvRefresh`.
pub fn refresh_env(s: &mut State, scope: Option<CellsScope>) {
    s.rpc.call::<CellEnvRefresh>((), move |s, res, _tx| match res {
        Ok(()) => {
            s.new_chat.status_notice = Some("Shell environment refreshed".to_string());
            if let Some(sc) = scope {
                refresh_scope(s, sc);
            }
        }
        Err(err) => {
            s.new_chat.status_notice = Some(format!("Environment refresh failed: {}", err.message));
        }
    });
}

/// Run all runnable cells in a scope via `CellRunAll`.
pub fn run_all(s: &mut State, scope: CellsScope, cells: Vec<(CellRef, String)>, session_key: String) {
    let pass_id = mint_id("p_");
    s.session.cells.runbook_error.remove(&session_key);
    let sc = scope.clone();
    s.rpc
        .call::<CellRunAll>((scope, cells, pass_id), move |s, res, _tx| match res {
            Ok(_pass) => {
                refresh_scope(s, sc);
            }
            Err(err) => {
                s.session
                    .cells
                    .runbook_error
                    .insert(session_key, err.message.clone());
                s.new_chat.status_notice = Some(format!("Run all failed: {}", err.message));
            }
        });
}

/// Ask the engine to convert a plain code snippet fence into a runnable cell via `CellPromote`.
pub fn promote_fence(
    s: &mut State,
    fence_key: String,
    session_id: String,
    entry_seq: i64,
    fence_index: u32,
    body: String,
) {
    s.session.cells.promoting.insert(fence_key.clone());
    s.rpc.call::<CellPromote>(
        (session_id.clone(), entry_seq, fence_index, body),
        move |s, res, _tx| {
            s.session.cells.promoting.remove(&fence_key);
            match res {
                Ok(promo) => {
                    let msg = match promo.outcome {
                        PromoteOutcome::Converted => "Converted snippet to runnable cell".to_string(),
                        PromoteOutcome::Declined => "Kept as static snippet".to_string(),
                        PromoteOutcome::Rejected => format!(
                            "Could not convert snippet{}",
                            promo
                                .detail
                                .as_deref()
                                .map(|d| format!(": {d}"))
                                .unwrap_or_default()
                        ),
                        PromoteOutcome::Stale => format!(
                            "Retry when turn finishes{}",
                            promo
                                .detail
                                .as_deref()
                                .map(|d| format!(" ({d})"))
                                .unwrap_or_default()
                        ),
                        PromoteOutcome::NotFound => "Snippet no longer present".to_string(),
                    };
                    s.new_chat.status_notice = Some(msg);
                    refresh_scope(s, session_scope(&session_id));
                }
                Err(err) => {
                    s.new_chat.status_notice = Some(format!("Promote failed: {}", err.message));
                }
            }
        },
    );
}

/// Promote / open a reply's runbook as a note via `CellReplyNoteGet` -> `DocCreate` -> `CellReplyNoteSet`.
/// Decoupling invariant: does NOT import `trellis` or `crate::panes`; records the note id in
/// `s.session.cells.reply_notes` and announces it via `s.new_chat.status_notice`.
pub fn open_as_note(s: &mut State, session_id: String, entry_id: String, title: String) {
    let map_key = format!("{session_id}:{entry_id}");
    if let Some(existing) = s.session.cells.reply_notes.get(&map_key).cloned() {
        let note_title = if title.trim().is_empty() {
            "Runbook".to_string()
        } else {
            title
        };
        s.session
            .pending_pane_requests
            .push(crate::session::PaneOpenRequest {
                kind: "note".to_string(),
                host_session: session_id,
                key: Some(existing.clone()),
                title: note_title,
                props: serde_json::json!({ "id": existing }),
            });
        return;
    }

    let sid = session_id.clone();
    let eid = entry_id.clone();
    let note_title = if title.trim().is_empty() {
        "Runbook".to_string()
    } else {
        title.clone()
    };
    s.rpc
        .call::<CellReplyNoteGet>((session_id, entry_id), move |s, res, _tx| match res {
            Ok(Some(doc_id)) => {
                s.session
                    .cells
                    .reply_notes
                    .insert(map_key, doc_id.clone());
                s.session
                    .pending_pane_requests
                    .push(crate::session::PaneOpenRequest {
                        kind: "note".to_string(),
                        host_session: sid,
                        key: Some(doc_id.clone()),
                        title: note_title,
                        props: serde_json::json!({ "id": doc_id }),
                    });
            }
            Ok(None) => {
                let doc_title = note_title.clone();
                s.rpc
                    .call::<DocCreate>((doc_title, None, None), move |s, created, _tx| {
                        match created {
                            Ok(summary) => {
                                let doc_id = summary.id.clone();
                                s.session
                                    .cells
                                    .reply_notes
                                    .insert(map_key, doc_id.clone());
                                s.rpc.fire::<CellReplyNoteSet>((sid.clone(), eid, doc_id.clone()));
                                s.session
                                    .pending_pane_requests
                                    .push(crate::session::PaneOpenRequest {
                                        kind: "note".to_string(),
                                        host_session: sid,
                                        key: Some(doc_id.clone()),
                                        title: summary.title.clone(),
                                        props: serde_json::json!({ "id": doc_id }),
                                    });
                            }
                            Err(err) => {
                                s.new_chat.status_notice =
                                    Some(format!("Create note failed: {}", err.message));
                            }
                        }
                    });
            }
            Err(err) => {
                s.new_chat.status_notice = Some(format!("Lookup note failed: {}", err.message));
            }
        });
}

/// Attach a live PTY stream for a running cell (`CellAttach`).
pub fn attach_cell(s: &mut State, run_id: String, rows: u16, cols: u16) {
    let (r, c) = crate::session::cells::live_terminal::clamp_pty_size(rows, cols);
    s.rpc.fire::<CellAttach>((run_id, Some(r), Some(c)));
}

/// Detach an attached PTY subscription (`CellDetach`).
pub fn detach_cell(s: &mut State, subscription_id: IntOrString) {
    s.rpc.fire::<CellDetach>((subscription_id,));
}

/// Resize an attached PTY (`CellResize`, clamped to `rows: 2..=200, cols: 10..=400`).
pub fn resize_cell(s: &mut State, run_id: String, rows: u16, cols: u16) {
    let (r, c) = crate::session::cells::live_terminal::clamp_pty_size(rows, cols);
    s.rpc.fire::<CellResize>((run_id, r, c));
}

/// Fetch replicated `cell_latest` rows for a note document (`CellLatest`).
pub fn fetch_latest(s: &mut State, doc_id: String) {
    let sk = scope_key(&doc_scope(&doc_id));
    s.rpc.call::<CellLatest>((doc_id,), move |s, res, _tx| {
        if let Ok(rows) = res {
            let slice = s.session.cells.scopes.entry(sk).or_default();
            slice.latest_doc_rows = rows;
        }
    });
}
