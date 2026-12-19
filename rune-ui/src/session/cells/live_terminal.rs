//! Live interactive PTY terminal for running shell cells (`LiveTerminal` + `TerminalViewer` `kind: 'cell'`).
//!
//! Consumes SEAM T (`crate::term`: `Term`, `TermViewOpts`, `TermInput`, `term_view`) and the
//! engine's `cell_attach` / `cell_detach` / `cell_input` / `cell_resize` RPCs.
//!
//! React sources:
//! - `crates/desktop/ui/src/components/cells/Cell.tsx` (`LiveTerminal`)
//! - `crates/desktop/ui/src/components/chat/TerminalViewer.tsx` (`kind: 'cell'`, `CELL_KEYS`)
//! - `crates/desktop/ui/src/components/chat/cell-size.ts` (`CELL_ROWS`, `CELL_COLS`, `estimateCellCols`, `liveRows`)
//!
//! Decoupling invariant: does NOT import `trellis` or `crate::panes`.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::{Cursor, Cx, El, Tx, col, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::session::cells::store;
use crate::term::{Term, TermInput, TermViewOpts, term_view};
use crate::theme::{dark as dark_theme, font, radius, text_px, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::types::{CellsScope, JobExit, PtyChunk};

// ============================================================================
// Sizing constants & helpers (`cell-size.ts` + `TerminalViewer.tsx`)
// ============================================================================

/// Default PTY grid height for a shell cell run (`cell-size.ts::CELL_ROWS`).
pub const CELL_ROWS: u16 = 30;
/// Fallback PTY grid width when the cell box has not been measured yet (`cell-size.ts::CELL_COLS`).
pub const CELL_COLS: u16 = 100;
/// Initial minimum visible rows for a live shell cell before output grows (`TerminalViewer.tsx::CELL_MIN_ROWS`).
pub const CELL_MIN_ROWS: u16 = 12;
/// Debounce delay (ms) before forwarding a measured terminal resize to `cell_resize` (`TerminalViewer.tsx::REFIT_MS`).
pub const REFIT_MS: u64 = 64;

/// Engine-enforced PTY bounds (`crates/cells/src/rpc.rs::cell_resize`).
pub const MIN_PTY_ROWS: u16 = 2;
pub const MAX_PTY_ROWS: u16 = 200;
pub const MIN_PTY_COLS: u16 = 10;
pub const MAX_PTY_COLS: u16 = 400;

/// Approximate monospace cell width at 12.5 px (`cell-size.ts`).
const MONO_CELL_W: f32 = 7.25;
/// Horizontal padding inside the cell terminal frame (`cell-size.ts`).
const CELL_PAD_X: f32 = 24.0;

/// Clamp `(rows, cols)` to the bounds accepted by `cell_attach` / `cell_resize`.
pub fn clamp_pty_size(rows: u16, cols: u16) -> (u16, u16) {
    (
        rows.clamp(MIN_PTY_ROWS, MAX_PTY_ROWS),
        cols.clamp(MIN_PTY_COLS, MAX_PTY_COLS),
    )
}

/// Estimate initial PTY columns from a cell card's laid-out width (`cell-size.ts::estimateCellCols`).
pub fn estimate_cell_cols(width_px: f32) -> u16 {
    if !width_px.is_finite() || width_px <= 0.0 {
        return CELL_COLS;
    }
    let cols = ((width_px - CELL_PAD_X).max(0.0) / MONO_CELL_W).floor();
    (cols as u16).clamp(MIN_PTY_COLS, MAX_PTY_COLS)
}

/// Visible rows for a growing inline cell terminal (`cell-size.ts::liveRows`).
pub fn live_rows(used: u16, min: u16, grid: u16) -> u16 {
    let hi = grid.max(min);
    used.clamp(min, hi)
}

/// Quick-key strip for shell cells (`TerminalViewer.tsx::CELL_KEYS`).
/// Arrows adapt to the running program's DECCKM cursor-key mode (`term.app_cursor()`).
pub const CELL_KEYS: &[(&str, fn(bool) -> &'static [u8])] = &[
    ("↑", |app| if app { b"\x1bOA" } else { b"\x1b[A" }),
    ("↓", |app| if app { b"\x1bOB" } else { b"\x1b[B" }),
    ("⏎", |_| b"\r"),
    ("Esc", |_| b"\x1b"),
    ("Tab", |_| b"\t"),
    ("^C", |_| b"\x03"),
];

// ============================================================================
// Thread-safe O(1)-clone wrapper around SEAM T `Term`
// ============================================================================

/// Shared handle around `crate::term::Term` so `CellsState` remains `Clone + Debug` in O(1)
/// regardless of `Term`'s own trait impls and without copying scrollback on state snapshots.
pub struct TermCell(Arc<Mutex<Term>>);

impl Clone for TermCell {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl fmt::Debug for TermCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.try_lock() {
            Ok(term) => {
                let (rows, cols) = term.size();
                f.debug_struct("TermCell")
                    .field("rows", &rows)
                    .field("cols", &cols)
                    .field("generation", &term.generation())
                    .field("alt_screen", &term.alt_screen())
                    .finish()
            }
            Err(_) => f.write_str("TermCell(<locked>)"),
        }
    }
}

impl TermCell {
    pub fn new(rows: u16, cols: u16) -> Self {
        let (r, c) = clamp_pty_size(rows, cols);
        Self(Arc::new(Mutex::new(Term::new(r, c))))
    }

    pub fn with_term<R>(&self, f: impl FnOnce(&Term) -> R) -> R {
        let guard = match self.0.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&guard)
    }

    pub fn with_term_mut<R>(&self, f: impl FnOnce(&mut Term) -> R) -> R {
        let mut guard = match self.0.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&mut guard)
    }

    /// Replace the inner emulator cleanly on `PtyChunk::Reset` so reconnects never duplicate output.
    pub fn reset(&self, rows: u16, cols: u16, bytes: &[u8]) {
        let (r, c) = clamp_pty_size(rows, cols);
        self.with_term_mut(|term| {
            *term = Term::new(r, c);
            if !bytes.is_empty() {
                term.feed(bytes);
            }
        });
    }

    pub fn feed(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.with_term_mut(|term| term.feed(bytes));
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        let (r, c) = clamp_pty_size(rows, cols);
        self.with_term_mut(|term| {
            if term.size() != (r, c) {
                term.resize(r, c);
            }
        });
    }

    pub fn size(&self) -> (u16, u16) {
        self.with_term(Term::size)
    }

    pub fn title(&self) -> Option<String> {
        self.with_term(|t| t.title().map(str::to_string))
    }

    pub fn alt_screen(&self) -> bool {
        self.with_term(Term::alt_screen)
    }

    pub fn app_cursor(&self) -> bool {
        self.with_term(Term::app_cursor)
    }

    pub fn used_rows(&self) -> u16 {
        self.with_term(count_used_rows)
    }
}

