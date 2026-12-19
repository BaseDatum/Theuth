//! Live Typst source editor and diagnostic error bar (`gaps-typst-editor`).
//!
//! Faithful Rust/Rune port of `crates/desktop/ui/src/components/typst/{TypstEditor.tsx,
//! TypstDocPane.tsx (ErrorBar), typst-lang.ts}` and `crates/desktop/ui/src/lib/codemirror-theme.ts`.
//!
//! Features:
//! - Typst syntax highlighting via `rune-highlights` (`"typst"` incremental lexer) mapped to
//!   theuth's exact `Tok` palette (`codemirror-theme.ts` + `typst-lang.ts`), cached by
//!   `TextEdit` content revision (never re-highlighted per frame).
//! - Inline diagnostics: analytic SDF wavy squiggles (`TextDecoration::underline(..).wavy()`),
//!   clickable severity gutter markers (`GutterMarker`) with native hover tooltips, and a
//!   diagnostic hover popover showing severity, `line:col`, message, and compiler hints.
//! - Context-aware completion popup backed by [`TypstDoc::completions`], cached by
//!   `(doc.version(), cursor)`, with `Ctrl+Space` manual trigger, auto-trigger after `#`, `.`,
//!   `@`, `<`, `$`, keyboard navigation (`Up`/`Down`/`Enter`/`Tab`/`Escape`), and click-to-accept.
//! - Docked Find bar (`Cmd/Ctrl+F`, `Cmd/Ctrl+G` / `F3`, `Shift+Cmd/Ctrl+G` / `Shift+F3`,
//!   `Escape`) with cached match highlights (`TextHighlight`), match counter (`i / N`),
//!   case-sensitivity toggle (`Aa`), and Prev/Next jump buttons.
//! - `Cmd/Ctrl+S` save, `Cmd/Ctrl+Z` / `Shift+Cmd/Ctrl+Z` / `Ctrl+Y` undo/redo, `Tab`/`Shift+Tab`
//!   indent/outdent, auto-indent on `Enter`, matching-bracket highlights, and optional auto-close
//!   pairs.
//! - Bidirectional cursor sync: emits [`EditorAction::Cursor`] and [`EditorAction::PreviewSync`]
//!   using [`TypstDoc::jump_from_cursor`], and accepts one-shot [`JumpTarget`] jumps (from preview
//!   clicks or error bar clicks) with smooth scroll-to-line and focus restoration.
//! - Standalone [`typst_error_bar`] helper porting `ErrorBar` from `TypstDocPane.tsx`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::{
    ClipboardContent, Color, Cursor, Cx, El, InputPress, Key, KeyEvent, ScrollPos, ScrollSpec,
    TextDecoration, TextEdit, TextHighlight, TextStyle, Tx, col, el, row, text, text_input,
};
use rune_kit::code_editor::{
    CodeEditor, CodeLayoutHandle, GutterMarker, IndentStyle, MarkerEvent, MarkerTone, SourceAnchor,
    auto_indent_enter, indent_selection, outdent_selection,
};
use rune_kit::syntax::{Syntax, SyntaxTheme};

use crate::icons;
use crate::theme::{Tok, font, text_px, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit;
use crate::typst_doc::{
    CompileStatus, Completion, CompletionKind, DiagSeverity, TypstDiag, TypstDoc, byte_to_line_col,
    line_col_to_byte, snap_char_boundary,
};

/// Default editor font size in logical points (`codemirror-theme.ts`: `fontSize: "13px"`).
pub const DEFAULT_FONT_SIZE: f32 = 13.0;
/// Default editor line height in logical points (`codemirror-theme.ts`: `lineHeight: "1.6"`).
pub const DEFAULT_LINE_HEIGHT: f32 = 20.8;
/// Horizontal padding inside the editor pane (`codemirror-theme.ts`: `padding: "10px 12px"`).
const EDITOR_PAD_X: f32 = 12.0;
/// Vertical padding inside the editor pane (`codemirror-theme.ts`: `padding: "10px 12px"`).
const EDITOR_PAD_Y: f32 = 10.0;
/// Cap total stored find matches so pathological 1-char queries on huge docs stay instant.
const MAX_FIND_MATCHES: usize = 5_000;
/// Cap painted `TextHighlight` boxes per frame while keeping exact total match count.
const MAX_FIND_HIGHLIGHTS: usize = 500;
/// Maximum completion rows shown in the popup at once.
const MAX_COMPLETION_ITEMS: usize = 24;

// ---------------------------------------------------------------------------
// Public Seam Types
// ---------------------------------------------------------------------------

/// One-shot cursor jump request passed via [`EditorOpts::jump_to`], mirroring React's
/// `goTo?: { line: number; col: number; seq: number } | null`.
///
/// Increment `seq` whenever issuing a new jump (even to the same byte offset).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JumpTarget {
    /// Monotonic jump sequence number; processed once per distinct value.
    pub seq: u64,
    /// Target UTF-8 byte offset in `doc.source()`.
    pub offset: usize,
}

impl JumpTarget {
    /// Create a jump target directly at UTF-8 byte `offset`.
    pub const fn byte(seq: u64, offset: usize) -> Self {
        Self { seq, offset }
    }

    /// Create a jump target from 1-based `(line, col)` in `source` (matching `TypstEditor.tsx`).
    pub fn line_col(seq: u64, source: &str, line: usize, col: usize) -> Self {
        Self {
            seq,
            offset: line_col_to_byte(source, line, col),
        }
    }
}

/// Configuration for [`typst_editor`] and [`typst_editor_with_state`].
#[derive(Clone, Debug, PartialEq)]
pub struct EditorOpts {
    /// Unique element key prefix so multiple Typst editors can coexist in the same window.
    pub key: String,
    /// Disables mutations while keeping selection, copy, find, and navigation enabled.
    pub read_only: bool,
    /// Show the line-number gutter (default `true`).
    pub line_numbers: bool,
    /// Soft-wrap long lines (default `true`, matching React `EditorView.lineWrapping`).
    pub wrap: bool,
    /// Indentation width in spaces when `use_tabs` is `false` (default `2`).
    pub tab_width: usize,
    /// Insert literal `\t` characters instead of spaces on `Tab` (default `false`).
    pub use_tabs: bool,
    /// Monospace font size in points (default `13.0`, matching `codemirror-theme.ts`).
    pub font_size: f32,
    /// Line height in points (default `20.8` = `13.0 * 1.6`).
    pub line_height: f32,
    /// Auto-close `()`, `[]`, `{}`, `""`, `''`, and backticks (default `true`).
    pub auto_close_pairs: bool,
    /// Render the compact bottom status strip (`Ln/Col`, `Page` sync pill, wrap, dirty/save).
    pub show_status_bar: bool,
    /// Render the collapsible diagnostic error bar directly under the editor (default `false` so
    /// split-pane callers can place [`typst_error_bar`] once across the full pane width).
    pub show_error_bar: bool,
    /// Optional fixed height in points. When `None`, the editor fills its parent flex container.
    pub height: Option<f32>,
    /// Optional one-shot jump request (e.g. from clicking a preview page or diagnostic row).
    pub jump_to: Option<JumpTarget>,
    /// Placeholder text shown when the document is empty.
    pub placeholder: String,
}

impl Default for EditorOpts {
    fn default() -> Self {
        Self {
            key: "typst-editor".to_string(),
            read_only: false,
            line_numbers: true,
            wrap: true,
            tab_width: 2,
            use_tabs: false,
            font_size: DEFAULT_FONT_SIZE,
            line_height: DEFAULT_LINE_HEIGHT,
            auto_close_pairs: true,
            show_status_bar: true,
            show_error_bar: false,
            height: None,
            jump_to: None,
            placeholder: "Write Typst source...".to_string(),
        }
    }
}

impl EditorOpts {
    /// Create default options scoped to `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            ..Self::default()
        }
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn line_numbers(mut self, line_numbers: bool) -> Self {
        self.line_numbers = line_numbers;
        self
    }

    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    pub fn tab_width(mut self, spaces: usize) -> Self {
        self.tab_width = spaces.max(1);
        self
    }

    pub fn use_tabs(mut self, use_tabs: bool) -> Self {
        self.use_tabs = use_tabs;
        self
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }

    pub fn line_height(mut self, lh: f32) -> Self {
        self.line_height = lh;
        self
    }

    pub fn auto_close_pairs(mut self, on: bool) -> Self {
        self.auto_close_pairs = on;
        self
    }

    pub fn show_status_bar(mut self, on: bool) -> Self {
        self.show_status_bar = on;
        self
    }

    pub fn show_error_bar(mut self, on: bool) -> Self {
        self.show_error_bar = on;
        self
    }

    pub fn height(mut self, height: Option<f32>) -> Self {
        self.height = height;
        self
    }

    pub fn jump_to(mut self, target: Option<JumpTarget>) -> Self {
        self.jump_to = target;
        self
    }

    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = text.into();
        self
    }

    fn indent_style(&self) -> IndentStyle {
        if self.use_tabs {
            IndentStyle::Tabs
        } else {
            IndentStyle::Spaces(self.tab_width.max(1))
        }
    }
}

/// Actions emitted by [`typst_editor`] / [`typst_editor_with_state`] to the host state.
#[derive(Clone, Debug, PartialEq)]
pub enum EditorAction {
    /// Minimal UTF-8 byte-range replacement to forward to [`TypstDoc::apply_edit`].
    Edit { range: Range<usize>, text: String },
    /// User pressed `Cmd/Ctrl+S` (or clicked the unsaved status pill) to save.
    Save,
    /// Caret moved to UTF-8 byte offset `usize` in the document source.
    Cursor(usize),
    /// Caret position mapped to preview coordinates via [`TypstDoc::jump_from_cursor`].
    PreviewSync {
        cursor: usize,
        page: usize,
        x_pt: f32,
        y_pt: f32,
    },
    /// User accepted a completion item. The corresponding [`EditorAction::Edit`] is emitted
    /// immediately before this notification so hosts that only handle `Edit` stay in sync.
    Complete(Completion),
}

// ---------------------------------------------------------------------------
// Persistent Editor State & Caches
// ---------------------------------------------------------------------------

/// Cached main-document diagnostic enriched with its clamped squiggle span and 1-based line/col.
#[derive(Clone, Debug)]
struct IndexedDiag {
    severity: DiagSeverity,
    message: String,
    hints: Vec<String>,
    /// Original diagnostic byte range (clamped to char boundaries).
    range: Range<usize>,
    /// Non-empty byte range guaranteed to draw a visible wavy squiggle.
    squiggle_range: Range<usize>,
    /// 1-based `(line, col)` at `range.start`.
    line: usize,
    col: usize,
}

/// Persistent UI state for one Typst editor instance.
///
/// Embed this inside your app `State` and call [`typst_editor_with_state`] for native OS IME,
/// drag-selection, multi-caret, and field context menus; or call the 4-arg [`typst_editor`] seam
/// directly (which manages an internal `TypstEditorState` per `opts.key` automatically).
pub struct TypstEditorState {
    /// Source editing buffer backing `CodeEditor`.
    pub edit: TextEdit,
    /// Search query buffer backing the docked Find bar (`Cmd/Ctrl+F`).
    pub find_query: TextEdit,
    /// Whether the Find bar is currently visible.
    pub find_open: bool,
    /// Case-sensitive search toggle in the Find bar.
    pub find_case_sensitive: bool,
    /// Active match index inside `cached_find_matches`.
    pub find_active: usize,
    /// Optional user override for soft-wrap toggled from the status bar.
    pub wrap_override: Option<bool>,
    /// Live layout / scroll-anchor handle shared with `CodeEditor`.
    pub layout: CodeLayoutHandle,
    /// Whether the completion popup is currently open.
    pub completion_open: bool,
    /// Highlighted row index inside `cached_completions`.
    pub completion_selected: usize,
    /// Caret byte offset when completions were last opened/refreshed.
    completion_cursor: usize,
    /// Hovered diagnostic index inside `cached_main_diags` (only updates when entering/leaving a
    /// diagnostic range, avoiding hover churn on clean text).
    hovered_diag_idx: Option<usize>,
    /// Latest measured scroll viewport `[width, height]` updated from `on_scroll_offset` without
    /// triggering view rebuilds.
    viewport_size: Rc<Cell<[f32; 2]>>,

