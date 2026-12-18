//! Shared `vt100` plain-text and ANSI renderer (design 232 §2.5, §8).
//!
//! Extracted from `crates/cells/src/render.rs` so both user-cell runs and
//! durable terminal history share one scrollback-preserving emulator pass.

use std::borrow::Cow;
#[cfg(not(target_os = "ios"))]
use std::num::NonZeroU16;

#[cfg(not(target_os = "ios"))]
use vt100::capture::{BasicFormattedCaptureState, RowContents, basic_formatted_to_plain};

/// Configuration for [`render_with`] and [`IncrementalRenderer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderOptions {
    /// Terminal width in columns.
    pub cols: u16,
    /// Terminal height in rows.
    pub rows: u16,
    /// Normal-screen scrollback rows retained inside the `vt100` parser.
    pub scrollback: usize,
    /// Maximum bytes kept for rows scrolled past `scrollback` (`Head` callback).
    pub head_cap: usize,
    /// When true, alternate-screen frames are omitted from `text` (and replaced
    /// with a single `[alternate screen active: <cols>x<rows>]` sentinel when
    /// the stream ends while still on the alternate screen).
    pub drop_alt_screen: bool,
}

/// The two renders of a terminal byte stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    /// Rows with SGR attributes, for static ANSI views.
    pub ansi: String,
    /// Plain text: `\r` resolved, spinners collapsed, escapes stripped, trailing blanks trimmed.
    pub text: String,
    /// Rows scrolled past `head_cap` that were counted rather than buffered.
    pub dropped_lines: u64,
    /// Whether the emulator was on the alternate screen at the end of the stream.
    pub ended_in_alt_screen: bool,
}

/// Normal-screen rows scrolled off the top of the parser's scrollback
/// (`Callbacks::on_scroll`), streamed into one basic-formatted capture so
/// wrapped rows join and attributes carry. Alternate-screen scrolls are always
/// dropped; rows past `cap` bytes are only counted.
#[cfg(not(target_os = "ios"))]
struct Head {
    buf: String,
    state: BasicFormattedCaptureState,
    cap: usize,
    more: u64,
}

#[cfg(not(target_os = "ios"))]
impl Head {
    fn new(cap: usize) -> Self {
        Self {
            buf: String::new(),
            state: BasicFormattedCaptureState::new(),
            cap,
            more: 0,
        }
    }
}

#[cfg(not(target_os = "ios"))]
impl vt100::Callbacks for Head {
    fn on_scroll(&mut self, row: RowContents<'_>, alternate_screen: bool) {
        if alternate_screen {
            return;
        }
        if self.buf.len() >= self.cap {
            self.more += 1;
            return;
        }
        let _ = row.write_formatted_basic(&mut self.buf, &mut self.state);
    }
}

/// Render `bytes` on a fresh `vt100` parser using `opts`, applying `line_filter`
/// to each `(formatted_ansi, plain_text)` logical line.
#[cfg(not(target_os = "ios"))]
pub fn render_with(
    bytes: &[u8],
    opts: &RenderOptions,
    line_filter: impl Fn(Cow<'_, str>, String) -> (Cow<'_, str>, String),
) -> Rendered {
    let nz = |n: u16| NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN);
    let head = Head::new(opts.head_cap);
    let mut parser =
        vt100::Parser::new_with_callbacks(nz(opts.rows), nz(opts.cols), opts.scrollback, head);
    parser.process(bytes);
    finish_parser(parser, opts, line_filter)
}

