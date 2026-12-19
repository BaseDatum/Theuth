//! Runnable code cells subsystem (`CellsState`, `CellFence`, `ResultCard`, `KernelStrip`, `RunbookBar`).
//! Lane: `session-cells`. React source: `crates/desktop/ui/src/components/cells/*`.
//!
//! Decoupling invariant: nothing in `rune-ui/src/session/cells/` imports `trellis` or `crate::panes`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{Cx, El, TextEdit, Tx};

use crate::app::State;
use crate::wire::Event;

pub mod cell_fence;
pub mod kernel_strip;
pub mod live_terminal;
pub mod outputs;
pub mod runbook;
pub mod store;

/// Frozen public seam (`CONTRACT.md` + `s3-scenes`).
/// Do not rename or remove fields; `s3-scenes` constructs struct literals directly.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellRunState {
    pub run_id: String,
    pub lang: String,
    pub status: String,
    pub ansi_output: String,
    pub outputs: Vec<serde_json::Value>,
    pub duration_ms: Option<u64>,
}

/// Frozen public seam (`CONTRACT.md` + `s3-scenes`) extended with internal cell store state.
///
/// The first three fields (`runs`, `kernels`, `confirm_line`) are the frozen seam used by
/// `s3-scenes` fixtures and cross-lane callers. All additional fields default cleanly and stay
/// synchronized with `runs`/`kernels` on every RPC reply and `CellEvent`.
#[derive(Clone, Debug, Default)]
pub struct CellsState {
    /// Frozen seam: latest/active run summary keyed by cell key or run id.
    pub runs: BTreeMap<String, CellRunState>,
    /// Frozen seam: kernel status summary keyed by kernel/lang key (e.g. `"bash" -> "ready"`).
    pub kernels: BTreeMap<String, String>,
    /// Frozen seam: active inline `LineConfirm` target `(cell_key, 1_based_line)`.
    pub confirm_line: Option<(String, usize)>,

    // ---- Extended live store & UI state (all Default) ----
    /// Live engine slices keyed by `store::scope_key(&CellsScope)`.
    pub scopes: BTreeMap<String, store::ScopeSlice>,
    /// Cached `cell_run_get` + paged `cell_output` data keyed by `run_id`.
    pub run_outputs: BTreeMap<String, store::RunOutputCache>,
    /// Fetched binary/SVG output files (`cell_output_file`) keyed by `"{run_id}/{name}"`.
    pub output_files: BTreeMap<String, store::OutputFileCache>,
    /// Cached `cell_interpreters` results keyed by `"{cwd}|{engine}"`.
    pub interpreters: BTreeMap<String, store::InterpretersCache>,
    /// Live `CodeEditor` buffers keyed by cell key.
    pub editors: BTreeMap<String, TextEdit>,
    /// Baseline source code for each editor so we know when a cell was edited.
    pub editor_baselines: BTreeMap<String, String>,
    /// Single-line `input()` / `getpass()` prompt editors keyed by `run_id`.
    pub input_edits: BTreeMap<String, TextEdit>,
    /// Explicit edited source text keyed by cell key (chat cells before press).
    pub edited_code: BTreeMap<String, String>,
    /// Selected historical run id keyed by cell key (`HistoryMenu`).
    pub picked_run: BTreeMap<String, String>,
    /// Timestamp (ms) when `Stop` was pressed for a run (arms `Kill` after 5 s).
    pub stopped_at_ms: BTreeMap<String, u64>,
    /// Transient 1.5 s per-line run marks keyed by `"{cell_key}:{line}"`.
    pub line_marks: BTreeMap<String, store::LineMarkEntry>,
    /// Transient 5 s warning when a line-run is blocked by a disarmed `after:` gate.
    pub line_gate_warning: BTreeMap<String, store::GateWarningEntry>,
    /// Active inline `LineConfirm` prompt keyed by cell key.
    pub active_ask: BTreeMap<String, store::ActiveAsk>,
    /// Cells where the user checked "Don't ask again" for destructive line confirmation.
    pub skip_line_confirm: BTreeSet<String>,
    /// Cells currently showing the inline advisory `after:` ("Run anyway") prompt.
    pub advisory_confirm: BTreeSet<String>,
    /// Persistent disclosure toggles (fold, `#|` raw header, hide output, JSON tree nodes,
    /// long-stream reveal, expanded output height, runbook `why?`, multi-kernel collapse).
    pub disclosures: BTreeMap<String, bool>,
    /// Selected traceback frame index keyed by traceback key.
    pub selected_tb_frame: BTreeMap<String, usize>,
    /// Copy-button checkmark expiry timestamp (ms) keyed by control key.
    pub copied_until_ms: BTreeMap<String, u64>,
    /// Runs already sent to the agent via `cell_ask`.
    pub asked_runs: BTreeSet<String>,
    /// Session reply -> note document id cache (`cell_reply_note_get` / `set`).
    pub reply_notes: BTreeMap<String, String>,
    /// Last Runbook bar error keyed by `session_id`.
    pub runbook_error: BTreeMap<String, String>,
    /// Last per-cell inline error keyed by `cell_key`.
    pub cell_errors: BTreeMap<String, String>,
    /// Fences currently running `cell_promote`.
    pub promoting: BTreeSet<String>,
    /// Selected interpreter override keyed by `"{session_id}:{lang}"`.
    pub interpreter_override: BTreeMap<String, String>,
    /// Live interactive PTY sessions keyed by `run_id` (`live_terminal.rs`).
    pub live_terms: BTreeMap<String, live_terminal::LiveCellTerm>,
    /// Collected console error lines from inline `text/html` web views, keyed by output key (capped at 20).
    pub html_errors: BTreeMap<String, Vec<String>>,
    /// Last polled whole-second clock tick for active running timers.
    pub live_tick_sec: u64,
    /// Last polled Kill-arming state count to avoid redundant repaints.
    pub armed_kill_count: usize,
}