    // Sync tracking against `TypstDoc`
    synced_doc_version: u64,
    synced_doc_len: usize,
    synced_doc_hash: u64,
    /// Snapshot of `edit.text` last emitted to `on_edit`, used to compute minimal diffs.
    last_emitted_text: String,
    /// Last reported caret byte offset.
    last_cursor: usize,
    /// Last processed `JumpTarget::seq`.
    last_jump_seq: u64,
    /// Pending one-shot jump `(seq, byte_offset)` awaiting layout pass to glide scroll + focus.
    pending_jump: Option<(u64, usize)>,

    // Diagnostic cache keyed by `(doc_version, diag_fingerprint, dark)`
    cached_diags_key: (u64, u64, bool),
    cached_main_diags: Vec<IndexedDiag>,
    cached_decorations: Vec<TextDecoration>,
    cached_markers: Vec<GutterMarker>,
    cached_error_count: usize,
    cached_warning_count: usize,

    // Find cache keyed by `(content_rev, query, case_sensitive, active_idx, dark)`
    cached_find_key: (u64, String, bool, usize, bool),
    cached_find_matches: Vec<Range<usize>>,
    cached_find_highlights: Vec<TextHighlight>,

    // Completion cache keyed by `(doc_version, text_rev, cursor)`
    cached_comp_key: (u64, u64, usize),
    cached_completions: Vec<Completion>,

    // Cursor -> preview sync cache keyed by `(doc_version, cursor)`
    cached_sync_key: (u64, usize),
    cached_sync: Option<(usize, f32, f32)>,
}

impl Default for TypstEditorState {
    fn default() -> Self {
        Self::new("")
    }
}

impl TypstEditorState {
    /// Create a fresh editor state initialized with `initial` source text.
    pub fn new(initial: &str) -> Self {
        let mut edit = TextEdit::new(initial);
        edit.set_return_inserts_newline(true);
        let mut find_query = TextEdit::new("");
        find_query.set_single_line(true);
        Self {
            edit,
            find_query,
            find_open: false,
            find_case_sensitive: false,
            find_active: 0,
            wrap_override: None,
            layout: CodeLayoutHandle::new(),
            completion_open: false,
            completion_selected: 0,
            completion_cursor: 0,
            hovered_diag_idx: None,
            viewport_size: Rc::new(Cell::new([640.0, 480.0])),
            synced_doc_version: u64::MAX,
            synced_doc_len: usize::MAX,
            synced_doc_hash: 0,
            last_emitted_text: initial.to_string(),
            last_cursor: 0,
            last_jump_seq: 0,
            pending_jump: None,
            cached_diags_key: (u64::MAX, 0, false),
            cached_main_diags: Vec::new(),
            cached_decorations: Vec::new(),
            cached_markers: Vec::new(),
            cached_error_count: 0,
            cached_warning_count: 0,
            cached_find_key: (u64::MAX, String::new(), false, usize::MAX, false),
            cached_find_matches: Vec::new(),
            cached_find_highlights: Vec::new(),
            cached_comp_key: (u64::MAX, u64::MAX, usize::MAX),
            cached_completions: Vec::new(),
            cached_sync_key: (u64::MAX, usize::MAX),
            cached_sync: None,
        }
    }

    /// Current caret UTF-8 byte offset in the editor buffer.
    pub fn cursor(&self) -> usize {
        snap_char_boundary(&self.edit.text, self.edit.focus)
    }

    /// Move caret to UTF-8 byte `offset`, smoothly scroll the viewport to center the line, and
    /// focus the editor input inside `code_key`.
    pub fn go_to(&mut self, offset: usize, scroll_key: &str, code_key: &str, tx: &mut Tx) {
        let clamped = snap_char_boundary(&self.edit.text, offset);
        self.edit.set_caret(clamped);
        self.last_cursor = clamped;
        self.completion_open = false;
        self.scroll_byte_into_view(clamped, scroll_key, tx);
        tx.focus_in(code_key, "input", false);
    }

    /// Move caret to 1-based `(line, col)` in the editor buffer, scroll into view, and focus.
    pub fn go_to_line_col(
        &mut self,
        line: usize,
        col: usize,
        scroll_key: &str,
        code_key: &str,
        tx: &mut Tx,
    ) {
        let offset = line_col_to_byte(&self.edit.text, line, col);
        self.go_to(offset, scroll_key, code_key, tx);
    }

    /// Open the docked Find bar, pre-filling any single-line selection, and focus the search input.
    pub fn open_find(&mut self, find_input_key: &str, tx: &mut Tx) {
        let sel = self.edit.selected();
        if !sel.is_empty() && !sel.contains('\n') && sel.len() <= 160 {
            self.find_query.replace_text(sel);
        }
        let qlen = self.find_query.text.len();
        self.find_query.set_selection(0, qlen);
        self.find_open = true;
        self.completion_open = false;
        self.recompute_find_matches_only();
        tx.focus_when_shown(find_input_key, false);
    }

    /// Close the Find bar and return keyboard focus to the editor input.
    pub fn close_find(&mut self, code_key: &str, tx: &mut Tx) {
        self.find_open = false;
        self.cached_find_highlights.clear();
        tx.focus_in(code_key, "input", false);
    }

    /// Open the completion popup at the current caret position using `doc.completions(cursor)`.
    pub fn trigger_completions(&mut self, doc: &TypstDoc) {
        let cursor = self.cursor();
        self.refresh_completions_from_doc(doc, cursor, true);
        if !self.cached_completions.is_empty() {
            self.completion_open = true;
            self.completion_selected = 0;
            self.completion_cursor = cursor;
        } else {
            self.completion_open = false;
        }
    }

    /// Dismiss the completion popup if open.
    pub fn dismiss_completions(&mut self) {
        self.completion_open = false;
    }

    /// Smoothly scroll `scroll_key` so `byte` sits roughly one-third down the viewport.
    fn scroll_byte_into_view(&self, byte: usize, scroll_key: &str, tx: &mut Tx) {
        let line0 = self.edit.line_of_byte(byte);
        let vp_h = self.viewport_size.get()[1].max(120.0);
        let target_offset = (vp_h * 0.30).clamp(24.0, 220.0);
        let anchor = SourceAnchor::at_line_col(line0, 0, target_offset);
        if self.layout.glide_to_anchor(tx, scroll_key, anchor).is_none() {
            let approx_y = (line0 as f32 * DEFAULT_LINE_HEIGHT - target_offset).max(0.0);
            tx.scroll_to_y(scroll_key, approx_y);
        }
    }

    /// Synchronize external `TypstDoc` changes (initial open, agent hot-reload, file reload) into
    /// `self.edit` without clobbering active user typing or undo history.
    fn sync_from_doc(&mut self, doc: &TypstDoc, opts: &EditorOpts) {
        let src = doc.source();
        let src_hash = hash_str(src);
        let doc_ver = doc.version();
        let doc_changed = doc_ver != self.synced_doc_version
            || src.len() != self.synced_doc_len
            || src_hash != self.synced_doc_hash;

        if doc_changed {
            self.synced_doc_version = doc_ver;
            self.synced_doc_len = src.len();
            self.synced_doc_hash = src_hash;

            if self.edit.text != src {
                let prev_focus = self.edit.focus;
                let was_focused = self.edit.focused;
                self.edit.replace_text(src);
                let clamped = snap_char_boundary(&self.edit.text, prev_focus);
                self.edit.set_caret(clamped);
                self.edit.focused = was_focused;
                self.last_emitted_text.clear();
                self.last_emitted_text.push_str(src);
                self.last_cursor = clamped;
                self.completion_open = false;
                self.hovered_diag_idx = None;
            } else if self.last_emitted_text != src {
                self.last_emitted_text.clear();
                self.last_emitted_text.push_str(src);
            }
        }

        // Apply one-shot `JumpTarget` if `seq` advanced.
        if let Some(jump) = opts.jump_to
            && jump.seq != 0
            && jump.seq != self.last_jump_seq
        {
            self.last_jump_seq = jump.seq;
            let clamped = snap_char_boundary(&self.edit.text, jump.offset);
            self.edit.set_caret(clamped);
            self.last_cursor = clamped;
            self.completion_open = false;
            self.pending_jump = Some((jump.seq, clamped));
        }
    }

    /// Refresh all derived caches (diagnostics, find highlights, completions, cursor preview sync)
    /// strictly when their version/input keys changed — zero work on steady frames.
    fn refresh_caches(&mut self, doc: &TypstDoc, t: &Tok, dark: bool) {
        let doc_ver = doc.version();

        // 1. Diagnostics -> wavy squiggles + gutter markers + hover lookup table.
        let diags = doc.diagnostics();
        let diag_fp = fingerprint_diagnostics(diags);
        let diag_key = (doc_ver, diag_fp, dark);
        if self.cached_diags_key != diag_key {
            self.cached_diags_key = diag_key;
            self.rebuild_diagnostic_caches(doc.source(), diags, t);
            // Clear stale hover index if diagnostics changed underneath.
            if self
                .hovered_diag_idx
                .is_some_and(|i| i >= self.cached_main_diags.len())
            {
                self.hovered_diag_idx = None;
            }
        }

        // 2. Find matches & highlights (only when Find bar is open and query non-empty).
        let text_rev = self.edit.content_revision();
        let query = self.find_query.text.as_str();
        if self.find_open && !query.is_empty() {
            let need_rebuild = self.cached_find_key.0 != text_rev
                || self.cached_find_key.1 != query
                || self.cached_find_key.2 != self.find_case_sensitive
                || self.cached_find_key.3 != self.find_active
                || self.cached_find_key.4 != dark;
            if need_rebuild {
                let query_owned = query.to_string();
                let matches_stale = self.cached_find_key.0 != text_rev
                    || self.cached_find_key.1 != query_owned
                    || self.cached_find_key.2 != self.find_case_sensitive;
                if matches_stale {
                    self.cached_find_matches =
                        find_matches(&self.edit.text, &query_owned, self.find_case_sensitive);
                    if self.cached_find_matches.is_empty() {
                        self.find_active = 0;
                    } else if self.find_active >= self.cached_find_matches.len() {
                        self.find_active = 0;
                    }
                }
                self.cached_find_highlights = build_find_highlights(
                    &self.cached_find_matches,
                    self.find_active,
                    t,
                );
                self.cached_find_key = (
                    text_rev,
                    query_owned,
                    self.find_case_sensitive,
                    self.find_active,
                    dark,
                );
            }
        } else if !self.cached_find_matches.is_empty() || !self.cached_find_highlights.is_empty() {
            self.cached_find_matches.clear();
            self.cached_find_highlights.clear();
            self.find_active = 0;
            self.cached_find_key = (text_rev, String::new(), self.find_case_sensitive, 0, dark);
        }

        // 3. Completions (only computed when completion popup is open and cursor/version changed).
        let cursor = self.cursor();
        if self.completion_open {
            self.refresh_completions_from_doc(doc, cursor, false);
            if self.cached_completions.is_empty() {
                self.completion_open = false;
            } else if self.completion_selected >= self.cached_completions.len() {
                self.completion_selected = 0;
            }
        }

        // 4. Cursor -> preview page coordinate lookup (cached by `(doc_version, cursor)`).
        let sync_key = (doc_ver, cursor);
        if self.cached_sync_key != sync_key {
            self.cached_sync_key = sync_key;
            self.cached_sync = doc.jump_from_cursor(cursor);
        }
    }

    fn recompute_find_matches_only(&mut self) {
        let q = self.find_query.text.clone();
        if q.is_empty() {
            self.cached_find_matches.clear();
            self.find_active = 0;
        } else {
            self.cached_find_matches =
                find_matches(&self.edit.text, &q, self.find_case_sensitive);
            if self.cached_find_matches.is_empty() {
                self.find_active = 0;
            } else {
                // Pick the first match at or after the current caret.
                let caret = self.cursor();
                self.find_active = self
                    .cached_find_matches
                    .iter()
                    .position(|r| r.start >= caret)
                    .unwrap_or(0);
            }
        }
        // Invalidate highlight key so next frame paints updated highlights.
        self.cached_find_key.0 = u64::MAX;
    }

