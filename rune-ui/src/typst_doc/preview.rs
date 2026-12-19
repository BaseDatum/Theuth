//! Live Typst paged preview, off-thread SVG rasterization cache, thumbnail `PageStrip`,
//! fullscreen slide `Present` mode, and split live-editing `typst_doc_pane`.
//!
//! Port of `crates/desktop/ui/src/components/typst/{TypstDocPane.tsx, TypstPage.tsx,
//! PageStrip.tsx, Present.tsx, PresentButton.tsx, TypstThumb.tsx, present-keys.ts,
//! present-pages.ts}`.
//!
//! Performance contract:
//! - Zero blocking I/O, RPC, Typst compilation, or SVG/PNG rasterization on the UI thread.
//! - All `svg_rgba_with_options` / `encode_png_rgba8` / file writes run on a dedicated
//!   background worker thread and wake Rune via [`register_waker`].
//! - Raster results are cached by `(content_hash, bucketed_max_side)` with pointer-keyed
//!   hash memoization for `Arc<str>` pages so 60 fps `view()` passes never re-hash SVG text.
//! - [`poll_raster_cache`] and [`poll_live_docs`] return `true` only when visible state changed.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, Drag, El, FileDialogOptions, Key, KeyEvent, Phase, Pixels, ScrollPos,
    ScrollSpec, SurfaceFit, Tx, Waker, col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, radius, sp, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::typst_doc::editor::{
    EditorAction, EditorOpts, JumpTarget, remove_local_editor_state, typst_editor,
};
use crate::typst_doc::session::{
    CompileStatus, DiagSeverity, DocTarget, ExportFormat, ExportState, PendingVersion, TypstDiag,
    TypstDoc, TypstNote, TypstPage,
};
use crate::typst_doc::text::byte_to_line_col;
use crate::ui::tooltip;
use crate::wire::types;

/// CSS reference pixels per typographic point (`96 / 72`).
pub const PX_PER_PT: f32 = 96.0 / 72.0;

/// Below this pane width, Editor and Preview swap full-width via a toolbar toggle
/// instead of rendering side-by-side (matches `COMPACT_PX = 640` in `TypstDocPane.tsx`).
pub const COMPACT_PX: f32 = 640.0;

const ZOOM_MIN_PCT: f32 = 25.0;
const ZOOM_MAX_PCT: f32 = 400.0;
const ZOOM_STEP_PCT: f32 = 25.0;
const PAGE_GAP_PX: f32 = 16.0;
const CANVAS_PAD_PX: f32 = 24.0;
const STRIP_WIDTH_PX: f32 = 104.0;
const THUMB_WIDTH_PX: f32 = 72.0;
const HI_DPI_RASTER_SCALE: f32 = 2.0;
const MAX_RASTER_CACHE_ENTRIES: usize = 160;
const MAX_PTR_HASH_ENTRIES: usize = 512;
const MAX_ERRORS_COLLAPSED: usize = 4;

// ============================================================================
// Off-thread SVG rasterization worker & content-hash LRU cache
// ============================================================================

/// Result of querying the off-thread SVG rasterization cache during `view()`.
#[derive(Clone)]
pub enum RasterLookup {
    /// Exact `(content_hash, bucketed_max_side)` rasterization is ready.
    Ready(Pixels),
    /// Exact target is rasterizing in the background; display this previous frame seamlessly.
    Stale(Pixels),
    /// Rasterization has been queued on the background worker.
    Pending,
    /// Rasterization failed (e.g. malformed SVG).
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RasterKey {
    svg_hash: u64,
    max_side: u32,
}

#[derive(Clone)]
enum RasterEntry {
    Ready(Pixels),
    Failed(String),
}

struct RasterJob {
    key: RasterKey,
    slot: Option<String>,
    svg: Arc<str>,
    high_priority: bool,
}

struct RasterState {
    cache: HashMap<RasterKey, RasterEntry>,
    lru: VecDeque<RasterKey>,
    /// Last successful rasterization per visual slot (e.g. `"doc/page/0"`) so zooming or
    /// live-editing never flashes blank white while the next raster finishes.
    slot_latest: HashMap<String, Pixels>,
    /// Pointer-memoized FNV/DefaultHasher digest for `Arc<str>` pages so repeated `view()`
    /// frames avoid re-hashing tens of kilobytes of SVG markup.
    ptr_hashes: HashMap<(usize, usize), u64>,
    in_flight: HashSet<RasterKey>,
    queue: VecDeque<RasterJob>,
}

impl RasterState {
    fn new() -> Self {
        Self {
            cache: HashMap::new(),
            lru: VecDeque::new(),
            slot_latest: HashMap::new(),
            ptr_hashes: HashMap::new(),
            in_flight: HashSet::new(),
            queue: VecDeque::new(),
        }
    }

    fn touch_lru(&mut self, key: RasterKey) {
        if let Some(pos) = self.lru.iter().position(|k| *k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key);
        while self.lru.len() > MAX_RASTER_CACHE_ENTRIES {
            if let Some(evict) = self.lru.pop_front() {
                self.cache.remove(&evict);
            }
        }
    }

    fn hash_arc_str(&mut self, svg: &Arc<str>) -> u64 {
        let ptr_key = (svg.as_ptr() as usize, svg.len());
        if let Some(&h) = self.ptr_hashes.get(&ptr_key) {
            return h;
        }
        let h = hash_str(svg.as_ref());
        if self.ptr_hashes.len() >= MAX_PTR_HASH_ENTRIES {
            self.ptr_hashes.clear();
        }
        self.ptr_hashes.insert(ptr_key, h);
        h
    }
}

struct RasterHub {
    state: Mutex<RasterState>,
    cv: Condvar,
    waker: Mutex<Option<Waker>>,
    started: AtomicBool,
    dirty: AtomicBool,
}

fn raster_hub() -> &'static RasterHub {
    static HUB: OnceLock<RasterHub> = OnceLock::new();
    HUB.get_or_init(|| RasterHub {
        state: Mutex::new(RasterState::new()),
        cv: Condvar::new(),
        waker: Mutex::new(None),
        started: AtomicBool::new(false),
        dirty: AtomicBool::new(false),
    })
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn bucket_max_side(max_side: u32) -> u32 {
    let rounded = max_side.saturating_add(63) / 64 * 64;
    rounded.clamp(128, 3200)
}

static RASTER_REVISION: AtomicU64 = AtomicU64::new(0);

/// Monotonic revision counter bumped only when an off-thread Typst SVG rasterization finishes.
pub fn raster_revision() -> u64 {
    RASTER_REVISION.load(Ordering::Relaxed)
}

fn wake_ui() {
    RASTER_REVISION.fetch_add(1, Ordering::Relaxed);
    let hub = raster_hub();
    hub.dirty.store(true, Ordering::Release);
    if let Ok(guard) = hub.waker.lock() {
        if let Some(w) = guard.as_ref() {
            w();
        }
    }
}

/// Register the Rune app waker so completed off-thread SVG rasterizations trigger a redraw.
///
/// Call once from `app.rs` `setup` alongside other waker registrations.
pub fn register_waker(waker: Waker) {
    if let Ok(mut guard) = raster_hub().waker.lock() {
        *guard = Some(waker.clone());
    }
    crate::typst_doc::session::set_global_waker(waker);
}

/// Spawn the background SVG rasterization thread eagerly (called from `app.rs` `on_ready`).
pub fn warm_raster_worker() {
    let hub = raster_hub();
    if hub
        .started
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let _ = std::thread::Builder::new()
        .name("typst-svg-raster".into())
        .spawn(move || loop {
            let job = {
                let mut st = match hub.state.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                while st.queue.is_empty() {
                    st = match hub.cv.wait(st) {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                }
                st.queue.pop_front()
            };

            let Some(job) = job else { continue };
            let opts = crate::snapshot::svg_raster_options(job.key.max_side);
            let outcome = match rune::svg_rgba_with_options(job.svg.as_bytes(), &opts) {
                Ok((w, h, rgba)) => RasterEntry::Ready(Pixels::from_rgba(w, h, rgba)),
                Err(err) => RasterEntry::Failed(format!("{err}")),
            };

            {
                let mut st = match hub.state.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                st.in_flight.remove(&job.key);
                if let (Some(slot), RasterEntry::Ready(px)) = (&job.slot, &outcome) {
                    if st.slot_latest.len() > MAX_RASTER_CACHE_ENTRIES * 2 {
                        st.slot_latest.clear();
                    }
                    st.slot_latest.insert(slot.clone(), px.clone());
                }
                st.cache.insert(job.key, outcome);
                st.touch_lru(job.key);
            }

            wake_ui();
        });
}

/// Returns `true` if at least one background SVG rasterization finished since the last poll.
pub fn poll_raster_cache() -> bool {
    raster_hub().dirty.swap(false, Ordering::AcqRel)
}

/// Request off-thread rasterization for an `&Arc<str>` SVG page, returning cached `Pixels`
/// immediately when available, stale slot pixels while upgrading resolution/revisions, or
/// `RasterLookup::Pending` after queuing the background job.
pub fn request_svg_arc_pixels(
    slot: Option<&str>,
    svg: &Arc<str>,
    max_side: u32,
    high_priority: bool,
) -> RasterLookup {
    if svg.is_empty() {
        return RasterLookup::Pending;
    }
    warm_raster_worker();

    let bucket = bucket_max_side(max_side);
    let hub = raster_hub();
    let mut st = match hub.state.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let svg_hash = st.hash_arc_str(svg);
    let key = RasterKey {
        svg_hash,
        max_side: bucket,
    };

    if let Some(entry) = st.cache.get(&key).cloned() {
        st.touch_lru(key);
        return match entry {
            RasterEntry::Ready(px) => {
                if let Some(slot_id) = slot {
                    st.slot_latest.insert(slot_id.to_owned(), px.clone());
                }
                RasterLookup::Ready(px)
            }
            RasterEntry::Failed(err) => RasterLookup::Failed(err),
        };
    }

    if rune::is_headless() {
        let opts = crate::snapshot::svg_raster_options(bucket);
        let outcome = match rune::svg_rgba_with_options(svg.as_bytes(), &opts) {
            Ok((w, h, rgba)) => RasterEntry::Ready(Pixels::from_rgba(w, h, rgba)),
            Err(err) => RasterEntry::Failed(format!("{err}")),
        };
        let lookup = match &outcome {
            RasterEntry::Ready(px) => {
                if let Some(slot_id) = slot {
                    st.slot_latest.insert(slot_id.to_owned(), px.clone());
                }
                RasterLookup::Ready(px.clone())
            }
            RasterEntry::Failed(err) => RasterLookup::Failed(err.clone()),
        };
        st.cache.insert(key, outcome);
        st.touch_lru(key);
        return lookup;
    }

    if st.in_flight.insert(key) {
        let job = RasterJob {
            key,
            slot: slot.map(str::to_owned),
            svg: Arc::clone(svg),
            high_priority,
        };
        if job.high_priority {
            st.queue.push_front(job);
        } else {
            st.queue.push_back(job);
        }
        hub.cv.notify_one();
    }

    if let Some(slot_id) = slot {
        if let Some(prev) = st.slot_latest.get(slot_id).cloned() {
            return RasterLookup::Stale(prev);
        }
    }

    RasterLookup::Pending
}

/// Convenience wrapper for `&str` SVGs (used by inline ```` ```typst ```` chat cards and thumbs).
pub fn request_svg_pixels(slot: Option<&str>, svg: &str, max_side: u32) -> RasterLookup {
    if svg.is_empty() {
        return RasterLookup::Pending;
    }
    warm_raster_worker();

    let bucket = bucket_max_side(max_side);
    let key = RasterKey {
        svg_hash: hash_str(svg),
        max_side: bucket,
    };
    let hub = raster_hub();
    let mut st = match hub.state.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };

    if let Some(entry) = st.cache.get(&key).cloned() {
        st.touch_lru(key);
        return match entry {
            RasterEntry::Ready(px) => {
                if let Some(slot_id) = slot {
                    st.slot_latest.insert(slot_id.to_owned(), px.clone());
                }
                RasterLookup::Ready(px)
            }
            RasterEntry::Failed(err) => RasterLookup::Failed(err),
        };
    }

    if rune::is_headless() {
        let opts = crate::snapshot::svg_raster_options(bucket);
        let outcome = match rune::svg_rgba_with_options(svg.as_bytes(), &opts) {
            Ok((w, h, rgba)) => RasterEntry::Ready(Pixels::from_rgba(w, h, rgba)),
            Err(err) => RasterEntry::Failed(format!("{err}")),
        };
        let lookup = match &outcome {
            RasterEntry::Ready(px) => {
                if let Some(slot_id) = slot {
                    st.slot_latest.insert(slot_id.to_owned(), px.clone());
                }
                RasterLookup::Ready(px.clone())
            }
            RasterEntry::Failed(err) => RasterLookup::Failed(err.clone()),
        };
        st.cache.insert(key, outcome);
        st.touch_lru(key);
        return lookup;
    }

    if st.in_flight.insert(key) {
        let job = RasterJob {
            key,
            slot: slot.map(str::to_owned),
            svg: Arc::<str>::from(svg),
            high_priority: true,
        };
        st.queue.push_front(job);
        hub.cv.notify_one();
    }

    if let Some(slot_id) = slot {
        if let Some(prev) = st.slot_latest.get(slot_id).cloned() {
            return RasterLookup::Stale(prev);
        }
    }

    RasterLookup::Pending
}

/// Rasterize an SVG to PNG and write it to `path` completely off the UI thread.
pub fn export_svg_to_png_async(
    svg: String,
    max_side: u32,
    path: PathBuf,
    on_done: impl FnOnce(Result<PathBuf, String>) + Send + 'static,
) {
    let _ = std::thread::Builder::new()
        .name("typst-png-export".into())
        .spawn(move || {
            let res = (|| -> Result<PathBuf, String> {
                let opts = crate::snapshot::svg_raster_options(max_side.clamp(256, 4096));
                let (w, h, rgba) = rune::svg_rgba_with_options(svg.as_bytes(), &opts)
                    .map_err(|e| format!("SVG raster failed: {e}"))?;
                let png = rune::encode_png_rgba8(w, h, &rgba)
                    .map_err(|e| format!("PNG encode failed: {e}"))?;
                std::fs::write(&path, png)
                    .map_err(|e| format!("Write failed ({}): {e}", path.display()))?;
                Ok(path)
            })();
            on_done(res);
            wake_ui();
        });
}

/// Write raw bytes to disk off the UI thread (used for SVG/PDF save dialogs).
pub fn write_bytes_async(
    path: PathBuf,
    bytes: Vec<u8>,
    on_done: impl FnOnce(Result<PathBuf, String>) + Send + 'static,
) {
    let _ = std::thread::Builder::new()
        .name("typst-file-write".into())
        .spawn(move || {
            let res = std::fs::write(&path, bytes)
                .map(|()| path.clone())
                .map_err(|e| format!("Write failed ({}): {e}", path.display()));
            on_done(res);
            wake_ui();
        });
}

// ============================================================================
// Slide backdrop & detection helpers (matching Present.tsx / PresentButton.tsx)
// ============================================================================

/// Detect whether pages look like a presentation deck (landscape multi-page), matching
/// `PresentButton.tsx` (`pages.length > 1 && pages[0].width > pages[0].height`).
pub fn looks_like_slides(pages: &[TypstPage]) -> bool {
    pages.len() > 1 && pages[0].width_pt > pages[0].height_pt
}

/// Extract the slide page fill color from the SVG markup so fullscreen presentation mode
/// letterboxes seamlessly to the deck's own background (port of `slideBackground()` in
/// `Present.tsx`).
pub fn parse_svg_backdrop(svg: &str) -> Option<Color> {
    let search = &svg[..svg.len().min(4096)];
    let mut cursor = search;
    while let Some(idx) = cursor.find("fill=\"#") {
        let after = &cursor[idx + 7..];
        if let Some(end) = after.find('"') {
            let hex = &after[..end];
            if let Some(color) = parse_rgb_hex(hex) {
                return Some(color);
            }
        }
        cursor = &cursor[idx + 7..];
    }
    None
}

fn parse_rgb_hex(hex: &str) -> Option<Color> {
    match hex.len() {
        6 => {
            let val = u32::from_str_radix(hex, 16).ok()?;
            Some(Color::srgb(val))
        }
        3 => {
            let mut b = hex.bytes();
            let r = hex_nibble(b.next()?)?;
            let g = hex_nibble(b.next()?)?;
            let bl = hex_nibble(b.next()?)?;
            let val = ((r << 4 | r) << 16) | ((g << 4 | g) << 8) | (bl << 4 | bl);
            Some(Color::srgb(val))
        }
        _ => None,
    }
}

fn hex_nibble(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'a'..=b'f' => Some((b - b'a' + 10) as u32),
        b'A'..=b'F' => Some((b - b'A' + 10) as u32),
        _ => None,
    }
}

