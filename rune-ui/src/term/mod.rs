//! Terminal emulator state and Rune grid view (SEAM T, backed by `ghostty-term` / `libghostty-vt`).
//!
//! Public API frozen by SEAM T:
//! - [`MouseMode`]
//! - [`Term`] (`new`, `feed`, `resize`, `size`, `generation`, `title`, `alt_screen`, `app_cursor`,
//!   `mouse_mode`, `bracketed_paste`, `plain_text`)
//! - [`TermViewOpts`]
//! - [`TermInput`]
//! - [`term_view`]
//!
//! Additional runtime hook:
//! - [`poll`] — advances focused cursor blink timers via `Tx::wake_after` (returns `true` only
//!   when a cursor's visible phase flips).

#![allow(dead_code)]

mod blink;
mod draw;
mod input;
mod metrics;
mod rows;
mod theme;
mod view;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ghostty_term::ffi::{
    GHOSTTY_MODE_BRACKETED_PASTE, GHOSTTY_MODE_DECCKM, GhosttyMode, ghostty_mode_new,
};
use ghostty_term::{ScrollOp, TerminalSnapshot, VtCore};
use rune::{Cx, El, Tx};

/// DEC private mouse reporting modes (`?9`, `?1000`, `?1002`, `?1003`).
const MODE_MOUSE_X10: GhosttyMode = ghostty_mode_new(9, false);
const MODE_MOUSE_NORMAL: GhosttyMode = ghostty_mode_new(1000, false);
const MODE_MOUSE_BUTTON: GhosttyMode = ghostty_mode_new(1002, false);
const MODE_MOUSE_ANY: GhosttyMode = ghostty_mode_new(1003, false);

/// Initial cell pixel size before the first layout pass measures the actual font metrics.
const INITIAL_CELL_W_PX: u32 = 8;
const INITIAL_CELL_H_PX: u32 = 17;

/// Active terminal mouse-tracking mode reported by the VT state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MouseMode {
    /// Mouse tracking is disabled.
    #[default]
    None,
    /// X10 compatibility mode (`DECSET ?9`).
    X10,
    /// Normal tracking (`DECSET ?1000`, press/release).
    Normal,
    /// Button-event tracking (`DECSET ?1002`, press/release/drag).
    ButtonEvent,
    /// Any-event tracking (`DECSET ?1003`, all motion).
    AnyEvent,
}

/// Configuration for rendering a [`Term`] with [`term_view`].
#[derive(Clone, Debug, PartialEq)]
pub struct TermViewOpts {
    /// Stable Rune key prefix for this terminal surface.
    pub key: String,
    /// Whether this terminal currently owns keyboard focus (controls cursor style/blink).
    pub focused: bool,
    /// Minimum visible rows when not filling its container (`fill == false`).
    pub min_rows: u16,
    /// Optional maximum visible rows when not filling its container (`fill == false`).
    pub max_rows: Option<u16>,
    /// When true, fills its container height and reports rows+cols resize; otherwise grows
    /// vertically between `min_rows..=max_rows` (matching React cell terminals).
    pub fill: bool,
    /// Monospace font size in points (default `12.0` matching `TerminalViewer.tsx`).
    pub font_size: f32,
}

impl Default for TermViewOpts {
    fn default() -> Self {
        Self {
            key: String::new(),
            focused: false,
            min_rows: 12,
            max_rows: Some(30),
            fill: false,
            font_size: theme::DEFAULT_FONT_SIZE,
        }
    }
}

/// User input and layout events emitted by [`term_view`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermInput {
    /// Encoded VT bytes to send to the remote PTY / cell kernel (keys, paste, mouse, replies).
    Bytes(Vec<u8>),
    /// New terminal grid dimensions computed from the laid-out box.
    Resize { rows: u16, cols: u16 },
    /// Focus state changed (clicked/focused or blurred).
    Focus(bool),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DragState {
    #[default]
    Idle,
    Selecting {
        anchor: (u16, u32),
    },
    Extending,
}