    fn step_find_match(&mut self, forward: bool, scroll_key: &str, tx: &mut Tx) -> Option<usize> {
        // Ensure matches are current with the latest query/text before stepping.
        let q = self.find_query.text.clone();
        if q.is_empty() {
            self.cached_find_matches.clear();
            self.find_active = 0;
            return None;
        }
        let text_rev = self.edit.content_revision();
        if self.cached_find_key.0 != text_rev
            || self.cached_find_key.1 != q
            || self.cached_find_key.2 != self.find_case_sensitive
        {
            self.cached_find_matches =
                find_matches(&self.edit.text, &q, self.find_case_sensitive);
            self.cached_find_key.0 = u64::MAX;
        }
        let len = self.cached_find_matches.len();
        if len == 0 {
            self.find_active = 0;
            return None;
        }
        self.find_active = if forward {
            (self.find_active + 1) % len
        } else {
            (self.find_active + len - 1) % len
        };
        let range = self.cached_find_matches[self.find_active].clone();
        self.edit.set_selection(range.start, range.end);
        self.last_cursor = range.end;
        self.cached_find_key.3 = usize::MAX;
        self.scroll_byte_into_view(range.start, scroll_key, tx);
        Some(range.end)
    }

    fn refresh_completions_from_doc(&mut self, doc: &TypstDoc, cursor: usize, force: bool) {
        let key = (doc.version(), self.edit.content_revision(), cursor);
        if !force && self.cached_comp_key == key {
            return;
        }
        self.cached_comp_key = key;
        let mut items = if self.edit.text == doc.source() {
            doc.completions(cursor)
        } else {
            crate::typst_doc::complete::completions_at(&self.edit.text, cursor)
        };
        items.truncate(MAX_COMPLETION_ITEMS);
        self.cached_completions = items;
    }

    fn refresh_completions_from_buffer(&mut self, cursor: usize) {
        let mut items = crate::typst_doc::complete::completions_at(&self.edit.text, cursor);
        items.truncate(MAX_COMPLETION_ITEMS);
        self.cached_completions = items;
        self.cached_comp_key = (self.synced_doc_version, self.edit.content_revision(), cursor);
    }

    fn rebuild_diagnostic_caches(&mut self, source: &str, diags: &[TypstDiag], t: &Tok) {
        self.cached_main_diags.clear();
        self.cached_decorations.clear();
        self.cached_markers.clear();
        self.cached_error_count = 0;
        self.cached_warning_count = 0;

        for diag in diags {
            match diag.severity {
                DiagSeverity::Error => self.cached_error_count += 1,
                DiagSeverity::Warning => self.cached_warning_count += 1,
            }
            // Only underline and mark diagnostics belonging to the main document (matching
            // React `TypstEditor.tsx` `toDiagnostics`). External-file diagnostics appear in
            // `typst_error_bar`.
            if !diag.file.is_empty() {
                continue;
            }
            let clamped_start = snap_char_boundary(source, diag.range.start);
            let clamped_end = snap_char_boundary(source, diag.range.end.max(clamped_start));
            let squiggle_range = diagnostic_squiggle_range(source, clamped_start..clamped_end);
            let (line, col) = byte_to_line_col(source, clamped_start);
            let line0 = line.saturating_sub(1);
            let idx = self.cached_main_diags.len();

            let color = severity_color(diag.severity, t);
            if !squiggle_range.is_empty() {
                self.cached_decorations.push(
                    TextDecoration::underline(squiggle_range.clone())
                        .wavy()
                        .color(color)
                        .thickness(1.3)
                        .offset(1.5),
                );
            }

            let (glyph, tone, priority, sev_name) = match diag.severity {
                DiagSeverity::Error => (
                    &icons::raw::CIRCLE_ALERT,
                    MarkerTone::Danger,
                    20,
                    "Error",
                ),
                DiagSeverity::Warning => (
                    &icons::raw::TRIANGLE_ALERT,
                    MarkerTone::Warning,
                    10,
                    "Warning",
                ),
            };
            let help_text = if let Some(first_hint) = diag.hints.first() {
                format!("{}: {} (hint: {})", sev_name, diag.message, first_hint)
            } else {
                format!("{}: {}", sev_name, diag.message)
            };
            self.cached_markers.push(
                GutterMarker::new(format!("diag-{idx}"), line0, glyph)
                    .tone(tone)
                    .color(color)
                    .priority(priority)
                    .label(format!("{sev_name} on line {line}"))
                    .help(help_text),
            );

            self.cached_main_diags.push(IndexedDiag {
                severity: diag.severity,
                message: diag.message.clone(),
                hints: diag.hints.clone(),
                range: clamped_start..clamped_end,
                squiggle_range,
                line,
                col,
            });
        }
    }

    /// Find the highest-priority diagnostic covering `byte` (errors preferred over warnings).
    fn diagnostic_index_at(&self, byte: usize) -> Option<usize> {
        let mut best: Option<(usize, u8)> = None;
        for (idx, d) in self.cached_main_diags.iter().enumerate() {
            let covers = if d.squiggle_range.is_empty() {
                byte == d.range.start
            } else {
                byte >= d.squiggle_range.start && byte <= d.squiggle_range.end
            };
            if covers {
                let rank = match d.severity {
                    DiagSeverity::Error => 2,
                    DiagSeverity::Warning => 1,
                };
                if best.is_none_or(|(_, r)| rank > r) {
                    best = Some((idx, rank));
                }
            }
        }
        best.map(|(i, _)| i)
    }

    /// Compute pending `Edit` / `Cursor` / `PreviewSync` actions without invoking caller callbacks
    /// while `self` (or `LOCAL_EDITORS`) is mutably borrowed.
    fn take_edit_and_cursor(
        &mut self,
        allow_auto_complete: bool,
        read_only: bool,
    ) -> PendingEmit {
        let mut emit = PendingEmit::default();
        let text_changed = self.edit.text != self.last_emitted_text;
        if text_changed {
            if let Some((range, inserted)) =
                compute_minimal_edit(&self.last_emitted_text, &self.edit.text)
            {
                self.last_emitted_text.clear();
                self.last_emitted_text.push_str(&self.edit.text);
                emit.edit = Some((range, inserted));
            } else {
                self.last_emitted_text.clear();
                self.last_emitted_text.push_str(&self.edit.text);
            }
            if !read_only && allow_auto_complete {
                let cursor = self.cursor();
                if should_auto_complete(&self.edit.text, cursor) {
                    self.refresh_completions_from_buffer(cursor);
                    if !self.cached_completions.is_empty() {
                        self.completion_open = true;
                        self.completion_selected = 0;
                        self.completion_cursor = cursor;
                    } else {
                        self.completion_open = false;
                    }
                } else {
                    self.completion_open = false;
                }
            }
        }

        let cursor = self.cursor();
        if cursor != self.last_cursor || text_changed {
            self.last_cursor = cursor;
            emit.cursor = Some(cursor);
            if let Some(sync) = self.cached_sync
                && self.cached_sync_key.1 == cursor
            {
                emit.preview_sync = Some(sync);
            }
        }
        emit
    }

    /// Apply completion item at `index` into `self.edit` and return the actions to emit outside
    /// any state borrow.
    fn accept_completion_at(&mut self, index: usize, read_only: bool) -> Option<PendingEmit> {
        if read_only {
            self.completion_open = false;
            return None;
        }
        let item = self.cached_completions.get(index).cloned()?;
        let start = snap_char_boundary(&self.edit.text, item.replace_range.start);
        let end = snap_char_boundary(&self.edit.text, item.replace_range.end.max(start));
        let applied = item.apply.clone();
        self.edit.undo_group(|e| {
            e.set_selection(start, end);
            e.insert_user(&applied);
        });
        let new_caret = snap_char_boundary(&self.edit.text, start + applied.len());
        self.edit.set_caret(new_caret);
        self.completion_open = false;
        self.completion_selected = 0;

        self.last_emitted_text.clear();
        self.last_emitted_text.push_str(&self.edit.text);
        self.last_cursor = new_caret;

        Some(PendingEmit {
            edit: Some((start..end, applied)),
            complete: Some(item),
            cursor: Some(new_caret),
            preview_sync: None,
        })
    }
}

/// Actions gathered while holding a mutable borrow on [`TypstEditorState`], emitted cleanly once
/// the borrow (including `LOCAL_EDITORS`'s `RefCell`) has been released.
#[derive(Default)]
struct PendingEmit {
    edit: Option<(Range<usize>, String)>,
    complete: Option<Completion>,
    cursor: Option<usize>,
    preview_sync: Option<(usize, f32, f32)>,
}

impl PendingEmit {
    fn emit<S>(self, s: &mut S, tx: &mut Tx, cb: &dyn Fn(&mut S, EditorAction, &mut Tx)) {
        if let Some((range, text)) = self.edit {
            cb(s, EditorAction::Edit { range, text }, tx);
        }
        if let Some(item) = self.complete {
            cb(s, EditorAction::Complete(item), tx);
        }
        if let Some(cursor) = self.cursor {
            cb(s, EditorAction::Cursor(cursor), tx);
            if let Some((page, x_pt, y_pt)) = self.preview_sync {
                cb(
                    s,
                    EditorAction::PreviewSync {
                        cursor,
                        page,
                        x_pt,
                        y_pt,
                    },
                    tx,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Thread-local State Registry for 4-arg Seam `typst_editor`
// ---------------------------------------------------------------------------

thread_local! {
    static LOCAL_EDITORS: RefCell<HashMap<String, TypstEditorState>> =
        RefCell::new(HashMap::new());
}

/// Remove a thread-local editor state created by [`typst_editor`] when a document tab closes.
pub fn remove_local_editor_state(key: &str) {
    LOCAL_EDITORS.with(|m| {
        m.borrow_mut().remove(key);
    });
}

enum EditorStore<S: 'static> {
    Local(String),
    Lens(Rc<dyn for<'a> Fn(&'a mut S) -> Option<&'a mut TypstEditorState>>),
}

impl<S: 'static> Clone for EditorStore<S> {
    fn clone(&self) -> Self {
        match self {
            Self::Local(k) => Self::Local(k.clone()),
            Self::Lens(l) => Self::Lens(Rc::clone(l)),
        }
    }
}

impl<S: 'static> EditorStore<S> {
    fn with_mut<R>(&self, s: &mut S, f: impl FnOnce(&mut TypstEditorState) -> R) -> Option<R> {
        match self {
            Self::Local(key) => LOCAL_EDITORS.with(|m| {
                let mut map = m.borrow_mut();
                let st = map.entry(key.clone()).or_default();
                Some(f(st))
            }),
            Self::Lens(lens) => lens(s).map(f),
        }
    }
}

// ---------------------------------------------------------------------------
// Theme & Syntax Highlighting (`codemirror-theme.ts` + `typst-lang.ts`)
// ---------------------------------------------------------------------------

/// Build theuth's Typst [`SyntaxTheme`] mapped strictly to [`Tok`] tokens (zero hex literals),
/// matching `crates/desktop/ui/src/lib/codemirror-theme.ts` and `typst-lang.ts`.
pub fn typst_syntax_theme(t: &Tok, dark: bool) -> SyntaxTheme {
    let k = theme_kit::kit_for(t, dark);
    SyntaxTheme::from_kit(&k)
        .with(Syntax::Heading, t.fg_primary)
        .with_weight(Syntax::Heading, weight::SEMIBOLD)
        .with(Syntax::Keyword, t.fg_accent)
        .with(Syntax::String, t.chart_4)
        .with(Syntax::Number, t.chart_2)
        .with(Syntax::Comment, t.fg_tertiary)
        .with(Syntax::Function, t.chart_3)
        .with(Syntax::Property, t.chart_1)
        .with(Syntax::Attribute, t.chart_1)
        .with(Syntax::Type, t.chart_5)
        .with(Syntax::Link, t.fg_accent)
        .with(Syntax::Punctuation, t.fg_tertiary)
        .with(Syntax::Operator, t.fg_secondary)
        .with(Syntax::Regex, t.chart_5)
        .with(Syntax::Variable, t.fg_primary)
        .with(Syntax::Parameter, t.fg_secondary)
        .with(Syntax::Inserted, t.status_success_fg)
        .with(Syntax::Deleted, t.status_danger_fg)
}

fn editor_kit(t: &Tok, dark: bool) -> rune_kit::Kit {
    let mut k = theme_kit::kit_for(t, dark);
    // Match `codemirror-theme.ts`: transparent/page-blended gutter, hairline muted border,
    // accent focus highlight.
    k.c.surface_weak = t.bg_page;
    k.c.bg_base = Color::TRANSPARENT;
    k.c.border_focus = t.fg_accent;
    k.c.text_faint = t.fg_tertiary;
    k
}

// ---------------------------------------------------------------------------
// Public Entry Points
// ---------------------------------------------------------------------------

/// Render a live Typst source editor (`SEAM` entry point).
///
/// Works with any generic app state `S: 'static` by keeping ephemeral editor UI state (caret,
/// undo stack, find bar, completions, hover diagnostics, scroll handle) in a thread-local store
/// keyed by `opts.key`. For full native OS IME and drag-to-select integration backed directly by a
/// field on `S`, see [`typst_editor_with_state`].
pub fn typst_editor<S: 'static>(
    doc: &TypstDoc,
    opts: &EditorOpts,
    cx: &mut Cx<S>,
    on_edit: impl Fn(&mut S, EditorAction, &mut Tx) + 'static,
) -> El {
    let key = opts.key.clone();
    let on_edit_rc: Rc<dyn Fn(&mut S, EditorAction, &mut Tx)> = Rc::new(on_edit);
    let store = EditorStore::Local(key.clone());

    LOCAL_EDITORS.with(|m| {
        let mut map = m.borrow_mut();
        let state = map
            .entry(key)
            .or_insert_with(|| TypstEditorState::new(doc.source()));
        build_editor_tree(doc, state, opts, cx, store, None, on_edit_rc)
    })
}

/// Render a live Typst source editor bound to a caller-owned [`TypstEditorState`] inside `S`.
///
/// Wires `CodeEditor::on_edit_opt` and the Find input's `on_edit_opt` natively so OS IME
/// composition, pointer drag-selection, multi-caret clicks, and native field context menus work
/// with zero translation layer.
pub fn typst_editor_with_state<S: 'static>(
    doc: &TypstDoc,
    state: &mut TypstEditorState,
    opts: &EditorOpts,
    cx: &mut Cx<S>,
    state_lens: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TypstEditorState> + 'static,
    on_edit: impl Fn(&mut S, EditorAction, &mut Tx) + 'static,
) -> El {
    let lens: Rc<dyn for<'a> Fn(&'a mut S) -> Option<&'a mut TypstEditorState>> =
        Rc::new(state_lens);
    let on_edit_rc: Rc<dyn Fn(&mut S, EditorAction, &mut Tx)> = Rc::new(on_edit);
    let store = EditorStore::Lens(Rc::clone(&lens));
    build_editor_tree(doc, state, opts, cx, store, Some(lens), on_edit_rc)
}