// ============================================================================
// Zoom mode, preview options, and preview actions
// ============================================================================

/// Page scaling mode for [`typst_preview`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomMode {
    /// Fit each page's width to the preview viewport (default, matching `TypstPage.tsx`).
    FitWidth,
    /// Fit the entire page within both viewport width and height.
    FitPage,
    /// Explicit zoom percentage (`25.0..=400.0`, where `100.0` = `1.0x` at 96 DPI).
    Percent(f32),
}

impl Default for ZoomMode {
    fn default() -> Self {
        Self::FitWidth
    }
}

impl ZoomMode {
    pub fn label(self) -> String {
        match self {
            Self::FitWidth => "Fit width".to_owned(),
            Self::FitPage => "Fit page".to_owned(),
            Self::Percent(p) => format!("{}%", p.round() as i32),
        }
    }

    pub fn compact_label(self) -> String {
        match self {
            Self::FitWidth => "Fit W".to_owned(),
            Self::FitPage => "Fit P".to_owned(),
            Self::Percent(p) => format!("{}%", p.round() as i32),
        }
    }

    /// Compute the effective CSS scale factor (`1.0` = `PX_PER_PT`) for a given page and viewport.
    pub fn scale_for_page(self, page_w_pt: f32, page_h_pt: f32, avail_w: f32, avail_h: f32) -> f32 {
        let nat_w = (page_w_pt * PX_PER_PT).max(1.0);
        let nat_h = (page_h_pt * PX_PER_PT).max(1.0);
        let usable_w = (avail_w - CANVAS_PAD_PX * 2.0).max(160.0);
        let usable_h = (avail_h - CANVAS_PAD_PX * 2.0).max(160.0);
        match self {
            Self::FitWidth => (usable_w / nat_w).clamp(0.25, 3.0),
            Self::FitPage => (usable_w / nat_w).min(usable_h / nat_h).clamp(0.25, 3.0),
            Self::Percent(pct) => (pct / 100.0).clamp(ZOOM_MIN_PCT / 100.0, ZOOM_MAX_PCT / 100.0),
        }
    }

    /// Step zoom in by 25% relative to the current effective scale.
    pub fn zoom_in(self, effective_scale: f32) -> Self {
        let cur_pct = match self {
            Self::Percent(p) => p,
            _ => (effective_scale * 100.0 / ZOOM_STEP_PCT).floor() * ZOOM_STEP_PCT,
        };
        Self::Percent((cur_pct + ZOOM_STEP_PCT).clamp(ZOOM_MIN_PCT, ZOOM_MAX_PCT))
    }

    /// Step zoom out by 25% relative to the current effective scale.
    pub fn zoom_out(self, effective_scale: f32) -> Self {
        let cur_pct = match self {
            Self::Percent(p) => p,
            _ => (effective_scale * 100.0 / ZOOM_STEP_PCT).ceil() * ZOOM_STEP_PCT,
        };
        Self::Percent((cur_pct - ZOOM_STEP_PCT).clamp(ZOOM_MIN_PCT, ZOOM_MAX_PCT))
    }
}

/// Page location highlighted when syncing editor cursor -> preview page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorTarget {
    /// 0-based page index.
    pub page: usize,
    /// Horizontal offset in Typst points from page left.
    pub x_pt: f32,
    /// Vertical offset in Typst points from page top.
    pub y_pt: f32,
}

/// Configuration for [`typst_preview`].
#[derive(Clone, Debug)]
pub struct PreviewOpts {
    /// Stable key prefix for layout queries, scroll targeting, and page elements.
    pub key: String,
    /// Current page zoom mode.
    pub zoom: ZoomMode,
    /// 0-based active page index (highlighted in `PageStrip` and shown as `1 / N`).
    pub active_page: usize,
    /// Show the `104px` right-hand thumbnail `PageStrip` when `pages.len() > 1`.
    pub show_strip: bool,
    /// Render the preview's own compact toolbar (zoom, `1 / N`, strip toggle, export menu).
    pub show_toolbar: bool,
    /// Render the `ErrorBar` banner above the page stack when diagnostics exist.
    pub show_error_bar: bool,
    /// Whether the preview's export popover (`PDF` / `PNG` / `SVG`) is open.
    pub export_menu_open: bool,
    /// Active in-progress export format (displays progress spinner on the Export button).
    pub exporting: Option<ExportFormat>,
    /// Expand the `ErrorBar` beyond the first 4 diagnostics.
    pub show_all_errors: bool,
    /// Optional editor-cursor sync marker rendered on the corresponding page.
    pub cursor_highlight: Option<CursorTarget>,
    /// Allow clicking rendered pages to jump back to source coordinates.
    pub interactive_jump: bool,
    /// Grow to fill available parent height (set `true` for panes/tiles, `false` for cards).
    pub fill: bool,
}

impl PreviewOpts {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            zoom: ZoomMode::FitWidth,
            active_page: 0,
            show_strip: true,
            show_toolbar: true,
            show_error_bar: true,
            export_menu_open: false,
            exporting: None,
            show_all_errors: false,
            cursor_highlight: None,
            interactive_jump: true,
            fill: true,
        }
    }
}

/// Interactive events emitted by [`typst_preview`].
#[derive(Clone, Debug, PartialEq)]
pub enum PreviewAction {
    /// User clicked a rendered page at Typst point coordinates `(x_pt, y_pt)`.
    ClickPage {
        page: usize,
        x_pt: f32,
        y_pt: f32,
    },
    /// User selected a page via `PageStrip` or Prev/Next controls.
    SelectPage(usize),
    /// Scrolling moved the viewport onto a different primary page.
    ActivePageChanged(usize),
    /// User changed zoom (`FitWidth`, `FitPage`, or explicit percentage).
    SetZoom(ZoomMode),
    /// User toggled the right-hand thumbnail `PageStrip`.
    ToggleStrip,
    /// User clicked a diagnostic entry in `ErrorBar` to jump to its source byte offset.
    JumpToDiagnostic {
        index: usize,
        byte_offset: usize,
    },
    /// User toggled `+N more` / `Show fewer` in `ErrorBar`.
    ToggleAllErrors,
    /// User toggled the Export menu popover.
    ToggleExportMenu,
    /// User chose an export format (`PDF`, `PNG`, or `SVG`).
    Export(ExportFormat),
}

// ============================================================================
// Generic UI micro-helpers (usable with any `Cx<S>`)
// ============================================================================

fn icon_btn<S: 'static>(
    t: &Tok,
    key: String,
    icon_el: El,
    tip: &str,
    active: bool,
    disabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let bg = if active {
        t.bg_layer_2
    } else {
        Color::TRANSPARENT
    };
    let mut b = row()
        .key(key)
        .size(28.0, 28.0)
        .items_center()
        .justify_center()
        .radius(radius::SM)
        .fill(bg)
        .child(icon_el);

    if disabled {
        b = b.disabled(true).opacity(0.45);
    } else {
        b = b
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .on_press(on_press);
    }
    tooltip(b, tip)
}

fn pill_btn<S: 'static>(
    t: &Tok,
    key: String,
    icon_el: Option<El>,
    label: &str,
    tip: &str,
    active: bool,
    accent: bool,
    disabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let (bg, fg, hover_bg, press_bg) = if accent {
        (t.fg_accent, t.fg_inverse, t.fg_accent_hover, t.fg_accent_hover)
    } else if active {
        (t.bg_layer_2, t.fg_primary, t.bg_layer_3, t.bg_layer_3)
    } else {
        (Color::TRANSPARENT, t.fg_secondary, t.bg_layer_2, t.bg_layer_3)
    };

    let mut b = row()
        .key(key)
        .h(28.0)
        .px(sp(2.0))
        .gap(sp(1.5))
        .items_center()
        .justify_center()
        .radius(radius::SM)
        .fill(bg);

    if let Some(ic) = icon_el {
        b = b.child(ic);
    }
    if !label.is_empty() {
        b = b.child(
            text(label)
                .font(text_xs(if accent || active {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                }))
                .color(fg),
        );
    }

    if disabled {
        b = b.disabled(true).opacity(0.45);
    } else {
        b = b
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(press_bg)
            .on_press(on_press);
    }

    if tip.is_empty() {
        b
    } else {
        tooltip(b, tip)
    }
}