/// iOS fallback (no `vt100` dependency on iOS).
#[cfg(target_os = "ios")]
pub fn render_with(
    bytes: &[u8],
    _opts: &RenderOptions,
    line_filter: impl Fn(Cow<'_, str>, String) -> (Cow<'_, str>, String),
) -> Rendered {
    let raw = String::from_utf8_lossy(bytes);
    let mut ansi = String::new();
    let mut lines = Vec::new();
    for line in raw.split('\n') {
        let stripped = line.strip_suffix('\r').unwrap_or(line);
        let (f, p) = line_filter(Cow::Borrowed(stripped), stripped.to_owned());
        ansi.push_str(&f);
        ansi.push_str("\r\n");
        lines.push(p.trim_end().to_owned());
    }
    ansi.truncate(ansi.len().saturating_sub(2));
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    Rendered {
        ansi,
        text: lines.join("\n"),
        dropped_lines: 0,
        ended_in_alt_screen: false,
    }
}

/// Render `bytes` with identity line filter.
pub fn render(bytes: &[u8], opts: &RenderOptions) -> Rendered {
    render_with(bytes, opts, |f, p| (f, p))
}

/// Incremental `vt100` renderer held by background terminal history tasks so
/// checkpoints only parse newly arrived bytes instead of replaying from offset 0.
#[cfg(not(target_os = "ios"))]
pub struct IncrementalRenderer {
    parser: vt100::Parser<Head>,
    opts: RenderOptions,
    /// Snapshot of normal-screen rows captured just before entering alternate screen,
    /// so mid-stream checkpoints taken while a TUI is open still preserve normal output.
    saved_normal: Option<Vec<(String, String)>>,
    in_alt_screen: bool,
}

#[cfg(not(target_os = "ios"))]
impl IncrementalRenderer {
    /// Construct a fresh incremental renderer with `opts`.
    pub fn new(opts: RenderOptions) -> Self {
        let nz = |n: u16| NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN);
        let parser = vt100::Parser::new_with_callbacks(
            nz(opts.rows),
            nz(opts.cols),
            opts.scrollback,
            Head::new(opts.head_cap),
        );
        Self {
            parser,
            opts,
            saved_normal: None,
            in_alt_screen: false,
        }
    }

    /// Feed newly appended raw bytes into the parser.
    pub fn process(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if !self.opts.drop_alt_screen {
            self.parser.process(bytes);
            self.in_alt_screen = self.parser.screen().alternate_screen();
            return;
        }
        // If we are not yet in alternate screen and this chunk might enter it,
        // process up to the alt-screen enter sequence first so we can snapshot
        // the intact normal screen before switching.
        if !self.in_alt_screen
            && let Some(pos) = find_alt_enter(bytes)
        {
            if pos > 0 {
                self.parser.process(&bytes[..pos]);
            }
            if !self.parser.screen().alternate_screen() {
                self.saved_normal = Some(extract_screen_lines(
                    &mut self.parser.screen().clone(),
                    self.opts.rows,
                    self.opts.cols,
                ));
            }
            self.parser.process(&bytes[pos..]);
            self.in_alt_screen = self.parser.screen().alternate_screen();
            if !self.in_alt_screen {
                self.saved_normal = None;
            }
            return;
        }
        self.parser.process(bytes);
        let now_alt = self.parser.screen().alternate_screen();
        if !now_alt {
            self.saved_normal = None;
        } else if !self.in_alt_screen && self.saved_normal.is_none() {
            // Entered alt screen across a chunk boundary without triggering `find_alt_enter`.
            self.saved_normal = Some(Vec::new());
        }
        self.in_alt_screen = now_alt;
    }

    /// Update the virtual screen size to match a PTY resize event.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let nz = |n: u16| NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN);
        self.opts.rows = rows;
        self.opts.cols = cols;
        self.parser.screen_mut().set_size(nz(rows), nz(cols));
    }

    /// Non-destructive checkpoint snapshot of the rendered output so far.
    pub fn snapshot(
        &self,
        line_filter: impl Fn(Cow<'_, str>, String) -> (Cow<'_, str>, String),
    ) -> Rendered {
        let dropped_lines = self.parser.callbacks().more;
        let head = self.parser.callbacks().buf.as_str();
        let ended_in_alt_screen = self.parser.screen().alternate_screen();
        let kept = if ended_in_alt_screen && self.opts.drop_alt_screen {
            self.saved_normal.clone().unwrap_or_default()
        } else {
            let mut screen = self.parser.screen().clone();
            extract_screen_lines(&mut screen, self.opts.rows, self.opts.cols)
        };
        assemble_rendered(
            head,
            dropped_lines,
            kept,
            ended_in_alt_screen,
            &self.opts,
            line_filter,
        )
    }

    /// Consume the renderer for the final close render (restores normal screen
    /// cleanly if still on alternate screen when `drop_alt_screen` is true).
    pub fn finish(
        self,
        line_filter: impl Fn(Cow<'_, str>, String) -> (Cow<'_, str>, String),
    ) -> Rendered {
        finish_parser(self.parser, &self.opts, line_filter)
    }
}