/// Count rows currently in use on the terminal screen (1-based index of the last non-blank line).
fn count_used_rows(term: &Term) -> u16 {
    let (rows, _) = term.size();
    if term.alt_screen() {
        return rows;
    }
    let text = term.plain_text();
    let mut last_non_blank: u16 = 0;
    for (idx, line) in text.split('\n').enumerate() {
        if !line.trim().is_empty() {
            last_non_blank = (idx + 1).min(u16::MAX as usize) as u16;
        }
    }
    last_non_blank
}

// ============================================================================
// Live PTY State per running cell run
// ============================================================================

/// Live PTY session state for one running (or just-finished) shell cell run.
#[derive(Clone, Debug)]
pub struct LiveCellTerm {
    pub run_id: String,
    pub cell_key: String,
    pub scope: CellsScope,
    pub term: TermCell,
    /// Active `Rpc::subscribe_stream` handle (`cell_attach` / `cell_detach`).
    pub sub_handle: Option<u64>,
    /// Whether the terminal surface or its wrapper currently owns keyboard focus.
    pub focused: bool,
    /// Monotonically growing visible row count in inline mode (`CELL_MIN_ROWS..=CELL_ROWS`).
    pub visible_rows: u16,
    /// Full-height TUI mode toggle (expands from inline `<=60vh` to `72vh` with `fill: true`).
    pub full_height: bool,
    /// Whether the optional quick-key strip (`CELL_KEYS`) is shown below the terminal.
    pub show_keys: bool,
    /// True once the running program has entered the alternate screen (`vim`, `htop`, `less`).
    pub alt_screen_seen: bool,
    /// True once the initial `PtyChunk::Reset` snapshot has been applied.
    pub received_reset: bool,
    /// True once `PtyChunk::Exit` or `CellEvent::RunFinished` has arrived.
    pub ended: bool,
    /// Exit status reported by `PtyChunk::Exit`.
    pub exit: Option<JobExit>,
    /// Remote engine label when the run lives on another host (`CellState.host` / `-32014`).
    pub elsewhere: Option<String>,
    /// Last `(rows, cols)` sent to the engine via `cell_attach` or `cell_resize`.
    pub last_sent_size: Option<(u16, u16)>,
    /// Pending debounced resize `(rows, cols, due_ms)` flushed by `poll_resizes`.
    pub pending_resize: Option<(u16, u16, u64)>,
}

