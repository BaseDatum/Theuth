//! Live Typst document session model (`SEAM Y`).
//!
//! Faithful Rust port of `crates/desktop/ui/src/components/typst/{doc.ts,rpc.ts,useTypstDoc.ts}`:
//! - Opens `.typ` artifacts (`typst_doc_open`), existing engine sessions (`DocTarget::Session`),
//!   or local `.typ` files (`DocTarget::Path`) off the UI thread.
//! - Debounces edits by [`DEBOUNCE_MS`] (150 ms) and coalesces updates with at most one compile
//!   in flight: intermediate texts are skipped and the newest text always wins.
//! - Preserves the last good pages across failing compiles and transport errors; reuses unchanged
//!   `Arc<str>` SVG pages by content hash when the engine replies `svg: ""` ([`merge_pages`]).
//! - Maps engine diagnostics (`1-based line:col`) into UTF-8 byte ranges in `source()`.
//! - Drains pending edits (skipping debounce immediately) before `save()` and `export()`.
//! - Tracks dirty/saved state, optional autosave, external version offers (`ArtifactShown` /
//!   disk changes) with reload/dismiss conflict handling, bidirectional click/cursor jumps, and
//!   non-blocking context-aware completions.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rune::{Tx, Waker};

use crate::typst_doc::complete::{Completion, completions_at};
use crate::typst_doc::text::{
    JumpAnchor, estimate_cursor_position, estimate_source_offset, line_col_to_byte,
    snap_char_boundary, wire_diag_to_typst_diag,
};
use crate::typst_doc::worker::{
    EngineRpcBackend, FileStamp, OpenedPathPayload, SavedOutcome, TypstBackend, TypstWorker,
    WorkerCmd, WorkerEvent,
};
use crate::wire::types;

/// Edit debounce delay before sending `typst_doc_update`, matching `doc.ts` (`DEBOUNCE_MS = 150`).
pub const DEBOUNCE_MS: u64 = 150;

/// External disk modification check interval for `DocTarget::Path` documents.
const FILE_WATCH_INTERVAL: Duration = Duration::from_millis(1_500);

/// Fallback poll wake slice used ONLY while background work is in flight and no Rune `Waker`
/// has been registered yet. Once `set_global_waker` or `TypstDoc::set_waker` is attached,
/// worker replies wake the UI directly without polling.
const NO_WAKER_FALLBACK_SLICE: Duration = Duration::from_millis(25);

/// Cap cached click-jump anchors per source revision.
const MAX_JUMP_ANCHORS: usize = 64;

/// Process-wide Rune event-loop waker registered once from `app::setup`.
fn global_waker_slot() -> &'static Mutex<Option<Waker>> {
    static SLOT: OnceLock<Mutex<Option<Waker>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Register the Rune event-loop [`Waker`] so background Typst worker completions wake `poll`
/// immediately without timer polling. Safe to call once from `app::setup`.
pub fn set_global_waker(waker: Waker) {
    if let Ok(mut g) = global_waker_slot().lock() {
        *g = Some(waker);
    }
}

fn get_global_waker() -> Option<Waker> {
    global_waker_slot().lock().ok().and_then(|g| g.clone())
}

/// What a [`TypstDoc`] opens.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DocTarget {
    /// A `.typ` file on the local filesystem.
    Path(PathBuf),
    /// An engine `.typ` artifact (`call_id`, artifact `id`, or artifact `name`).
    Artifact(String),
    /// An already-open engine Typst document session id.
    Session { id: String },
}

/// One compiled SVG page (`SEAM Y`).
#[derive(Clone, Debug, PartialEq)]
pub struct TypstPage {
    pub index: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub svg: Arc<str>,
}

/// Severity of a Typst compiler diagnostic (`SEAM Y`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagSeverity {
    Error,
    Warning,
}

/// One Typst compiler diagnostic mapped to a UTF-8 byte range in `source()` (`SEAM Y`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypstDiag {
    pub severity: DiagSeverity,
    pub message: String,
    /// Empty string for the main document; otherwise project path, `@ns/name:ver/path`, or
    /// `"theme preamble"`.
    pub file: String,
    pub range: Range<usize>,
    pub hints: Vec<String>,
}

/// High-level compile lifecycle state of a [`TypstDoc`] (`SEAM Y`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompileStatus {
    /// Fetching the artifact / reading the file and running the initial compile.
    #[default]
    Opening,
    /// Recompiling an edit on the background worker.
    Compiling,
    /// Last compile succeeded (warnings may still be present in `diagnostics()`).
    Ok,
    /// Last compile returned compiler errors; the last good `pages()` remain visible.
    Error,
    /// Opening or transport failed (see `open_error()` / `update_error()`).
    Failed,
}

/// Export target format (`SEAM Y`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ExportFormat {
    #[default]
    Pdf,
    Png,
    Svg,
}

impl ExportFormat {
    pub fn to_wire(self) -> types::TypstExportFormat {
        match self {
            Self::Pdf => types::TypstExportFormat::Pdf,
            Self::Png => types::TypstExportFormat::Png,
            Self::Svg => types::TypstExportFormat::Svg,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Png => "png",
            Self::Svg => "svg",
        }
    }
}

/// Progress and outcome of an export request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ExportState {
    #[default]
    Idle,
    Running {
        format: ExportFormat,
        page: Option<usize>,
    },
    Done {
        format: ExportFormat,
        artifact: String,
        name: String,
        paths: Vec<PathBuf>,
        dest: Option<PathBuf>,
    },
    Failed {
        format: ExportFormat,
        error: String,
    },
}

/// Presenter note emitted by `#note[…]` in `@theuth/slides`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypstNote {
    pub page: usize,
    pub text: String,
}

/// A newer (or different) version of the document held while the editor has unsaved edits
/// (`doc.ts` `PendingVersion`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingVersion {
    pub call_id: String,
    pub version: u64,
    pub agent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocPhase {
    Opening,
    Ready,
    Failed,
}

#[derive(Clone, Debug)]
struct PendingExportReq {
    format: ExportFormat,
    page: Option<usize>,
    dest: Option<PathBuf>,
}

/// Merge new engine pages with the previous set, reusing the previous `TypstPage` (`Arc<str>` SVG)
/// wherever the content hash is unchanged and filling empty `svg: ""` replies from the previous
/// copy (`doc.ts` `mergePages`).
pub fn merge_pages(
    prev: &[TypstPage],
    prev_hashes: &[String],
    next: &[types::Page],
) -> (Vec<TypstPage>, Vec<String>) {
    let mut by_hash: HashMap<&str, &TypstPage> = HashMap::with_capacity(prev.len());
    for (page, hash) in prev.iter().zip(prev_hashes.iter()) {
        by_hash.insert(hash.as_str(), page);
    }

    let mut out_pages = Vec::with_capacity(next.len());
    let mut out_hashes = Vec::with_capacity(next.len());

    for p in next {
        let idx = p.index as usize;
        let w = p.width_pt as f32;
        let h = p.height_pt as f32;
        let page = match by_hash.get(p.hash.as_str()) {
            Some(old) if p.svg.is_empty() || p.svg.as_str() == old.svg.as_ref() => {
                if old.index == idx
                    && (old.width_pt - w).abs() < f32::EPSILON
                    && (old.height_pt - h).abs() < f32::EPSILON
                {
                    (*old).clone()
                } else {
                    TypstPage {
                        index: idx,
                        width_pt: w,
                        height_pt: h,
                        svg: Arc::clone(&old.svg),
                    }
                }
            }
            _ => TypstPage {
                index: idx,
                width_pt: w,
                height_pt: h,
                svg: Arc::from(p.svg.as_str()),
            },
        };
        out_pages.push(page);
        out_hashes.push(p.hash.clone());
    }

    (out_pages, out_hashes)
}

/// One open live `.typ` document (`SEAM Y`).
pub struct TypstDoc {
    target: DocTarget,
    worker: TypstWorker,