fn export_format_label(fmt: ExportFormat) -> &'static str {
    match fmt {
        ExportFormat::Pdf => "PDF",
        ExportFormat::Png => "PNG",
        ExportFormat::Svg => "SVG",
    }
}

fn render_export_menu<S: 'static>(
    t: &Tok,
    key_prefix: &str,
    exporting: Option<ExportFormat>,
    has_pages: bool,
    on_pick: Rc<dyn Fn(&mut S, ExportFormat, &mut Tx)>,
) -> El {
    let items: &[(ExportFormat, &str, &str)] = &[
        (ExportFormat::Pdf, "Export PDF", "Multi-page vector document"),
        (ExportFormat::Png, "Export PNG", "High-DPI raster image"),
        (ExportFormat::Svg, "Export SVG", "Scalable vector markup"),
    ];

    let mut menu = col()
        .key(format!("{key_prefix}/export-menu"))
        .w(196.0)
        .padding(sp(1.0))
        .gap(2.0)
        .radius(radius::MD)
        .fill(t.bg_elevated)
        .border(1.0, t.border_default)
        .shadow(4.0, 14.0, Color::BLACK.alpha(0.18));

    for &(fmt, label, sub) in items {
        let cb = Rc::clone(&on_pick);
        let busy = exporting == Some(fmt);
        let ic = match fmt {
            ExportFormat::Pdf => icons::file_down(14.0, t.fg_secondary),
            ExportFormat::Png => icons::image_down(14.0, t.fg_secondary),
            ExportFormat::Svg => icons::file_code(14.0, t.fg_secondary),
        };
        let mut item = row()
            .key(format!("{key_prefix}/export-item/{}", export_format_label(fmt)))
            .w_full()
            .px(sp(2.0))
            .py(sp(1.5))
            .gap(sp(2.0))
            .items_center()
            .radius(radius::SM)
            .child(if busy {
                icons::loader_2(14.0, t.fg_accent)
            } else {
                ic
            })
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(
                        text(if busy { "Exporting..." } else { label })
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    )
                    .child(
                        text(sub)
                            .font(text_px(10.5, 13.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );

        if has_pages && exporting.is_none() {
            item = item
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2)
                .press_fill(t.bg_layer_3)
                .on_press(move |s: &mut S, tx: &mut Tx| cb(s, fmt, tx));
        } else {
            item = item.disabled(true).opacity(0.5);
        }
        menu = menu.child(item);
    }

    menu
}

// ============================================================================
// Status inspection helper (matches SEAM Y CompileStatus)
// ============================================================================

struct StatusSummary {
    opening: bool,
    compiling: bool,
    failed: bool,
    has_error: bool,
    error_message: Option<String>,
}

fn summarize_status(doc: &TypstDoc) -> StatusSummary {
    let status = doc.status();
    let opening = matches!(status, CompileStatus::Opening);
    let compiling = matches!(status, CompileStatus::Opening | CompileStatus::Compiling);
    let failed = matches!(status, CompileStatus::Failed);
    let diag_err = doc
        .diagnostics()
        .iter()
        .any(|d| matches!(d.severity, DiagSeverity::Error));
    let error_message = doc
        .open_error()
        .or_else(|| doc.update_error())
        .or_else(|| doc.save_error())
        .map(str::to_owned);
    let status_err = matches!(status, CompileStatus::Error | CompileStatus::Failed);
    StatusSummary {
        opening,
        compiling,
        failed,
        has_error: diag_err || status_err || error_message.is_some(),
        error_message,
    }
}

/// Stable page element key used for `Tx::scroll_into_view` and click targeting.
pub fn page_el_key(prefix: &str, page_index: usize) -> String {
    format!("{prefix}/page/{page_index}")
}

/// Stable cursor-highlight element key used for `Tx::scroll_center`.
pub fn cursor_highlight_key(prefix: &str) -> String {
    format!("{prefix}/cursor-hl")
}

// ============================================================================
// ErrorBar (port of TypstDocPane.tsx ErrorBar)
// ============================================================================

/// Render the Typst diagnostic error banner (`TypstDocPane.tsx` `ErrorBar`), showing up to 4
/// clickable diagnostics with a `+N more` overflow toggle and `"Showing the last good pages."`.
pub fn render_error_bar<S: 'static>(
    t: &Tok,
    key_prefix: &str,
    source: &str,
    diagnostics: &[TypstDiag],
    has_pages: bool,
    show_all: bool,
    on_jump: Rc<dyn Fn(&mut S, usize, usize, &mut Tx)>,
    on_toggle_all: Rc<dyn Fn(&mut S, &mut Tx)>,
) -> El {
    let total = diagnostics.len();
    let visible_count = if show_all {
        total
    } else {
        total.min(MAX_ERRORS_COLLAPSED)
    };

    let mut bar = col()
        .key(format!("{key_prefix}/error-bar"))
        .w_full()
        .min_w(0.0)
        .max_h(160.0)
        .px(sp(3.0))
        .py(sp(1.5))
        .gap(sp(1.0))
        .fill(t.status_danger_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border)
        .scroll(ScrollSpec::default());

    for (idx, d) in diagnostics.iter().take(visible_count).enumerate() {
        let (line, col_num) = byte_to_line_col(source, d.range.start);
        let loc = if !d.file.is_empty() && d.file != "main.typ" {
            format!("{}:{line}:{col_num}", d.file)
        } else {
            format!("{line}:{col_num}")
        };
        let is_warn = matches!(d.severity, DiagSeverity::Warning);
        let fg = if is_warn {
            t.status_warning_fg
        } else {
            t.status_danger_fg
        };
        let byte_offset = d.range.start;
        let jump_cb = Rc::clone(&on_jump);

        let mut item = col()
            .key(format!("{key_prefix}/err/{idx}"))
            .w_full()
            .min_w(0.0)
            .px(sp(1.0))
            .py(2.0)
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2.alpha(0.35))
            .focusable(true)
            .press_on_return()
            .on_press(move |s: &mut S, tx: &mut Tx| jump_cb(s, idx, byte_offset, tx))
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(sp(2.0))
                    .items_center()
                    .child(
                        text(loc)
                            .font(text_xs_mono(weight::SEMIBOLD))
                            .color(fg),
                    )
                    .child(
                        text(&d.message)
                            .font(text_xs(weight::NORMAL))
                            .color(fg)
                            .wrap(),
                    ),
            );

        for (hi, hint) in d.hints.iter().enumerate() {
            item = item.child(
                row()
                    .key(format!("{key_prefix}/err/{idx}/hint/{hi}"))
                    .w_full()
                    .min_w(0.0)
                    .px(sp(3.0))
                    .child(
                        text(format!("hint: {hint}"))
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap(),
                    ),
            );
        }

        bar = bar.child(item);
    }

    if total > MAX_ERRORS_COLLAPSED || has_pages {
        let mut footer = row()
            .w_full()
            .min_w(0.0)
            .gap(sp(3.0))
            .items_center()
            .px(sp(1.0));

        if total > MAX_ERRORS_COLLAPSED {
            let more_label = if show_all {
                "Show fewer".to_owned()
            } else {
                format!("+{} more", total - MAX_ERRORS_COLLAPSED)
            };
            let toggle_cb = Rc::clone(&on_toggle_all);
            footer = footer.child(
                row()
                    .key(format!("{key_prefix}/err-more"))
                    .px(sp(1.5))
                    .py(1.0)
                    .radius(radius::SM)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2.alpha(0.4))
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |s: &mut S, tx: &mut Tx| toggle_cb(s, tx))
                    .child(
                        text(more_label)
                            .font(text_px(11.0, 15.0, weight::SEMIBOLD))
                            .color(t.status_danger_fg),
                    ),
            );
        }

        if has_pages {
            footer = footer.child(
                text("Showing the last good pages.")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_secondary),
            );
        }

        bar = bar.child(footer);
    }

    bar
}

// ============================================================================
// PageStrip (port of PageStrip.tsx — 104px sidebar with 72px white thumbnails)
// ============================================================================