impl LiveCellTerm {
    fn new(
        cell_key: String,
        run_id: String,
        scope: CellsScope,
        rows: u16,
        cols: u16,
        elsewhere: Option<String>,
    ) -> Self {
        let (r, c) = clamp_pty_size(rows, cols);
        Self {
            run_id,
            cell_key,
            scope,
            term: TermCell::new(r, c),
            sub_handle: None,
            focused: false,
            visible_rows: CELL_MIN_ROWS.min(r),
            full_height: false,
            show_keys: false,
            alt_screen_seen: false,
            received_reset: false,
            ended: false,
            exit: None,
            elsewhere,
            last_sent_size: Some((r, c)),
            pending_resize: None,
        }
    }
}

/// Pre-populate a live cell terminal with recorded PTY bytes for headless fixture scenes
/// (zero engine RPC).
#[allow(clippy::too_many_arguments)]
pub fn seed_fixture_live(
    s: &mut State,
    cell_key: String,
    run_id: String,
    scope: CellsScope,
    rows: u16,
    cols: u16,
    pty_bytes: &[u8],
    full_height: bool,
    show_keys: bool,
) {
    let mut live = LiveCellTerm::new(cell_key, run_id.clone(), scope, rows, cols, None);
    live.term.reset(rows, cols, pty_bytes);
    live.received_reset = true;
    live.focused = true;
    live.full_height = full_height;
    live.show_keys = show_keys;
    update_live_geometry(&mut live);
    s.session.cells.live_terms.insert(run_id, live);
}

// ============================================================================
// Attach / Stream / Input / Resize / Detach lifecycle
// ============================================================================

/// Attach to a running shell cell's PTY via `cell_attach` (idempotent per `run_id`).
///
/// Detaches any older live terminal owned by the same `cell_key`. If `host_elsewhere` is `Some`,
/// records the remote host instead of subscribing locally.
#[allow(clippy::too_many_arguments)]
pub fn attach(
    s: &mut State,
    cell_key: String,
    run_id: String,
    scope: CellsScope,
    rows: u16,
    cols: u16,
    host_elsewhere: Option<String>,
) {
    if run_id.is_empty() {
        return;
    }
    let (rows, cols) = clamp_pty_size(rows, cols);

    // Detach any stale live terminal belonging to a previous run of this same cell.
    let stale_ids: Vec<String> = s
        .session
        .cells
        .live_terms
        .iter()
        .filter(|(rid, lt)| lt.cell_key == cell_key && rid.as_str() != run_id.as_str())
        .map(|(rid, _)| rid.clone())
        .collect();
    for old_rid in stale_ids {
        remove_and_detach(s, &old_rid);
    }

    // Check if this run already has a LiveCellTerm.
    if let Some(existing) = s.session.cells.live_terms.get_mut(&run_id) {
        if host_elsewhere.is_some() && existing.elsewhere.is_none() {
            existing.elsewhere = host_elsewhere;
        }
        if existing.sub_handle.is_some() || existing.ended || existing.elsewhere.is_some() {
            return;
        }
        // Re-mounting a still-running cell after it was scrolled out / folded: re-subscribe.
        let (r, c) = existing.term.size();
        let rid = run_id.clone();
        let handle = s.rpc.subscribe_stream(
            "cell_attach",
            serde_json::json!([run_id, r, c]),
            "cell_detach",
            move |s, item, tx| {
                on_pty_chunk(s, &rid, &item, tx);
            },
        );
        if let Some(live) = s.session.cells.live_terms.get_mut(&run_id) {
            live.sub_handle = Some(handle);
            live.last_sent_size = Some((r, c));
        }
        return;
    }

    let mut live = LiveCellTerm::new(
        cell_key,
        run_id.clone(),
        scope,
        rows,
        cols,
        host_elsewhere.clone(),
    );

    if host_elsewhere.is_none() {
        let rid = run_id.clone();
        let handle = s.rpc.subscribe_stream(
            "cell_attach",
            serde_json::json!([run_id, rows, cols]),
            "cell_detach",
            move |s, item, tx| {
                on_pty_chunk(s, &rid, &item, tx);
            },
        );
        live.sub_handle = Some(handle);
    }

    s.session.cells.live_terms.insert(run_id, live);
}