    /// Lifecycle phase (`opening` | `ready` | `failed` in `doc.ts`).
    phase: DocPhase,
    open_error: Option<String>,
    update_error: Option<String>,
    save_error: Option<String>,

    /// Document metadata.
    name: String,
    version: u64,
    artifact_id: Option<String>,
    /// Owning chat session id for filtering `ArtifactShown` events (`useTypstDoc.ts`).
    owner_session: Option<String>,
    /// Engine Typst document session id (`typ-...`) when backed by `typeset::sessions`.
    session: Option<String>,

    /// Current editor source and last opened/saved baseline (`source != base` => dirty).
    source: String,
    base: String,
    /// Last source text sent to the engine/compiler.
    sent: Option<String>,
    /// Monotonic counter bumped on every source mutation (invalidates jump anchors).
    source_rev: u64,

    /// Last good compile output (preserved when a newer compile fails or transport drops).
    pages: Vec<TypstPage>,
    page_hashes: Vec<String>,
    diagnostics: Vec<TypstDiag>,
    ok: bool,
    millis: u32,
    slides: bool,
    notes: Vec<TypstNote>,

    /// Request pacing & coalescing (`doc.ts` `#gen`, `#timer`, `#inFlight`, `#opening`).
    generation: u64,
    opening_version: Option<u64>,
    debounce_due: Option<Instant>,
    in_flight_update: bool,
    in_flight_open: bool,

    /// Save & export draining.
    saving: bool,
    pending_save: bool,
    in_flight_save: bool,
    autosave_delay: Option<Duration>,
    autosave_due: Option<Instant>,
    pending_export: Option<PendingExportReq>,
    in_flight_export: bool,
    export_state: ExportState,

    /// External version / disk-change conflict handling.
    pending_version: Option<PendingVersion>,
    file_stamp: Option<FileStamp>,
    next_file_watch: Option<Instant>,
    in_flight_path_poll: bool,
    pending_disk_source: Option<(String, Option<FileStamp>)>,

    /// Bidirectional click/cursor jump cache & async exact engine jump delivery.
    jump_anchors: Vec<JumpAnchor>,
    pending_jump: Option<usize>,

    disposed: bool,
}

impl TypstDoc {
    /// Open `target` (`Path`, `Artifact`, or existing `Session`) asynchronously off the UI thread.
    pub fn open(target: DocTarget) -> Self {
        Self::open_with_backend(target, EngineRpcBackend::new(), Instant::now())
    }

    /// Construct a [`TypstDoc`] with a custom [`TypstBackend`] and initial clock (for unit tests).
    pub(crate) fn open_with_backend<B: TypstBackend>(
        target: DocTarget,
        backend: B,
        now: Instant,
    ) -> Self {
        let worker = TypstWorker::spawn(backend, None, get_global_waker);
        let initial_name = match &target {
            DocTarget::Path(p) => p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "document.typ".to_owned()),
            DocTarget::Artifact(id) => id.clone(),
            DocTarget::Session { id } => id.clone(),
        };