#[cfg(not(target_os = "ios"))]
fn find_alt_enter(bytes: &[u8]) -> Option<usize> {
    const SEQS: &[&[u8]] = &[b"\x1b[?1049h", b"\x1b[?1047h", b"\x1b[?47h"];
    let mut best: Option<usize> = None;
    for seq in SEQS {
        if let Some(pos) = bytes.windows(seq.len()).position(|w| w == *seq) {
            best = Some(best.map_or(pos, |b| b.min(pos)));
        }
    }
    best
}

#[cfg(not(target_os = "ios"))]
fn finish_parser(
    mut parser: vt100::Parser<Head>,
    opts: &RenderOptions,
    line_filter: impl Fn(Cow<'_, str>, String) -> (Cow<'_, str>, String),
) -> Rendered {
    let ended_in_alt_screen = parser.screen().alternate_screen();
    let skip_screen = if ended_in_alt_screen && opts.drop_alt_screen {
        // Exit alternate screen on this render-only parser so normal-screen
        // scrollback and visible rows prior to the TUI are restored intact.
        parser.process(b"\x1b[?1049l");
        if parser.screen().alternate_screen() {
            parser.process(b"\x1b[?1047l\x1b[?47l");
        }
        parser.screen().alternate_screen()
    } else {
        false
    };
    let dropped_lines = parser.callbacks().more;
    let head = std::mem::take(&mut parser.callbacks_mut().buf);
    let kept = if skip_screen {
        Vec::new()
    } else {
        extract_screen_lines(parser.screen_mut(), opts.rows, opts.cols)
    };
    assemble_rendered(
        &head,
        dropped_lines,
        kept,
        ended_in_alt_screen,
        opts,
        line_filter,
    )
}

#[cfg(not(target_os = "ios"))]
fn extract_screen_lines(screen: &mut vt100::Screen, rows: u16, cols: u16) -> Vec<(String, String)> {
    // On the alternate screen `set_scrollback` is a no-op and `scrollback()` is 0, so only
    // what is visible is rendered — what the user saw when the program left it on.
    screen.set_scrollback(usize::MAX);
    let retained = screen.scrollback();
    // (formatted, plain) per text line: a wrapped row continues the previous line so a wide
    // line stays one line; its rows join at a reset (each row's SGR starts from default).
    let mut kept: Vec<(String, String)> = Vec::with_capacity(retained + usize::from(rows));
    let mut wrapping = false;
    let mut take = |formatted: String, plain: String, wrapped: bool| {
        match kept.last_mut() {
            Some((f, p)) if wrapping => {
                f.push_str("\x1b[m");
                f.push_str(&formatted);
                p.push_str(&plain);
            }
            _ => kept.push((formatted, plain)),
        }
        wrapping = wrapped;
    };
    for off in (1..=retained).rev() {
        screen.set_scrollback(off);
        let formatted = screen.rows_formatted(0, cols).next().unwrap_or_default();
        let plain = screen.rows(0, cols).next().unwrap_or_default();
        take(formatted, plain, screen.row_wrapped(0));
    }
    screen.set_scrollback(0);
    let visible: Vec<(String, String)> = screen
        .rows_formatted(0, cols)
        .zip(screen.rows(0, cols))
        .collect();
    for (r, (formatted, plain)) in (0u16..).zip(visible) {
        take(formatted, plain, screen.row_wrapped(r));
    }
    kept
}