pub(crate) struct TermInner {
    pub(crate) vt: VtCore,
    pub(crate) snap: Arc<TerminalSnapshot>,
    pub(crate) generation: u64,
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) cell_w_px: u32,
    pub(crate) cell_h_px: u32,
    /// Monotonic high-water mark of used rows for auto-growing non-fill cell terminals.
    pub(crate) peak_used_rows: u16,
    /// Last `(rows, cols)` reported by `on_layout_tx` so scroll/steady layouts stay silent.
    pub(crate) last_reported_size: Option<(u16, u16)>,
    pub(crate) drag: DragState,
    pub(crate) scroll_px_accum: f32,
    pub(crate) last_mouse_cell: Option<(u16, u16)>,
}

impl TermInner {
    pub(crate) fn refresh_snapshot(&mut self) {
        self.snap = self.vt.snapshot();
        self.generation = self.generation.wrapping_add(1);
        let used = if self.snap.alt_screen || self.snap.scrollbar.total > self.snap.scrollbar.len {
            self.snap.rows
        } else {
            self.snap.cursor.row.saturating_add(1)
        };
        if used > self.peak_used_rows {
            self.peak_used_rows = used;
        }
    }

    pub(crate) fn mouse_mode(&self) -> MouseMode {
        if self.vt.mode_enabled(MODE_MOUSE_ANY) {
            MouseMode::AnyEvent
        } else if self.vt.mode_enabled(MODE_MOUSE_BUTTON) {
            MouseMode::ButtonEvent
        } else if self.vt.mode_enabled(MODE_MOUSE_NORMAL) {
            MouseMode::Normal
        } else if self.vt.mode_enabled(MODE_MOUSE_X10) {
            MouseMode::X10
        } else {
            MouseMode::None
        }
    }

    /// Updates the VT's stored cell pixel size when DPI or font size changes, without disturbing
    /// grid dimensions.
    pub(crate) fn sync_cell_px(&mut self, cell_w_px: u32, cell_h_px: u32) {
        let cw = cell_w_px.max(1);
        let ch = cell_h_px.max(1);
        if self.cell_w_px != cw || self.cell_h_px != ch {
            self.cell_w_px = cw;
            self.cell_h_px = ch;
            self.vt.resize(self.cols, self.rows, cw, ch);
        }
    }
}

/// VT100/xterm terminal emulator state backed by `libghostty-vt` (`ghostty_term::VtCore`).
pub struct Term {
    pub(crate) inner: Rc<RefCell<TermInner>>,
    /// Cached OSC 0/2 title so [`Term::title`] can return `Option<&str>` directly.
    title_cache: Option<String>,
}