/// Stream callback invoked on the UI thread by `Rpc::subscribe_stream` for every `PtyChunk`.
fn on_pty_chunk(s: &mut State, run_id: &str, item: &serde_json::Value, _tx: &mut Tx) {
    let Ok(chunk) = serde_json::from_value::<PtyChunk>(item.clone()) else {
        return;
    };

    match chunk {
        PtyChunk::Reset { rows, cols, data } => {
            let bytes = store::base64_decode(&data).unwrap_or_default();
            if let Some(live) = s.session.cells.live_terms.get_mut(run_id) {
                let (r, c) = clamp_pty_size(rows, cols);
                live.term.reset(r, c, &bytes);
                live.received_reset = true;
                live.last_sent_size = Some((r, c));
                update_live_geometry(live);
            }
        }
        PtyChunk::Data { data } => {
            let bytes = store::base64_decode(&data).unwrap_or_default();
            if let Some(live) = s.session.cells.live_terms.get_mut(run_id) {
                live.term.feed(&bytes);
                update_live_geometry(live);
            }
        }
        PtyChunk::Exit { exit } => {
            let mut sub_to_close = None;
            let mut scope_to_refresh = None;
            if let Some(live) = s.session.cells.live_terms.get_mut(run_id) {
                live.ended = true;
                live.exit = Some(exit);
                live.pending_resize = None;
                sub_to_close = live.sub_handle.take();
                scope_to_refresh = Some(live.scope.clone());
            }
            if let Some(handle) = sub_to_close {
                s.rpc.unsubscribe_stream(handle);
            }
            s.session.cells.stopped_at_ms.remove(run_id);
            store::fetch_run_output_force(s, run_id.to_string());
            if let Some(sc) = scope_to_refresh {
                store::refresh_scope(s, sc);
            }
        }
    }
}

/// Update `alt_screen_seen` and monotonically grow `visible_rows` after feeding PTY bytes.
fn update_live_geometry(live: &mut LiveCellTerm) {
    let (grid_rows, _) = live.term.size();
    let grid_cap = grid_rows.min(CELL_ROWS).max(CELL_MIN_ROWS);
    if live.term.alt_screen() {
        live.alt_screen_seen = true;
        live.visible_rows = live.visible_rows.max(grid_cap);
    } else {
        let used = live.term.used_rows();
        let grown = live_rows(used, CELL_MIN_ROWS, grid_cap);
        live.visible_rows = live.visible_rows.max(grown);
    }
}

/// Detach an active `cell_attach` stream when its `LiveTerminal` unmounts or hides.
///
/// Leaves the `LiveCellTerm` entry in place (with `sub_handle = None`) so scrolling back into view
/// or transitioning to the finished transcript does not flash blank.
pub fn detach(s: &mut State, run_id: &str) {
    let handle = s
        .session
        .cells
        .live_terms
        .get_mut(run_id)
        .and_then(|live| {
            live.pending_resize = None;
            live.focused = false;
            live.sub_handle.take()
        });
    if let Some(h) = handle {
        s.rpc.unsubscribe_stream(h);
    }
}

/// Detach and remove a specific run's live terminal entry.
pub fn remove_and_detach(s: &mut State, run_id: &str) {
    if let Some(mut live) = s.session.cells.live_terms.remove(run_id) {
        if let Some(h) = live.sub_handle.take() {
            s.rpc.unsubscribe_stream(h);
        }
    }
}