impl CellsState {
    /// Read a boolean disclosure toggle with a fallback default.
    pub fn disclosed(&self, key: &str, default: bool) -> bool {
        self.disclosures.get(key).copied().unwrap_or(default)
    }

    /// Flip a boolean disclosure toggle.
    pub fn toggle_disclosure(&mut self, key: impl Into<String>, default: bool) -> bool {
        let k = key.into();
        let next = !self.disclosures.get(&k).copied().unwrap_or(default);
        self.disclosures.insert(k, next);
        next
    }

    /// Set a disclosure toggle explicitly.
    pub fn set_disclosure(&mut self, key: impl Into<String>, open: bool) {
        self.disclosures.insert(key.into(), open);
    }

    /// Record that a copy button was triggered (shows check icon for 2 seconds).
    pub fn mark_copied(&mut self, key: impl Into<String>) {
        let now = crate::composer_meta::money::now_ms();
        self.copied_until_ms.insert(key.into(), now.saturating_add(2_000));
    }

    /// Whether a copy button is currently within its 2-second checkmark window.
    pub fn is_copied(&self, key: &str) -> bool {
        let now = crate::composer_meta::money::now_ms();
        self.copied_until_ms
            .get(key)
            .is_some_and(|&until| until > now)
    }

    /// Ensure an editable `TextEdit` exists for `cell_key`, initialized to `initial_code` if new
    /// or if the underlying baseline changed without user edits.
    pub fn editor_mut(&mut self, cell_key: &str, initial_code: &str) -> &mut TextEdit {
        let baseline_changed = self
            .editor_baselines
            .get(cell_key)
            .is_none_or(|b| b != initial_code);
        let has_user_edit = self.edited_code.contains_key(cell_key);
        if baseline_changed && !has_user_edit {
            self.editor_baselines
                .insert(cell_key.to_string(), initial_code.to_string());
            self.editors
                .insert(cell_key.to_string(), TextEdit::new(initial_code));
        }
        self.editors
            .entry(cell_key.to_string())
            .or_insert_with(|| TextEdit::new(initial_code))
    }

    /// Ensure an `InputLine` editor exists for `run_id`.
    pub fn input_edit_mut(&mut self, run_id: &str) -> &mut TextEdit {
        self.input_edits
            .entry(run_id.to_string())
            .or_default()
    }