#[cfg(not(target_os = "ios"))]
fn assemble_rendered(
    head: &str,
    dropped_lines: u64,
    kept: Vec<(String, String)>,
    ended_in_alt_screen: bool,
    opts: &RenderOptions,
    line_filter: impl Fn(Cow<'_, str>, String) -> (Cow<'_, str>, String),
) -> Rendered {
    let mut ansi = String::new();
    let mut lines: Vec<String> = Vec::new();
    // The scrolled-out head, one capture line per text line. Attributes carry across its
    // lines, so only the head's end carries the reset.
    if !head.is_empty() {
        for line in head.split('\n') {
            let (formatted, plain) = line_filter(
                Cow::Borrowed(line),
                basic_formatted_to_plain(line).collect(),
            );
            ansi.push_str(&formatted);
            ansi.push_str("\r\n");
            lines.push(plain);
        }
        ansi.truncate(ansi.len() - 2);
        ansi.push_str("\x1b[m\r\n");
        if dropped_lines > 0 {
            let log_name = if opts.drop_alt_screen {
                "raw.log(.zst)"
            } else {
                "term.log"
            };
            let note = format!("… {dropped_lines} more lines are in {log_name}");
            ansi.push_str(&note);
            ansi.push_str("\r\n");
            lines.push(note);
        }
    }
    let mut kept: Vec<(Cow<'_, str>, String)> = kept
        .into_iter()
        .map(|(f, p)| line_filter(Cow::Owned(f), p))
        .collect();
    // The screen's unused rows are not output (171F B3).
    while kept.last().is_some_and(|(_, p)| p.trim_end().is_empty()) {
        kept.pop();
    }
    // Each ansi line ends with a reset so attributes never leak across lines.
    for (formatted, plain) in kept {
        ansi.push_str(&formatted);
        ansi.push_str("\x1b[m\r\n");
        lines.push(plain);
    }
    if ended_in_alt_screen && opts.drop_alt_screen {
        let sentinel = format!("[alternate screen active: {}x{}]", opts.cols, opts.rows);
        ansi.push_str(&sentinel);
        ansi.push_str("\x1b[m\r\n");
        lines.push(sentinel);
    }
    // Lines end with `ESC[m CR LF`; drop the last CRLF so the render ends with the reset.
    ansi.truncate(ansi.len().saturating_sub(2));
    for line in &mut lines {
        let end = line.trim_end().len();
        line.truncate(end);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    Rendered {
        ansi,
        text: lines.join("\n"),
        dropped_lines,
        ended_in_alt_screen,
    }
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;

    fn default_opts(drop_alt_screen: bool) -> RenderOptions {
        RenderOptions {
            cols: 80,
            rows: 24,
            scrollback: 1_000,
            head_cap: 1024 * 1024,
            drop_alt_screen,
        }
    }

    #[test]
    fn alt_screen_frames_dropped_and_normal_preserved() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"before tui\r\n");
        bytes.extend_from_slice(b"\x1b[?1049h");
        bytes.extend_from_slice(b"VIM_FRAME_SECRET_UI\r\n");
        for i in 0..40 {
            bytes.extend_from_slice(format!("alt line {i}\r\n").as_bytes());
        }
        bytes.extend_from_slice(b"\x1b[?1049l");
        bytes.extend_from_slice(b"after tui\r\n");

        let out = render(&bytes, &default_opts(true));
        assert!(!out.ended_in_alt_screen);
        assert!(out.text.contains("before tui"), "{:?}", out.text);
        assert!(out.text.contains("after tui"), "{:?}", out.text);
        assert!(!out.text.contains("VIM_FRAME_SECRET_UI"), "{:?}", out.text);
        assert!(!out.text.contains("alt line"), "{:?}", out.text);
    }

    #[test]
    fn ended_in_alt_screen_emits_sentinel_and_omits_tui_buffer() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"shell prompt$ vim\r\n");
        bytes.extend_from_slice(b"\x1b[?1049h\x1b[2J\x1b[H");
        bytes.extend_from_slice(b"HTOP_REDRAW_BUFFER\r\nCPU 100%\r\n");

        let opts = default_opts(true);
        let out = render(&bytes, &opts);
        assert!(out.ended_in_alt_screen);
        assert!(out.text.contains("shell prompt$ vim"), "{:?}", out.text);
        assert!(!out.text.contains("HTOP_REDRAW_BUFFER"), "{:?}", out.text);
        assert!(
            out.text.ends_with("[alternate screen active: 80x24]"),
            "{:?}",
            out.text
        );

        // With drop_alt_screen: false (cells mode), alt screen stays visible and no sentinel.
        let kept = render(&bytes, &default_opts(false));
        assert!(kept.ended_in_alt_screen);
        assert!(kept.text.contains("HTOP_REDRAW_BUFFER"), "{:?}", kept.text);
        assert!(
            !kept.text.contains("[alternate screen active:"),
            "{:?}",
            kept.text
        );
    }

    #[test]
    fn incremental_renderer_matches_one_shot_and_handles_alt_screen_checkpoint() {
        let opts = default_opts(true);
        let mut inc = IncrementalRenderer::new(opts.clone());
        inc.process(b"line 1\r\nline 2\r\n");
        let snap1 = inc.snapshot(|f, p| (f, p));
        assert_eq!(snap1.text, "line 1\nline 2");
        assert!(!snap1.ended_in_alt_screen);

        inc.process(b"\x1b[?1049hTUI_FRAME_ONLY\r\n");
        let snap2 = inc.snapshot(|f, p| (f, p));
        assert!(snap2.ended_in_alt_screen);
        assert!(snap2.text.contains("line 1\nline 2"), "{:?}", snap2.text);
        assert!(!snap2.text.contains("TUI_FRAME_ONLY"), "{:?}", snap2.text);
        assert!(
            snap2.text.ends_with("[alternate screen active: 80x24]"),
            "{:?}",
            snap2.text
        );

        inc.process(b"\x1b[?1049lline 3\r\n");
        let final_out = inc.finish(|f, p| (f, p));
        assert!(!final_out.ended_in_alt_screen);
        assert_eq!(final_out.text, "line 1\nline 2\nline 3");
    }

    #[test]
    fn dropped_lines_note_names_raw_log_for_terminal_history_and_term_log_for_cells() {
        let mut bytes = String::new();
        for i in 1..=300 {
            bytes.push_str(&format!("{i}\r\n"));
        }
        let hist_opts = RenderOptions {
            cols: 80,
            rows: 24,
            scrollback: 50,
            head_cap: 50,
            drop_alt_screen: true,
        };
        let hist = render(bytes.as_bytes(), &hist_opts);
        assert!(hist.dropped_lines > 0);
        assert!(
            hist.text.contains(&format!(
                "… {} more lines are in raw.log(.zst)",
                hist.dropped_lines
            )),
            "{:?}",
            hist.text
        );
        assert!(!hist.text.contains("term.log"), "{:?}", hist.text);

        let cell_opts = RenderOptions {
            drop_alt_screen: false,
            ..hist_opts
        };
        let cell = render(bytes.as_bytes(), &cell_opts);
        assert!(cell.dropped_lines > 0);
        assert!(
            cell.text.contains(&format!(
                "… {} more lines are in term.log",
                cell.dropped_lines
            )),
            "{:?}",
            cell.text
        );
    }
}