        let mut doc = Self {
            target: target.clone(),
            worker,
            phase: DocPhase::Opening,
            open_error: None,
            update_error: None,
            save_error: None,
            name: initial_name,
            version: 0,
            artifact_id: None,
            owner_session: None,
            session: None,
            source: String::new(),
            base: String::new(),
            sent: None,
            source_rev: 0,
            pages: Vec::new(),
            page_hashes: Vec::new(),
            diagnostics: Vec::new(),
            ok: true,
            millis: 0,
            slides: false,
            notes: Vec::new(),
            generation: 0,
            opening_version: None,
            debounce_due: None,
            in_flight_update: false,
            in_flight_open: false,
            saving: false,
            pending_save: false,
            in_flight_save: false,
            autosave_delay: None,
            autosave_due: None,
            pending_export: None,
            in_flight_export: false,
            export_state: ExportState::Idle,
            pending_version: None,
            file_stamp: None,
            next_file_watch: None,
            in_flight_path_poll: false,
            pending_disk_source: None,
            jump_anchors: Vec::new(),
            pending_jump: None,
            disposed: false,
        };
        doc.begin_open(target, None, now);
        doc
    }

    /// Construct a ready in-memory [`TypstDoc`] for headless scenes without starting an RPC open.
    #[allow(clippy::too_many_arguments)]
    pub fn from_fixture(
        target: DocTarget,
        name: String,
        version: u64,
        source: String,
        base: String,
        pages: Vec<TypstPage>,
        diagnostics: Vec<TypstDiag>,
        ok: bool,
        millis: u32,
        slides: bool,
        notes: Vec<TypstNote>,
    ) -> Self {
        let worker = TypstWorker::spawn(EngineRpcBackend::new(), None, get_global_waker);
        let page_hashes = pages.iter().map(|p| format!("fix-{}", p.index)).collect();
        Self {
            target,
            worker,
            phase: DocPhase::Ready,
            open_error: None,
            update_error: None,
            save_error: None,
            name,
            version,
            artifact_id: Some("art-typst-fixture".to_owned()),
            owner_session: None,
            session: Some("typ-fixture".to_owned()),
            sent: Some(source.clone()),
            source,
            base,
            source_rev: 1,
            pages,
            page_hashes,
            diagnostics,
            ok,
            millis,
            slides,
            notes,
            generation: 1,
            opening_version: None,
            debounce_due: None,
            in_flight_update: false,
            in_flight_open: false,
            saving: false,
            pending_save: false,
            in_flight_save: false,
            autosave_delay: None,
            autosave_due: None,
            pending_export: None,
            in_flight_export: false,
            export_state: ExportState::Idle,
            pending_version: None,
            file_stamp: None,
            next_file_watch: None,
            in_flight_path_poll: false,
            pending_disk_source: None,
            jump_anchors: Vec::new(),
            pending_jump: None,
            disposed: false,
        }
    }

    /// Attach initial metadata known from an `Artifact` record (chat session, file name, version)
    /// before `typst_doc_open` settles, mirroring `new TypstDoc(rpc, { name, version })`.
    pub fn set_doc_context(
        &mut self,
        owner_session: Option<String>,
        name: Option<String>,
        version: Option<u64>,
    ) {
        if owner_session.is_some() {
            self.owner_session = owner_session;
        }
        if let Some(n) = name
            && !n.is_empty()
        {
            self.name = n;
        }
        if let Some(v) = version {
            if self.phase == DocPhase::Opening {
                self.opening_version = Some(v);
            }
            if self.version == 0 {
                self.version = v;
            }
        }
    }

    /// Attach a per-document Rune [`Waker`] so worker completions wake the UI loop directly.
    pub fn set_waker(&mut self, waker: Waker) {
        self.worker.set_waker(waker);
    }

    /// Configure optional autosave after edits go idle (`None` = explicit save only, matching
    /// React's ⌘S / "Save version" button).
    pub fn set_autosave(&mut self, delay: Option<Duration>) {
        self.autosave_delay = delay;
        if delay.is_none() {
            self.autosave_due = None;
        }
    }

    /// Current document source text.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Current saved artifact/document version number.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Apply a UTF-8 byte-range edit to the source text, arming the 150 ms compile debounce.
    ///
    /// Out-of-bounds or mid-codepoint offsets are safely clamped to valid UTF-8 char boundaries.
    pub fn apply_edit(&mut self, range: Range<usize>, text: &str) {
        self.apply_edit_at(range, text, Instant::now());
    }

    pub(crate) fn apply_edit_at(&mut self, range: Range<usize>, text: &str, now: Instant) {
        let start = snap_char_boundary(&self.source, range.start);
        let end = snap_char_boundary(&self.source, range.end.max(start));
        if &self.source[start..end] == text {
            return;
        }
        self.source.replace_range(start..end, text);
        self.on_source_edited(now);
    }

    /// Replace the entire document source text, arming the 150 ms compile debounce.
    pub fn set_source(&mut self, text: String) {
        self.set_source_at(text, Instant::now());
    }

    pub(crate) fn set_source_at(&mut self, text: String, now: Instant) {
        if text == self.source {
            return;
        }
        self.source = text;
        self.on_source_edited(now);
    }

    /// Last successfully compiled pages (preserved across failing compiles and transport errors).
    pub fn pages(&self) -> &[TypstPage] {
        &self.pages
    }

    /// Diagnostics from the newest compile, with UTF-8 byte ranges into `source()`.
    pub fn diagnostics(&self) -> &[TypstDiag] {
        &self.diagnostics
    }

    /// Current high-level compile status (`Opening`, `Compiling`, `Ok`, `Error`, `Failed`).
    pub fn status(&self) -> CompileStatus {
        match self.phase {
            DocPhase::Opening => CompileStatus::Opening,
            DocPhase::Failed => CompileStatus::Failed,
            DocPhase::Ready => {
                if self.in_flight_update {
                    CompileStatus::Compiling
                } else if self.update_error.is_some() {
                    CompileStatus::Failed
                } else if !self.ok {
                    CompileStatus::Error
                } else {
                    CompileStatus::Ok
                }
            }
        }
    }

    /// Drain background worker replies and advance debounce/autosave/watch timers.
    ///
    /// Returns `true` ONLY when visible state changed so idle windows do zero unnecessary redraws.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let now = Instant::now();
        self.poll_at(now, |dur| tx.wake_after(dur))
    }

    /// Deterministic testable core of [`Self::poll`].
    pub(crate) fn poll_at(&mut self, now: Instant, mut wake: impl FnMut(Duration)) -> bool {
        if self.disposed {
            return false;
        }

        let mut changed = false;

        // 1. Drain all ready background worker replies.
        while let Some(ev) = self.worker.try_recv() {
            if self.handle_worker_event(ev, now) {
                changed = true;
            }
        }

        // 2. Fire edit debounce deadline if due (`DEBOUNCE_MS = 150`).
        if let Some(due) = self.debounce_due
            && now >= due
        {
            self.debounce_due = None;
            if self.pump() {
                changed = true;
            }
        }

        // 3. Fire optional autosave deadline if due.
        if let Some(due) = self.autosave_due
            && now >= due
        {
            self.autosave_due = None;
            if self.phase == DocPhase::Ready && self.is_dirty() && !self.saving {
                self.save();
                changed = true;
            }
        }

        // 4. Periodic external file change check for `DocTarget::Path` (off-thread).
        if let DocTarget::Path(path) = &self.target
            && self.phase == DocPhase::Ready
            && !self.in_flight_save
            && !self.in_flight_path_poll
            && let Some(due) = self.next_file_watch
            && now >= due
        {
            self.in_flight_path_poll = true;
            self.next_file_watch = Some(now + FILE_WATCH_INTERVAL);
            self.worker.send(WorkerCmd::PollPathChange {
                generation: self.generation,
                path: path.clone(),
                known_stamp: self.file_stamp,
            });
        }

        // 5. Schedule the single nearest future wake needed (never spin when idle).
        let mut next_wait: Option<Duration> = None;
        let mut consider = |d: Duration| {
            next_wait = Some(match next_wait {
                Some(cur) => cur.min(d),
                None => d,
            });
        };

        if let Some(due) = self.debounce_due {
            consider(due.saturating_duration_since(now).max(Duration::from_millis(1)));
        }
        if let Some(due) = self.autosave_due {
            consider(due.saturating_duration_since(now).max(Duration::from_millis(1)));
        }
        if matches!(self.target, DocTarget::Path(_))
            && self.phase == DocPhase::Ready
            && let Some(due) = self.next_file_watch
        {
            consider(due.saturating_duration_since(now).max(Duration::from_millis(50)));
        }
        if self.has_in_flight_work() && !self.has_any_waker() {
            consider(NO_WAKER_FALLBACK_SLICE);
        }

        if let Some(wait) = next_wait {
            wake(wait);
        }

        changed
    }

    /// Save the current source as a new artifact version (`typst_doc_save`) or write back to disk
    /// (`DocTarget::Path`).
    ///
    /// Matches `doc.ts` `#drain()`: immediately flushes any debounced edit before issuing the save
    /// so the saved version always matches the editor's current text.
    pub fn save(&mut self) {
        if self.disposed || self.phase != DocPhase::Ready {
            return;
        }
        match &self.target {
            DocTarget::Artifact(_) | DocTarget::Session { .. } => {
                if self.session.is_none() {
                    return;
                }
            }
            DocTarget::Path(_) => {}
        }

        self.saving = true;
        self.save_error = None;
        self.pending_save = true;
        self.debounce_due = None;
        self.autosave_due = None;
        self.advance_drain();
    }

    /// Export the current document (`Pdf`, `Png`, or `Svg`), draining pending edits first.
    ///
    /// If `dest` is `Some(path)`, the exported file is copied to `dest` on the background worker.
    /// For single-page PNG/SVG export, use [`Self::export_page`].
    pub fn export(&mut self, format: ExportFormat, dest: Option<PathBuf>) {
        self.export_page(format, None, dest);
    }

    /// Export the current document (or a specific 0-based `page` for `Png`/`Svg`), draining
    /// pending edits first (`doc.ts` `export(format, page?)`).
    pub fn export_page(
        &mut self,
        format: ExportFormat,
        page: Option<usize>,
        dest: Option<PathBuf>,
    ) {
        if self.disposed || self.phase != DocPhase::Ready {
            return;
        }
        match &self.target {
            DocTarget::Artifact(_) | DocTarget::Session { .. } => {
                if self.session.is_none() {
                    return;
                }
            }
            DocTarget::Path(_) => {}
        }

        let page_arg = match format {
            ExportFormat::Pdf => None,
            ExportFormat::Png | ExportFormat::Svg => page,
        };
        self.export_state = ExportState::Running {
            format,
            page: page_arg,
        };
        self.pending_export = Some(PendingExportReq {
            format,
            page: page_arg,
            dest,
        });
        self.debounce_due = None;
        self.advance_drain();
    }

    /// Context-aware Typst completions at UTF-8 byte offset `cursor` in `source()`.
    ///
    /// Always non-blocking (< 0.1 ms).
    pub fn completions(&self, cursor: usize) -> Vec<Completion> {
        completions_at(&self.source, cursor)
    }

    /// Map a click at `(x_pt, y_pt)` on 0-based `page` to a UTF-8 byte offset in `source()`.
    ///
    /// Never blocks the UI thread: returns an exact cached engine jump offset if available within
    /// 4 pt, otherwise computes a fast structural/proportional source offset immediately while
    /// also dispatching `typst_doc_jump` to the background worker so [`Self::take_pending_jump`]
    /// receives the exact `typst-ide` position when it arrives.
    pub fn jump_from_click(&self, page: usize, x_pt: f32, y_pt: f32) -> Option<usize> {
        if self.pages.is_empty()
            || page >= self.pages.len()
            || !x_pt.is_finite()
            || !y_pt.is_finite()
        {
            return None;
        }

        let has_close_anchor = self.jump_anchors.iter().any(|a| {
            a.page == page && {
                let dx = a.x_pt - x_pt;
                let dy = a.y_pt - y_pt;
                dx * dx + dy * dy <= 16.0
            }
        });

        if !has_close_anchor
            && !self.disposed
            && let Some(session) = &self.session
        {
            self.worker.send(WorkerCmd::JumpFromClick {
                generation: self.generation,
                source_rev: self.source_rev,
                session: session.clone(),
                page,
                x_pt,
                y_pt,
            });
        }

        estimate_source_offset(
            &self.source,
            &self.pages,
            page,
            x_pt,
            y_pt,
            &self.jump_anchors,
        )
    }

    /// Explicitly request an asynchronous exact `typst_doc_jump` from the engine; the resulting
    /// byte offset is delivered via [`Self::take_pending_jump`] after [`Self::poll`].
    pub fn request_jump_from_click(&mut self, page: usize, x_pt: f32, y_pt: f32) {
        if self.disposed || page >= self.pages.len() || !x_pt.is_finite() || !y_pt.is_finite() {
            return;
        }
        if let Some(session) = &self.session {
            self.worker.send(WorkerCmd::JumpFromClick {
                generation: self.generation,
                source_rev: self.source_rev,
                session: session.clone(),
                page,
                x_pt,
                y_pt,
            });
        } else if let Some(off) = estimate_source_offset(
            &self.source,
            &self.pages,
            page,
            x_pt,
            y_pt,
            &self.jump_anchors,
        ) {
            self.pending_jump = Some(off);
        }
    }

    /// Consume the latest exact editor byte offset returned by `typst_doc_jump`, if any.
    pub fn take_pending_jump(&mut self) -> Option<usize> {
        self.pending_jump.take()
    }

    /// Map an editor UTF-8 byte offset `cursor` to a preview position `(page_index, x_pt, y_pt)`.
    ///
    /// Always non-blocking.
    pub fn jump_from_cursor(&self, cursor: usize) -> Option<(usize, f32, f32)> {
        estimate_cursor_position(&self.source, &self.pages, cursor, &self.jump_anchors)
    }

    // -----------------------------------------------------------------------
    // Parity accessors & versioning / conflict / lifecycle controls (`doc.ts`)
    // -----------------------------------------------------------------------

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn target(&self) -> &DocTarget {
        &self.target
    }

    pub fn artifact_id(&self) -> Option<&str> {
        self.artifact_id.as_deref()
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// True when the editor has unsaved edits (`source != base`, matching `doc.ts`).
    pub fn is_dirty(&self) -> bool {
        self.source != self.base
    }

    pub fn is_opening(&self) -> bool {
        self.phase == DocPhase::Opening
    }

    pub fn is_ready(&self) -> bool {
        self.phase == DocPhase::Ready
    }

    pub fn is_failed(&self) -> bool {
        self.phase == DocPhase::Failed
    }

    pub fn is_compiling(&self) -> bool {
        self.in_flight_update
    }

    pub fn is_ok(&self) -> bool {
        self.ok
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn open_error(&self) -> Option<&str> {
        self.open_error.as_deref()
    }

    pub fn update_error(&self) -> Option<&str> {
        self.update_error.as_deref()
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    pub fn millis(&self) -> u32 {
        self.millis
    }

    pub fn is_slides(&self) -> bool {
        self.slides
    }

    pub fn notes(&self) -> &[TypstNote] {
        &self.notes
    }

    pub fn page_hash(&self, index: usize) -> Option<&str> {
        self.page_hashes.get(index).map(String::as_str)
    }

    pub fn export_state(&self) -> &ExportState {
        &self.export_state
    }

    pub fn clear_export_state(&mut self) {
        if !matches!(self.export_state, ExportState::Running { .. }) {
            self.export_state = ExportState::Idle;
        }
    }

    pub fn pending_version(&self) -> Option<&PendingVersion> {
        self.pending_version.as_ref()
    }

    /// Offer another version of this document (agent showed a new version, or host switched
    /// version): reloads immediately when the editor is clean, else holds it as `pending_version`
    /// for the user's Reload / Keep editing banner (`doc.ts` `offer`).
    pub fn offer_version(&mut self, next: PendingVersion) {
        if self.disposed {
            return;
        }
        if next.version == self.version || self.opening_version == Some(next.version) {
            return;
        }
        if self
            .pending_version
            .as_ref()
            .is_some_and(|p| p.version == next.version)
        {
            return;
        }
        if next.agent && next.version < self.version {
            return;
        }
        if self.phase == DocPhase::Ready && self.is_dirty() {
            self.pending_version = Some(next);
        } else {
            let call_id = next.call_id;
            let version = next.version;
            self.begin_open(DocTarget::Artifact(call_id), Some(version), Instant::now());
        }
    }

    /// Feed a live `Event::ArtifactShown` bus notification into this document (`useTypstDoc.ts`).
    pub fn on_artifact_shown(&mut self, session: &str, artifact: &types::Artifact) {
        if self.disposed {
            return;
        }
        if let Some(owner) = &self.owner_session
            && owner != session
        {
            return;
        }
        if artifact.name != self.name {
            return;
        }
        self.offer_version(PendingVersion {
            call_id: artifact.call_id.clone(),
            version: u64::from(artifact.version),
            agent: true,
        });
    }

    /// Accept the held pending version (or external disk change), dropping unsaved edits
    /// (`doc.ts` `reload`).
    pub fn reload_pending(&mut self) {
        let Some(p) = self.pending_version.take() else {
            return;
        };
        if let Some((disk_source, stamp)) = self.pending_disk_source.take() {
            self.file_stamp = stamp;
            self.source = disk_source.clone();
            self.base = disk_source;
            self.version = p.version;
            self.source_rev = self.source_rev.saturating_add(1);
            self.jump_anchors.clear();
            self.debounce_due = None;
            self.autosave_due = None;
            let _ = self.pump();
            return;
        }
        self.begin_open(
            DocTarget::Artifact(p.call_id),
            Some(p.version),
            Instant::now(),
        );
    }

    /// Keep editing and dismiss the pending version banner (`doc.ts` `dismissPending`).
    pub fn dismiss_pending(&mut self) {
        self.pending_version = None;
        self.pending_disk_source = None;
    }

    /// Retry opening the current target after an open failure (`TypstDocPane.tsx` Retry button).
    pub fn retry_open(&mut self) {
        let target = self.target.clone();
        self.begin_open(target, self.opening_version, Instant::now());
    }

    /// Reopen this document handle against a new target, closing any existing engine session.
    pub fn reopen(&mut self, target: DocTarget) {
        self.begin_open(target, None, Instant::now());
    }

    /// Close any open engine session and mark this document disposed (`doc.ts` `dispose`).
    pub fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.generation = self.generation.saturating_add(1);
        self.debounce_due = None;
        self.autosave_due = None;
        self.close_session();
        self.disposed = true;
    }

    // -----------------------------------------------------------------------
    // Internal state machine
    // -----------------------------------------------------------------------

    fn begin_open(&mut self, target: DocTarget, version: Option<u64>, now: Instant) {
        self.generation = self.generation.saturating_add(1);
        let generation = self.generation;
        self.opening_version = version;
        self.debounce_due = None;
        self.autosave_due = None;
        self.in_flight_update = false;
        self.in_flight_save = false;
        self.in_flight_export = false;
        self.in_flight_path_poll = false;
        self.pending_save = false;
        self.pending_export = None;
        self.pending_version = None;
        self.pending_disk_source = None;
        self.saving = false;
        self.open_error = None;
        self.update_error = None;
        self.save_error = None;
        self.jump_anchors.clear();
        self.pending_jump = None;
        self.close_session();
        self.target = target.clone();

        match target {
            DocTarget::Artifact(artifact) => {
                self.phase = DocPhase::Opening;
                self.in_flight_open = true;
                self.worker
                    .send(WorkerCmd::OpenArtifact { generation, artifact });
            }
            DocTarget::Path(path) => {
                if let Some(fname) = path.file_name() {
                    self.name = fname.to_string_lossy().into_owned();
                }
                self.phase = DocPhase::Opening;
                self.in_flight_open = true;
                self.next_file_watch = Some(now + FILE_WATCH_INTERVAL);
                self.worker.send(WorkerCmd::OpenPath { generation, path });
            }
            DocTarget::Session { id } => {
                self.session = Some(id);
                self.phase = DocPhase::Ready;
                self.in_flight_open = false;
                self.ok = true;
                self.sent = Some(self.source.clone());
            }
        }
    }

    fn close_session(&mut self) {
        let session = self.session.take();
        self.sent = None;
        if let Some(session) = session {
            self.worker.send(WorkerCmd::CloseSession { session });
        }
    }

    fn on_source_edited(&mut self, now: Instant) {
        self.source_rev = self.source_rev.saturating_add(1);
        self.jump_anchors.clear();
        self.save_error = None;
        self.debounce_due = Some(now + Duration::from_millis(DEBOUNCE_MS));
        if let Some(delay) = self.autosave_delay {
            self.autosave_due = Some(now + delay);
        }
    }

    fn needs_update_push(&self) -> bool {
        self.sent.as_deref() != Some(self.source.as_str())
    }

    /// Send the newest text unless it is already the engine's or a compile is already in flight
    /// (`doc.ts` `#pump`). Returns `true` if `compiling` transitioned from `false` to `true`.
    fn pump(&mut self) -> bool {
        if self.disposed || self.in_flight_update || self.phase != DocPhase::Ready {
            return false;
        }
        if !self.needs_update_push() {
            return false;
        }

        let text = self.source.clone();
        let generation = self.generation;

        match &self.target {
            DocTarget::Artifact(_) | DocTarget::Session { .. } => {
                let Some(session) = self.session.clone() else {
                    return false;
                };
                self.sent = Some(text.clone());
                self.in_flight_update = true;
                self.worker.send(WorkerCmd::UpdateSession {
                    generation,
                    session,
                    source: text,
                });
                true
            }
            DocTarget::Path(_) => {
                self.sent = Some(text.clone());
                self.in_flight_update = true;
                self.worker.send(WorkerCmd::CompileSource {
                    generation,
                    source: text,
                });
                true
            }
        }
    }

    /// Advance drained save/export operations once every edit has been delivered (`doc.ts` `#drain`).
    fn advance_drain(&mut self) {
        if self.disposed || self.phase != DocPhase::Ready {
            return;
        }
        if !self.pending_save && self.pending_export.is_none() {
            return;
        }

        // Flush any unsent text immediately (skipping debounce).
        if !self.in_flight_update && self.needs_update_push() {
            self.debounce_due = None;
            let _ = self.pump();
            return;
        }
        if self.in_flight_update {
            return;
        }

        // Engine / compiler now holds the latest source: dispatch pending save and/or export.
        if self.pending_save && !self.in_flight_save {
            self.pending_save = false;
            self.in_flight_save = true;
            let saved_source = self.sent.clone().unwrap_or_else(|| self.source.clone());
            let generation = self.generation;
            match &self.target {
                DocTarget::Artifact(_) | DocTarget::Session { .. } => {
                    if let Some(session) = self.session.clone() {
                        self.worker.send(WorkerCmd::SaveSession {
                            generation,
                            session,
                            saved_source,
                        });
                    } else {
                        self.in_flight_save = false;
                        self.saving = false;
                    }
                }
                DocTarget::Path(path) => {
                    self.worker.send(WorkerCmd::SavePath {
                        generation,
                        path: path.clone(),
                        saved_source,
                    });
                }
            }
        }

        if !self.in_flight_export
            && let Some(req) = self.pending_export.take()
        {
            self.in_flight_export = true;
            let generation = self.generation;
            let (session, source) = match &self.target {
                DocTarget::Artifact(_) | DocTarget::Session { .. } => {
                    (self.session.clone(), None)
                }
                DocTarget::Path(_) => (None, Some(self.source.clone())),
            };
            self.worker.send(WorkerCmd::Export {
                generation,
                session,
                source,
                format: req.format,
                page: req.page,
                dest: req.dest,
            });
        }
    }

    fn apply_compile_output(&mut self, out: types::CompileOutput) {
        if out.ok {
            let (pages, hashes) = merge_pages(&self.pages, &self.page_hashes, &out.pages);
            self.pages = pages;
            self.page_hashes = hashes;
            self.slides = out.slides;
            self.notes = out
                .notes
                .into_iter()
                .map(|n| TypstNote {
                    page: n.page as usize,
                    text: n.text,
                })
                .collect();
        }
        self.ok = out.ok;
        self.diagnostics = out
            .diagnostics
            .iter()
            .map(|d| wire_diag_to_typst_diag(&self.source, d))
            .collect();
        self.millis = out.millis;
        self.update_error = None;
    }

    fn handle_worker_event(&mut self, ev: WorkerEvent, now: Instant) -> bool {
        match ev {
            WorkerEvent::OpenedArtifact { generation, result } => {
                if generation != self.generation {
                    if let Ok(opened) = result {
                        self.worker.send(WorkerCmd::CloseSession {
                            session: opened.session,
                        });
                    }
                    return false;
                }
                self.in_flight_open = false;
                self.opening_version = None;
                match result {
                    Ok(opened) => {
                        self.session = Some(opened.session);
                        self.artifact_id = Some(opened.artifact);
                        self.name = opened.name;
                        self.version = u64::from(opened.version);
                        self.source = opened.source.clone();
                        self.base = opened.source.clone();
                        self.sent = Some(opened.source);
                        self.source_rev = self.source_rev.saturating_add(1);
                        self.phase = DocPhase::Ready;
                        self.open_error = None;
                        self.apply_compile_output(opened.output);
                        true
                    }
                    Err(err) => {
                        self.phase = DocPhase::Failed;
                        self.open_error = Some(err);
                        true
                    }
                }
            }
            WorkerEvent::OpenedPath {
                generation,
                path: _,
                result,
            } => {
                if generation != self.generation {
                    return false;
                }
                self.in_flight_open = false;
                self.opening_version = None;
                match result {
                    Ok(OpenedPathPayload {
                        source,
                        stamp,
                        compile,
                    }) => {
                        self.file_stamp = stamp;
                        self.next_file_watch = Some(now + FILE_WATCH_INTERVAL);
                        self.source = source.clone();
                        self.base = source.clone();
                        self.sent = Some(source);
                        self.version = self.version.max(1);
                        self.source_rev = self.source_rev.saturating_add(1);
                        self.phase = DocPhase::Ready;
                        self.open_error = None;
                        match compile {
                            Ok(out) => self.apply_compile_output(out),
                            Err(err) => {
                                self.update_error = Some(err);
                            }
                        }
                        true
                    }
                    Err(err) => {
                        self.phase = DocPhase::Failed;
                        self.open_error = Some(err);
                        true
                    }
                }
            }
            WorkerEvent::Updated { generation, result } => {
                if generation != self.generation {
                    return false;
                }
                self.in_flight_update = false;
                match result {
                    Ok(out) => {
                        self.apply_compile_output(out);
                        // Coalescing (`doc.ts` lines 162-164): if newer edits arrived and their
                        // debounce already fired (or a drain is active), send the newest text now.
                        if self.debounce_due.is_none() && self.needs_update_push() {
                            let _ = self.pump();
                        }
                        self.advance_drain();
                    }
                    Err(err) => {
                        self.update_error = Some(err.clone());
                        // Mirror `doc.ts` `#drain()` throwing when an update fails before save/export.
                        if self.pending_save {
                            self.pending_save = false;
                            self.saving = self.in_flight_save;
                            self.save_error = Some(err.clone());
                        }
                        if let Some(req) = self.pending_export.take() {
                            self.export_state = ExportState::Failed {
                                format: req.format,
                                error: err,
                            };
                        }
                        if self.debounce_due.is_none() && self.needs_update_push() {
                            let _ = self.pump();
                        }
                    }
                }
                true
            }
            WorkerEvent::Saved {
                generation,
                saved_source,
                result,
            } => {
                if generation != self.generation {
                    return false;
                }
                self.in_flight_save = false;
                match result {
                    Ok(SavedOutcome::Artifact { artifact, version }) => {
                        self.base = saved_source;
                        self.artifact_id = Some(artifact);
                        self.version = u64::from(version);
                        self.save_error = None;
                    }
                    Ok(SavedOutcome::Path { stamp }) => {
                        self.base = saved_source;
                        self.file_stamp = stamp;
                        self.version = self.version.saturating_add(1);
                        self.save_error = None;
                    }
                    Err(err) => {
                        self.save_error = Some(err);
                    }
                }
                self.advance_drain();
                self.saving = self.in_flight_save || self.pending_save;
                true
            }
            WorkerEvent::Exported {
                generation,
                format,
                dest,
                result,
            } => {
                if generation != self.generation {
                    return false;
                }
                self.in_flight_export = false;
                self.export_state = match result {
                    Ok(exported) => ExportState::Done {
                        format,
                        artifact: exported.artifact,
                        name: exported.name,
                        paths: exported.paths.into_iter().map(PathBuf::from).collect(),
                        dest,
                    },
                    Err(error) => ExportState::Failed { format, error },
                };
                self.advance_drain();
                true
            }
            WorkerEvent::Jumped {
                generation,
                source_rev,
                page,
                x_pt,
                y_pt,
                result,
            } => {
                if generation != self.generation || source_rev != self.source_rev {
                    return false;
                }
                match result {
                    Ok(Some(hit)) => {
                        let byte_offset =
                            line_col_to_byte(&self.source, hit.line as usize, hit.col as usize);
                        if self.jump_anchors.len() >= MAX_JUMP_ANCHORS {
                            self.jump_anchors.remove(0);
                        }
                        self.jump_anchors.push(JumpAnchor {
                            page,
                            x_pt,
                            y_pt,
                            byte_offset,
                        });
                        self.pending_jump = Some(byte_offset);
                        true
                    }
                    Ok(None) | Err(_) => false,
                }
            }
            WorkerEvent::ExternalPathChanged {
                generation,
                path,
                source,
                stamp,
            } => {
                if generation != self.generation {
                    return false;
                }
                self.in_flight_path_poll = false;
                self.file_stamp = stamp;
                if source == self.source {
                    return false;
                }
                if !self.is_dirty() {
                    self.source = source.clone();
                    self.base = source;
                    self.version = self.version.saturating_add(1);
                    self.source_rev = self.source_rev.saturating_add(1);
                    self.jump_anchors.clear();
                    self.pending_version = None;
                    self.pending_disk_source = None;
                    self.debounce_due = None;
                    let _ = self.pump();
                } else {
                    self.pending_version = Some(PendingVersion {
                        call_id: path.display().to_string(),
                        version: self.version.saturating_add(1),
                        agent: false,
                    });
                    self.pending_disk_source = Some((source, stamp));
                }
                true
            }
            WorkerEvent::PathPollUnchanged { generation } => {
                if generation == self.generation {
                    self.in_flight_path_poll = false;
                }
                false
            }
        }
    }

    fn has_in_flight_work(&self) -> bool {
        self.in_flight_open
            || self.in_flight_update
            || self.in_flight_save
            || self.in_flight_export
            || self.in_flight_path_poll
    }

    fn has_any_waker(&self) -> bool {
        self.worker.has_local_waker() || get_global_waker().is_some()
    }
}

impl Drop for TypstDoc {
    fn drop(&mut self) {
        self.dispose();
    }
}

// ---------------------------------------------------------------------------
// Unit tests (full port of crates/desktop/ui/src/components/typst/doc.test.ts)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Condvar, Mutex};

    use super::*;

    fn wire_page(index: u32, hash: &str, svg: Option<&str>) -> types::Page {
        types::Page {
            index,
            hash: hash.to_owned(),
            width_pt: 595.0,
            height_pt: 842.0,
            svg: svg
                .map(str::to_owned)
                .unwrap_or_else(|| format!("<svg>{hash}</svg>")),
        }
    }

    fn wire_out(pages: Vec<types::Page>) -> types::CompileOutput {
        types::CompileOutput {
            key: "k".to_owned(),
            ok: true,
            pages,
            diagnostics: Vec::new(),
            notes: Vec::new(),
            slides: false,
            cached: false,
            millis: 12,
        }
    }

    fn wire_opened(session: &str, artifact: &str, version: u32, source: &str) -> types::TypstDocOpened {
        types::TypstDocOpened {
            session: session.to_owned(),
            artifact: artifact.to_owned(),
            version,
            name: "report.typ".to_owned(),
            source: source.to_owned(),
            output: wire_out(vec![wire_page(0, "a", None)]),
        }
    }

    struct PendingUpdate {
        session: String,
        source: String,
        reply: Arc<(Mutex<Option<Result<types::CompileOutput, String>>>, Condvar)>,
    }

    #[derive(Default)]
    struct MockLog {
        opens: Vec<String>,
        open_replies: VecDeque<Result<types::TypstDocOpened, String>>,
        updates: Vec<PendingUpdate>,
        saves: Vec<String>,
        closes: Vec<String>,
        jumps: Vec<(String, u32, f64, f64)>,
        exports: Vec<(Option<String>, types::TypstExportFormat, Option<u32>)>,
    }

    struct MockBackend {
        log: Arc<(Mutex<MockLog>, Condvar)>,
    }

    impl MockBackend {
        fn new(first_open: types::TypstDocOpened) -> (Self, Arc<(Mutex<MockLog>, Condvar)>) {
            let mut log = MockLog::default();
            log.open_replies.push_back(Ok(first_open));
            let shared = Arc::new((Mutex::new(log), Condvar::new()));
            (
                Self {
                    log: Arc::clone(&shared),
                },
                shared,
            )
        }
    }

    impl TypstBackend for MockBackend {
        fn open_artifact(&mut self, artifact: &str) -> Result<types::TypstDocOpened, String> {
            let (lock, cv) = &*self.log;
            let mut g = lock.lock().unwrap();
            g.opens.push(artifact.to_owned());
            let res = g
                .open_replies
                .pop_front()
                .unwrap_or_else(|| Ok(wire_opened("s-default", artifact, 1, "= Hi")));
            cv.notify_all();
            res
        }

        fn update_session(
            &mut self,
            session: &str,
            source: &str,
        ) -> Result<types::CompileOutput, String> {
            let reply = Arc::new((Mutex::new(None), Condvar::new()));
            {
                let (lock, cv) = &*self.log;
                let mut g = lock.lock().unwrap();
                g.updates.push(PendingUpdate {
                    session: session.to_owned(),
                    source: source.to_owned(),
                    reply: Arc::clone(&reply),
                });
                cv.notify_all();
            }
            let (rlock, rcv) = &*reply;
            let mut rg = rlock.lock().unwrap();
            while rg.is_none() {
                rg = rcv.wait(rg).unwrap();
            }
            rg.take().unwrap()
        }

        fn save_session(&mut self, session: &str) -> Result<types::TypstDocSaved, String> {
            let (lock, cv) = &*self.log;
            let mut g = lock.lock().unwrap();
            g.saves.push(session.to_owned());
            cv.notify_all();
            Ok(types::TypstDocSaved {
                artifact: "call-2".to_owned(),
                version: 2,
            })
        }

        fn jump_session(
            &mut self,
            session: &str,
            page: u32,
            x_pt: f64,
            y_pt: f64,
        ) -> Result<Option<types::TypstJump>, String> {
            let (lock, cv) = &*self.log;
            let mut g = lock.lock().unwrap();
            g.jumps.push((session.to_owned(), page, x_pt, y_pt));
            cv.notify_all();
            Ok(Some(types::TypstJump { line: 3, col: 5 }))
        }

        fn close_session(&mut self, session: &str) {
            let (lock, cv) = &*self.log;
            let mut g = lock.lock().unwrap();
            g.closes.push(session.to_owned());
            cv.notify_all();
        }

        fn compile_source(&mut self, _source: &str) -> Result<types::CompileOutput, String> {
            Ok(wire_out(vec![wire_page(0, "p0", None)]))
        }

        fn export(
            &mut self,
            session: Option<String>,
            _source: Option<String>,
            format: types::TypstExportFormat,
            page: Option<u32>,
            _scale: Option<f32>,
        ) -> Result<types::TypstExported, String> {
            let (lock, cv) = &*self.log;
            let mut g = lock.lock().unwrap();
            g.exports.push((session, format, page));
            cv.notify_all();
            Ok(types::TypstExported {
                artifact: "call-x".to_owned(),
                name: "report.pdf".to_owned(),
                paths: vec!["/a/report.pdf".to_owned()],
            })
        }
    }

    fn wait_for(
        log: &Arc<(Mutex<MockLog>, Condvar)>,
        pred: impl Fn(&MockLog) -> bool,
    ) {
        let (lock, cv) = &**log;
        let mut g = lock.lock().unwrap();
        while !pred(&g) {
            g = cv.wait(g).unwrap();
        }
    }

    fn resolve_update(
        log: &Arc<(Mutex<MockLog>, Condvar)>,
        idx: usize,
        res: Result<types::CompileOutput, String>,
    ) {
        let reply = {
            let (lock, _) = &**log;
            let g = lock.lock().unwrap();
            Arc::clone(&g.updates[idx].reply)
        };
        let (rlock, rcv) = &*reply;
        *rlock.lock().unwrap() = Some(res);
        rcv.notify_all();
    }

    fn poll_until(doc: &mut TypstDoc, now: Instant, pred: impl Fn(&TypstDoc) -> bool) {
        for _ in 0..200 {
            doc.poll_at(now, |_| {});
            if pred(doc) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("condition not met in poll_until");
    }

    #[test]
    fn merge_pages_reuses_arc_and_fills_empty_svg() {
        let prev = vec![
            TypstPage {
                index: 0,
                width_pt: 595.0,
                height_pt: 842.0,
                svg: Arc::from("<svg>a</svg>"),
            },
            TypstPage {
                index: 1,
                width_pt: 595.0,
                height_pt: 842.0,
                svg: Arc::from("<svg>b</svg>"),
            },
        ];
        let prev_hashes = vec!["a".to_owned(), "b".to_owned()];
        let next_wire = vec![
            wire_page(0, "a", Some("")),
            wire_page(1, "c", None),
            wire_page(2, "b", Some("")),
        ];

        let (merged, hashes) = merge_pages(&prev, &prev_hashes, &next_wire);
        assert!(Arc::ptr_eq(&merged[0].svg, &prev[0].svg));
        assert_eq!(merged[1].svg.as_ref(), "<svg>c</svg>");
        assert_eq!(merged[2].index, 2);
        assert!(Arc::ptr_eq(&merged[2].svg, &prev[1].svg));
        assert_eq!(hashes, vec!["a", "c", "b"]);
    }

    #[test]
    fn open_source_pages_version_and_close_on_dispose() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Hi"));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        assert_eq!(log.0.lock().unwrap().opens, vec!["call-1"]);
        assert_eq!(doc.source(), "= Hi");
        assert_eq!(doc.base(), "= Hi");
        assert_eq!(doc.version(), 1);
        assert_eq!(doc.millis(), 12);
        assert_eq!(doc.page_hash(0), Some("a"));

        doc.dispose();
        wait_for(&log, |l| l.closes == vec!["s1"]);
    }

    #[test]
    fn debounces_150ms_and_coalesces_one_in_flight() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Hi"));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        doc.set_source_at("= H".into(), t0);
        doc.set_source_at("= He".into(), t0);
        let t1 = t0 + Duration::from_millis(DEBOUNCE_MS - 1);
        assert!(!doc.poll_at(t1, |_| {}));
        assert!(log.0.lock().unwrap().updates.is_empty());

        let t2 = t0 + Duration::from_millis(DEBOUNCE_MS);
        assert!(doc.poll_at(t2, |_| {}));
        wait_for(&log, |l| l.updates.len() == 1);
        assert_eq!(log.0.lock().unwrap().updates[0].source, "= He");
        assert_eq!(doc.status(), CompileStatus::Compiling);

        // Typing on while in flight: debounce fires, nothing else sent until reply settles.
        doc.set_source_at("= Hel".into(), t2);
        let t3 = t2 + Duration::from_millis(DEBOUNCE_MS);
        doc.poll_at(t3, |_| {});
        doc.set_source_at("= Hell".into(), t3);
        doc.set_source_at("= Hello".into(), t3);
        let t4 = t3 + Duration::from_millis(DEBOUNCE_MS);
        doc.poll_at(t4, |_| {});
        assert_eq!(log.0.lock().unwrap().updates.len(), 1);

        resolve_update(&log, 0, Ok(wire_out(vec![wire_page(0, "b", None)])));
        poll_until(&mut doc, t4, |d| d.page_hash(0) == Some("b"));
        wait_for(&log, |l| l.updates.len() == 2);
        {
            let g = log.0.lock().unwrap();
            assert_eq!(g.updates[0].session, "s1");
            assert_eq!(g.updates[1].session, "s1");
            assert_eq!(g.updates[1].source, "= Hello");
        }

        resolve_update(&log, 1, Ok(wire_out(vec![wire_page(0, "c", None)])));
        poll_until(&mut doc, t4, |d| d.page_hash(0) == Some("c") && !d.is_compiling());
        assert_eq!(doc.status(), CompileStatus::Ok);
    }

    #[test]
    fn reply_while_newer_edit_debouncing_waits_for_timer() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Hi"));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        doc.set_source_at("= A".into(), t0);
        let t1 = t0 + Duration::from_millis(DEBOUNCE_MS);
        doc.poll_at(t1, |_| {});
        wait_for(&log, |l| l.updates.len() == 1);

        // User edits while update #0 is in flight; debounce has NOT expired yet.
        doc.set_source_at("= AB".into(), t1);
        resolve_update(&log, 0, Ok(wire_out(vec![wire_page(0, "a2", None)])));
        poll_until(&mut doc, t1, |d| !d.is_compiling() && d.page_hash(0) == Some("a2"));
        assert_eq!(log.0.lock().unwrap().updates.len(), 1);

        // Once the 150 ms debounce expires, update #1 is dispatched.
        let t2 = t1 + Duration::from_millis(DEBOUNCE_MS);
        assert!(doc.poll_at(t2, |_| {}));
        wait_for(&log, |l| l.updates.len() == 2);
        assert_eq!(log.0.lock().unwrap().updates[1].source, "= AB");

        resolve_update(&log, 1, Ok(wire_out(vec![wire_page(0, "ab", None)])));
        poll_until(&mut doc, t2, |d| !d.is_compiling() && d.page_hash(0) == Some("ab"));
    }

    #[test]
    fn unchanged_pages_keep_arc_across_recompile() {
        let t0 = Instant::now();
        let mut opened = wire_opened("s1", "call-1", 1, "= Hi");
        opened.output = wire_out(vec![wire_page(0, "p1", None), wire_page(1, "p2", None)]);
        let (backend, log) = MockBackend::new(opened);
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        let first_p0 = Arc::clone(&doc.pages()[0].svg);
        let first_p1 = Arc::clone(&doc.pages()[1].svg);

        doc.set_source_at("= Hi!".into(), t0);
        let t1 = t0 + Duration::from_millis(DEBOUNCE_MS);
        doc.poll_at(t1, |_| {});
        wait_for(&log, |l| l.updates.len() == 1);

        // Engine omits svg (`""`) for unchanged hash "p1" and sends new svg for page 1.
        resolve_update(
            &log,
            0,
            Ok(wire_out(vec![
                wire_page(0, "p1", Some("")),
                wire_page(1, "p2-new", None),
            ])),
        );
        poll_until(&mut doc, t1, |d| !d.is_compiling());

        assert!(Arc::ptr_eq(&doc.pages()[0].svg, &first_p0));
        assert!(!Arc::ptr_eq(&doc.pages()[1].svg, &first_p1));
        assert_eq!(doc.pages()[1].svg.as_ref(), "<svg>p2-new</svg>");
    }

    #[test]
    fn failing_compile_and_transport_error_keep_last_good_pages() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Hi"));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());
        let good_svg = Arc::clone(&doc.pages()[0].svg);

        doc.set_source_at("#let = broken".into(), t0);
        let t1 = t0 + Duration::from_millis(DEBOUNCE_MS);
        doc.poll_at(t1, |_| {});
        wait_for(&log, |l| l.updates.len() == 1);

        let diag = types::Diag {
            severity: "error".into(),
            message: "expected pattern".into(),
            hints: Vec::new(),
            file: None,
            line: 1,
            col: 6,
            end_line: 1,
            end_col: 7,
        };
        let mut fail_out = wire_out(Vec::new());
        fail_out.ok = false;
        fail_out.diagnostics = vec![diag];
        resolve_update(&log, 0, Ok(fail_out));

        poll_until(&mut doc, t1, |d| !d.is_compiling());
        assert_eq!(doc.status(), CompileStatus::Error);
        assert!(Arc::ptr_eq(&doc.pages()[0].svg, &good_svg));
        assert_eq!(doc.diagnostics().len(), 1);
        assert_eq!(doc.diagnostics()[0].range, 5..6);

        // Transport failure keeps them too.
        doc.set_source_at("#let x = 1".into(), t1);
        let t2 = t1 + Duration::from_millis(DEBOUNCE_MS);
        doc.poll_at(t2, |_| {});
        wait_for(&log, |l| l.updates.len() == 2);
        resolve_update(&log, 1, Err("socket closed".into()));

        poll_until(&mut doc, t2, |d| !d.is_compiling());
        assert_eq!(doc.status(), CompileStatus::Failed);
        assert_eq!(doc.update_error(), Some("socket closed"));
        assert!(Arc::ptr_eq(&doc.pages()[0].svg, &good_svg));
    }

    #[test]
    fn save_drains_pending_edit_first_then_marks_clean_at_new_version() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Hi"));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        doc.set_source_at("= Saved".into(), t0);
        doc.save();
        wait_for(&log, |l| l.updates.len() == 1);
        assert_eq!(log.0.lock().unwrap().updates[0].source, "= Saved");
        assert!(log.0.lock().unwrap().saves.is_empty());

        resolve_update(&log, 0, Ok(wire_out(vec![wire_page(0, "b", None)])));
        poll_until(&mut doc, t0, |d| !d.is_saving());

        assert_eq!(log.0.lock().unwrap().saves, vec!["s1"]);
        assert_eq!(doc.base(), "= Saved");
        assert_eq!(doc.source(), "= Saved");
        assert_eq!(doc.version(), 2);
        assert!(!doc.is_dirty());
    }

    #[test]
    fn offer_version_reloads_clean_and_holds_for_dirty() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Hi"));
        {
            let mut g = log.0.lock().unwrap();
            g.open_replies
                .push_back(Ok(wire_opened("s2", "call-2", 2, "= Agent")));
            g.open_replies
                .push_back(Ok(wire_opened("s3", "call-3", 3, "= Agent 2")));
        }
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        doc.offer_version(PendingVersion {
            call_id: "call-2".into(),
            version: 2,
            agent: true,
        });
        poll_until(&mut doc, t0, |d| d.is_ready() && d.version() == 2);
        assert_eq!(log.0.lock().unwrap().closes, vec!["s1"]);
        assert_eq!(doc.source(), "= Agent");
        assert!(doc.pending_version().is_none());

        doc.set_source_at("= Mine".into(), t0);
        doc.offer_version(PendingVersion {
            call_id: "call-3".into(),
            version: 3,
            agent: true,
        });
        assert_eq!(doc.pending_version().map(|p| p.version), Some(3));
        assert_eq!(log.0.lock().unwrap().opens.len(), 2);

        // Own version and stale agent version are ignored.
        doc.offer_version(PendingVersion {
            call_id: "call-2".into(),
            version: 2,
            agent: true,
        });
        doc.offer_version(PendingVersion {
            call_id: "call-1".into(),
            version: 1,
            agent: true,
        });
        assert_eq!(doc.pending_version().map(|p| p.version), Some(3));

        doc.reload_pending();
        poll_until(&mut doc, t0, |d| d.is_ready() && d.version() == 3);
        assert_eq!(doc.source(), "= Agent 2");
        assert_eq!(doc.base(), "= Agent 2");
        assert!(doc.pending_version().is_none());
    }

    #[test]
    fn reply_for_closed_session_is_dropped() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Hi"));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        doc.set_source_at("= Late".into(), t0);
        let t1 = t0 + Duration::from_millis(DEBOUNCE_MS);
        doc.poll_at(t1, |_| {});
        wait_for(&log, |l| l.updates.len() == 1);

        doc.dispose();
        resolve_update(&log, 0, Ok(wire_out(vec![wire_page(0, "late", None)])));
        assert!(!doc.poll_at(t1, |_| {}));
        assert_eq!(doc.page_hash(0), Some("a"));
    }

    #[test]
    fn jump_and_export_go_to_open_session() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened(
            "s1",
            "call-1",
            1,
            "= Heading\nSecond line\nThird line here",
        ));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());

        // Non-blocking jump returns an immediate estimate and queues exact engine jump.
        let approx = doc.jump_from_click(0, 72.0, 200.0);
        assert!(approx.is_some());
        wait_for(&log, |l| l.jumps.len() == 1);
        poll_until(&mut doc, t0, |d| d.pending_jump.is_some());
        let exact = doc.take_pending_jump().unwrap();
        // Mock returns line 3, col 5 -> byte offset of 'd' in "Third".
        assert_eq!(exact, line_col_to_byte(doc.source(), 3, 5));

        // Subsequent click within 4 pt uses cached exact anchor immediately.
        assert_eq!(doc.jump_from_click(0, 72.5, 200.5), Some(exact));

        // Cursor -> preview jump hits the cached exact anchor.
        assert_eq!(doc.jump_from_cursor(exact), Some((0, 72.0, 200.0)));

        // Export drains pending edits before calling typst_export.
        doc.set_source_at("= Heading\nUpdated".into(), t0);
        doc.export_page(ExportFormat::Png, Some(0), None);
        wait_for(&log, |l| l.updates.len() == 1);
        assert!(log.0.lock().unwrap().exports.is_empty());

        resolve_update(&log, 0, Ok(wire_out(vec![wire_page(0, "b", None)])));
        poll_until(&mut doc, t0, |d| {
            matches!(d.export_state(), ExportState::Done { .. })
        });
        let g = log.0.lock().unwrap();
        assert_eq!(
            g.exports,
            vec![(Some("s1".to_owned()), types::TypstExportFormat::Png, Some(0))]
        );
    }

    #[test]
    fn apply_edit_clamps_utf8_and_autosave_fires_after_delay() {
        let t0 = Instant::now();
        let (backend, log) = MockBackend::new(wire_opened("s1", "call-1", 1, "= Héllo"));
        let mut doc = TypstDoc::open_with_backend(DocTarget::Artifact("call-1".into()), backend, t0);
        poll_until(&mut doc, t0, |d| d.is_ready());
        doc.set_autosave(Some(Duration::from_millis(500)));

        // Mid-codepoint range (byte 4 is inside 2-byte 'é' at 3..5) clamps safely to 3..5.
        doc.apply_edit_at(4..5, "e", t0);
        assert_eq!(doc.source(), "= Hello");
        assert!(doc.is_dirty());

        let t1 = t0 + Duration::from_millis(500);
        assert!(doc.poll_at(t1, |_| {}));
        wait_for(&log, |l| l.updates.len() == 1);
        resolve_update(&log, 0, Ok(wire_out(vec![wire_page(0, "b", None)])));
        poll_until(&mut doc, t1, |d| !d.is_saving());
        assert!(!doc.is_dirty());
        assert_eq!(doc.version(), 2);
    }
}