    /// Cheap content-sensitive signature of all visible/interactive cell state for `rune::memo`.
    pub fn sig(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.runs.len().hash(&mut h);
        for (k, r) in &self.runs {
            k.hash(&mut h);
            r.run_id.hash(&mut h);
            r.status.hash(&mut h);
            r.ansi_output.len().hash(&mut h);
            r.outputs.len().hash(&mut h);
            r.duration_ms.hash(&mut h);
        }
        self.kernels.hash(&mut h);
        self.confirm_line.hash(&mut h);
        self.scopes.len().hash(&mut h);
        for (k, sc) in &self.scopes {
            k.hash(&mut h);
            sc.live_runs.len().hash(&mut h);
            for (rid, r) in &sc.live_runs {
                rid.hash(&mut h);
                std::mem::discriminant(&r.state).hash(&mut h);
            }
            sc.states.len().hash(&mut h);
            sc.history.len().hash(&mut h);
            sc.kernels.len().hash(&mut h);
        }
        self.run_outputs.len().hash(&mut h);
        for (k, ro) in &self.run_outputs {
            k.hash(&mut h);
            ro.full_text.as_deref().map(str::len).hash(&mut h);
            ro.full_total_bytes.hash(&mut h);
            ro.loading.hash(&mut h);
            ro.error.as_deref().hash(&mut h);
        }
        self.output_files.len().hash(&mut h);
        self.disclosures.hash(&mut h);
        self.html_errors.len().hash(&mut h);
        for (k, errs) in &self.html_errors {
            k.hash(&mut h);
            errs.len().hash(&mut h);
        }
        self.live_terms.len().hash(&mut h);
        for (k, lt) in &self.live_terms {
            k.hash(&mut h);
            lt.term.with_term(crate::term::Term::generation).hash(&mut h);
            lt.focused.hash(&mut h);
            lt.visible_rows.hash(&mut h);
            lt.full_height.hash(&mut h);
            lt.show_keys.hash(&mut h);
            lt.alt_screen_seen.hash(&mut h);
            lt.received_reset.hash(&mut h);
            lt.ended.hash(&mut h);
            lt.elsewhere.as_deref().hash(&mut h);
        }
        self.editors.len().hash(&mut h);
        for (k, ed) in &self.editors {
            k.hash(&mut h);
            ed.text.len().hash(&mut h);
            ed.anchor.hash(&mut h);
            ed.focus.hash(&mut h);
            ed.focused.hash(&mut h);
        }
        self.input_edits.len().hash(&mut h);
        for (k, ed) in &self.input_edits {
            k.hash(&mut h);
            ed.text.len().hash(&mut h);
            ed.anchor.hash(&mut h);
            ed.focus.hash(&mut h);
            ed.focused.hash(&mut h);
        }
        self.edited_code.len().hash(&mut h);
        self.picked_run.hash(&mut h);
        self.stopped_at_ms.len().hash(&mut h);
        self.line_marks.len().hash(&mut h);
        self.line_gate_warning.len().hash(&mut h);
        self.active_ask.len().hash(&mut h);
        self.advisory_confirm.len().hash(&mut h);
        self.selected_tb_frame.hash(&mut h);
        self.copied_until_ms.len().hash(&mut h);
        self.asked_runs.len().hash(&mut h);
        self.cell_errors.hash(&mut h);
        self.promoting.len().hash(&mut h);
        self.runbook_error.hash(&mut h);
        self.interpreter_override.hash(&mut h);
        self.live_tick_sec.hash(&mut h);
        self.armed_kill_count.hash(&mut h);
        h.finish()
    }
}

/// Kick off initial live-cell hydration (`CellLive`) once the RPC transport is ready.
pub fn start(s: &mut State) {
    store::start(s);
}

/// Handle incoming `subscribe_events` notifications for cells and document cell-latest updates.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    store::on_event(s, ev, tx);
}

/// Advance live execution timers, 5 s Kill arming, debounced PTY resizes, and transient feedback banners.
/// Returns `true` ONLY when visible state actually changed.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let now_ms = crate::composer_meta::money::now_ms();
    let mut changed = live_terminal::poll_resizes(s, now_ms, tx);
    let cells = &mut s.session.cells;

    // 1. Prune expired copy checkmarks (2s window).
    let before_copied = cells.copied_until_ms.len();
    cells.copied_until_ms.retain(|_, &mut until| until > now_ms);
    if cells.copied_until_ms.len() != before_copied {
        changed = true;
    }

    // 2. Prune expired line-run marks (1.5s window).
    let before_marks = cells.line_marks.len();
    cells.line_marks.retain(|_, entry| entry.until_ms > now_ms);
    if cells.line_marks.len() != before_marks {
        changed = true;
    }

    // 3. Prune expired line-run gate warnings (5s window).
    let before_warns = cells.line_gate_warning.len();
    cells
        .line_gate_warning
        .retain(|_, entry| entry.until_ms > now_ms);
    if cells.line_gate_warning.len() != before_warns {
        changed = true;
    }

    // 4. Track 5s Stop -> Kill arming transitions.
    let armed_kills = cells
        .stopped_at_ms
        .values()
        .filter(|&&ts| now_ms.saturating_sub(ts) >= 5_000)
        .count();
    if armed_kills != cells.armed_kill_count {
        cells.armed_kill_count = armed_kills;
        changed = true;
    }

    // 5. Tick live elapsed clock once per whole second ONLY while at least one run is active.
    let has_running = cells.runs.values().any(|r| {
        matches!(
            r.status.as_str(),
            "running" | "Running" | "queued" | "Queued"
        )
    }) || cells.scopes.values().any(|scope| {
        scope.live_runs.values().any(|r| {
            matches!(
                r.state,
                crate::wire::types::CellsRunState::Running
                    | crate::wire::types::CellsRunState::Queued
            )
        })
    });

    if has_running {
        let sec = now_ms / 1_000;
        if sec != cells.live_tick_sec {
            cells.live_tick_sec = sec;
            changed = true;
        }
    }

    changed
}

/// Frozen seam: render a code fence (either a runnable `Cell` or a plain `Snippet`) inside a
/// session transcript message.
pub fn view_fence(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    lang: &str,
    code: &str,
    session_id: &str,
) -> El {
    cell_fence::view(s, cx, key, lang, code, session_id)
}