impl Term {
    /// Creates a new terminal with `rows` × `cols` and 5,000 lines of scrollback.
    pub fn new(rows: u16, cols: u16) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let theme = theme::xterm_theme();
        let mut vt = VtCore::new(cols, rows, theme::SCROLLBACK_LINES, theme)
            .expect("libghostty-vt terminal initialization failed");
        vt.resize(cols, rows, INITIAL_CELL_W_PX, INITIAL_CELL_H_PX);
        let snap = vt.snapshot();
        Self {
            inner: Rc::new(RefCell::new(TermInner {
                vt,
                snap,
                generation: 1,
                rows,
                cols,
                cell_w_px: INITIAL_CELL_W_PX,
                cell_h_px: INITIAL_CELL_H_PX,
                peak_used_rows: 1,
                last_reported_size: None,
                drag: DragState::Idle,
                scroll_px_accum: 0.0,
                last_mouse_cell: None,
            })),
            title_cache: None,
        }
    }

    /// Feeds raw PTY output bytes into the VT parser and updates cached render state.
    ///
    /// Runs snapshot extraction eagerly here (outside `view`) so `term_view` never extracts from
    /// `libghostty-vt` during rendering. Drains VT query replies because the Theuth engine answers
    /// DA1/DA2/DSR/OSC 10/11 queries directly.
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let next_title = {
            let mut inner = self.inner.borrow_mut();
            inner.vt.feed(bytes);
            // Drain internal query responses (engine answers DA1/DA2/DSR/OSC 10/11 itself) and
            // pending events so callback queues never grow unbounded.
            let _ = inner.vt.take_pty_writes();
            let _ = inner.vt.take_events();
            inner.refresh_snapshot();
            if inner.snap.title.is_empty() {
                None
            } else {
                Some(inner.snap.title.clone())
            }
        };
        self.title_cache = next_title;
    }

    /// Resizes the terminal grid to `rows` × `cols`.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let mut inner = self.inner.borrow_mut();
        if inner.rows == rows && inner.cols == cols {
            return;
        }
        inner.rows = rows;
        inner.cols = cols;
        let cw = inner.cell_w_px;
        let ch = inner.cell_h_px;
        inner.vt.resize(cols, rows, cw, ch);
        inner.last_reported_size = Some((rows, cols));
        inner.refresh_snapshot();
    }

    /// Returns the current `(rows, cols)` grid dimensions.
    pub fn size(&self) -> (u16, u16) {
        let inner = self.inner.borrow();
        (inner.rows, inner.cols)
    }

    /// Monotonically increasing generation counter bumped whenever visible terminal state changes.
    pub fn generation(&self) -> u64 {
        self.inner.borrow().generation
    }

    /// Current terminal window title set via OSC 0/2, if non-empty.
    pub fn title(&self) -> Option<&str> {
        self.title_cache.as_deref()
    }

    /// Whether the alternate screen buffer (`DECSET ?1047`/`?1049`) is active.
    pub fn alt_screen(&self) -> bool {
        self.inner.borrow().snap.alt_screen
    }

    /// Whether application cursor keys mode (`DECCKM`, `DECSET ?1`) is active.
    pub fn app_cursor(&self) -> bool {
        self.inner.borrow().vt.mode_enabled(GHOSTTY_MODE_DECCKM)
    }

    /// Active mouse reporting mode.
    pub fn mouse_mode(&self) -> MouseMode {
        self.inner.borrow().mouse_mode()
    }

    /// Whether bracketed paste mode (`DECSET ?2004`) is active.
    pub fn bracketed_paste(&self) -> bool {
        self.inner.borrow().vt.mode_enabled(GHOSTTY_MODE_BRACKETED_PASTE)
    }

    /// Plain-text dump of the current screen contents (trimmed trailing spaces per line).
    pub fn plain_text(&self) -> String {
        let inner = self.inner.borrow();
        let rows = &inner.snap.screen_rows;
        let mut last_non_empty = 0usize;
        for (idx, row) in rows.iter().enumerate() {
            if !row.trimmed_text().is_empty() {
                last_non_empty = idx + 1;
            }
        }
        let mut out = String::new();
        for (idx, row) in rows.iter().take(last_non_empty).enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(row.trimmed_text());
        }
        out
    }

    /// Clears scrollback history and resets the auto-growth peak row watermark.
    #[allow(dead_code)]
    pub fn clear_scrollback(&mut self) {
        let mut inner = self.inner.borrow_mut();
        inner.vt.clear_scrollback();
        inner.peak_used_rows = 1;
        inner.refresh_snapshot();
    }

    /// Scrolls the viewport back to the live bottom row.
    #[allow(dead_code)]
    pub fn scroll_to_bottom(&mut self) {
        let mut inner = self.inner.borrow_mut();
        if !inner.snap.scrollbar.at_bottom {
            inner.vt.scroll(ScrollOp::Bottom);
            inner.refresh_snapshot();
        }
    }

    /// Returns currently selected text, if any.
    #[allow(dead_code)]
    pub fn selected_text(&self) -> Option<String> {
        self.inner.borrow().vt.selected_text()
    }

    /// Encodes `text` for pasting (wrapping in bracketed paste markers when `?2004` is active).
    #[allow(dead_code)]
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        self.inner.borrow().vt.encode_paste(text)
    }
}

/// Renders the terminal grid and wires keyboard, paste, mouse, selection/copy, scrollback,
/// cursor blinking, and box-measured resize notifications.
pub fn term_view<S: 'static>(
    term: &Term,
    opts: &TermViewOpts,
    cx: &mut Cx<S>,
    on_input: impl Fn(&mut S, TermInput, &mut Tx) + 'static,
) -> El {
    view::term_view(term, opts, cx, on_input)
}

/// Advances focused terminal cursor blink timers driven by `Tx::wake_after`.
///
/// Call from the app's `poll(now, tx)` hook and OR the return value into `poll`'s dirty flag.
/// Returns `true` ONLY when a focused terminal's cursor visibly flips between lit and off.
pub fn poll(now: f64, tx: &mut Tx) -> bool {
    blink::poll(now, tx)
}

/// Monotonic revision counter bumped only when a focused terminal's cursor visibly flips.
pub fn revision() -> u64 {
    blink::revision()
}