/// Standalone collapsible/scrollable diagnostic error bar porting `ErrorBar` from
/// `crates/desktop/ui/src/components/typst/TypstDocPane.tsx`.
///
/// Renders an empty zero-size placeholder when `doc.diagnostics()` is empty. Clicking any
/// main-document diagnostic invokes `on_jump(s, diag.range.start, tx)`.
pub fn typst_error_bar<S: 'static>(
    doc: &TypstDoc,
    key_prefix: &str,
    cx: &mut Cx<S>,
    on_jump: impl Fn(&mut S, usize, &mut Tx) + 'static,
) -> El {
    let diags = doc.diagnostics();
    if diags.is_empty() {
        return el().key(format!("{key_prefix}/err-empty")).size(0.0, 0.0);
    }

    let t = tok(cx);
    let source = doc.source();
    let on_jump_rc: Rc<dyn Fn(&mut S, usize, &mut Tx)> = Rc::new(on_jump);

    let mut list = col()
        .key(format!("{key_prefix}/err-list"))
        .w_full()
        .min_w(0.0);

    for (i, d) in diags.iter().enumerate() {
        let is_main = d.file.is_empty();
        let (line, col_num) = if is_main {
            byte_to_line_col(source, d.range.start)
        } else {
            (0, 0)
        };
        let jump_offset = d.range.start;
        let sev_color = severity_color(d.severity, t);
        let sev_icon = match d.severity {
            DiagSeverity::Error => icons::alert_circle(13.0, sev_color),
            DiagSeverity::Warning => icons::alert_triangle(13.0, sev_color),
        };

        let mut line_row = row()
            .key(format!("{key_prefix}/err-head-{i}"))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .items_start()
            .child(col().pt(1.5).child(sev_icon));

        if !d.file.is_empty() {
            line_row = line_row.child(
                text(d.file.clone())
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_tertiary),
            );
        }

        if is_main && line > 0 {
            line_row = line_row.child(
                text(format!("{line}:{col_num}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }

        line_row = line_row.child(
            text(d.message.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_primary)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        );

        let mut item = col()
            .key(format!("{key_prefix}/err-item-{i}"))
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(6.0)
            .gap(2.0)
            .child(line_row);

        if i > 0 {
            item = item.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }

        for (hi, hint) in d.hints.iter().enumerate() {
            item = item.child(
                row()
                    .key(format!("{key_prefix}/err-hint-{i}-{hi}"))
                    .w_full()
                    .min_w(0.0)
                    .pl(19.0)
                    .child(
                        text(format!("hint: {hint}"))
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }

        if is_main {
            let jump_cb = Rc::clone(&on_jump_rc);
            item = item
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.65))
                .press_fill(t.bg_layer_2)
                .press_on_return()
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    jump_cb(s, jump_offset, tx);
                });
        }

        list = list.child(item);
    }

    col()
        .key(format!("{key_prefix}/err-bar"))
        .w_full()
        .min_w(0.0)
        .max_h(144.0)
        .fill(t.bg_layer_1)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .scroll(ScrollSpec::default())
        .child(list)
}

// ---------------------------------------------------------------------------
// Main Editor View Builder
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_editor_tree<S: 'static>(
    doc: &TypstDoc,
    state: &mut TypstEditorState,
    opts: &EditorOpts,
    cx: &mut Cx<S>,
    store: EditorStore<S>,
    lens: Option<Rc<dyn for<'a> Fn(&'a mut S) -> Option<&'a mut TypstEditorState>>>,
    on_edit: Rc<dyn Fn(&mut S, EditorAction, &mut Tx)>,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);

    // 1. Sync external `TypstDoc` updates & one-shot `JumpTarget`, then refresh versioned caches.
    state.sync_from_doc(doc, opts);
    state.refresh_caches(doc, t, dark);

    let key = opts.key.clone();
    let code_key = format!("{key}/code");
    let scroll_key = format!("{key}/scroll");
    let find_input_key = format!("{key}/find-input");
    let effective_wrap = state.wrap_override.unwrap_or(opts.wrap);
    let read_only = opts.read_only;
    let indent_style = opts.indent_style();

    let kit = editor_kit(t, dark);
    let syntax_theme = typst_syntax_theme(t, dark);
    let code_style = TextStyle::new(opts.font_size, weight::NORMAL)
        .lh(opts.line_height)
        .family(font::MONO);

    // 2. Build the core `CodeEditor` widget with Typst incremental syntax highlighting, wavy
    //    diagnostic squiggles, gutter markers, find highlights, and layout handle.
    let mut ce = CodeEditor::new(&state.edit)
        .key(code_key.clone())
        .language("typst")
        .syntax_theme(syntax_theme)
        .style(code_style)
        .plain()
        .internal_scroll(false)
        .padding(EDITOR_PAD_X, EDITOR_PAD_Y)
        .line_numbers(opts.line_numbers)
        .highlight_active_line(true)
        .highlight_matching_brackets(true)
        .wrap(effective_wrap)
        .tab_width(opts.tab_width)
        .use_tabs(opts.use_tabs)
        .indent_with_tab(true)
        .auto_indent(true)
        .auto_close_pairs(opts.auto_close_pairs)
        .read_only(read_only)
        .reveal_caret_on_focus(true)
        .caret_color(t.fg_accent)
        .selection_color(t.fg_accent.alpha(0.24))
        .placeholder(opts.placeholder.clone())
        .label("Typst source editor")
        .layout_handle(&state.layout);

    if !state.cached_decorations.is_empty() {
        ce = ce.text_decorations(state.cached_decorations.iter().copied());
    }
    if !state.cached_find_highlights.is_empty() {
        ce = ce.text_highlights(state.cached_find_highlights.iter().cloned());
    }
    if !state.cached_markers.is_empty() {
        ce = ce
            .gutter_marker_lanes(1)
            .markers(state.cached_markers.iter().cloned());
    }

    // Gutter marker press -> jump caret to diagnostic & focus editor.
    {
        let st = store.clone();
        let sk = scroll_key.clone();
        let ck = code_key.clone();
        let cb = Rc::clone(&on_edit);
        ce = ce.on_marker_press(move |s: &mut S, ev: MarkerEvent, tx: &mut Tx| {
            let _ = st.with_mut(s, |state| {
                let diag_offset = ev
                    .id
                    .strip_prefix("diag-")
                    .and_then(|n| n.parse::<usize>().ok())
                    .and_then(|idx| state.cached_main_diags.get(idx))
                    .map(|d| d.range.start);
                let target = diag_offset
                    .unwrap_or_else(|| line_col_to_byte(&state.edit.text, ev.line + 1, 1));
                state.go_to(target, &sk, &ck, tx);
            });
            let cursor_and_sync = st.with_mut(s, |state| {
                let c = state.cursor();
                (c, state.cached_sync)
            });
            if let Some((cursor, sync)) = cursor_and_sync {
                cb(s, EditorAction::Cursor(cursor), tx);
                if let Some((page, x_pt, y_pt)) = sync {
                    cb(
                        s,
                        EditorAction::PreviewSync {
                            cursor,
                            page,
                            x_pt,
                            y_pt,
                        },
                        tx,
                    );
                }
            }
        });
    }

    // Diagnostic hover tracking: only updates state when crossing into/out of a diagnostic span.
    {
        let st = store.clone();
        ce = ce.on_hover_offset(move |s: &mut S, opt_byte: Option<usize>, _tx: &mut Tx| {
            let _ = st.with_mut(s, |state| {
                let next = opt_byte.and_then(|b| state.diagnostic_index_at(b));
                if next != state.hovered_diag_idx {
                    state.hovered_diag_idx = next;
                }
            });
        });
    }

    // Bind either native `EditLens` (`typst_editor_with_state`) or thread-local interactive mode
    // (`typst_editor`).
    if let Some(lens_rc) = lens.as_ref() {
        let lens_edit = Rc::clone(lens_rc);
        ce = ce.on_edit_opt(move |s: &mut S| lens_edit(s).map(|st| &mut st.edit));

        let lens_change = Rc::clone(lens_rc);
        let cb_change = Rc::clone(&on_edit);
        ce = ce.on_change(move |s: &mut S, tx: &mut Tx| {
            // Pull out edits cleanly without holding mutable borrow on `s` across `cb_change`.
            let (maybe_edit, maybe_cursor, maybe_sync) = {
                let Some(state) = lens_change(s) else {
                    return;
                };
                let edit_diff = if state.edit.text != state.last_emitted_text {
                    let diff = compute_minimal_edit(&state.last_emitted_text, &state.edit.text);
                    state.last_emitted_text.clear();
                    state.last_emitted_text.push_str(&state.edit.text);
                    diff
                } else {
                    None
                };
                if !read_only {
                    let cursor = state.cursor();
                    if should_auto_complete(&state.edit.text, cursor) {
                        state.refresh_completions_from_buffer(cursor);
                        if !state.cached_completions.is_empty() {
                            state.completion_open = true;
                            state.completion_selected = 0;
                            state.completion_cursor = cursor;
                        } else {
                            state.completion_open = false;
                        }
                    } else {
                        state.completion_open = false;
                    }
                }
                let cursor = state.cursor();
                state.last_cursor = cursor;
                let sync = (state.cached_sync_key.1 == cursor)
                    .then_some(state.cached_sync)
                    .flatten();
                (edit_diff, Some(cursor), sync)
            };
            if let Some((range, text)) = maybe_edit {
                cb_change(s, EditorAction::Edit { range, text }, tx);
            }
            if let Some(cursor) = maybe_cursor {
                cb_change(s, EditorAction::Cursor(cursor), tx);
                if let Some((page, x_pt, y_pt)) = maybe_sync {
                    cb_change(
                        s,
                        EditorAction::PreviewSync {
                            cursor,
                            page,
                            x_pt,
                            y_pt,
                        },
                        tx,
                    );
                }
            }
        });

        let lens_sel = Rc::clone(lens_rc);
        let cb_sel = Rc::clone(&on_edit);
        ce = ce.on_input_selection(move |s: &mut S, tx: &mut Tx| {
            let cursor_event = {
                let Some(state) = lens_sel(s) else {
                    return;
                };
                let cursor = state.cursor();
                if state.completion_open && cursor != state.completion_cursor {
                    state.completion_open = false;
                }
                if cursor != state.last_cursor {
                    state.last_cursor = cursor;
                    let sync = (state.cached_sync_key.1 == cursor)
                        .then_some(state.cached_sync)
                        .flatten();
                    Some((cursor, sync))
                } else {
                    None
                }
            };
            if let Some((cursor, sync)) = cursor_event {
                cb_sel(s, EditorAction::Cursor(cursor), tx);
                if let Some((page, x_pt, y_pt)) = sync {
                    cb_sel(
                        s,
                        EditorAction::PreviewSync {
                            cursor,
                            page,
                            x_pt,
                            y_pt,
                        },
                        tx,
                    );
                }
            }
        });

        let lens_blur = Rc::clone(lens_rc);
        ce = ce.on_blur(move |s: &mut S, _tx: &mut Tx| {
            if let Some(state) = lens_blur(s) {
                state.completion_open = false;
                state.hovered_diag_idx = None;
            }
        });
    } else {
        // 4-arg `typst_editor` fallback mode: drive `state.edit` directly from key, press,
        // paste, copy, and focus handlers so editing works out of the box with any `S: 'static`.
        let st_key = store.clone();
        let cb_key = Rc::clone(&on_edit);
        let auto_close = opts.auto_close_pairs;
        ce = ce.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            let mut handled = false;
            let pending = st_key
                .with_mut(s, |state| {
                    handled = handle_local_editor_key(
                        state,
                        ev,
                        tx,
                        read_only,
                        indent_style,
                        auto_close,
                    );
                    if handled {
                        Some(state.take_edit_and_cursor(true, read_only))
                    } else {
                        None
                    }
                })
                .flatten();
            if let Some(emit) = pending {
                emit.emit(s, tx, cb_key.as_ref());
            }
            handled
        });

        let st_press = store.clone();
        let cb_press = Rc::clone(&on_edit);
        let ck_press = code_key.clone();
        ce = ce.on_input_press(move |s: &mut S, press: &InputPress, tx: &mut Tx| {
            let Some(offset) = press.offset() else {
                return false;
            };
            let pending = st_press.with_mut(s, |state| {
                let clamped = snap_char_boundary(&state.edit.text, offset);
                match press.clicks() {
                    2 => {
                        let (a, b) = word_bounds_at(&state.edit.text, clamped);
                        state.edit.set_selection(a, b);
                    }
                    3 => {
                        let (a, b) = line_bounds_at(&state.edit.text, clamped);
                        state.edit.set_selection(a, b);
                    }
                    _ => {
                        if press.mods().shift {
                            let anchor = state.edit.anchor;
                            state.edit.set_selection(anchor, clamped);
                        } else {
                            state.edit.set_caret(clamped);
                        }
                    }
                }
                state.edit.focused = true;
                state.completion_open = false;
                tx.focus_in(&ck_press, "input", false);
                state.take_edit_and_cursor(false, read_only)
            });
            if let Some(emit) = pending {
                emit.emit(s, tx, cb_press.as_ref());
            }
            true
        });

        let st_paste = store.clone();
        let cb_paste = Rc::clone(&on_edit);
        ce = ce.on_input_paste(move |s: &mut S, content: &ClipboardContent, tx: &mut Tx| {
            if read_only {
                return false;
            }
            let pasted = content.text();
            if pasted.is_empty() {
                return false;
            }
            let pending = st_paste.with_mut(s, |state| {
                state.edit.insert_user(pasted);
                state.completion_open = false;
                state.take_edit_and_cursor(false, read_only)
            });
            if let Some(emit) = pending {
                emit.emit(s, tx, cb_paste.as_ref());
            }
            true
        });

        let st_copy = store.clone();
        let cb_copy = Rc::clone(&on_edit);
        ce = ce.on_input_copy(move |s: &mut S, cut: bool, tx: &mut Tx| {
            let result = st_copy
                .with_mut(s, |state| {
                    let sel = state.edit.selected().to_string();
                    if sel.is_empty() {
                        return None;
                    }
                    let pending = if cut && !read_only {
                        state.edit.insert_user("");
                        state.completion_open = false;
                        Some(state.take_edit_and_cursor(false, read_only))
                    } else {
                        None
                    };
                    Some((ClipboardContent::new(sel), pending))
                })
                .flatten();
            if let Some((clip, pending)) = result {
                if let Some(emit) = pending {
                    emit.emit(s, tx, cb_copy.as_ref());
                }
                Some(clip)
            } else {
                None
            }
        });

        let st_focus = store.clone();
        ce = ce.on_focus_change(move |s: &mut S, focused: bool, _tx: &mut Tx| {
            let _ = st_focus.with_mut(s, |state| {
                state.edit.focused = focused;
                if !focused {
                    state.completion_open = false;
                    state.hovered_diag_idx = None;
                }
            });
        });
    }

    let code_el = ce.build(&kit);

    // 3. Scroll viewport around `CodeEditor` (supports both vertical fill and 2D scroll when
    //    `wrap == false`, keeping `CodeLayoutHandle::set_scroll_offset` synced with zero rebuilds).
    let layout_for_scroll = state.layout.clone();
    let vp_cell = Rc::clone(&state.viewport_size);
    let mut scroll_vp = col()
        .key(scroll_key.clone())
        .w_full()
        .min_w(0.0)
        .on_scroll_offset(move |pos: ScrollPos| {
            layout_for_scroll.set_scroll_offset(pos.offset);
            vp_cell.set(pos.viewport);
        })
        .child(code_el);

    scroll_vp = if effective_wrap {
        scroll_vp.scroll(ScrollSpec::default())
    } else {
        scroll_vp.scroll_xy()
    };

    scroll_vp = match opts.height {
        Some(h) => scroll_vp.h(h),
        None => scroll_vp.grow(1.0).min_h(0.0),
    };

    // 4. Editor stage wrapper (holds scroll viewport + floating completion popup + diagnostic hover
    //    card + one-shot jump sentinel).
    let mut stage = col()
        .key(format!("{key}/stage"))
        .w_full()
        .min_w(0.0)
        .clip_rounded(0.0)
        .child(scroll_vp);
    stage = match opts.height {
        Some(h) => stage.h(h),
        None => stage.grow(1.0).min_h(0.0),
    };

    // One-shot jump sentinel (runs once on layout when `JumpTarget::seq` advances).
    if let Some((seq, target_byte)) = state.pending_jump {
        let st_jump = store.clone();
        let sk_jump = scroll_key.clone();
        let ck_jump = code_key.clone();
        let cb_jump = Rc::clone(&on_edit);
        stage = stage.child(
            el().key(format!("{key}/jump-{seq}"))
                .size(0.0, 0.0)
                .on_layout_tx(move |s: &mut S, _rect: [f32; 4], tx: &mut Tx| {
                    let triggered = st_jump
                        .with_mut(s, |state| {
                            if state.pending_jump == Some((seq, target_byte)) {
                                state.pending_jump = None;
                                state.go_to(target_byte, &sk_jump, &ck_jump, tx);
                                Some((state.cursor(), state.cached_sync))
                            } else {
                                None
                            }
                        })
                        .flatten();
                    if let Some((cursor, sync)) = triggered {
                        cb_jump(s, EditorAction::Cursor(cursor), tx);
                        if let Some((page, x_pt, y_pt)) = sync {
                            cb_jump(
                                s,
                                EditorAction::PreviewSync {
                                    cursor,
                                    page,
                                    x_pt,
                                    y_pt,
                                },
                                tx,
                            );
                        }
                    }
                }),
        );
    }

    // Floating completion popup (anchored near caret, clamped inside stage viewport).
    if state.completion_open && !state.cached_completions.is_empty() && !read_only {
        stage = stage.child(build_completion_popup(
            &key,
            state,
            opts,
            t,
            store.clone(),
            Rc::clone(&on_edit),
        ));
    }

    // Floating diagnostic hover card (only shown when hovering a squiggled diagnostic and the
    // completion popup isn't covering the caret).
    if !state.completion_open
        && let Some(diag_idx) = state.hovered_diag_idx
        && let Some(diag) = state.cached_main_diags.get(diag_idx)
    {
        stage = stage.child(build_diagnostic_hover_card(&key, state, opts, diag, t));
    }

    // 5. Outer root container with `on_key_preview` for shortcuts that must win while typing:
    //    `Cmd/Ctrl+S`, `Cmd/Ctrl+F`, `Cmd/Ctrl+G`/`F3`, `Ctrl+Space`, completion navigation
    //    (`Up`/`Down`/`Enter`/`Tab`/`Escape`), and `Escape` to dismiss Find bar.
    let mut root = col()
        .key(key.clone())
        .w_full()
        .min_w(0.0)
        .fill(t.bg_page);

    if opts.height.is_none() {
        root = root.grow(1.0).min_h(0.0);
    }

    // Preview key interceptor.
    {
        let st_prev = store.clone();
        let cb_prev = Rc::clone(&on_edit);
        let sk_prev = scroll_key.clone();
        let ck_prev = code_key.clone();
        let fk_prev = find_input_key.clone();

        root = root.on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            // 1. Cmd/Ctrl+S -> Save.
            if ev.is_command('s') && !ev.mods.shift && !ev.mods.alt {
                cb_prev(s, EditorAction::Save, tx);
                return true;
            }

            // 2. Cmd/Ctrl+F -> Open & focus Find bar.
            if ev.is_command('f') && !ev.mods.shift && !ev.mods.alt {
                let _ = st_prev.with_mut(s, |state| {
                    state.open_find(&fk_prev, tx);
                });
                return true;
            }

            // 3. Cmd/Ctrl+G or F3 -> Next/previous find match.
            let is_find_next =
                (ev.is_command('g') && !ev.mods.alt) || matches!(ev.key, Key::Function(3));
            if is_find_next {
                let forward = !ev.mods.shift;
                let jumped = st_prev
                    .with_mut(s, |state| {
                        if !state.find_query.text.is_empty() {
                            state.find_open = true;
                            state.step_find_match(forward, &sk_prev, tx)
                        } else {
                            None
                        }
                    })
                    .flatten();
                if let Some(cursor) = jumped {
                    cb_prev(s, EditorAction::Cursor(cursor), tx);
                    return true;
                }
            }

            // 4. Ctrl+Space -> Manually trigger completions at caret.
            let is_ctrl_space = matches!(&ev.key, Key::Text(s) if s == " ")
                && ev.mods.ctrl
                && !ev.mods.alt
                && !ev.mods.logo;
            if is_ctrl_space && !read_only {
                let _ = st_prev.with_mut(s, |state| {
                    let cursor = state.cursor();
                    state.refresh_completions_from_buffer(cursor);
                    if !state.cached_completions.is_empty() {
                        state.completion_open = true;
                        state.completion_selected = 0;
                        state.completion_cursor = cursor;
                    }
                });
                return true;
            }

            // 5. Completion popup keyboard navigation (intercepts before CodeEditor handles arrows,
            //    Enter, Tab, or Escape).
            let comp_state = st_prev
                .with_mut(s, |state| {
                    (
                        state.completion_open,
                        state.cached_completions.len(),
                        state.completion_selected,
                    )
                })
                .unwrap_or((false, 0, 0));

            if !read_only
                && comp_state.0
                && comp_state.1 > 0
                && !ev.mods.cmd
                && !ev.mods.ctrl
                && !ev.mods.alt
            {
                match &ev.key {
                    Key::Down => {
                        let _ = st_prev.with_mut(s, |state| {
                            let len = state.cached_completions.len().max(1);
                            state.completion_selected = (state.completion_selected + 1) % len;
                        });
                        return true;
                    }
                    Key::Up => {
                        let _ = st_prev.with_mut(s, |state| {
                            let len = state.cached_completions.len().max(1);
                            state.completion_selected =
                                (state.completion_selected + len - 1) % len;
                        });
                        return true;
                    }
                    Key::Enter | Key::Tab => {
                        let idx = comp_state.2;
                        let pending = st_prev
                            .with_mut(s, |state| state.accept_completion_at(idx, read_only))
                            .flatten();
                        if let Some(emit) = pending {
                            emit.emit(s, tx, cb_prev.as_ref());
                            return true;
                        }
                    }
                    Key::Escape => {
                        let _ = st_prev.with_mut(s, |state| {
                            state.completion_open = false;
                        });
                        return true;
                    }
                    _ => {}
                }
            }

            // 6. Escape closes the Find bar when open.
            if matches!(ev.key, Key::Escape) {
                let closed = st_prev
                    .with_mut(s, |state| {
                        if state.find_open {
                            state.close_find(&ck_prev, tx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if closed {
                    return true;
                }
            }

            false
        });
    }

    // Docked Find bar (top).
    if state.find_open {
        root = root.child(build_find_bar(
            &key,
            &find_input_key,
            &scroll_key,
            &code_key,
            state,
            t,
            store.clone(),
            lens.as_ref().map(Rc::clone),
            Rc::clone(&on_edit),
        ));
    }

    // Main editor stage (grows to fill available height).
    root = root.child(stage);

    // Optional compact status bar (bottom of editor).
    if opts.show_status_bar {
        root = root.child(build_status_bar(
            &key,
            doc,
            state,
            opts,
            effective_wrap,
            t,
            store.clone(),
            Rc::clone(&on_edit),
        ));
    }

    // Optional inline error bar (when `opts.show_error_bar` is enabled).
    if opts.show_error_bar {
        let st_err = store.clone();
        let sk_err = scroll_key.clone();
        let ck_err = code_key.clone();
        let cb_err = Rc::clone(&on_edit);
        root = root.child(typst_error_bar(doc, &key, cx, move |s: &mut S, offset, tx| {
            let _ = st_err.with_mut(s, |state| {
                state.go_to(offset, &sk_err, &ck_err, tx);
            });
            cb_err(s, EditorAction::Cursor(offset), tx);
        }));
    }

    root
}

// ---------------------------------------------------------------------------
// Find Bar (`Cmd/Ctrl+F`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_find_bar<S: 'static>(
    key: &str,
    find_input_key: &str,
    scroll_key: &str,
    code_key: &str,
    state: &TypstEditorState,
    t: &Tok,
    store: EditorStore<S>,
    lens: Option<Rc<dyn for<'a> Fn(&'a mut S) -> Option<&'a mut TypstEditorState>>>,
    on_edit: Rc<dyn Fn(&mut S, EditorAction, &mut Tx)>,
) -> El {
    let query_empty = state.find_query.text.is_empty();
    let total = state.cached_find_matches.len();
    let count_label = if query_empty {
        String::new()
    } else if total == 0 {
        "No matches".to_string()
    } else {
        let shown_idx = (state.find_active + 1).min(total);
        if total >= MAX_FIND_MATCHES {
            format!("{shown_idx} / {total}+")
        } else {
            format!("{shown_idx} / {total}")
        }
    };
    let count_color = if !query_empty && total == 0 {
        t.status_danger_fg
    } else {
        t.fg_tertiary
    };

    let mut input_el = text_input(&state.find_query, text_xs_mono(weight::NORMAL))
        .key(find_input_key.to_string())
        .single_line()
        .w_full()
        .min_w(120.0)
        .color(t.fg_primary)
        .placeholder("Find in document...", t.fg_tertiary)
        .caret(t.fg_accent, t.fg_accent.alpha(0.24));

    if let Some(lens_rc) = lens {
        let l_edit = Rc::clone(&lens_rc);
        input_el = input_el.on_edit_opt(move |s: &mut S| l_edit(s).map(|st| &mut st.find_query));

        let l_chg = Rc::clone(&lens_rc);
        let sk_chg = scroll_key.to_string();
        input_el = input_el.on_input_change(move |s: &mut S, tx: &mut Tx| {
            if let Some(state) = l_chg(s) {
                state.recompute_find_matches_only();
                if let Some(first) = state.cached_find_matches.get(state.find_active).cloned() {
                    state.scroll_byte_into_view(first.start, &sk_chg, tx);
                }
            }
        });

        let l_key = Rc::clone(&lens_rc);
        let sk_key = scroll_key.to_string();
        let cb_key = Rc::clone(&on_edit);
        input_el = input_el.on_input_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(ev.key, Key::Enter) && ev.mods.shift {
                let jumped = l_key(s).and_then(|state| state.step_find_match(false, &sk_key, tx));
                if let Some(c) = jumped {
                    cb_key(s, EditorAction::Cursor(c), tx);
                }
                return true;
            }
            false
        });
    } else {
        let st_k = store.clone();
        let sk_k = scroll_key.to_string();
        let ck_k = code_key.to_string();
        let cb_k = Rc::clone(&on_edit);
        input_el = input_el.on_input_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(ev.key, Key::Escape) {
                let _ = st_k.with_mut(s, |state| {
                    state.close_find(&ck_k, tx);
                });
                return true;
            }
            if matches!(ev.key, Key::Enter) {
                let forward = !ev.mods.shift;
                let jumped = st_k
                    .with_mut(s, |state| state.step_find_match(forward, &sk_k, tx))
                    .flatten();
                if let Some(c) = jumped {
                    cb_k(s, EditorAction::Cursor(c), tx);
                }
                return true;
            }
            let mut handled = false;
            let _ = st_k.with_mut(s, |state| {
                let before = state.find_query.content_revision();
                let outcome = state.find_query.key(ev, None);
                if let Some(copy) = outcome.copy {
                    tx.copy(copy);
                }
                if state.find_query.content_revision() != before {
                    state.recompute_find_matches_only();
                    if let Some(first) = state.cached_find_matches.get(state.find_active).cloned() {
                        state.scroll_byte_into_view(first.start, &sk_k, tx);
                    }
                    handled = true;
                } else {
                    handled = !matches!(ev.key, Key::Tab);
                }
            });
            handled
        });

        let st_p = store.clone();
        let sk_p = scroll_key.to_string();
        input_el = input_el.on_input_paste(
            move |s: &mut S, content: &ClipboardContent, tx: &mut Tx| {
                let pasted = content.text();
                if pasted.is_empty() {
                    return false;
                }
                let single_line = pasted.replace(['\r', '\n'], " ");
                let _ = st_p.with_mut(s, |state| {
                    state.find_query.insert_user(&single_line);
                    state.recompute_find_matches_only();
                    if let Some(first) = state.cached_find_matches.get(state.find_active).cloned() {
                        state.scroll_byte_into_view(first.start, &sk_p, tx);
                    }
                });
                true
            },
        );
    }

    // Enter / Shift+Enter in Lens mode via `on_submit` and `on_input_key` for Shift+Enter.
    {
        let st_sub = store.clone();
        let sk_sub = scroll_key.to_string();
        let cb_sub = Rc::clone(&on_edit);
        input_el = input_el.on_submit(move |s: &mut S, tx: &mut Tx| {
            let jumped = st_sub
                .with_mut(s, |state| state.step_find_match(true, &sk_sub, tx))
                .flatten();
            if let Some(c) = jumped {
                cb_sub(s, EditorAction::Cursor(c), tx);
            }
        });
    }

    let input_box = row()
        .key(format!("{key}/find-box"))
        .grow(1.0)
        .min_w(0.0)
        .max_w(280.0)
        .h(24.0)
        .px(7.0)
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .fill(t.bg_page)
        .border(1.0, t.border_default)
        .child(icons::search(12.0, t.fg_tertiary))
        .child(input_el);

    // Case-sensitivity toggle (`Aa`).
    let case_active = state.find_case_sensitive;
    let st_case = store.clone();
    let case_btn = row()
        .key(format!("{key}/find-case"))
        .h(22.0)
        .px(6.0)
        .center()
        .radius(5.0)
        .fill(if case_active {
            t.fg_accent.alpha(0.18)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if case_active {
            t.fg_accent.alpha(0.24)
        } else {
            t.bg_layer_2
        })
        .press_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .keeps_text_selection()
        .press_on_return()
        .help("Match case")
        .on_press(move |s: &mut S, _tx: &mut Tx| {
            let _ = st_case.with_mut(s, |state| {
                state.find_case_sensitive = !state.find_case_sensitive;
                state.recompute_find_matches_only();
            });
        })
        .child(
            text("Aa")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(if case_active {
                    t.fg_accent
                } else {
                    t.fg_secondary
                }),
        );

    // Previous match button.
    let st_prev = store.clone();
    let sk_prev = scroll_key.to_string();
    let cb_prev = Rc::clone(&on_edit);
    let prev_btn = row()
        .key(format!("{key}/find-prev"))
        .size(22.0, 22.0)
        .center()
        .radius(5.0)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .keeps_text_selection()
        .press_on_return()
        .help("Previous match (Shift+Enter)")
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let jumped = st_prev
                .with_mut(s, |state| state.step_find_match(false, &sk_prev, tx))
                .flatten();
            if let Some(c) = jumped {
                cb_prev(s, EditorAction::Cursor(c), tx);
            }
        })
        .child(icons::chevron_up(13.0, t.fg_secondary));

    // Next match button.
    let st_next = store.clone();
    let sk_next = scroll_key.to_string();
    let cb_next = Rc::clone(&on_edit);
    let next_btn = row()
        .key(format!("{key}/find-next"))
        .size(22.0, 22.0)
        .center()
        .radius(5.0)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .keeps_text_selection()
        .press_on_return()
        .help("Next match (Enter)")
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let jumped = st_next
                .with_mut(s, |state| state.step_find_match(true, &sk_next, tx))
                .flatten();
            if let Some(c) = jumped {
                cb_next(s, EditorAction::Cursor(c), tx);
            }
        })
        .child(icons::chevron_down(13.0, t.fg_secondary));

    // Close button.
    let st_close = store.clone();
    let ck_close = code_key.to_string();
    let close_btn = row()
        .key(format!("{key}/find-close"))
        .size(22.0, 22.0)
        .center()
        .radius(5.0)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .keeps_text_selection()
        .press_on_return()
        .help("Close find (Escape)")
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let _ = st_close.with_mut(s, |state| {
                state.close_find(&ck_close, tx);
            });
        })
        .child(icons::x(13.0, t.fg_secondary));

    let mut bar = row()
        .key(format!("{key}/find-bar"))
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(5.0)
        .gap(6.0)
        .center_y()
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(input_box)
        .child(case_btn)
        .child(prev_btn)
        .child(next_btn);

    if !count_label.is_empty() {
        bar = bar.child(
            text(count_label)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(count_color),
        );
    }

    bar.child(el().grow(1.0).min_w(0.0)).child(close_btn)
}