/// Detach and remove all live terminals owned by `cell_key` (e.g. before a re-run).
pub fn detach_cell(s: &mut State, cell_key: &str) {
    let rids: Vec<String> = s
        .session
        .cells
        .live_terms
        .iter()
        .filter(|(_, lt)| lt.cell_key == cell_key)
        .map(|(rid, _)| rid.clone())
        .collect();
    for rid in rids {
        remove_and_detach(s, &rid);
    }
}

/// Mark a run finished when `CellEvent::RunFinished` arrives (closes the stream immediately).
pub fn mark_run_finished(s: &mut State, run_id: &str) {
    let handle = s
        .session
        .cells
        .live_terms
        .get_mut(run_id)
        .and_then(|live| {
            live.ended = true;
            live.pending_resize = None;
            live.sub_handle.take()
        });
    if let Some(h) = handle {
        s.rpc.unsubscribe_stream(h);
    }
}

/// Clean up a finished live terminal once `CellRunGet` has delivered the final transcript.
pub fn cleanup_finished(s: &mut State, run_id: &str) {
    let should_remove = s
        .session
        .cells
        .live_terms
        .get(run_id)
        .is_some_and(|lt| lt.ended);
    if should_remove {
        remove_and_detach(s, run_id);
    }
}

/// Handle `TermInput` emitted by SEAM T (`crate::term::term_view`).
pub fn handle_input(s: &mut State, run_id: &str, input: TermInput, tx: &mut Tx) {
    match input {
        TermInput::Bytes(bytes) => {
            if bytes.is_empty() {
                return;
            }
            let can_write = s
                .session
                .cells
                .live_terms
                .get(run_id)
                .is_none_or(|lt| !lt.ended && lt.elsewhere.is_none());
            if can_write {
                store::send_pty_bytes(s, run_id.to_string(), &bytes);
            }
        }
        TermInput::Resize { rows, cols } => {
            let (r, c) = clamp_pty_size(rows, cols);
            let now_ms = crate::composer_meta::money::now_ms();
            let mut should_wake = false;
            if let Some(live) = s.session.cells.live_terms.get_mut(run_id) {
                live.term.resize(r, c);
                if !live.ended && live.elsewhere.is_none() {
                    if live.last_sent_size == Some((r, c)) {
                        live.pending_resize = None;
                    } else {
                        live.pending_resize = Some((r, c, now_ms.saturating_add(REFIT_MS)));
                        should_wake = true;
                    }
                }
            }
            if should_wake {
                tx.wake_after(Duration::from_millis(REFIT_MS));
            }
        }
        TermInput::Focus(focused) => {
            if let Some(live) = s.session.cells.live_terms.get_mut(run_id) {
                live.focused = focused;
            }
        }
    }
}

/// Flush debounced `cell_resize` requests whose 64 ms timer has elapsed.
///
/// Called from `cells::poll`. Schedules `tx.wake_after` only while another resize is pending.
/// Returns `false` because sending an RPC resize does not by itself alter visible frame state.
pub fn poll_resizes(s: &mut State, now_ms: u64, tx: &mut Tx) -> bool {
    let mut to_send: Vec<(String, u16, u16)> = Vec::new();
    let mut earliest_wait_ms: Option<u64> = None;

    for (rid, live) in &mut s.session.cells.live_terms {
        if live.ended || live.elsewhere.is_some() {
            live.pending_resize = None;
            continue;
        }
        if let Some((r, c, due_ms)) = live.pending_resize {
            if now_ms >= due_ms {
                live.pending_resize = None;
                if live.last_sent_size != Some((r, c)) {
                    live.last_sent_size = Some((r, c));
                    to_send.push((rid.clone(), r, c));
                }
            } else {
                let wait = due_ms.saturating_sub(now_ms).max(1);
                earliest_wait_ms = Some(match earliest_wait_ms {
                    Some(prev) => prev.min(wait),
                    None => wait,
                });
            }
        }
    }

    for (rid, r, c) in to_send {
        store::resize_cell(s, rid, r, c);
    }

    if let Some(wait) = earliest_wait_ms {
        tx.wake_after(Duration::from_millis(wait));
    }

    false
}