fn render_page_strip<S: 'static>(
    t: &Tok,
    key_prefix: &str,
    pages: &[TypstPage],
    active_page: usize,
    on_action: Rc<dyn Fn(&mut S, PreviewAction, &mut Tx)>,
) -> El {
    let mut strip = col()
        .key(format!("{key_prefix}/strip"))
        .w(STRIP_WIDTH_PX)
        .h_full()
        .min_h(0.0)
        .padding(sp(2.0))
        .gap(sp(2.0))
        .items_center()
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
        .scroll(ScrollSpec::default());

    for (i, page) in pages.iter().enumerate() {
        let active = i == active_page;
        let aspect = (page.height_pt / page.width_pt.max(1.0)).clamp(0.35, 2.2);
        let thumb_w = THUMB_WIDTH_PX;
        let thumb_h = (thumb_w * aspect).round().max(32.0);
        let slot = format!("{key_prefix}/thumb/{i}");
        let lookup = request_svg_arc_pixels(Some(&slot), &page.svg, 192, false);

        let paper = match lookup {
            RasterLookup::Ready(px) | RasterLookup::Stale(px) => el()
                .size(thumb_w, thumb_h)
                .fill(Color::WHITE)
                .border(
                    if active { 2.0 } else { 1.0 },
                    if active {
                        t.fg_accent
                    } else {
                        Color::BLACK.alpha(0.12)
                    },
                )
                .shadow(1.0, 2.0, Color::BLACK.alpha(0.08))
                .pixels_fit(&px, SurfaceFit::Fit),
            RasterLookup::Pending | RasterLookup::Failed(_) => col()
                .size(thumb_w, thumb_h)
                .items_center()
                .justify_center()
                .fill(Color::WHITE)
                .border(
                    if active { 2.0 } else { 1.0 },
                    if active {
                        t.fg_accent
                    } else {
                        Color::BLACK.alpha(0.12)
                    },
                )
                .child(
                    text(format!("{}", i + 1))
                        .font(text_px(10.0, 12.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        };

        let cb = Rc::clone(&on_action);
        let scroll_target = page_el_key(key_prefix, page.index);
        let btn = col()
            .key(format!("{key_prefix}/strip-item/{i}"))
            .w_full()
            .px(sp(1.5))
            .py(sp(1.5))
            .gap(sp(1.0))
            .items_center()
            .radius(radius::SM)
            .fill(if active {
                t.bg_layer_2
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.scroll_into_view(&scroll_target);
                cb(s, PreviewAction::SelectPage(i), tx);
            })
            .child(paper)
            .child(
                text(format!("{}", i + 1))
                    .font(text_px(10.5, 13.0, if active { weight::SEMIBOLD } else { weight::NORMAL }))
                    .color(if active { t.fg_accent } else { t.fg_tertiary }),
            );

        strip = strip.child(btn);
    }

    strip
}

// ============================================================================
// Public `typst_preview` (live paged SVG preview)
// ============================================================================

/// Render a live paged Typst preview with off-thread cached SVG rasterization, white-paper
/// page elevation, zoom controls (`FitWidth` / `FitPage` / `%`), `1 / N` page indicator,
/// thumbnail `PageStrip`, click-to-jump source sync, cursor highlight overlay, `ErrorBar`,
/// and Export menu (`PDF` / `PNG` / `SVG`).
pub fn typst_preview<S: 'static>(
    doc: &TypstDoc,
    opts: &PreviewOpts,
    cx: &mut Cx<S>,
    on_action: impl Fn(&mut S, PreviewAction, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let cb: Rc<dyn Fn(&mut S, PreviewAction, &mut Tx)> = Rc::new(on_action);
    let pages = doc.pages();
    let total = pages.len();
    let active_page = if total == 0 {
        0
    } else {
        opts.active_page.min(total - 1)
    };
    let status = summarize_status(doc);

    let scroll_key = format!("{}/scroll", opts.key);
    let (avail_w, avail_h) = cx
        .layout_size(&scroll_key)
        .map(|[w, h]| (w.max(240.0), h.max(240.0)))
        .unwrap_or((640.0, 720.0));

    let effective_scale = pages
        .get(active_page)
        .or_else(|| pages.first())
        .map(|p| opts.zoom.scale_for_page(p.width_pt, p.height_pt, avail_w, avail_h))
        .unwrap_or(1.0);

    let mut root = col()
        .key(format!("{}/preview-root", opts.key))
        .w_full()
        .min_w(0.0)
        .fill(t.bg_layer_1);

    if opts.fill {
        root = root.grow(1.0).h_full().min_h(0.0);
    }

    // 1. Optional compact preview toolbar
    if opts.show_toolbar {
        let mut bar = row()
            .key(format!("{}/preview-bar", opts.key))
            .w_full()
            .h(36.0)
            .px(sp(2.0))
            .gap(sp(1.0))
            .items_center()
            .fill(t.bg_page)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

        // Compile status indicator
        if status.compiling {
            bar = bar.child(
                row()
                    .gap(sp(1.0))
                    .items_center()
                    .px(sp(1.0))
                    .child(icons::loader_2(13.0, t.fg_accent))
                    .child(
                        text("Compiling…")
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        } else if status.has_error {
            bar = bar.child(
                row()
                    .gap(sp(1.0))
                    .items_center()
                    .px(sp(1.0))
                    .child(icons::alert_triangle(13.0, t.status_danger_fg))
                    .child(
                        text(format!("{} issue(s)", doc.diagnostics().len()))
                            .font(text_px(11.0, 15.0, weight::MEDIUM))
                            .color(t.status_danger_fg),
                    ),
            );
        }

        // Page prev / 1 / N / next
        if total > 0 {
            let cb_prev = Rc::clone(&cb);
            let prev_idx = active_page.saturating_sub(1);
            let prev_target = page_el_key(&opts.key, pages[prev_idx].index);
            bar = bar.child(icon_btn(
                t,
                format!("{}/prev-page", opts.key),
                icons::chevron_left(14.0, t.fg_secondary),
                "Previous page",
                false,
                active_page == 0,
                move |s: &mut S, tx: &mut Tx| {
                    tx.scroll_into_view(&prev_target);
                    cb_prev(s, PreviewAction::SelectPage(prev_idx), tx);
                },
            ));

            bar = bar.child(
                text(format!("{} / {}", active_page + 1, total))
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_secondary),
            );

            let cb_next = Rc::clone(&cb);
            let next_idx = (active_page + 1).min(total - 1);
            let next_target = page_el_key(&opts.key, pages[next_idx].index);
            bar = bar.child(icon_btn(
                t,
                format!("{}/next-page", opts.key),
                icons::chevron_right(14.0, t.fg_secondary),
                "Next page",
                false,
                active_page + 1 >= total,
                move |s: &mut S, tx: &mut Tx| {
                    tx.scroll_into_view(&next_target);
                    cb_next(s, PreviewAction::SelectPage(next_idx), tx);
                },
            ));
        }

        bar = bar.child(spacer());

        // Zoom controls: [-], [Fit W | Fit P | %], [+]
        let cb_zout = Rc::clone(&cb);
        let zout_next = opts.zoom.zoom_out(effective_scale);
        bar = bar.child(icon_btn(
            t,
            format!("{}/zoom-out", opts.key),
            icons::zoom_out(14.0, t.fg_secondary),
            "Zoom out",
            false,
            false,
            move |s: &mut S, tx: &mut Tx| cb_zout(s, PreviewAction::SetZoom(zout_next), tx),
        ));

        let cb_zcycle = Rc::clone(&cb);
        let next_mode = match opts.zoom {
            ZoomMode::FitWidth => ZoomMode::FitPage,
            ZoomMode::FitPage => ZoomMode::Percent(100.0),
            ZoomMode::Percent(_) => ZoomMode::FitWidth,
        };
        bar = bar.child(pill_btn(
            t,
            format!("{}/zoom-mode", opts.key),
            None,
            &opts.zoom.compact_label(),
            "Cycle zoom (Fit width / Fit page / 100%)",
            false,
            false,
            false,
            move |s: &mut S, tx: &mut Tx| cb_zcycle(s, PreviewAction::SetZoom(next_mode), tx),
        ));

        let cb_zin = Rc::clone(&cb);
        let zin_next = opts.zoom.zoom_in(effective_scale);
        bar = bar.child(icon_btn(
            t,
            format!("{}/zoom-in", opts.key),
            icons::zoom_in(14.0, t.fg_secondary),
            "Zoom in",
            false,
            false,
            move |s: &mut S, tx: &mut Tx| cb_zin(s, PreviewAction::SetZoom(zin_next), tx),
        ));

        // PageStrip toggle when multi-page
        if total > 1 {
            let cb_strip = Rc::clone(&cb);
            bar = bar.child(icon_btn(
                t,
                format!("{}/strip-toggle", opts.key),
                icons::gallery_horizontal(14.0, if opts.show_strip { t.fg_accent } else { t.fg_secondary }),
                "Toggle page thumbnails",
                opts.show_strip,
                false,
                move |s: &mut S, tx: &mut Tx| cb_strip(s, PreviewAction::ToggleStrip, tx),
            ));
        }

        // Export button + dropdown popover
        let cb_ex_toggle = Rc::clone(&cb);
        let export_label = match opts.exporting {
            Some(fmt) => format!("{}…", export_format_label(fmt)),
            None => "Export".to_owned(),
        };
        let export_icon = if opts.exporting.is_some() {
            icons::loader_2(13.0, t.fg_accent)
        } else {
            icons::download(13.0, t.fg_secondary)
        };
        let mut export_wrap = col()
            .key(format!("{}/export-wrap", opts.key))
            .child(pill_btn(
                t,
                format!("{}/export-btn", opts.key),
                Some(export_icon),
                &export_label,
                "Export PDF, PNG, or SVG",
                opts.export_menu_open,
                false,
                total == 0,
                move |s: &mut S, tx: &mut Tx| cb_ex_toggle(s, PreviewAction::ToggleExportMenu, tx),
            ));

        if opts.export_menu_open {
            let cb_ex_pick = Rc::clone(&cb);
            let menu = render_export_menu(
                t,
                &opts.key,
                opts.exporting,
                total > 0,
                Rc::new(move |s: &mut S, fmt: ExportFormat, tx: &mut Tx| {
                    cb_ex_pick(s, PreviewAction::Export(fmt), tx);
                }),
            )
            .absolute(-124.0, 32.0);
            export_wrap = export_wrap.child(menu);
        }

        bar = bar.child(export_wrap);
        root = root.child(bar);
    }

    // 2. Diagnostic ErrorBar above the page stack
    if opts.show_error_bar && !doc.diagnostics().is_empty() {
        let cb_jump = Rc::clone(&cb);
        let cb_more = Rc::clone(&cb);
        root = root.child(render_error_bar(
            t,
            &opts.key,
            doc.source(),
            doc.diagnostics(),
            !pages.is_empty(),
            opts.show_all_errors,
            Rc::new(move |s: &mut S, index: usize, byte_offset: usize, tx: &mut Tx| {
                cb_jump(
                    s,
                    PreviewAction::JumpToDiagnostic { index, byte_offset },
                    tx,
                );
            }),
            Rc::new(move |s: &mut S, tx: &mut Tx| cb_more(s, PreviewAction::ToggleAllErrors, tx)),
        ));
    }

    // 3. Body: scrollable paged canvas + optional right-hand 104px PageStrip
    let mut page_stack = col()
        .key(format!("{}/pages", opts.key))
        .w_full()
        .min_w(0.0)
        .padding(CANVAS_PAD_PX)
        .gap(PAGE_GAP_PX)
        .items_center();

    let mut page_bottoms: Vec<f32> = Vec::with_capacity(pages.len());
    let mut running_y = CANVAS_PAD_PX;

    if pages.is_empty() {
        let empty_msg = if status.compiling {
            "Compiling document…"
        } else if status.has_error {
            status
                .error_message
                .as_deref()
                .unwrap_or("Fix the diagnostics above to render pages.")
        } else {
            "No pages yet."
        };
        page_stack = page_stack.child(
            col()
                .key(format!("{}/empty", opts.key))
                .w_full()
                .min_h(220.0)
                .items_center()
                .justify_center()
                .gap(sp(2.0))
                .child(if status.compiling {
                    icons::loader_2(20.0, t.fg_tertiary)
                } else {
                    icons::file_text(20.0, t.fg_tertiary)
                })
                .child(
                    text(empty_msg)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else {
        let hi_dpi = HI_DPI_RASTER_SCALE;
        for (i, page) in pages.iter().enumerate() {
            let scale = opts
                .zoom
                .scale_for_page(page.width_pt, page.height_pt, avail_w, avail_h);
            let disp_w = (page.width_pt * PX_PER_PT * scale).round().max(80.0);
            let disp_h = (page.height_pt * PX_PER_PT * scale).round().max(80.0);
            running_y += disp_h;
            page_bottoms.push(running_y);
            running_y += PAGE_GAP_PX;

            let max_side = (disp_w.max(disp_h) * hi_dpi).round() as u32;
            let slot = format!("{}/page-px/{}", opts.key, page.index);
            let near_viewport = i.abs_diff(active_page) <= 2;
            let lookup = request_svg_arc_pixels(Some(&slot), &page.svg, max_side, near_viewport);

            let content = match lookup {
                RasterLookup::Ready(px) => el()
                    .size(disp_w, disp_h)
                    .pixels_fit(&px, SurfaceFit::Fit),
                RasterLookup::Stale(px) => el()
                    .size(disp_w, disp_h)
                    .pixels_fit(&px, SurfaceFit::Fit)
                    .child(
                        row()
                            .absolute(disp_w - 28.0, 8.0)
                            .size(20.0, 20.0)
                            .items_center()
                            .justify_center()
                            .radius(radius::FULL)
                            .fill(t.bg_elevated.alpha(0.85))
                            .child(icons::loader_2(12.0, t.fg_accent)),
                    ),
                RasterLookup::Pending => col()
                    .size(disp_w, disp_h)
                    .items_center()
                    .justify_center()
                    .gap(sp(2.0))
                    .child(icons::loader_2(16.0, t.fg_tertiary))
                    .child(
                        text(format!("Rendering page {}…", i + 1))
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
                RasterLookup::Failed(err) => col()
                    .size(disp_w, disp_h)
                    .padding(sp(4.0))
                    .items_center()
                    .justify_center()
                    .gap(sp(1.5))
                    .child(icons::alert_triangle(18.0, t.status_danger_fg))
                    .child(
                        text(format!("Failed to render page {}: {err}", i + 1))
                            .font(text_xs(weight::NORMAL))
                            .color(t.status_danger_fg)
                            .wrap(),
                    ),
            };

            // White paper card matching TypstPage.tsx: `bg-white shadow-sm ring-1 ring-black/10`
            let mut paper = col()
                .key(page_el_key(&opts.key, page.index))
                .size(disp_w, disp_h)
                .fill(Color::WHITE)
                .border(1.0, Color::BLACK.alpha(0.10))
                .shadow(1.0, 3.0, Color::BLACK.alpha(0.10))
                .child(content);

            // Optional cursor-to-preview highlight band + marker dot
            if let Some(hl) = opts.cursor_highlight {
                if hl.page == page.index || hl.page == i {
                    let rx = (hl.x_pt / page.width_pt.max(1.0)).clamp(0.0, 1.0);
                    let ry = (hl.y_pt / page.height_pt.max(1.0)).clamp(0.0, 1.0);
                    let top = (ry * disp_h - 10.0).clamp(0.0, (disp_h - 20.0).max(0.0));
                    let left = (rx * disp_w - 5.0).clamp(0.0, (disp_w - 10.0).max(0.0));
                    paper = paper
                        .child(
                            el()
                                .key(cursor_highlight_key(&opts.key))
                                .absolute(0.0, top)
                                .size(disp_w, 20.0)
                                .fill(t.fg_accent.alpha(0.14))
                                .border_sides([1.0, 0.0, 1.0, 0.0], t.fg_accent.alpha(0.45)),
                        )
                        .child(
                            el()
                                .absolute(left, (ry * disp_h - 5.0).clamp(0.0, (disp_h - 10.0).max(0.0)))
                                .size(10.0, 10.0)
                                .radius(radius::FULL)
                                .fill(t.fg_accent)
                                .border(2.0, Color::WHITE),
                        );
                }
            }

            // Click-to-jump source navigation
            if opts.interactive_jump {
                let page_idx = page.index;
                let pw = page.width_pt;
                let ph = page.height_pt;
                let cb_click = Rc::clone(&cb);
                paper = paper
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut S, tx: &mut Tx| {
                        let (x_pt, y_pt) = match tx.press_point() {
                            Some(pt) if pt.w > 0.0 && pt.h > 0.0 => (
                                (pt.x / pt.w).clamp(0.0, 1.0) * pw,
                                (pt.y / pt.h).clamp(0.0, 1.0) * ph,
                            ),
                            _ => (0.0, 0.0),
                        };
                        cb_click(
                            s,
                            PreviewAction::ClickPage {
                                page: page_idx,
                                x_pt,
                                y_pt,
                            },
                            tx,
                        );
                    });
            }

            page_stack = page_stack.child(paper);
        }
    }

    let cb_scroll = Rc::clone(&cb);
    let cur_active = active_page;
    let mut canvas = col()
        .key(scroll_key)
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_layer_1)
        .scroll_xy()
        .on_scroll_offset_state(move |s: &mut S, pos: ScrollPos, tx: &mut Tx| {
            if page_bottoms.is_empty() {
                return;
            }
            let probe_y = pos.offset[1] + (pos.viewport[1] * 0.25).min(120.0);
            let idx = page_bottoms
                .iter()
                .position(|&bottom| bottom >= probe_y)
                .unwrap_or(page_bottoms.len() - 1);
            if idx != cur_active {
                cb_scroll(s, PreviewAction::ActivePageChanged(idx), tx);
            }
        })
        .child(page_stack);

    if opts.fill {
        canvas = canvas.h_full();
    } else {
        canvas = canvas.max_h(560.0);
    }

    let mut body = row()
        .key(format!("{}/preview-body", opts.key))
        .w_full()
        .min_w(0.0)
        .child(canvas);

    if opts.fill {
        body = body.grow(1.0).h_full().min_h(0.0);
    }

    if opts.show_strip && total > 1 {
        body = body.child(render_page_strip(
            t,
            &opts.key,
            pages,
            active_page,
            Rc::clone(&cb),
        ));
    }

    root.child(body)
}

// ============================================================================
// Fullscreen Present Mode (port of Present.tsx)
// ============================================================================

/// Actions emitted by [`typst_present_overlay`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresentAction {
    Close,
    SetPage(usize),
    ToggleNotes,
    ToggleStrip,
}

/// Render the fullscreen slide presentation overlay (letterboxed to slide backdrop, HUD,
/// keyboard navigation, presenter notes drawer, and bottom thumbnail strip).
pub fn typst_present_overlay<S: 'static>(
    pages: &[TypstPage],
    notes: &[TypstNote],
    key_prefix: &str,
    current_page: usize,
    show_notes: bool,
    show_strip: bool,
    cx: &mut Cx<S>,
    on_action: impl Fn(&mut S, PresentAction, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let total = pages.len();
    if total == 0 {
        return el().key(format!("{key_prefix}/present-empty"));
    }
    let idx = current_page.min(total - 1);
    let page = &pages[idx];
    let cb: Rc<dyn Fn(&mut S, PresentAction, &mut Tx)> = Rc::new(on_action);

    let backdrop = parse_svg_backdrop(&page.svg).unwrap_or(Color::BLACK);
    let stage_key = format!("{key_prefix}/present-stage");
    let (stage_w, stage_h) = cx
        .layout_size(&stage_key)
        .map(|[w, h]| (w.max(320.0), h.max(240.0)))
        .unwrap_or((960.0, 560.0));

    let notes_w = if show_notes { 276.0 } else { 0.0 };
    let usable_w = (stage_w - notes_w - 48.0).max(200.0);
    let usable_h = (stage_h - 32.0).max(160.0);
    let aspect = page.width_pt / page.height_pt.max(1.0);
    let (slide_w, slide_h) = if usable_w / usable_h > aspect {
        ((usable_h * aspect).round(), usable_h.round())
    } else {
        (usable_w.round(), (usable_w / aspect).round())
    };

    let hi_dpi = HI_DPI_RASTER_SCALE;
    let max_side = (slide_w.max(slide_h) * hi_dpi).round() as u32;
    let slot = format!("{key_prefix}/present-slide/{idx}");
    let slide_el = match request_svg_arc_pixels(Some(&slot), &page.svg, max_side, true) {
        RasterLookup::Ready(px) | RasterLookup::Stale(px) => el()
            .size(slide_w, slide_h)
            .fill(Color::WHITE)
            .shadow(4.0, 24.0, Color::BLACK.alpha(0.35))
            .pixels_fit(&px, SurfaceFit::Fit),
        RasterLookup::Pending => col()
            .size(slide_w, slide_h)
            .items_center()
            .justify_center()
            .fill(Color::WHITE)
            .child(icons::loader_2(22.0, t.fg_tertiary)),
        RasterLookup::Failed(err) => col()
            .size(slide_w, slide_h)
            .items_center()
            .justify_center()
            .fill(Color::WHITE)
            .child(
                text(format!("Render error: {err}"))
                    .font(text_sm(weight::NORMAL))
                    .color(t.status_danger_fg),
            ),
    };

    // Click right half to advance, left half to go back (or simple next)
    let cb_stage_click = Rc::clone(&cb);
    let stage_canvas = col()
        .key(stage_key)
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .justify_center()
        .fill(backdrop)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let go_prev = tx
                .press_point()
                .map(|pt| pt.w > 0.0 && pt.x < pt.w * 0.25)
                .unwrap_or(false);
            let target = if go_prev {
                idx.saturating_sub(1)
            } else {
                (idx + 1).min(total - 1)
            };
            cb_stage_click(s, PresentAction::SetPage(target), tx);
        })
        .child(slide_el);

    let mut stage_row = row()
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(stage_canvas);

    if show_notes {
        let note_body = notes
            .iter()
            .filter(|n| n.page == idx || n.page == page.index)
            .map(|n| n.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let note_display = if note_body.is_empty() {
            "No speaker notes for this slide.".to_owned()
        } else {
            note_body
        };
        stage_row = stage_row.child(
            col()
                .key(format!("{key_prefix}/present-notes"))
                .w(276.0)
                .h_full()
                .min_h(0.0)
                .padding(sp(4.0))
                .gap(sp(2.0))
                .fill(t.bg_layer_1)
                .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                .scroll(ScrollSpec::default())
                .child(
                    text("Speaker notes")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(
                    text(note_display)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                ),
        );
    }

    // Top-right HUD bar
    let cb_prev = Rc::clone(&cb);
    let cb_next = Rc::clone(&cb);
    let cb_notes = Rc::clone(&cb);
    let cb_strip = Rc::clone(&cb);
    let cb_close = Rc::clone(&cb);

    let hud = row()
        .key(format!("{key_prefix}/present-hud"))
        .w_full()
        .h(44.0)
        .px(sp(3.0))
        .gap(sp(1.5))
        .items_center()
        .fill(t.bg_page.alpha(0.92))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icon_btn(
            t,
            format!("{key_prefix}/pres-prev"),
            icons::chevron_left(15.0, t.fg_primary),
            "Previous slide (Left / Backspace)",
            false,
            idx == 0,
            move |s: &mut S, tx: &mut Tx| cb_prev(s, PresentAction::SetPage(idx.saturating_sub(1)), tx),
        ))
        .child(
            text(format!("{} / {}", idx + 1, total))
                .font(text_xs_mono(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(icon_btn(
            t,
            format!("{key_prefix}/pres-next"),
            icons::chevron_right(15.0, t.fg_primary),
            "Next slide (Right / Space)",
            false,
            idx + 1 >= total,
            move |s: &mut S, tx: &mut Tx| {
                cb_next(s, PresentAction::SetPage((idx + 1).min(total - 1)), tx)
            },
        ))
        .child(spacer())
        .child(pill_btn(
            t,
            format!("{key_prefix}/pres-notes-btn"),
            Some(icons::sticky_note(
                14.0,
                if show_notes { t.fg_accent } else { t.fg_secondary },
            )),
            "Notes",
            "Toggle speaker notes (N)",
            show_notes,
            false,
            false,
            move |s: &mut S, tx: &mut Tx| cb_notes(s, PresentAction::ToggleNotes, tx),
        ))
        .child(pill_btn(
            t,
            format!("{key_prefix}/pres-strip-btn"),
            Some(icons::gallery_horizontal(
                14.0,
                if show_strip { t.fg_accent } else { t.fg_secondary },
            )),
            "Slides",
            "Toggle slide strip (T)",
            show_strip,
            false,
            false,
            move |s: &mut S, tx: &mut Tx| cb_strip(s, PresentAction::ToggleStrip, tx),
        ))
        .child(pill_btn(
            t,
            format!("{key_prefix}/pres-exit"),
            Some(icons::x(14.0, t.fg_secondary)),
            "Exit",
            "Exit presentation (Esc)",
            false,
            false,
            false,
            move |s: &mut S, tx: &mut Tx| cb_close(s, PresentAction::Close, tx),
        ));

    // Optional horizontal bottom slide strip
    let mut overlay = col()
        .key(format!("{key_prefix}/present-modal"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(backdrop)
        .focusable(true)
        .child(hud)
        .child(stage_row);

    if show_strip {
        let mut hstrip = row()
            .key(format!("{key_prefix}/present-hstrip"))
            .w_full()
            .h(96.0)
            .px(sp(3.0))
            .py(sp(2.0))
            .gap(sp(2.0))
            .items_center()
            .fill(t.bg_page.alpha(0.94))
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .scroll_x();

        for (i, p) in pages.iter().enumerate() {
            let active = i == idx;
            let a = (p.width_pt / p.height_pt.max(1.0)).clamp(0.5, 2.2);
            let th = 62.0;
            let tw = (th * a).round().clamp(44.0, 128.0);
            let slot_t = format!("{key_prefix}/pres-thumb/{i}");
            let thumb = match request_svg_arc_pixels(Some(&slot_t), &p.svg, 192, false) {
                RasterLookup::Ready(px) | RasterLookup::Stale(px) => el()
                    .size(tw, th)
                    .fill(Color::WHITE)
                    .border(
                        if active { 2.0 } else { 1.0 },
                        if active { t.fg_accent } else { Color::BLACK.alpha(0.15) },
                    )
                    .pixels_fit(&px, SurfaceFit::Fit),
                _ => col()
                    .size(tw, th)
                    .items_center()
                    .justify_center()
                    .fill(Color::WHITE)
                    .border(
                        if active { 2.0 } else { 1.0 },
                        if active { t.fg_accent } else { Color::BLACK.alpha(0.15) },
                    )
                    .child(
                        text(format!("{}", i + 1))
                            .font(text_px(10.0, 12.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            };
            let cb_pick = Rc::clone(&cb);
            hstrip = hstrip.child(
                col()
                    .key(format!("{key_prefix}/pres-thumb-btn/{i}"))
                    .padding(3.0)
                    .gap(2.0)
                    .items_center()
                    .radius(radius::SM)
                    .fill(if active { t.bg_layer_2 } else { Color::TRANSPARENT })
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |s: &mut S, tx: &mut Tx| cb_pick(s, PresentAction::SetPage(i), tx))
                    .child(thumb)
                    .child(
                        text(format!("{}", i + 1))
                            .font(text_px(10.0, 12.0, weight::MEDIUM))
                            .color(if active { t.fg_accent } else { t.fg_tertiary }),
                    ),
            );
        }
        overlay = overlay.child(hstrip);
    }

    // Keyboard navigation matching `present-keys.ts`
    let cb_key = Rc::clone(&cb);
    overlay.on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| -> bool {
        match &ev.key {
            Key::Escape => {
                cb_key(s, PresentAction::Close, tx);
                true
            }
            Key::Right | Key::Down | Key::PageDown | Key::Enter => {
                cb_key(s, PresentAction::SetPage((idx + 1).min(total - 1)), tx);
                true
            }
            Key::Left | Key::Up | Key::PageUp | Key::Backspace => {
                cb_key(s, PresentAction::SetPage(idx.saturating_sub(1)), tx);
                true
            }
            Key::Home => {
                cb_key(s, PresentAction::SetPage(0), tx);
                true
            }
            Key::End => {
                cb_key(s, PresentAction::SetPage(total - 1), tx);
                true
            }
            Key::Text(ch) if ch == " " => {
                cb_key(s, PresentAction::SetPage((idx + 1).min(total - 1)), tx);
                true
            }
            Key::Text(ch) if ch.eq_ignore_ascii_case("n") => {
                cb_key(s, PresentAction::ToggleNotes, tx);
                true
            }
            Key::Text(ch) if ch.eq_ignore_ascii_case("t") => {
                cb_key(s, PresentAction::ToggleStrip, tx);
                true
            }
            _ => false,
        }
    })
}

// ============================================================================
// Full live document pane (`typst_doc_pane`) — Editor + Preview split + Toolbar
// ============================================================================

/// Active view mode when the document pane is narrower than [`COMPACT_PX`] (640 px).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneMode {
    Preview,
    Edit,
}

/// UI state for a live Typst document pane.
#[derive(Clone, Debug)]
pub struct DocPaneState {
    pub mode: PaneMode,
    pub show_editor_wide: bool,
    pub split_ratio: f32,
    pub drag_start_ratio: f32,
    pub zoom: ZoomMode,
    pub active_page: usize,
    pub show_strip: bool,
    pub show_all_errors: bool,
    pub export_menu_open: bool,
    pub exporting: Option<ExportFormat>,
    pub cursor_byte: usize,
    pub cursor_highlight: Option<CursorTarget>,
    pub present_open: bool,
    pub present_page: usize,
    pub present_notes: bool,
    pub present_strip: bool,
    pub pending_version: Option<u32>,
    pub dirty: bool,
    pub saving: bool,
    pub last_compile_ms: Option<u32>,
    pub status_banner: Option<(String, bool)>,
}

impl Default for DocPaneState {
    fn default() -> Self {
        Self {
            mode: PaneMode::Preview,
            show_editor_wide: true,
            split_ratio: 0.5,
            drag_start_ratio: 0.5,
            zoom: ZoomMode::FitWidth,
            active_page: 0,
            show_strip: true,
            show_all_errors: false,
            export_menu_open: false,
            exporting: None,
            cursor_byte: 0,
            cursor_highlight: None,
            present_open: false,
            present_page: 0,
            present_notes: false,
            present_strip: false,
            pending_version: None,
            dirty: false,
            saving: false,
            last_compile_ms: None,
            status_banner: None,
        }
    }
}

/// Configuration for [`typst_doc_pane`].
#[derive(Clone, Debug)]
pub struct DocPaneOpts {
    pub key: String,
    pub title: String,
    pub version_label: Option<String>,
    pub fill: bool,
}

/// Actions emitted by [`typst_doc_pane`].
#[derive(Clone, Debug, PartialEq)]
pub enum DocPaneAction {
    SetMode(PaneMode),
    ToggleEditorWide,
    SetSplitRatio(f32),
    Save,
    RetryOpen,
    DismissExportBanner,
    KeepEditingPending,
    ReloadPending,
    OpenPresent,
    Present(PresentAction),
    Preview(PreviewAction),
}

/// Render the full live Typst document pane matching `TypstDocPane.tsx`:
/// - `h-11` (`44px`) toolbar with responsive compact toggle (`< 640px`), wide split toggle,
///   page count / compile status / dirty dot, Present button, Save (`⌘S`), Export menu (`PDF`/`PNG`/`SVG`)
/// - Pending external/agent version conflict banner (`Keep editing` / `Reload`)
/// - Responsive body: compact single-pane swap or wide draggable split (`editor_el` + [`typst_preview`])
/// - Fullscreen [`typst_present_overlay`] when presenting
pub fn typst_doc_pane<S: 'static>(
    doc: &TypstDoc,
    pane: &DocPaneState,
    opts: &DocPaneOpts,
    editor_el: El,
    cx: &mut Cx<S>,
    on_action: impl Fn(&mut S, DocPaneAction, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let cb: Rc<dyn Fn(&mut S, DocPaneAction, &mut Tx)> = Rc::new(on_action);
    let pages = doc.pages();
    let total = pages.len();
    let status = summarize_status(doc);
    let dirty = doc.is_dirty() || pane.dirty;
    let saving = doc.is_saving() || pane.saving;
    let active_export = match doc.export_state() {
        ExportState::Running { format, .. } => Some(*format),
        _ => pane.exporting,
    };

    let root_key = format!("{}/doc-pane", opts.key);
    let body_key = format!("{}/doc-body", opts.key);
    let pane_w = cx
        .layout_size(&root_key)
        .map(|[w, _]| w)
        .unwrap_or(920.0);
    let compact = pane_w < COMPACT_PX;

    // Fullscreen Present mode replaces the pane body cleanly inside its host
    if pane.present_open && total > 0 {
        let cb_pres = Rc::clone(&cb);
        return typst_present_overlay(
            pages,
            doc.notes(),
            &opts.key,
            pane.present_page,
            pane.present_notes,
            pane.present_strip,
            cx,
            move |s: &mut S, act: PresentAction, tx: &mut Tx| {
                cb_pres(s, DocPaneAction::Present(act), tx);
            },
        );
    }

    // 1. Top `h-11` (44px) toolbar matching TypstDocPane.tsx
    let mut toolbar = row()
        .key(format!("{}/toolbar", opts.key))
        .w_full()
        .h(44.0)
        .px(sp(2.0))
        .gap(sp(1.0))
        .items_center()
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if compact {
        // Segmented Preview / Edit toggle (< 640px)
        let cb_prev_mode = Rc::clone(&cb);
        let cb_edit_mode = Rc::clone(&cb);
        toolbar = toolbar.child(
            row()
                .key(format!("{}/compact-toggle", opts.key))
                .padding(2.0)
                .gap(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(pill_btn(
                    t,
                    format!("{}/mode-preview", opts.key),
                    Some(icons::eye(
                        13.0,
                        if pane.mode == PaneMode::Preview {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        },
                    )),
                    "Preview",
                    "Show paged preview",
                    pane.mode == PaneMode::Preview,
                    false,
                    false,
                    move |s: &mut S, tx: &mut Tx| {
                        cb_prev_mode(s, DocPaneAction::SetMode(PaneMode::Preview), tx)
                    },
                ))
                .child(pill_btn(
                    t,
                    format!("{}/mode-edit", opts.key),
                    Some(icons::code_2(
                        13.0,
                        if pane.mode == PaneMode::Edit {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        },
                    )),
                    "Edit",
                    "Show Typst source editor",
                    pane.mode == PaneMode::Edit,
                    false,
                    false,
                    move |s: &mut S, tx: &mut Tx| {
                        cb_edit_mode(s, DocPaneAction::SetMode(PaneMode::Edit), tx)
                    },
                )),
        );
    } else {
        // Wide mode: split-editor toggle button
        let cb_split = Rc::clone(&cb);
        toolbar = toolbar.child(icon_btn(
            t,
            format!("{}/toggle-editor", opts.key),
            icons::columns_2(
                15.0,
                if pane.show_editor_wide {
                    t.fg_accent
                } else {
                    t.fg_secondary
                },
            ),
            if pane.show_editor_wide {
                "Hide source editor"
            } else {
                "Show source editor"
            },
            pane.show_editor_wide,
            false,
            move |s: &mut S, tx: &mut Tx| cb_split(s, DocPaneAction::ToggleEditorWide, tx),
        ));
    }

    // Status icon + page count + compile time + dirty indicator
    if status.compiling {
        toolbar = toolbar.child(icons::loader_2(14.0, t.fg_accent));
    } else if status.has_error {
        toolbar = toolbar.child(icons::alert_triangle(14.0, t.status_danger_fg));
    }

    let mut meta_parts: Vec<String> = Vec::new();
    if !opts.title.is_empty() && !compact {
        meta_parts.push(opts.title.clone());
    }
    if let Some(ver) = &opts.version_label {
        meta_parts.push(ver.clone());
    }
    if total > 0 {
        meta_parts.push(if total == 1 {
            "1 page".to_owned()
        } else {
            format!("{total} pages")
        });
    }
    let compile_ms = if doc.millis() > 0 {
        Some(doc.millis())
    } else {
        pane.last_compile_ms
    };
    if let Some(ms) = compile_ms {
        meta_parts.push(format!("{ms} ms"));
    }
    if dirty {
        meta_parts.push("edited".to_owned());
    }
    if !meta_parts.is_empty() {
        toolbar = toolbar.child(
            text(meta_parts.join(" · "))
                .font(text_xs(weight::NORMAL))
                .color(if dirty {
                    t.fg_primary
                } else {
                    t.fg_tertiary
                })
                .truncate(),
        );
    }

    toolbar = toolbar.child(spacer());

    // Compact zoom controls in top toolbar so preview bar doesn't double up
    if total > 0 && !compact {
        let active_p = pane.active_page.min(total - 1);
        let eff_scale = pages
            .get(active_p)
            .map(|p| pane.zoom.scale_for_page(p.width_pt, p.height_pt, pane_w * 0.5, 640.0))
            .unwrap_or(1.0);

        let cb_zout = Rc::clone(&cb);
        let zout_val = pane.zoom.zoom_out(eff_scale);
        toolbar = toolbar.child(icon_btn(
            t,
            format!("{}/tb-zout", opts.key),
            icons::zoom_out(14.0, t.fg_secondary),
            "Zoom out",
            false,
            false,
            move |s: &mut S, tx: &mut Tx| {
                cb_zout(s, DocPaneAction::Preview(PreviewAction::SetZoom(zout_val)), tx)
            },
        ));

        let cb_zcycle = Rc::clone(&cb);
        let next_zoom = match pane.zoom {
            ZoomMode::FitWidth => ZoomMode::FitPage,
            ZoomMode::FitPage => ZoomMode::Percent(100.0),
            ZoomMode::Percent(_) => ZoomMode::FitWidth,
        };
        toolbar = toolbar.child(pill_btn(
            t,
            format!("{}/tb-zmode", opts.key),
            None,
            &pane.zoom.compact_label(),
            "Cycle zoom (Fit width / Fit page / 100%)",
            false,
            false,
            false,
            move |s: &mut S, tx: &mut Tx| {
                cb_zcycle(s, DocPaneAction::Preview(PreviewAction::SetZoom(next_zoom)), tx)
            },
        ));

        let cb_zin = Rc::clone(&cb);
        let zin_val = pane.zoom.zoom_in(eff_scale);
        toolbar = toolbar.child(icon_btn(
            t,
            format!("{}/tb-zin", opts.key),
            icons::zoom_in(14.0, t.fg_secondary),
            "Zoom in",
            false,
            false,
            move |s: &mut S, tx: &mut Tx| {
                cb_zin(s, DocPaneAction::Preview(PreviewAction::SetZoom(zin_val)), tx)
            },
        ));
    }

    // PageStrip toggle when multi-page
    if total > 1 {
        let cb_strip = Rc::clone(&cb);
        toolbar = toolbar.child(icon_btn(
            t,
            format!("{}/tb-strip", opts.key),
            icons::gallery_horizontal(
                14.0,
                if pane.show_strip {
                    t.fg_accent
                } else {
                    t.fg_secondary
                },
            ),
            "Toggle page thumbnails",
            pane.show_strip,
            false,
            move |s: &mut S, tx: &mut Tx| {
                cb_strip(s, DocPaneAction::Preview(PreviewAction::ToggleStrip), tx)
            },
        ));
    }

    // Present button (matches PresentButton.tsx — shown for decks or multi-page docs)
    if total > 0 && (doc.is_slides() || looks_like_slides(pages) || total > 1) {
        let cb_present = Rc::clone(&cb);
        toolbar = toolbar.child(pill_btn(
            t,
            format!("{}/tb-present", opts.key),
            Some(icons::presentation(14.0, t.fg_secondary)),
            if compact { "" } else { "Present" },
            "Present slides fullscreen",
            false,
            false,
            false,
            move |s: &mut S, tx: &mut Tx| cb_present(s, DocPaneAction::OpenPresent, tx),
        ));
    }

    // Save button (⌘S)
    let cb_save = Rc::clone(&cb);
    let save_icon = if saving {
        icons::loader_2(14.0, if dirty { t.fg_inverse } else { t.fg_secondary })
    } else {
        icons::save(14.0, if dirty { t.fg_inverse } else { t.fg_secondary })
    };
    toolbar = toolbar.child(pill_btn(
        t,
        format!("{}/tb-save", opts.key),
        Some(save_icon),
        if saving {
            "Saving…"
        } else if compact {
            ""
        } else {
            "Save"
        },
        "Save version (⌘S)",
        false,
        dirty,
        !dirty || saving,
        move |s: &mut S, tx: &mut Tx| cb_save(s, DocPaneAction::Save, tx),
    ));

    // Export button + popover
    let cb_export_toggle = Rc::clone(&cb);
    let exp_icon = if active_export.is_some() {
        icons::loader_2(14.0, t.fg_accent)
    } else {
        icons::download(14.0, t.fg_secondary)
    };
    let exp_label = match active_export {
        Some(fmt) => format!("{}…", export_format_label(fmt)),
        None if compact => String::new(),
        None => "Export".to_owned(),
    };
    let mut export_wrap = col()
        .key(format!("{}/tb-export-wrap", opts.key))
        .child(pill_btn(
            t,
            format!("{}/tb-export-btn", opts.key),
            Some(exp_icon),
            &exp_label,
            "Export PDF, PNG, or SVG",
            pane.export_menu_open,
            false,
            total == 0,
            move |s: &mut S, tx: &mut Tx| {
                cb_export_toggle(s, DocPaneAction::Preview(PreviewAction::ToggleExportMenu), tx)
            },
        ));

    if pane.export_menu_open {
        let cb_export_pick = Rc::clone(&cb);
        let menu = render_export_menu(
            t,
            &format!("{}/tb", opts.key),
            active_export,
            total > 0,
            Rc::new(move |s: &mut S, fmt: ExportFormat, tx: &mut Tx| {
                cb_export_pick(s, DocPaneAction::Preview(PreviewAction::Export(fmt)), tx);
            }),
        )
        .absolute(-128.0, 32.0);
        export_wrap = export_wrap.child(menu);
    }
    toolbar = toolbar.child(export_wrap);

    // 2. Build preview element (toolbar folded into top bar above!)
    let preview_opts = PreviewOpts {
        key: format!("{}/prev", opts.key),
        zoom: pane.zoom,
        active_page: pane.active_page,
        show_strip: pane.show_strip,
        show_toolbar: false,
        show_error_bar: true,
        export_menu_open: false,
        exporting: active_export,
        show_all_errors: pane.show_all_errors,
        cursor_highlight: pane.cursor_highlight,
        interactive_jump: true,
        fill: true,
    };
    let cb_prev = Rc::clone(&cb);
    let preview_el = typst_preview(doc, &preview_opts, cx, move |s, act, tx| {
        cb_prev(s, DocPaneAction::Preview(act), tx);
    });

    // 3. Body: compact single-pane vs wide split with draggable divider
    let body_el = if compact {
        let active_child = match pane.mode {
            PaneMode::Edit => editor_el,
            PaneMode::Preview => preview_el,
        };
        col()
            .key(body_key)
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(active_child)
    } else if pane.show_editor_wide {
        let body_w = cx
            .layout_size(&body_key)
            .map(|[w, _]| w.max(COMPACT_PX))
            .unwrap_or(pane_w.max(COMPACT_PX));
        let ratio = pane.split_ratio.clamp(0.25, 0.75);
        let editor_w = (body_w * ratio).round().clamp(240.0, (body_w - 260.0).max(240.0));

        let cb_drag = Rc::clone(&cb);
        let start_ratio = ratio;
        let divider = col()
            .key(format!("{}/split-divider", opts.key))
            .w(5.0)
            .h_full()
            .items_center()
            .justify_center()
            .fill(t.border_subtle)
            .hover_fill(t.fg_accent.alpha(0.55))
            .cursor(Cursor::ResizeColumn)
            .on_drag(move |s: &mut S, drag: &mut Drag, tx: &mut Tx| {
                match drag.phase {
                    Phase::Down => {
                        drag.data = start_ratio;
                    }
                    Phase::Move | Phase::Up if body_w > 0.0 => {
                        let next = (drag.data + drag.dx / body_w).clamp(0.25, 0.75);
                        cb_drag(s, DocPaneAction::SetSplitRatio(next), tx);
                    }
                    _ => {}
                }
            });

        row()
            .key(body_key)
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(
                col()
                    .key(format!("{}/editor-col", opts.key))
                    .w(editor_w)
                    .h_full()
                    .min_w(220.0)
                    .min_h(0.0)
                    .fill(t.bg_page)
                    .child(editor_el),
            )
            .child(divider)
            .child(
                col()
                    .key(format!("{}/preview-col", opts.key))
                    .grow(1.0)
                    .h_full()
                    .min_w(240.0)
                    .min_h(0.0)
                    .child(preview_el),
            )
    } else {
        col()
            .key(body_key)
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(preview_el)
    };

    // 4. Assemble root container + pending version banner + status feedback + ⌘S shortcut
    let mut root = col()
        .key(root_key)
        .w_full()
        .min_w(0.0)
        .fill(t.bg_page)
        .child(toolbar);

    if opts.fill {
        root = root.grow(1.0).h_full().min_h(0.0);
    }

    if let Some(pending) = doc.pending_version() {
        let cb_keep = Rc::clone(&cb);
        let cb_reload = Rc::clone(&cb);
        let msg = if pending.agent {
            format!(
                "Changed by agent (v{}) — your edits are not saved.",
                pending.version
            )
        } else {
            format!(
                "A newer version (v{}) is available — your edits are not saved.",
                pending.version
            )
        };
        root = root.child(
            row()
                .key(format!("{}/pending-banner", opts.key))
                .w_full()
                .px(sp(3.0))
                .py(sp(1.5))
                .gap(sp(2.0))
                .items_center()
                .fill(t.bg_layer_2)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text(msg)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .child(spacer())
                .child(pill_btn(
                    t,
                    format!("{}/pending-keep", opts.key),
                    None,
                    "Keep editing",
                    "Dismiss notice and continue editing your local draft",
                    false,
                    false,
                    false,
                    move |s: &mut S, tx: &mut Tx| cb_keep(s, DocPaneAction::KeepEditingPending, tx),
                ))
                .child(pill_btn(
                    t,
                    format!("{}/pending-reload", opts.key),
                    Some(icons::refresh_cw(12.0, t.fg_inverse)),
                    "Reload",
                    "Discard local edits and load the newer version",
                    false,
                    true,
                    false,
                    move |s: &mut S, tx: &mut Tx| cb_reload(s, DocPaneAction::ReloadPending, tx),
                )),
        );
    }

    if let Some(open_err) = doc.open_error() {
        let cb_retry = Rc::clone(&cb);
        root = root.child(
            row()
                .key(format!("{}/open-error-banner", opts.key))
                .w_full()
                .px(sp(3.0))
                .py(sp(1.5))
                .gap(sp(2.0))
                .items_center()
                .fill(t.status_danger_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border)
                .child(icons::alert_triangle(14.0, t.status_danger_fg))
                .child(
                    text(open_err)
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                )
                .child(spacer())
                .child(pill_btn(
                    t,
                    format!("{}/retry-open", opts.key),
                    Some(icons::refresh_cw(12.0, t.fg_primary)),
                    "Retry",
                    "Retry opening document",
                    false,
                    false,
                    false,
                    move |s: &mut S, tx: &mut Tx| cb_retry(s, DocPaneAction::RetryOpen, tx),
                )),
        );
    } else if let Some(err_msg) = doc.save_error().or_else(|| doc.update_error()) {
        root = root.child(
            row()
                .key(format!("{}/op-error-banner", opts.key))
                .w_full()
                .px(sp(3.0))
                .py(sp(1.0))
                .gap(sp(1.5))
                .items_center()
                .fill(t.status_danger_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border)
                .child(icons::alert_triangle(13.0, t.status_danger_fg))
                .child(
                    text(err_msg)
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                ),
        );
    }

    // Export completion / failure feedback banner from TypstDoc::export_state()
    let export_banner = match doc.export_state() {
        ExportState::Done {
            format, dest, name, ..
        } => {
            let label = export_format_label(*format);
            let target_str = dest
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| name.clone());
            Some((format!("Exported {label} ({target_str})"), false))
        }
        ExportState::Failed { format, error } => Some((
            format!("{} export failed: {error}", export_format_label(*format)),
            true,
        )),
        _ => pane.status_banner.clone(),
    };

    if let Some((msg, is_err)) = export_banner {
        let cb_dismiss = Rc::clone(&cb);
        root = root.child(
            row()
                .key(format!("{}/status-banner", opts.key))
                .w_full()
                .px(sp(3.0))
                .py(sp(1.0))
                .gap(sp(2.0))
                .items_center()
                .fill(if is_err {
                    t.status_danger_bg
                } else {
                    t.status_success_bg
                })
                .border_sides(
                    [0.0, 0.0, 1.0, 0.0],
                    if is_err {
                        t.status_danger_border
                    } else {
                        t.status_success_border
                    },
                )
                .child(
                    text(msg)
                        .font(text_xs(weight::NORMAL))
                        .color(if is_err {
                            t.status_danger_fg
                        } else {
                            t.status_success_fg
                        })
                        .truncate(),
                )
                .child(spacer())
                .child(icon_btn(
                    t,
                    format!("{}/status-dismiss", opts.key),
                    icons::x(12.0, t.fg_secondary),
                    "Dismiss",
                    false,
                    false,
                    move |s: &mut S, tx: &mut Tx| {
                        cb_dismiss(s, DocPaneAction::DismissExportBanner, tx)
                    },
                )),
        );
    }

    let cb_key = Rc::clone(&cb);
    root.child(body_el)
        .on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| -> bool {
            if ev.is_command('s') {
                if dirty && !saving {
                    cb_key(s, DocPaneAction::Save, tx);
                }
                return true;
            }
            false
        })
}

// ============================================================================
// App-integrated live document registry (bridges State -> TypstDoc + preview)
// ============================================================================

struct LiveDocEntry {
    target: DocTarget,
    doc: TypstDoc,
    pane: DocPaneState,
    /// True while the pane is mounted in the active view tree; cleared on unmount so
    /// scrolled-away or hidden `.typ` documents schedule zero poll wakes.
    mounted: bool,
    /// Monotonic jump sequence passed to [`EditorOpts::jump_to`] so repeated jumps to the
    /// same byte offset still scroll and focus the editor caret.
    jump_seq: u64,
    /// Latest one-shot caret jump target handed to [`typst_editor`].
    jump_target: Option<JumpTarget>,
}

fn live_docs() -> &'static Mutex<HashMap<String, LiveDocEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, LiveDocEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn editor_instance_key(key: &str) -> String {
    format!("{key}/editor")
}

/// Poll all open live Typst documents in the registry.
///
/// Returns `true` ONLY when at least one mounted document produced a visible state change
/// (compiled pages, diagnostics, status, save, export completion, or async click-jump).
/// Wire this into `app.rs` `poll()` alongside [`poll_raster_cache`].
pub fn poll_live_docs(tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Ok(mut map) = live_docs().lock() {
        for entry in map.values_mut() {
            if !entry.mounted {
                continue;
            }
            if entry.doc.poll(tx) {
                changed = true;
                entry.pane.dirty = entry.doc.is_dirty();
                entry.pane.saving = entry.doc.is_saving();
                if entry.doc.millis() > 0 {
                    entry.pane.last_compile_ms = Some(entry.doc.millis());
                }
                entry.pane.exporting = match entry.doc.export_state() {
                    ExportState::Running { format, .. } => Some(*format),
                    _ => None,
                };
                if let Some(exact_byte) = entry.doc.take_pending_jump() {
                    entry.pane.cursor_byte = exact_byte;
                    entry.jump_seq = entry.jump_seq.saturating_add(1);
                    entry.jump_target = Some(JumpTarget::byte(entry.jump_seq, exact_byte));
                }
                let max_p = entry.doc.pages().len().saturating_sub(1);
                if entry.pane.active_page > max_p {
                    entry.pane.active_page = max_p;
                }
                if entry.pane.present_page > max_p {
                    entry.pane.present_page = max_p;
                }
            }
        }
    }
    if changed {
        RASTER_REVISION.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// Forward an engine `Event::ArtifactShown` to every open live Typst document so clean
/// editors auto-reload newer agent versions and dirty editors show the conflict banner.
pub fn on_artifact_shown(session_id: &str, artifact: &types::Artifact) {
    if let Ok(mut map) = live_docs().lock() {
        for entry in map.values_mut() {
            entry.doc.on_artifact_shown(session_id, artifact);
        }
    }
}

/// Remove and dispose a live Typst document from the registry when its pane or tile closes.
pub fn close_live_doc(key: &str) {
    remove_local_editor_state(&editor_instance_key(key));
    if let Ok(mut map) = live_docs().lock() {
        if let Some(mut entry) = map.remove(key) {
            entry.doc.dispose();
        }
    }
}

/// Offer a specific artifact version (e.g. from the artifact panel version switcher) to an
/// open live Typst document. Clean editors switch immediately; dirty editors show the banner.
pub fn offer_external_version(key: &str, call_id: String, version: u64, agent: bool) {
    if let Ok(mut map) = live_docs().lock() {
        if let Some(entry) = map.get_mut(key) {
            entry.doc.offer_version(PendingVersion {
                call_id,
                version,
                agent,
            });
        }
    }
}

/// Seed a pre-built fixture [`TypstDoc`] and [`DocPaneState`] into the live doc registry
/// (for deterministic headless scenes without engine RPC).
pub fn seed_fixture_doc(key: &str, target: DocTarget, doc: TypstDoc, pane: DocPaneState) {
    remove_local_editor_state(&editor_instance_key(key));
    if let Ok(mut map) = live_docs().lock() {
        if let Some(mut old) = map.remove(key) {
            old.doc.dispose();
        }
        map.insert(
            key.to_owned(),
            LiveDocEntry {
                target,
                doc,
                pane,
                mounted: true,
                jump_seq: 0,
                jump_target: None,
            },
        );
    }
}

fn ensure_live_doc_entry(
    key: &str,
    target: &DocTarget,
    session_id: Option<&str>,
    title: &str,
    version_hint: Option<u32>,
) {
    let mut replaced = false;
    if let Ok(mut map) = live_docs().lock() {
        let need_open = match map.get_mut(key) {
            Some(existing) if existing.target == *target => {
                existing.mounted = true;
                false
            }
            _ => true,
        };
        if need_open {
            if let Some(mut old) = map.remove(key) {
                old.doc.dispose();
                replaced = true;
            }
            let mut doc = TypstDoc::open(target.clone());
            doc.set_doc_context(
                session_id.filter(|s| !s.is_empty()).map(str::to_owned),
                (!title.is_empty()).then(|| title.to_owned()),
                version_hint.map(u64::from),
            );
            map.insert(
                key.to_owned(),
                LiveDocEntry {
                    target: target.clone(),
                    doc,
                    pane: DocPaneState::default(),
                    mounted: true,
                    jump_seq: 0,
                    jump_target: None,
                },
            );
        }
    }
    if replaced {
        remove_local_editor_state(&editor_instance_key(key));
    }
}

fn update_live_entry(key: &str, f: impl FnOnce(&mut LiveDocEntry)) {
    if let Ok(mut map) = live_docs().lock() {
        if let Some(entry) = map.get_mut(key) {
            f(entry);
            RASTER_REVISION.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn default_export_name(title: &str, fmt: ExportFormat) -> (String, &'static str, &'static str) {
    let stem: String = title
        .trim_end_matches(".typ")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stem = if stem.is_empty() {
        "document".to_owned()
    } else {
        stem
    };
    match fmt {
        ExportFormat::Pdf => (format!("{stem}.pdf"), "PDF document", "pdf"),
        ExportFormat::Png => (format!("{stem}.png"), "PNG image", "png"),
        ExportFormat::Svg => (format!("{stem}.svg"), "SVG vector", "svg"),
    }
}

fn trigger_live_export(key: String, title: String, fmt: ExportFormat, page: Option<usize>, tx: &mut Tx) {
    let (file_name, filter_label, ext) = default_export_name(&title, fmt);
    let mut opts = FileDialogOptions::default();
    opts.title = format!("Export {file_name}");
    opts.file_name = Some(file_name);
    opts.filters = vec![(filter_label.to_owned(), vec![ext.to_owned()])];

    tx.save_file::<State>(opts, move |_s, res, _tx| {
        if let Ok(Some(dest)) = res {
            update_live_entry(&key, |entry| {
                entry.pane.export_menu_open = false;
                entry.pane.exporting = Some(fmt);
                entry.pane.status_banner = None;
                let page_arg = match fmt {
                    ExportFormat::Pdf => None,
                    ExportFormat::Png | ExportFormat::Svg => page,
                };
                entry.doc.export_page(fmt, page_arg, Some(dest));
            });
        } else {
            update_live_entry(&key, |entry| {
                entry.pane.export_menu_open = false;
            });
        }
    });
}

/// Mount a complete, live-editable Typst document pane for any [`DocTarget`] (`Path`,
/// `Artifact`, or `Session`), wired into `State`, [`typst_editor`], the off-thread SVG
/// raster cache, bidirectional editor/preview jump sync, save (`⌘S`), export
/// (`PDF`/`PNG`/`SVG`), and fullscreen Present mode.
pub fn view_live_typst_pane(
    _s: &State,
    cx: &mut Cx<State>,
    key: &str,
    target: DocTarget,
    title: &str,
    version_hint: Option<u32>,
    session_id: Option<&str>,
    fill: bool,
) -> El {
    ensure_live_doc_entry(key, &target, session_id, title, version_hint);

    let key_owned = key.to_owned();
    let title_owned = title.to_owned();

    let guard = match live_docs().lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let Some(entry) = guard.get(key) else {
        return el().key(format!("{key}/missing"));
    };

    let editor_el = build_live_editor_view(&entry.doc, entry.jump_target, key, cx);

    let doc_ver = entry.doc.version();
    let version_label = if doc_ver > 0 {
        Some(format!("v{doc_ver}"))
    } else {
        version_hint.map(|v| format!("v{v}"))
    };

    let display_title = if !title_owned.is_empty() {
        title_owned.clone()
    } else if !entry.doc.name().is_empty() {
        entry.doc.name().to_owned()
    } else {
        "document.typ".to_owned()
    };

    let opts = DocPaneOpts {
        key: key_owned.clone(),
        title: display_title.clone(),
        version_label,
        fill,
    };

    let k_act = key_owned.clone();
    let t_act = display_title;
    let view_el = typst_doc_pane(
        &entry.doc,
        &entry.pane,
        &opts,
        editor_el,
        cx,
        move |_st: &mut State, action: DocPaneAction, tx: &mut Tx| match action {
            DocPaneAction::SetMode(m) => {
                update_live_entry(&k_act, |e| e.pane.mode = m);
            }
            DocPaneAction::ToggleEditorWide => {
                update_live_entry(&k_act, |e| {
                    e.pane.show_editor_wide = !e.pane.show_editor_wide;
                });
            }
            DocPaneAction::SetSplitRatio(r) => {
                update_live_entry(&k_act, |e| e.pane.split_ratio = r.clamp(0.25, 0.75));
            }
            DocPaneAction::Save => {
                update_live_entry(&k_act, |e| {
                    e.pane.saving = true;
                    e.pane.status_banner = None;
                    e.doc.save();
                });
            }
            DocPaneAction::RetryOpen => {
                update_live_entry(&k_act, |e| {
                    e.doc.retry_open();
                });
            }
            DocPaneAction::DismissExportBanner => {
                update_live_entry(&k_act, |e| {
                    e.doc.clear_export_state();
                    e.pane.status_banner = None;
                });
            }
            DocPaneAction::KeepEditingPending => {
                update_live_entry(&k_act, |e| e.doc.dismiss_pending());
            }
            DocPaneAction::ReloadPending => {
                remove_local_editor_state(&editor_instance_key(&k_act));
                update_live_entry(&k_act, |e| {
                    e.doc.reload_pending();
                    e.pane.cursor_highlight = None;
                    e.jump_target = None;
                });
            }
            DocPaneAction::OpenPresent => {
                update_live_entry(&k_act, |e| {
                    e.pane.present_open = true;
                    e.pane.present_page = e.pane.active_page;
                });
            }
            DocPaneAction::Present(pact) => {
                update_live_entry(&k_act, |e| match pact {
                    PresentAction::Close => e.pane.present_open = false,
                    PresentAction::SetPage(p) => {
                        e.pane.present_page = p;
                        e.pane.active_page = p;
                    }
                    PresentAction::ToggleNotes => e.pane.present_notes = !e.pane.present_notes,
                    PresentAction::ToggleStrip => e.pane.present_strip = !e.pane.present_strip,
                });
            }
            DocPaneAction::Preview(pact) => match pact {
                PreviewAction::ClickPage { page, x_pt, y_pt } => {
                    update_live_entry(&k_act, |e| {
                        e.pane.active_page = page;
                        e.pane.cursor_highlight = Some(CursorTarget { page, x_pt, y_pt });
                        // Dispatch exact engine `typst_doc_jump` off-thread AND apply immediate estimate
                        e.doc.request_jump_from_click(page, x_pt, y_pt);
                        if let Some(byte_offset) = e.doc.jump_from_click(page, x_pt, y_pt) {
                            e.pane.cursor_byte = byte_offset;
                            e.pane.mode = PaneMode::Edit;
                            e.pane.show_editor_wide = true;
                            e.jump_seq = e.jump_seq.saturating_add(1);
                            e.jump_target = Some(JumpTarget::byte(e.jump_seq, byte_offset));
                        }
                    });
                }
                PreviewAction::SelectPage(p) => {
                    update_live_entry(&k_act, |e| e.pane.active_page = p);
                }
                PreviewAction::ActivePageChanged(p) => {
                    update_live_entry(&k_act, |e| e.pane.active_page = p);
                }
                PreviewAction::SetZoom(z) => {
                    update_live_entry(&k_act, |e| e.pane.zoom = z);
                }
                PreviewAction::ToggleStrip => {
                    update_live_entry(&k_act, |e| e.pane.show_strip = !e.pane.show_strip);
                }
                PreviewAction::JumpToDiagnostic { byte_offset, .. } => {
                    update_live_entry(&k_act, |e| {
                        e.pane.cursor_byte = byte_offset;
                        e.pane.mode = PaneMode::Edit;
                        e.pane.show_editor_wide = true;
                        e.jump_seq = e.jump_seq.saturating_add(1);
                        e.jump_target = Some(JumpTarget::byte(e.jump_seq, byte_offset));
                        if let Some((page, x_pt, y_pt)) = e.doc.jump_from_cursor(byte_offset) {
                            e.pane.active_page = page;
                            e.pane.cursor_highlight = Some(CursorTarget { page, x_pt, y_pt });
                            tx.scroll_center(&cursor_highlight_key(&format!("{k_act}/prev")));
                        }
                    });
                }
                PreviewAction::ToggleAllErrors => {
                    update_live_entry(&k_act, |e| e.pane.show_all_errors = !e.pane.show_all_errors);
                }
                PreviewAction::ToggleExportMenu => {
                    update_live_entry(&k_act, |e| {
                        e.pane.export_menu_open = !e.pane.export_menu_open
                    });
                }
                PreviewAction::Export(fmt) => {
                    let active_p = live_docs()
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&k_act).map(|e| e.pane.active_page));
                    trigger_live_export(k_act.clone(), t_act.clone(), fmt, active_p, tx);
                }
            },
        },
    );

    drop(guard);
    let k_unmount = key_owned;
    view_el.on_unmount_any(move |tx: &mut Tx| {
        if let Ok(mut map) = live_docs().lock() {
            if let Some(entry) = map.get_mut(&k_unmount) {
                entry.mounted = false;
            }
        }
        tx.live_only();
    })
}

/// Build the live Typst source editor pane inside [`view_live_typst_pane`] by composing
/// [`crate::typst_doc::editor::typst_editor`] (Typst syntax highlighting, wavy diagnostic
/// squiggles, gutter markers, autocomplete popup, docked Find bar, and cursor-to-preview sync).
fn build_live_editor_view(
    doc: &TypstDoc,
    jump_target: Option<JumpTarget>,
    key: &str,
    cx: &mut Cx<State>,
) -> El {
    let ed_opts = EditorOpts::new(editor_instance_key(key))
        .read_only(doc.is_opening())
        .line_numbers(true)
        .wrap(true)
        .show_status_bar(true)
        .show_error_bar(false)
        .jump_to(jump_target);

    let k_act = key.to_owned();
    let prev_prefix = format!("{key}/prev");

    typst_editor(doc, &ed_opts, cx, move |_st: &mut State, act, tx: &mut Tx| {
        match act {
            EditorAction::Edit { range, text } => {
                update_live_entry(&k_act, |e| {
                    e.doc.apply_edit(range, &text);
                    e.pane.dirty = e.doc.is_dirty();
                });
            }
            EditorAction::Save => {
                update_live_entry(&k_act, |e| {
                    e.pane.saving = true;
                    e.pane.status_banner = None;
                    e.doc.save();
                });
            }
            EditorAction::Cursor(offset) => {
                update_live_entry(&k_act, |e| {
                    e.pane.cursor_byte = offset;
                });
            }
            EditorAction::PreviewSync {
                cursor,
                page,
                x_pt,
                y_pt,
            } => {
                update_live_entry(&k_act, |e| {
                    let page_changed = e.pane.active_page != page;
                    e.pane.cursor_byte = cursor;
                    e.pane.active_page = page;
                    e.pane.cursor_highlight = Some(CursorTarget { page, x_pt, y_pt });
                    if page_changed {
                        tx.scroll_into_view(&page_el_key(&prev_prefix, page));
                    }
                });
            }
            EditorAction::Complete(_) => {
                // `typst_editor` already emitted the corresponding `EditorAction::Edit`.
            }
        }
    })
}