// ---------------------------------------------------------------------------
// Floating Completion Popup
// ---------------------------------------------------------------------------

fn build_completion_popup<S: 'static>(
    key: &str,
    state: &TypstEditorState,
    opts: &EditorOpts,
    t: &Tok,
    store: EditorStore<S>,
    on_edit: Rc<dyn Fn(&mut S, EditorAction, &mut Tx)>,
) -> El {
    let cursor = state.cursor();
    let (left, top) = popup_anchor_coords(state, opts, cursor, 288.0, 224.0);

    let mut list = col()
        .key(format!("{key}/comp-list"))
        .w_full()
        .min_w(0.0)
        .py(4.0);

    for (idx, item) in state.cached_completions.iter().enumerate() {
        let selected = idx == state.completion_selected;
        let (badge_txt, badge_color) = completion_kind_badge(item.kind, t);
        let st_pick = store.clone();
        let cb_pick = Rc::clone(&on_edit);
        let ck_pick = format!("{key}/code");
        let ro = opts.read_only;

        let mut item_row = row()
            .key(format!("{key}/comp-item-{idx}"))
            .w_full()
            .min_w(0.0)
            .h(24.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .fill(if selected {
                t.fg_accent.alpha(0.16)
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(if selected {
                t.fg_accent.alpha(0.22)
            } else {
                t.bg_layer_2.alpha(0.75)
            })
            .press_fill(t.fg_accent.alpha(0.26))
            .cursor(Cursor::Pointer)
            .keeps_text_selection()
            .on_press(move |s: &mut S, tx: &mut Tx| {
                // Separate state mutation and callback invocation for both Local and Lens stores.
                let pending = st_pick
                    .with_mut(s, |state| state.accept_completion_at(idx, ro))
                    .flatten();
                if let Some(emit) = pending {
                    emit.emit(s, tx, cb_pick.as_ref());
                }
                tx.focus_in(&ck_pick, "input", false);
            })
            .child(
                row()
                    .key(format!("{key}/comp-kind-{idx}"))
                    .w(28.0)
                    .h(16.0)
                    .center()
                    .radius(4.0)
                    .fill(badge_color.alpha(0.16))
                    .child(
                        text(badge_txt)
                            .font(text_px(9.5, 12.0, weight::SEMIBOLD).family(font::MONO))
                            .color(badge_color),
                    ),
            )
            .child(
                text(item.label.clone())
                    .font(text_xs_mono(if selected {
                        weight::SEMIBOLD
                    } else {
                        weight::NORMAL
                    }))
                    .color(t.fg_primary),
            );

        if let Some(detail) = &item.detail {
            item_row = item_row.child(
                text(detail.clone())
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        }

        list = list.child(item_row);
    }

    col()
        .key(format!("{key}/comp-popup"))
        .absolute(left, top)
        .w(288.0)
        .max_h(224.0)
        .radius(8.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(6.0, 18.0, t.fg_primary.alpha(0.16))
        .scroll(ScrollSpec::default())
        .child(list)
}

// ---------------------------------------------------------------------------
// Floating Diagnostic Hover Card
// ---------------------------------------------------------------------------

fn build_diagnostic_hover_card(
    key: &str,
    state: &TypstEditorState,
    opts: &EditorOpts,
    diag: &IndexedDiag,
    t: &Tok,
) -> El {
    let (left, top) = popup_anchor_coords(state, opts, diag.squiggle_range.start, 340.0, 128.0);
    let sev_color = severity_color(diag.severity, t);
    let (sev_label, sev_icon) = match diag.severity {
        DiagSeverity::Error => ("Error", icons::alert_circle(13.0, sev_color)),
        DiagSeverity::Warning => ("Warning", icons::alert_triangle(13.0, sev_color)),
    };

    let mut card = col()
        .key(format!("{key}/diag-hover"))
        .absolute(left, top)
        .max_w(340.0)
        .px(10.0)
        .py(8.0)
        .gap(4.0)
        .radius(8.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(6.0, 16.0, t.fg_primary.alpha(0.14))
        .child(
            row()
                .key(format!("{key}/diag-hover-head"))
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(sev_icon)
                .child(
                    text(sev_label)
                        .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                        .color(sev_color),
                )
                .child(
                    text(format!("Ln {}, Col {}", diag.line, diag.col))
                        .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                        .color(t.fg_tertiary),
                ),
        )
        .child(
            text(diag.message.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_primary)
                .wrap(),
        );

    for (hi, hint) in diag.hints.iter().enumerate() {
        card = card.child(
            text(format!("hint: {hint}"))
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .wrap()
                .key(format!("{key}/diag-hover-hint-{hi}")),
        );
    }

    card
}

/// Compute clamped `(left, top)` coordinates inside the editor stage for a floating popover
/// anchored to UTF-8 `byte` in the document.
fn popup_anchor_coords(
    state: &TypstEditorState,
    opts: &EditorOpts,
    byte: usize,
    popup_w: f32,
    popup_h: f32,
) -> (f32, f32) {
    let [vp_w, vp_h] = state.viewport_size.get();
    let [scroll_x, scroll_y] = state.layout.scroll_offset();

    let gutter_w = if opts.line_numbers {
        let marker_w = if state.cached_markers.is_empty() {
            0.0
        } else {
            20.0
        };
        44.0 + marker_w
    } else {
        0.0
    };

    let (text_x, text_y) = state
        .layout
        .position_for_byte(byte)
        .map(|[x, y]| (x, y))
        .unwrap_or_else(|| {
            let (line, col) = byte_to_line_col(&state.edit.text, byte);
            (
                (col.saturating_sub(1)) as f32 * (opts.font_size * 0.6),
                (line.saturating_sub(1)) as f32 * opts.line_height,
            )
        });

    let raw_x = gutter_w + EDITOR_PAD_X + text_x - scroll_x;
    let raw_y_below = EDITOR_PAD_Y + text_y - scroll_y + opts.line_height + 4.0;
    let raw_y_above = EDITOR_PAD_Y + text_y - scroll_y - popup_h - 4.0;

    let max_x = (vp_w - popup_w - 8.0).max(8.0);
    let left = raw_x.clamp(8.0, max_x);

    let top = if raw_y_below + popup_h <= vp_h - 6.0 || raw_y_above < 6.0 {
        raw_y_below.clamp(6.0, (vp_h - 40.0).max(6.0))
    } else {
        raw_y_above.max(6.0)
    };

    (left, top)
}

// ---------------------------------------------------------------------------
// Bottom Status Strip
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_status_bar<S: 'static>(
    key: &str,
    doc: &TypstDoc,
    state: &TypstEditorState,
    opts: &EditorOpts,
    effective_wrap: bool,
    t: &Tok,
    store: EditorStore<S>,
    on_edit: Rc<dyn Fn(&mut S, EditorAction, &mut Tx)>,
) -> El {
    let cursor = state.cursor();
    let (line, col_num) = byte_to_line_col(&state.edit.text, cursor);

    let mut left_group = row()
        .key(format!("{key}/status-left"))
        .gap(10.0)
        .center_y()
        .child(
            text(format!("Ln {line}, Col {col_num}"))
                .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary),
        );

    // Clickable Page sync pill when `jump_from_cursor` resolves a page.
    if let Some((page, x_pt, y_pt)) = state.cached_sync {
        let cb_sync = Rc::clone(&on_edit);
        left_group = left_group.child(
            row()
                .key(format!("{key}/status-page"))
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .hover_fill(t.bg_layer_2)
                .press_fill(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .keeps_text_selection()
                .press_on_return()
                .help("Sync preview to cursor")
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    cb_sync(
                        s,
                        EditorAction::PreviewSync {
                            cursor,
                            page,
                            x_pt,
                            y_pt,
                        },
                        tx,
                    );
                })
                .child(
                    text(format!("Page {}", page + 1))
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

    // Diagnostic counts or compile indicator.
    if state.cached_error_count > 0 {
        left_group = left_group.child(
            row()
                .key(format!("{key}/status-errs"))
                .gap(3.0)
                .center_y()
                .child(icons::alert_circle(11.0, t.status_danger_fg))
                .child(
                    text(state.cached_error_count.to_string())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                ),
        );
    }
    if state.cached_warning_count > 0 {
        left_group = left_group.child(
            row()
                .key(format!("{key}/status-warns"))
                .gap(3.0)
                .center_y()
                .child(icons::alert_triangle(11.0, t.status_warning_fg))
                .child(
                    text(state.cached_warning_count.to_string())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_warning_fg),
                ),
        );
    }
    if matches!(doc.status(), CompileStatus::Compiling | CompileStatus::Opening) {
        left_group = left_group.child(
            text("Compiling…")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    // Right group: Wrap toggle + Tab setting + Save/Dirty indicator.
    let st_wrap = store.clone();
    let wrap_btn = row()
        .key(format!("{key}/status-wrap"))
        .px(5.0)
        .py(1.0)
        .radius(4.0)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .keeps_text_selection()
        .press_on_return()
        .help("Toggle soft line wrap")
        .on_press(move |s: &mut S, _tx: &mut Tx| {
            let _ = st_wrap.with_mut(s, |state| {
                let current = state.wrap_override.unwrap_or(effective_wrap);
                state.wrap_override = Some(!current);
            });
        })
        .child(
            text(if effective_wrap { "Wrap" } else { "No wrap" })
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    let indent_label = if opts.use_tabs {
        "Tabs".to_string()
    } else {
        format!("Spaces: {}", opts.tab_width.max(1))
    };

    let mut right_group = row()
        .key(format!("{key}/status-right"))
        .gap(10.0)
        .center_y()
        .child(wrap_btn)
        .child(
            text(indent_label)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    if opts.read_only {
        right_group = right_group.child(
            text("Read-only")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    } else if doc.is_saving() {
        right_group = right_group.child(
            text("Saving…")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_accent),
        );
    } else if doc.is_dirty() {
        let cb_save = Rc::clone(&on_edit);
        right_group = right_group.child(
            row()
                .key(format!("{key}/status-save"))
                .px(6.0)
                .py(1.0)
                .gap(4.0)
                .center_y()
                .radius(4.0)
                .fill(t.fg_accent.alpha(0.14))
                .hover_fill(t.fg_accent.alpha(0.22))
                .press_fill(t.fg_accent.alpha(0.28))
                .cursor(Cursor::Pointer)
                .keeps_text_selection()
                .press_on_return()
                .help("Save document (Cmd/Ctrl+S)")
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    cb_save(s, EditorAction::Save, tx);
                })
                .child(icons::save(11.0, t.fg_accent))
                .child(
                    text("Unsaved")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_accent),
                ),
        );
    } else if doc.is_ready() {
        right_group = right_group.child(
            text("Saved")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    row()
        .key(format!("{key}/status-bar"))
        .w_full()
        .min_w(0.0)
        .h(24.0)
        .px(10.0)
        .justify_between()
        .center_y()
        .fill(t.bg_layer_1)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(left_group)
        .child(right_group)
}

// ---------------------------------------------------------------------------
// Local Fallback Keyboard Driver (4-arg `typst_editor`)
// ---------------------------------------------------------------------------

fn handle_local_editor_key(
    state: &mut TypstEditorState,
    ev: &KeyEvent,
    tx: &mut Tx,
    read_only: bool,
    indent: IndentStyle,
    auto_close_pairs: bool,
) -> bool {
    let m = ev.mods;

    // Undo / Redo.
    if !read_only && ev.is_command('z') && !m.alt {
        if m.shift {
            state.edit.redo();
        } else {
            state.edit.undo();
        }
        return true;
    }
    if !read_only && ev.is_command('y') && !m.shift && !m.alt {
        state.edit.redo();
        return true;
    }

    // Tab / Shift+Tab indent & outdent.
    if !read_only && !m.cmd && !m.ctrl && !m.alt && !m.logo {
        match &ev.key {
            Key::Tab => {
                if m.shift {
                    outdent_selection(&mut state.edit, indent);
                } else {
                    indent_selection(&mut state.edit, indent);
                }
                return true;
            }
            Key::Enter if !m.shift => {
                auto_indent_enter(&mut state.edit, indent);
                return true;
            }
            Key::Text(ch) if auto_close_pairs && ch.len() == 1 => {
                if let Some(close) = auto_close_pair(ch.as_bytes()[0]) {
                    let (a, b) = state.edit.range();
                    if a != b {
                        let wrapped = format!("{ch}{}{}", state.edit.selected(), close as char);
                        state.edit.insert_user(&wrapped);
                        state.edit.set_selection(a + 1, b + 1);
                        return true;
                    }
                    let next_byte = state.edit.text.as_bytes().get(b).copied();
                    if next_byte.is_none_or(|nb| {
                        nb.is_ascii_whitespace() || matches!(nb, b')' | b']' | b'}' | b',' | b';')
                    }) {
                        let pair = [ch.as_bytes()[0], close];
                        if let Ok(pair_str) = std::str::from_utf8(&pair) {
                            state.edit.insert_user(pair_str);
                            state.edit.set_caret(a + 1);
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Read-only filter: permit navigation, selection, copy, and Escape blur.
    if read_only {
        let allowed = matches!(
            ev.key,
            Key::Left
                | Key::Right
                | Key::Up
                | Key::Down
                | Key::Home
                | Key::End
                | Key::PageUp
                | Key::PageDown
                | Key::Escape
        ) || ev.is_command('a')
            || ev.is_command('c');
        if !allowed {
            return false;
        }
    }

    let before_rev = state.edit.content_revision();
    let before_sel = (state.edit.anchor, state.edit.focus);
    let outcome = state.edit.key(ev, None);
    if let Some(copy) = outcome.copy {
        tx.copy(copy);
    }
    if outcome.blur {
        tx.blur();
    }
    state.edit.content_revision() != before_rev
        || (state.edit.anchor, state.edit.focus) != before_sel
        || outcome.blur
}

fn auto_close_pair(open: u8) -> Option<u8> {
    match open {
        b'(' => Some(b')'),
        b'[' => Some(b']'),
        b'{' => Some(b'}'),
        b'"' => Some(b'"'),
        b'`' => Some(b'`'),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Pure Helpers (Tested)
// ---------------------------------------------------------------------------

/// Compute a minimal UTF-8 char-boundary-safe `(byte_range_in_old, replacement_text)` patch
/// transforming `old` into `new`. Returns `None` when `old == new`.
pub fn compute_minimal_edit(old: &str, new: &str) -> Option<(Range<usize>, String)> {
    if old == new {
        return None;
    }
    let old_b = old.as_bytes();
    let new_b = new.as_bytes();

    // Longest common prefix (backed up to a UTF-8 char boundary in both strings).
    let mut prefix = 0usize;
    let min_len = old_b.len().min(new_b.len());
    while prefix < min_len && old_b[prefix] == new_b[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old.is_char_boundary(prefix) || !new.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    // Longest common suffix not overlapping `prefix`.
    let mut old_end = old_b.len();
    let mut new_end = new_b.len();
    while old_end > prefix && new_end > prefix && old_b[old_end - 1] == new_b[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    while old_end < old_b.len()
        && (!old.is_char_boundary(old_end) || !new.is_char_boundary(new_end))
    {
        old_end += 1;
        new_end += 1;
    }

    Some((prefix..old_end, new[prefix..new_end].to_string()))
}

/// Expand a zero-width diagnostic point range to a visible char/token span so wavy squiggles
/// always appear even on point errors (e.g., unexpected EOF or single-column syntax errors).
fn diagnostic_squiggle_range(source: &str, range: Range<usize>) -> Range<usize> {
    if source.is_empty() {
        return 0..0;
    }
    let start = snap_char_boundary(source, range.start);
    let end = snap_char_boundary(source, range.end.max(start));
    if start < end {
        return start..end;
    }
    // Zero-width span: highlight the token/char at `start`, or step back one char if at line end/EOF.
    if start < source.len() {
        let rest = &source[start..];
        let mut chars = rest.chars();
        if let Some(first) = chars.next()
            && first != '\n'
            && first != '\r'
        {
            if is_ident_char(first) {
                let mut token_end = start + first.len_utf8();
                for ch in chars {
                    if is_ident_char(ch) {
                        token_end += ch.len_utf8();
                    } else {
                        break;
                    }
                }
                return start..token_end;
            }
            return start..(start + first.len_utf8());
        }
    }
    // Fall back to the preceding character on the same line if available.
    if start > 0
        && let Some((prev_idx, prev_ch)) = source[..start].char_indices().next_back()
        && prev_ch != '\n'
    {
        return prev_idx..start;
    }
    start..start
}

/// Find all non-overlapping occurrences of `query` in `source` (up to [`MAX_FIND_MATCHES`]).
fn find_matches(source: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if query.is_empty() || source.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if case_sensitive {
        let mut pos = 0usize;
        while let Some(rel) = source[pos..].find(query) {
            let start = pos + rel;
            let end = start + query.len();
            out.push(start..end);
            if out.len() >= MAX_FIND_MATCHES {
                break;
            }
            pos = end;
        }
    } else if query.is_ascii() {
        // Fast ASCII case-insensitive scan preserving exact byte offsets in UTF-8 `source`.
        let hay = source.as_bytes();
        let needle: Vec<u8> = query.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let nlen = needle.len();
        if nlen <= hay.len() {
            let mut i = 0usize;
            let limit = hay.len() - nlen;
            while i <= limit {
                if hay[i].to_ascii_lowercase() == needle[0]
                    && hay[i..i + nlen]
                        .iter()
                        .zip(&needle)
                        .all(|(h, n)| h.to_ascii_lowercase() == *n)
                    && source.is_char_boundary(i)
                    && source.is_char_boundary(i + nlen)
                {
                    out.push(i..i + nlen);
                    if out.len() >= MAX_FIND_MATCHES {
                        break;
                    }
                    i += nlen;
                } else {
                    i += 1;
                }
            }
        }
    } else {
        // General Unicode case-insensitive fallback mapping char indices back to original bytes.
        let needle_lower = query.to_lowercase();
        let mut lower_buf = String::with_capacity(source.len());
        let mut byte_map: Vec<usize> = Vec::with_capacity(source.len() + 1);
        for (orig_idx, ch) in source.char_indices() {
            for lc in ch.to_lowercase() {
                let mut tmp = [0u8; 4];
                let s = lc.encode_utf8(&mut tmp);
                lower_buf.push_str(s);
                for _ in 0..s.len() {
                    byte_map.push(orig_idx);
                }
            }
        }
        byte_map.push(source.len());

        let mut pos = 0usize;
        while let Some(rel) = lower_buf[pos..].find(&needle_lower) {
            let l_start = pos + rel;
            let l_end = l_start + needle_lower.len();
            let orig_start = byte_map[l_start];
            let orig_end = byte_map.get(l_end).copied().unwrap_or(source.len());
            if orig_start < orig_end {
                out.push(orig_start..orig_end);
                if out.len() >= MAX_FIND_MATCHES {
                    break;
                }
            }
            pos = l_end;
        }
    }
    out
}

fn build_find_highlights(
    matches: &[Range<usize>],
    active_idx: usize,
    t: &Tok,
) -> Vec<TextHighlight> {
    if matches.is_empty() {
        return Vec::new();
    }
    let total = matches.len();
    let (start_i, end_i) = if total <= MAX_FIND_HIGHLIGHTS {
        (0, total)
    } else {
        let half = MAX_FIND_HIGHLIGHTS / 2;
        let s = active_idx.saturating_sub(half).min(total - MAX_FIND_HIGHLIGHTS);
        (s, s + MAX_FIND_HIGHLIGHTS)
    };

    let bg_match = t.fg_accent.alpha(0.22);
    let bg_active = t.fg_accent.alpha(0.36);
    let mut out = Vec::with_capacity(end_i - start_i);
    for (idx, r) in matches[start_i..end_i].iter().enumerate() {
        let abs_idx = start_i + idx;
        if abs_idx == active_idx {
            out.push(
                TextHighlight::new(r.clone(), bg_active)
                    .ring(t.fg_accent, 1.0)
                    .pad(0.5)
                    .radius(2.0),
            );
        } else {
            out.push(TextHighlight::new(r.clone(), bg_match).pad(0.5).radius(2.0));
        }
    }
    out
}

/// Decide whether auto-completion should open immediately after an edit at `cursor`.
fn should_auto_complete(source: &str, cursor: usize) -> bool {
    let cursor = snap_char_boundary(source, cursor);
    if cursor == 0 {
        return false;
    }
    let before = &source[..cursor];
    let Some(last) = before.chars().next_back() else {
        return false;
    };
    if matches!(last, '#' | '@' | '.') {
        return true;
    }
    if is_ident_char(last) {
        // Walk backwards over the current identifier prefix to see if it follows a Typst trigger.
        let ident_start = before
            .char_indices()
            .rev()
            .take_while(|&(_, ch)| is_ident_char(ch))
            .last()
            .map_or(cursor, |(i, _)| i);
        let prefix_len = cursor - ident_start;
        if ident_start > 0 {
            let prev = before[..ident_start].chars().next_back();
            if matches!(prev, Some('#' | '@' | '.' | '(' | ',' | '$')) {
                return true;
            }
            // `#set <target>` / `#show <target>`
            let trimmed = before[..ident_start].trim_end();
            if prefix_len >= 1 && (trimmed.ends_with("#set") || trimmed.ends_with("#show")) {
                return true;
            }
        }
    }
    false
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

fn word_bounds_at(source: &str, byte: usize) -> (usize, usize) {
    let byte = snap_char_boundary(source, byte);
    let start = source[..byte]
        .char_indices()
        .rev()
        .take_while(|&(_, ch)| is_ident_char(ch))
        .last()
        .map_or(byte, |(i, _)| i);
    let end = source[byte..]
        .char_indices()
        .take_while(|&(_, ch)| is_ident_char(ch))
        .last()
        .map_or(byte, |(i, ch)| byte + i + ch.len_utf8());
    (start, end)
}

fn line_bounds_at(source: &str, byte: usize) -> (usize, usize) {
    let byte = snap_char_boundary(source, byte);
    let start = source[..byte].rfind('\n').map_or(0, |i| i + 1);
    let end = source[byte..]
        .find('\n')
        .map_or(source.len(), |i| byte + i + 1);
    (start, end)
}

fn severity_color(severity: DiagSeverity, t: &Tok) -> Color {
    match severity {
        DiagSeverity::Error => t.status_danger_fg,
        DiagSeverity::Warning => t.status_warning_fg,
    }
}

fn completion_kind_badge(kind: CompletionKind, t: &Tok) -> (&'static str, Color) {
    match kind {
        CompletionKind::Function => ("fn", t.chart_3),
        CompletionKind::Keyword => ("kw", t.fg_accent),
        CompletionKind::Symbol => ("sym", t.chart_5),
        CompletionKind::Param => ("arg", t.chart_1),
        CompletionKind::Label => ("lbl", t.chart_2),
        CompletionKind::Package => ("pkg", t.chart_4),
        CompletionKind::Type => ("ty", t.chart_5),
        CompletionKind::Constant => ("val", t.chart_2),
    }
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn fingerprint_diagnostics(diags: &[TypstDiag]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    diags.len().hash(&mut h);
    for d in diags {
        d.severity.hash(&mut h);
        d.file.hash(&mut h);
        d.range.start.hash(&mut h);
        d.range.end.hash(&mut h);
        d.message.hash(&mut h);
        d.hints.hash(&mut h);
    }
    h.finish()
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_edit_handles_insert_delete_replace_and_utf8() {
        assert_eq!(compute_minimal_edit("hello", "hello"), None);
        assert_eq!(
            compute_minimal_edit("hello world", "hello typst world"),
            Some((6..6, "typst ".to_string()))
        );
        assert_eq!(
            compute_minimal_edit("hello typst world", "hello world"),
            Some((6..12, String::new()))
        );
        // Multi-byte UTF-8 safety (`é` = 2 bytes, `—` = 3 bytes).
        let old = "= Résumé — Draft";
        let new = "= Résumé — Final";
        let (range, repl) = compute_minimal_edit(old, new).expect("diff");
        let mut applied = old.to_string();
        applied.replace_range(range, &repl);
        assert_eq!(applied, new);
    }

    #[test]
    fn find_matches_case_sensitive_and_insensitive() {
        let src = "#set heading(numbering: \"1.\")\n= Heading One\n== heading two";
        let ci = find_matches(src, "heading", false);
        assert_eq!(ci.len(), 3);
        let cs = find_matches(src, "Heading", true);
        assert_eq!(cs.len(), 1);
        assert_eq!(&src[cs[0].clone()], "Heading");
    }

    #[test]
    fn diagnostic_squiggle_expands_point_errors() {
        let src = "#let foo = 1\n#bar";
        // Point error on `bar` expands to full identifier `bar`.
        let r = diagnostic_squiggle_range(src, 14..14);
        assert_eq!(&src[r], "bar");
        // Point error at EOF highlights preceding char `r`.
        let eof = diagnostic_squiggle_range(src, src.len()..src.len());
        assert_eq!(&src[eof], "r");
        // Non-empty range is preserved as-is.
        let explicit = diagnostic_squiggle_range(src, 5..8);
        assert_eq!(&src[explicit], "foo");
    }

    #[test]
    fn auto_complete_trigger_detection() {
        assert!(should_auto_complete("#", 1));
        assert!(should_auto_complete("#te", 3));
        assert!(should_auto_complete("@fig", 4));
        assert!(should_auto_complete("#set he", 7));
        assert!(should_auto_complete("#text(fi", 8));
        assert!(!should_auto_complete("plain prose", 11));
        assert!(!should_auto_complete("", 0));
    }

    #[test]
    fn word_and_line_bounds_select_cleanly() {
        let src = "alpha beta-gamma\nsecond line";
        let (ws, we) = word_bounds_at(src, 9);
        assert_eq!(&src[ws..we], "beta-gamma");
        let (ls, le) = line_bounds_at(src, 9);
        assert_eq!(&src[ls..le], "alpha beta-gamma\n");
    }
}