// ============================================================================
// Formatting helpers
// ============================================================================

fn first_non_blank_line(code: &str) -> &str {
    code.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
}

fn exit_text(exit: &JobExit) -> String {
    match exit {
        JobExit::Exited(code) => format!("exit {code}"),
        JobExit::Timeout => "timed out".to_string(),
        JobExit::Killed => "killed".to_string(),
        JobExit::Lost => "lost".to_string(),
    }
}

// ============================================================================
// LiveTerminal View (`Cell.tsx::LiveTerminal` + `TerminalViewer.tsx`)
// ============================================================================

/// Render the live interactive PTY terminal for a running shell cell.
///
/// Mirrors React's `LiveTerminal` (`Cell.tsx`) + `TerminalViewer` (`kind: 'cell'`):
/// - Soot dark terminal canvas (`theme::dark().bg_page` / `fg_primary`) with accent focus ring.
/// - `$ <first command line>` header, optional OSC title, `TUI` badge in alt-screen, quick-keys
///   toggle (`CELL_KEYS`), and Expand/Compact full-height toggle for `vim` / `htop` / `less`.
/// - Attaches via `cell_attach` on mount, auto-focuses the grid, streams raw bytes via `cell_input`,
///   debounces `cell_resize` at 64 ms, and detaches via `cell_detach` on unmount.
#[allow(clippy::too_many_arguments)]
pub fn view_live_terminal(
    s: &State,
    cx: &mut Cx<State>,
    cell_key: &str,
    code: &str,
    label: &str,
    run_id: &str,
    scope: CellsScope,
    host_elsewhere: Option<String>,
) -> El {
    let t = tok(cx);
    let dark = dark_theme();

    let live = s.session.cells.live_terms.get(run_id);
    let focused = live.is_some_and(|l| l.focused);
    let full_height = live.is_some_and(|l| l.full_height);
    let show_keys = live.is_some_and(|l| l.show_keys);
    let ended = live.is_some_and(|l| l.ended);
    let alt_screen = live.is_some_and(|l| l.term.alt_screen());
    let app_cursor = live.is_some_and(|l| l.term.app_cursor());
    let osc_title = live.and_then(|l| l.term.title()).filter(|s| !s.trim().is_empty());
    let elsewhere = live
        .and_then(|l| l.elsewhere.clone())
        .or_else(|| host_elsewhere.clone());

    // Compute fitted initial columns from the card's laid-out width (matches `estimateCellCols`).
    let card_width = cx
        .layout_size(&format!("{cell_key}-cell-card"))
        .map(|[w, _]| w)
        .unwrap_or(0.0);
    let cols_hint = estimate_cell_cols(card_width);
    let rows_hint = CELL_ROWS;

    let (cur_rows, cur_cols) = live
        .map(|l| l.term.size())
        .unwrap_or((CELL_MIN_ROWS, cols_hint));
    let vis_rows = live
        .map(|l| l.visible_rows.clamp(CELL_MIN_ROWS, CELL_ROWS))
        .unwrap_or(CELL_MIN_ROWS);

    let term_key = format!("cell-term-grid:{cell_key}:{run_id}");
    let mount_key = format!("cell-live-term:{cell_key}:{run_id}");

    // ---- Soot header row (`$ <first command line>` + OSC title + TUI badge + Keys/Expand toggles) ----
    let first_line = first_non_blank_line(code);
    let mut top_bar = row()
        .key(format!("{mount_key}-hdr"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .px(8.0)
        .py(4.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], dark.border_subtle.alpha(0.65))
        .child(icons::terminal(11.5, dark.fg_tertiary))
        .child(
            text(format!("$ {first_line}"))
                .font(text_px(11.5, 16.0, weight::NORMAL).family(font::MONO))
                .color(dark.fg_secondary)
                .truncate()
                .min_w(0.0),
        );

    if let Some(title) = &osc_title {
        if title != first_line {
            top_bar = top_bar
                .child(
                    text("·")
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(dark.fg_tertiary.alpha(0.6))
                        .shrink_by(0.0),
                )
                .child(
                    text(title.clone())
                        .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                        .color(dark.fg_tertiary)
                        .truncate()
                        .min_w(0.0),
                );
        }
    }

    if alt_screen {
        top_bar = top_bar.child(
            text("TUI")
                .font(text_px(9.5, 13.0, weight::SEMIBOLD).family(font::MONO))
                .color(t.fg_accent)
                .px(5.0)
                .py(1.0)
                .radius(radius::SM)
                .fill(t.fg_accent.alpha(0.16))
                .shrink_by(0.0),
        );
    }

    top_bar = top_bar.child(spacer());

    if elsewhere.is_none() {
        // Quick-key bar toggle (`CELL_KEYS`).
        let rid_keys = run_id.to_string();
        let tk_keys = term_key.clone();
        top_bar = top_bar.child(
            button_with(
                cx,
                icons::keyboard(
                    12.0,
                    if show_keys {
                        t.fg_accent
                    } else {
                        dark.fg_tertiary
                    },
                ),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{mount_key}-keys-btn"))
                    .a11y_label(if show_keys {
                        "Hide terminal quick keys"
                    } else {
                        "Show terminal quick keys"
                    }),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(lt) = s.session.cells.live_terms.get_mut(&rid_keys) {
                    lt.show_keys = !lt.show_keys;
                }
                tx.focus(tk_keys.clone(), false);
            }),
        );

        // Full-height TUI toggle (inline <=60vh vs expanded 72vh).
        let rid_fh = run_id.to_string();
        let tk_fh = term_key.clone();
        top_bar = top_bar.child(
            button_with(
                cx,
                if full_height {
                    icons::minimize_2(11.5, t.fg_accent)
                } else {
                    icons::maximize_2(11.5, dark.fg_tertiary)
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{mount_key}-height-btn"))
                    .a11y_label(if full_height {
                        "Compact terminal height"
                    } else {
                        "Expand terminal height"
                    }),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(lt) = s.session.cells.live_terms.get_mut(&rid_fh) {
                    lt.full_height = !lt.full_height;
                }
                tx.focus(tk_fh.clone(), false);
            }),
        );
    }

    // Clicking the top bar focuses the terminal grid so users can immediately type.
    let tk_focus_hdr = term_key.clone();
    top_bar = top_bar
        .cursor(Cursor::Pointer)
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            tx.focus(tk_focus_hdr.clone(), false);
        });

    // ---- Terminal Grid Body (SEAM T `crate::term::term_view`) ----
    let win_h = cx.window_height().max(480.0);
    let inline_max_h = (win_h * 0.60).clamp(220.0, 620.0);
    let expanded_h = (win_h * 0.72).clamp(320.0, 820.0);

    let term_body = if let Some(where_host) = &elsewhere {
        row()
            .key(format!("{mount_key}-elsewhere"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_center()
            .px(12.0)
            .py(24.0)
            .child(
                text(format!("live output on {where_host}"))
                    .font(text_px(12.0, 16.0, weight::NORMAL).family(font::MONO))
                    .color(dark.fg_tertiary),
            )
    } else {
        let opts = TermViewOpts {
            key: term_key.clone(),
            focused,
            min_rows: if full_height { CELL_ROWS } else { vis_rows },
            max_rows: if full_height { None } else { Some(CELL_ROWS) },
            fill: full_height,
            font_size: 12.0,
        };
        let rid_input = run_id.to_string();
        let grid_el = if let Some(lt) = live {
            lt.term.with_term(|term| {
                term_view(term, &opts, cx, move |s: &mut State, inp: TermInput, tx: &mut Tx| {
                    handle_input(s, &rid_input, inp, tx);
                })
            })
        } else {
            let placeholder = Term::new(vis_rows, cols_hint);
            term_view(
                &placeholder,
                &opts,
                cx,
                move |s: &mut State, inp: TermInput, tx: &mut Tx| {
                    handle_input(s, &rid_input, inp, tx);
                },
            )
        };

        let mut wrap = col()
            .key(format!("{mount_key}-grid-wrap"))
            .w_full()
            .min_w(0.0)
            .px(4.0)
            .py(4.0)
            .child(grid_el);
        wrap = if full_height {
            wrap.h(expanded_h)
        } else {
            wrap.max_h(inline_max_h)
        };
        wrap
    };

    // ---- Soot Terminal Box (accent focus ring matching `ring-1 ring-fg-accent`) ----
    let ring_color = if focused || !ended {
        t.fg_accent
    } else {
        dark.border_subtle
    };

    let mut box_el = col()
        .key(format!("{mount_key}-box"))
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .padding(2.0)
        .border(1.0, ring_color)
        .fill(dark.bg_page)
        .clip_rounded(radius::MD)
        .child(top_bar)
        .child(term_body);

    // Optional `CELL_KEYS` quick-key bar (`↑`, `↓`, `⏎`, `Esc`, `Tab`, `^C`).
    if show_keys && elsewhere.is_none() && !ended {
        let mut keys_row = row()
            .key(format!("{mount_key}-quick-keys"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(4.0)
            .px(6.0)
            .py(4.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], dark.border_subtle.alpha(0.65));

        for (idx, &(key_lbl, seq_fn)) in CELL_KEYS.iter().enumerate() {
            let bytes = seq_fn(app_cursor).to_vec();
            let rid_k = run_id.to_string();
            let tk_k = term_key.clone();
            keys_row = keys_row.child(
                row()
                    .key(format!("{mount_key}-qkey-{idx}"))
                    .items_center()
                    .justify_center()
                    .px(8.0)
                    .py(3.0)
                    .radius(radius::SM)
                    .border(1.0, dark.border_subtle)
                    .fill(dark.bg_layer_2)
                    .hover_fill(dark.bg_layer_1)
                    .cursor(Cursor::Pointer)
                    .child(
                        text(key_lbl)
                            .font(text_px(11.0, 14.0, weight::MEDIUM).family(font::MONO))
                            .color(dark.fg_primary),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        store::send_pty_bytes(s, rid_k.clone(), &bytes);
                        tx.focus(tk_k.clone(), false);
                    }),
            );
        }
        box_el = box_el.child(keys_row);
    }

    // ---- Hint & Status Strip (`Cell.tsx` + `TerminalViewer.tsx::statusLine`) ----
    let hint_text = if let Some(where_host) = &elsewhere {
        format!("live output on {where_host}")
    } else if ended {
        "process exited — loading output…".to_string()
    } else {
        "the terminal is live — type or use arrows".to_string()
    };

    let mut status_parts: Vec<String> = Vec::new();
    if !label.is_empty() {
        status_parts.push(label.to_string());
    }
    if elsewhere.is_none() {
        status_parts.push(format!("{cur_cols}×{cur_rows}"));
    }
    if let Some(ex) = live.and_then(|l| l.exit.as_ref()) {
        status_parts.push(exit_text(ex));
    }
    let status_line = status_parts.join(" · ");

    let mut footer = row()
        .key(format!("{mount_key}-hint-row"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(2.0)
        .child(
            text(hint_text)
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(if ended { t.fg_tertiary } else { t.fg_accent })
                .truncate()
                .min_w(0.0),
        );

    if !status_line.is_empty() {
        footer = footer.child(spacer()).child(
            text(status_line)
                .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );
    }

    // ---- Mount / Unmount / Focus-Within Wiring ----
    let ck_mount = cell_key.to_string();
    let rid_mount = run_id.to_string();
    let scope_mount = scope;
    let host_mount = host_elsewhere;
    let tk_mount = term_key;
    let rid_unmount = run_id.to_string();
    let rid_focus = run_id.to_string();

    col()
        .key(mount_key)
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(6.0)
        .gap(4.0)
        .on_mount(move |s: &mut State, tx: &mut Tx| {
            let is_local = host_mount.is_none();
            attach(
                s,
                ck_mount.clone(),
                rid_mount.clone(),
                scope_mount.clone(),
                rows_hint,
                cols_hint,
                host_mount.clone(),
            );
            if is_local {
                tx.focus(tk_mount.clone(), false);
            }
        })
        .on_unmount(move |s: &mut State, _tx: &mut Tx| {
            detach(s, &rid_unmount);
        })
        .on_focus_within_change(move |s: &mut State, within: bool, _tx: &mut Tx| {
            if let Some(lt) = s.session.cells.live_terms.get_mut(&rid_focus) {
                lt.focused = within;
            }
        })
        .child(box_el)
        .child(footer)
}
