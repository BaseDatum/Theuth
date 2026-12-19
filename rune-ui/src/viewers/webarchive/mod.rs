//! Web Archive viewer (`/archives/$id` and `TileKind::Archive`).
//!
//! Ports `crates/desktop/ui/src/routes/archives.$id.tsx` and
//! `crates/desktop/ui/src/components/webarchive/{WebArchiveViewer.tsx, types.ts}`.
//! Reuses:
//! - `rune_kit::Markdown` for `Reader` mode
//! - `crate::web::web_view` for sandboxed live archived HTML (`Page` mode)
//! - `rune_kit::media_viewer` for zoom/pan `Screenshot` mode
//! - `rune_kit::syntax` for syntax-highlighted `Raw` mode
//!
//! Owned by lane `viewer-webarchive`.

pub mod types;
pub mod viewer;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use rune::{Cx, El, ImageLimits, Key, KeyEvent, Pixels, TextEdit, Tx};
use rune_kit::media_viewer::{AspectRatio, MediaViewerState};

use crate::app::{Route, State};
use crate::library::router::{LibraryRoute, ViewHost, navigate_in_host, parse_view_path};
use crate::panes::TileKind;
use crate::rpc::ConnState;
use crate::viewers::webarchive::types::{
    ArchiveToast, DeleteTarget, FORMAT_PAGE_HTML, FORMAT_READER_HTML, FORMAT_READER_MD,
    FORMAT_SHOT, RawFormatSource, ToastTone, decode_base64_bytes, format_cache_key,
    is_format_usable, is_http_url, lookup_cached_format,
};
use crate::wire;
use crate::wire::methods;
use crate::wire::types::{
    Formats, WebArchiveDetail, WebArchiveFormatPayload, WebArchiveSnapshotRow,
};

/// Frozen active tab enum for [`ArchiveOpenRecord`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveViewerTab {
    #[default]
    Reader,
    Page,
    Shot,
    Text,
    Links,
    Meta,
}

/// Frozen per-archive data record stored in [`WebArchiveViewerState::by_id`].
#[derive(Default)]
pub struct ArchiveOpenRecord {
    pub detail: Option<WebArchiveDetail>,
    pub loading: bool,
    pub error: Option<String>,
    pub selected_snapshot_id: Option<String>,
    pub active_tab: ArchiveViewerTab,
    pub formats: BTreeMap<String, WebArchiveFormatPayload>,
    pub recapturing: bool,
    pub tag_draft: String,
    pub show_meta_drawer: bool,
}

/// Internal transient UI state per open archive (kept out of [`ArchiveOpenRecord`] so external
/// struct-literal fixture initializers with `..Default::default()` never break).
pub(crate) struct ArchiveUiState {
    pub rail_initialized: bool,
    pub pending_detail_load: bool,
    pub loaded_snapshot_id: Option<String>,
    pub loading_formats: BTreeSet<String>,
    pub format_errors: BTreeMap<String, String>,
    pub page_zoom: u32,
    pub shot_viewer: MediaViewerState,
    pub shot_pixels: Option<Pixels>,
    pub shot_dims: Option<(u32, u32)>,
    pub shot_decoded_key: Option<String>,
    pub shot_decoding: bool,
    pub shot_decode_error: Option<String>,
    pub raw_source: RawFormatSource,
    pub search_open: bool,
    pub search_edit: TextEdit,
    pub tag_input_open: bool,
    pub tag_edit: TextEdit,
    pub tag_busy: bool,
    pub copied_until: Option<Instant>,
    pub delete_confirm: Option<DeleteTarget>,
    pub deleting: bool,
    pub toast: Option<(ArchiveToast, Instant)>,
    pub active_web_key: Option<String>,
}

impl Default for ArchiveUiState {
    fn default() -> Self {
        Self {
            rail_initialized: false,
            pending_detail_load: false,
            loaded_snapshot_id: None,
            loading_formats: BTreeSet::new(),
            format_errors: BTreeMap::new(),
            page_zoom: 100,
            shot_viewer: MediaViewerState::new(),
            shot_pixels: None,
            shot_dims: None,
            shot_decoded_key: None,
            shot_decoding: false,
            shot_decode_error: None,
            raw_source: RawFormatSource::PageHtml,
            search_open: false,
            search_edit: TextEdit::default(),
            tag_input_open: false,
            tag_edit: TextEdit::default(),
            tag_busy: false,
            copied_until: None,
            delete_confirm: None,
            deleting: false,
            toast: None,
            active_web_key: None,
        }
    }
}

/// Top-level Web Archive viewer state stored on `State::viewers.webarchive`.
#[derive(Default)]
pub struct WebArchiveViewerState {
    pub by_id: BTreeMap<String, ArchiveOpenRecord>,
    pub(crate) ui: BTreeMap<String, ArchiveUiState>,
}

impl WebArchiveViewerState {
    pub(crate) fn ui_for(&self, archive_id: &str) -> Option<&ArchiveUiState> {
        self.ui.get(archive_id)
    }

    pub(crate) fn ui_mut(&mut self, archive_id: &str) -> &mut ArchiveUiState {
        self.ui.entry(archive_id.to_owned()).or_default()
    }
}

/// Resolve the currently active snapshot row for an archive record, matching `WebArchiveViewer.tsx`.
pub(crate) fn active_snapshot<'a>(
    record: &'a ArchiveOpenRecord,
    url_snapshot_id: Option<&str>,
) -> Option<&'a WebArchiveSnapshotRow> {
    let detail = record.detail.as_ref()?;
    let wanted = record
        .selected_snapshot_id
        .as_deref()
        .or(url_snapshot_id)
        .filter(|s| !s.is_empty());
    if let Some(id) = wanted {
        detail
            .snapshots
            .iter()
            .find(|s| s.id == id)
            .or_else(|| detail.snapshots.first())
    } else {
        detail.snapshots.first()
    }
}

/// Resolve the active snapshot's [`Formats`] (or fallback to `detail.item.formats`).
pub(crate) fn active_formats<'a>(
    record: &'a ArchiveOpenRecord,
    url_snapshot_id: Option<&str>,
) -> Option<&'a Formats> {
    if let Some(snap) = active_snapshot(record, url_snapshot_id) {
        Some(&snap.formats)
    } else {
        record.detail.as_ref().map(|d| &d.item.formats)
    }
}

/// Extract archive ID from a `TileKind::Archive` tile, matching `panes::tiles::kinds::archive`.
fn tile_archive_id(tile: &crate::panes::TileRecord) -> String {
    let raw = tile
        .props
        .get("archiveId")
        .or_else(|| tile.props.get("archive_id"))
        .or_else(|| tile.props.get("id"))
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.trim());
    let clean = raw.split(['?', '#']).next().unwrap_or(raw);
    let stripped = clean
        .strip_prefix("/archives/")
        .or_else(|| clean.strip_prefix("archive:"))
        .unwrap_or(clean);
    stripped.trim_matches('/').to_owned()
}

fn tile_snapshot_id(tile: &crate::panes::TileRecord) -> Option<String> {
    tile.props
        .get("snapshotId")
        .or_else(|| tile.props.get("snapshot_id"))
        .or_else(|| tile.props.get("snapshot"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Initial startup hook (`viewers::start`). Loads any archive already active in the route or tiles.
pub fn start(s: &mut State) {
    let mut to_load: Vec<(String, Option<String>)> = Vec::new();
    if let Route::View(ref path) = s.route
        && let LibraryRoute::WebArchive {
            archive_id,
            snapshot_id,
        } = parse_view_path(path)
    {
        to_load.push((archive_id, snapshot_id));
    }
    for tile in s.panes.tiles.values() {
        if tile.kind == TileKind::Archive {
            let aid = tile_archive_id(tile);
            if !aid.is_empty() {
                to_load.push((aid, tile_snapshot_id(tile)));
            }
        } else if tile.kind == TileKind::View
            && let Some(p) = tile.props.get("path").and_then(|v| v.as_str())
            && let LibraryRoute::WebArchive {
                archive_id,
                snapshot_id,
            } = parse_view_path(p)
        {
            to_load.push((archive_id, snapshot_id));
        }
    }
    for (aid, snap) in to_load {
        ensure_loaded(s, &aid, snap.as_deref());
    }
}

/// Ensure detail metadata and active-tab format payload are loaded for `(archive_id, snapshot_id)`.
pub fn ensure_loaded(s: &mut State, archive_id: &str, snapshot_id: Option<&str>) {
    let id = archive_id.trim();
    if id.is_empty() {
        return;
    }

    let snap_clean = snapshot_id
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned);

    let (already_loaded, loading, has_detail, req_snap, active_tab) = {
        let rec = s.viewers.webarchive.by_id.entry(id.to_owned()).or_default();
        let ui = s.viewers.webarchive.ui.entry(id.to_owned()).or_default();

        if !ui.rail_initialized {
            ui.rail_initialized = true;
            // Desktop default: side rail open (`!isMobileLayout()` in WebArchiveViewer.tsx),
            // while respecting pre-seeded headless scene records that already populated `detail`.
            if rec.detail.is_none() {
                rec.show_meta_drawer = true;
            }
        }

        if let Some(ref wanted) = snap_clean
            && rec.selected_snapshot_id.as_deref() != Some(wanted.as_str())
        {
            rec.selected_snapshot_id = Some(wanted.clone());
        }

        let target_snap = rec.selected_snapshot_id.clone();
        let already = rec.detail.is_some()
            && (rune::is_headless() || ui.loaded_snapshot_id == target_snap);
        (
            already,
            rec.loading,
            rec.detail.is_some(),
            target_snap,
            rec.active_tab,
        )
    };

    if rune::is_headless() {
        if has_detail && active_tab == ArchiveViewerTab::Shot {
            maybe_decode_cached_shot(s, id, req_snap.as_deref());
        }
        return;
    }

    if already_loaded {
        ensure_tab_formats(s, id, active_tab);
        return;
    }

    if loading {
        return;
    }

    if s.conn != ConnState::Open {
        let ui = s.viewers.webarchive.ui_mut(id);
        ui.pending_detail_load = true;
        return;
    }

    fetch_detail(s, id.to_owned(), req_snap);
}

/// Dispatch `methods::WebArchiveGet` for `(archive_id, snapshot_id)`.
pub(crate) fn fetch_detail(s: &mut State, archive_id: String, snapshot_id: Option<String>) {
    if archive_id.is_empty() || rune::is_headless() {
        return;
    }
    if s.conn != ConnState::Open {
        s.viewers.webarchive.ui_mut(&archive_id).pending_detail_load = true;
        return;
    }

    {
        let rec = s
            .viewers
            .webarchive
            .by_id
            .entry(archive_id.clone())
            .or_default();
        rec.loading = true;
        rec.error = None;
        let ui = s.viewers.webarchive.ui.entry(archive_id.clone()).or_default();
        ui.pending_detail_load = false;
    }

    let id_cb = archive_id.clone();
    let snap_cb = snapshot_id.clone();
    s.rpc
        .call::<methods::WebArchiveGet>((archive_id, snapshot_id), move |st, res, tx| {
            match res {
                Ok(detail) => {
                    let tab = {
                        let rec = st
                            .viewers
                            .webarchive
                            .by_id
                            .entry(id_cb.clone())
                            .or_default();
                        let ui = st
                            .viewers
                            .webarchive
                            .ui
                            .entry(id_cb.clone())
                            .or_default();
                        rec.loading = false;
                        rec.error = None;
                        if rec.selected_snapshot_id.is_none()
                            && let Some(first) = detail.snapshots.first()
                        {
                            rec.selected_snapshot_id = Some(first.id.clone());
                        }
                        ui.loaded_snapshot_id = snap_cb.or_else(|| rec.selected_snapshot_id.clone());
                        rec.detail = Some(detail);
                        rec.active_tab
                    };
                    ensure_tab_formats(st, &id_cb, tab);
                }
                Err(err) => {
                    let rec = st
                        .viewers
                        .webarchive
                        .by_id
                        .entry(id_cb.clone())
                        .or_default();
                    rec.loading = false;
                    rec.error = Some(err.message);
                }
            }
            tx.instant();
        });
}

/// Ensure whichever lazy format(s) the active tab needs are fetched and cached.
pub(crate) fn ensure_tab_formats(s: &mut State, archive_id: &str, tab: ArchiveViewerTab) {
    let Some(rec) = s.viewers.webarchive.by_id.get(archive_id) else {
        return;
    };
    if rec.detail.is_none() {
        return;
    }
    let snap_id = active_snapshot(rec, None).map(|sn| sn.id.clone());
    let Some(formats) = active_formats(rec, None).cloned() else {
        return;
    };

    match tab {
        ArchiveViewerTab::Reader => {
            // Prefer native Markdown (`reader_md`) for `rune_kit::Markdown`, falling back to
            // sanitized `reader_html` (converted to Markdown) when `reader_md` is unavailable.
            if is_format_usable(Some(&formats.reader_md)) {
                fetch_format(s, archive_id, FORMAT_READER_MD, snap_id);
            } else if is_format_usable(Some(&formats.reader_html)) {
                fetch_format(s, archive_id, FORMAT_READER_HTML, snap_id);
            }
        }
        ArchiveViewerTab::Page => {
            if is_format_usable(Some(&formats.page_html)) {
                fetch_format(s, archive_id, FORMAT_PAGE_HTML, snap_id);
            }
        }
        ArchiveViewerTab::Shot => {
            if is_format_usable(Some(&formats.shot)) {
                fetch_format(s, archive_id, FORMAT_SHOT, snap_id);
            }
        }
        ArchiveViewerTab::Text => {
            let raw_src = s
                .viewers
                .webarchive
                .ui_for(archive_id)
                .map(|u| u.raw_source)
                .unwrap_or_default();
            if let Some(fmt) = raw_src.rpc_format() {
                let usable = match raw_src {
                    RawFormatSource::PageHtml => is_format_usable(Some(&formats.page_html)),
                    RawFormatSource::ReaderHtml => is_format_usable(Some(&formats.reader_html)),
                    RawFormatSource::ReaderMd => is_format_usable(Some(&formats.reader_md)),
                    RawFormatSource::ManifestJson => false,
                };
                if usable {
                    fetch_format(s, archive_id, fmt, snap_id);
                }
            }
        }
        ArchiveViewerTab::Links | ArchiveViewerTab::Meta => {
            // Served directly from `detail.manifest` & `detail.item`.
        }
    }
}

/// Fetch one format payload via `methods::WebArchiveReadFormat` and cache per `(snapshot_id, format)`.
pub(crate) fn fetch_format(
    s: &mut State,
    archive_id: &str,
    format: &str,
    snapshot_id: Option<String>,
) {
    let cache_key = format_cache_key(snapshot_id.as_deref(), format);

    let already_cached = s
        .viewers
        .webarchive
        .by_id
        .get(archive_id)
        .is_some_and(|rec| {
            lookup_cached_format(&rec.formats, snapshot_id.as_deref(), format).is_some()
        });
    if already_cached {
        if format == FORMAT_SHOT {
            maybe_decode_cached_shot(s, archive_id, snapshot_id.as_deref());
        }
        return;
    }

    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }

    {
        let ui = s.viewers.webarchive.ui_mut(archive_id);
        if ui.loading_formats.contains(&cache_key) {
            return;
        }
        ui.loading_formats.insert(cache_key.clone());
        ui.format_errors.remove(&cache_key);
    }

    let id_cb = archive_id.to_owned();
    let fmt_cb = format.to_owned();
    let key_cb = cache_key;
    s.rpc.call::<methods::WebArchiveReadFormat>(
        (archive_id.to_owned(), format.to_owned(), snapshot_id),
        move |st, res, tx| {
            st.viewers
                .webarchive
                .ui_mut(&id_cb)
                .loading_formats
                .remove(&key_cb);
            match res {
                Ok(payload) => {
                    let is_shot = fmt_cb == FORMAT_SHOT;
                    let shot_data = if is_shot {
                        Some(payload.data.clone())
                    } else {
                        None
                    };
                    st.viewers
                        .webarchive
                        .by_id
                        .entry(id_cb.clone())
                        .or_default()
                        .formats
                        .insert(key_cb.clone(), payload);
                    if let Some(b64) = shot_data {
                        decode_shot_bytes(st, id_cb, key_cb, b64, tx);
                    }
                }
                Err(err) => {
                    st.viewers
                        .webarchive
                        .ui_mut(&id_cb)
                        .format_errors
                        .insert(key_cb, err.message);
                }
            }
            tx.instant();
        },
    );
}

/// If `shot` payload is already cached in `record.formats` (e.g. fixture or previously fetched),
/// ensure it is decoded into `Pixels` for `rune_kit::media_viewer`.
pub(crate) fn maybe_decode_cached_shot(
    s: &mut State,
    archive_id: &str,
    snapshot_id: Option<&str>,
) {
    let cache_key = format_cache_key(snapshot_id, FORMAT_SHOT);
    let needs_decode = s
        .viewers
        .webarchive
        .ui_for(archive_id)
        .is_none_or(|ui| {
            !ui.shot_decoding
                && (ui.shot_decoded_key.as_deref() != Some(cache_key.as_str())
                    || ui.shot_pixels.is_none())
        });
    if !needs_decode {
        return;
    }
    let data = s
        .viewers
        .webarchive
        .by_id
        .get(archive_id)
        .and_then(|rec| lookup_cached_format(&rec.formats, snapshot_id, FORMAT_SHOT))
        .map(|p| p.data.clone());
    let Some(b64) = data else {
        return;
    };
    if b64.is_empty() {
        return;
    }

    let ui = s.viewers.webarchive.ui_mut(archive_id);
    ui.shot_decoding = true;
    ui.shot_decode_error = None;

    if crate::bg::handle().is_some() && !rune::is_headless() {
        let id_apply = archive_id.to_owned();
        let key_apply = cache_key;
        crate::bg::spawn_then(
            "theuth-decode-webarchive-shot",
            move || decode_and_rasterize_shot(&b64),
            move |st, result, tx| {
                apply_decoded_shot(st, &id_apply, key_apply, result);
                tx.instant();
            },
        );
    } else {
        let result = decode_and_rasterize_shot(&b64);
        apply_decoded_shot(s, archive_id, cache_key, result);
    }
}

fn decode_shot_bytes(
    s: &mut State,
    archive_id: String,
    cache_key: String,
    b64: String,
    _tx: &mut Tx,
) {
    {
        let ui = s.viewers.webarchive.ui_mut(&archive_id);
        ui.shot_decoding = true;
        ui.shot_decode_error = None;
    }
    if crate::bg::handle().is_some() && !rune::is_headless() {
        let id_apply = archive_id.clone();
        let key_apply = cache_key.clone();
        crate::bg::spawn_then(
            "theuth-decode-webarchive-shot",
            move || decode_and_rasterize_shot(&b64),
            move |st, result, tx| {
                apply_decoded_shot(st, &id_apply, key_apply, result);
                tx.instant();
            },
        );
    } else {
        let result = decode_and_rasterize_shot(&b64);
        apply_decoded_shot(s, &archive_id, cache_key, result);
    }
}

fn decode_and_rasterize_shot(b64: &str) -> Result<(u32, u32, Vec<u8>), String> {
    let raw = decode_base64_bytes(b64)?;
    rune::raster_rgba_contain(&raw, 2400, 4096, ImageLimits::new())
        .map_err(|e| format!("Failed to decode screenshot: {e}"))
}

fn apply_decoded_shot(
    s: &mut State,
    archive_id: &str,
    cache_key: String,
    result: Result<(u32, u32, Vec<u8>), String>,
) {
    let ui = s.viewers.webarchive.ui_mut(archive_id);
    ui.shot_decoding = false;
    match result {
        Ok((w, h, rgba)) => {
            ui.shot_pixels = Some(Pixels::from_rgba(w, h, rgba));
            ui.shot_dims = Some((w, h));
            ui.shot_viewer
                .set_aspect(AspectRatio::new(w as f32, h as f32));
            ui.shot_viewer.reset_camera();
            ui.shot_decoded_key = Some(cache_key);
            ui.shot_decode_error = None;
        }
        Err(err) => {
            ui.shot_pixels = None;
            ui.shot_dims = None;
            ui.shot_decoded_key = Some(cache_key);
            ui.shot_decode_error = Some(err);
        }
    }
}

/// Switch active viewer tab, releasing the `crate::web` surface cleanly when leaving `Page` mode.
pub(crate) fn select_tab(s: &mut State, archive_id: &str, tab: ArchiveViewerTab, tx: &mut Tx) {
    let prev = s
        .viewers
        .webarchive
        .by_id
        .get(archive_id)
        .map(|r| r.active_tab)
        .unwrap_or_default();

    if prev == ArchiveViewerTab::Page && tab != ArchiveViewerTab::Page {
        release_web_surface(s, archive_id);
    }

    s.viewers
        .webarchive
        .by_id
        .entry(archive_id.to_owned())
        .or_default()
        .active_tab = tab;

    ensure_tab_formats(s, archive_id, tab);
    tx.instant();
}

/// Release any tracked `crate::web` surface key for `archive_id`. Because `crate::web::web_view`
/// is only mounted while `active_tab == ArchiveViewerTab::Page` and the viewer is on screen,
/// unmounting drops the `NativeView` slot and triggers `crate::web::host`'s park + drop lifecycle.
pub fn release_web_surface(s: &mut State, archive_id: &str) {
    if let Some(ui) = s.viewers.webarchive.ui.get_mut(archive_id) {
        ui.active_web_key = None;
    }
}

/// Switch raw sub-source inside the `Raw` tab and lazily fetch its format if needed.
pub(crate) fn select_raw_source(
    s: &mut State,
    archive_id: &str,
    source: RawFormatSource,
    tx: &mut Tx,
) {
    s.viewers.webarchive.ui_mut(archive_id).raw_source = source;
    ensure_tab_formats(s, archive_id, ArchiveViewerTab::Text);
    tx.instant();
}

/// Switch active snapshot for `archive_id`, refetching its manifest and active tab format.
pub(crate) fn select_snapshot(
    s: &mut State,
    archive_id: &str,
    snapshot_id: String,
    tx: &mut Tx,
) {
    let changed = {
        let rec = s
            .viewers
            .webarchive
            .by_id
            .entry(archive_id.to_owned())
            .or_default();
        if rec.selected_snapshot_id.as_deref() == Some(snapshot_id.as_str()) {
            false
        } else {
            rec.selected_snapshot_id = Some(snapshot_id.clone());
            true
        }
    };
    if !changed {
        return;
    }

    {
        let ui = s.viewers.webarchive.ui_mut(archive_id);
        ui.shot_decoded_key = None;
        ui.shot_pixels = None;
        ui.shot_dims = None;
        ui.shot_decode_error = None;
        ui.active_web_key = None;
    }

    if !rune::is_headless() && s.conn == ConnState::Open {
        fetch_detail(s, archive_id.to_owned(), Some(snapshot_id));
    } else {
        let tab = s
            .viewers
            .webarchive
            .by_id
            .get(archive_id)
            .map(|r| r.active_tab)
            .unwrap_or_default();
        ensure_tab_formats(s, archive_id, tab);
    }
    tx.instant();
}

/// Re-archive (`methods::WebArchiveCapture`) the archive's live URL.
pub(crate) fn recapture(s: &mut State, archive_id: &str, url: String, tx: &mut Tx) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    {
        let rec = s
            .viewers
            .webarchive
            .by_id
            .entry(archive_id.to_owned())
            .or_default();
        if rec.recapturing {
            return;
        }
        rec.recapturing = true;
    }

    let id_cb = archive_id.to_owned();
    s.rpc.call::<methods::WebArchiveCapture>(
        (url, None, None, None, Some(false), None),
        move |st, res, tx2| {
            if let Some(rec) = st.viewers.webarchive.by_id.get_mut(&id_cb) {
                rec.recapturing = false;
            }
            match res {
                Ok(summary) => {
                    if summary.status == "unchanged" {
                        let msg = summary
                            .why
                            .filter(|w| !w.is_empty())
                            .unwrap_or_else(|| "Page unchanged since last capture".to_owned());
                        show_toast(st, &id_cb, ToastTone::Info, msg, tx2);
                    } else {
                        show_toast(
                            st,
                            &id_cb,
                            ToastTone::Success,
                            "Captured fresh snapshot",
                            tx2,
                        );
                        if !summary.snapshot.is_empty() {
                            if let Some(rec) = st.viewers.webarchive.by_id.get_mut(&id_cb) {
                                rec.selected_snapshot_id = Some(summary.snapshot.clone());
                            }
                            fetch_detail(st, id_cb.clone(), Some(summary.snapshot));
                        } else {
                            fetch_detail(st, id_cb.clone(), None);
                        }
                    }
                }
                Err(err) => {
                    show_toast(st, &id_cb, ToastTone::Error, err.message, tx2);
                }
            }
            tx2.instant();
        },
    );
    tx.instant();
}

/// Toggle `"Save for later"` via `methods::WebArchiveUpdate`.
pub(crate) fn toggle_later(s: &mut State, archive_id: &str, later: bool, tx: &mut Tx) {
    if rune::is_headless() {
        if let Some(rec) = s.viewers.webarchive.by_id.get_mut(archive_id)
            && let Some(ref mut detail) = rec.detail
        {
            detail.item.later = later;
        }
        tx.instant();
        return;
    }
    if s.conn != ConnState::Open {
        return;
    }
    let id_cb = archive_id.to_owned();
    s.rpc.call::<methods::WebArchiveUpdate>(
        (
            archive_id.to_owned(),
            Some(later),
            None,
            None,
            None,
            None,
            None,
        ),
        move |st, res, tx2| {
            match res {
                Ok(updated) => {
                    if let Some(rec) = st.viewers.webarchive.by_id.get_mut(&id_cb)
                        && let Some(ref mut detail) = rec.detail
                    {
                        detail.item = updated;
                    }
                    show_toast(
                        st,
                        &id_cb,
                        ToastTone::Success,
                        if later {
                            "Saved for later"
                        } else {
                            "Removed from Later"
                        },
                        tx2,
                    );
                }
                Err(err) => {
                    show_toast(st, &id_cb, ToastTone::Error, err.message, tx2);
                }
            }
            tx2.instant();
        },
    );
}

/// Add a tag pill via `methods::WebArchiveUpdate`.
pub(crate) fn add_tag(s: &mut State, archive_id: &str, raw: &str, tx: &mut Tx) {
    let cleaned = raw
        .trim()
        .trim_start_matches('#')
        .trim()
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        return;
    }

    let already_exists = s
        .viewers
        .webarchive
        .by_id
        .get(archive_id)
        .and_then(|r| r.detail.as_ref())
        .is_some_and(|d| d.item.tags.iter().any(|t| t.eq_ignore_ascii_case(&cleaned)));
    if already_exists {
        if let Some(rec) = s.viewers.webarchive.by_id.get_mut(archive_id) {
            rec.tag_draft.clear();
        }
        s.viewers
            .webarchive
            .ui_mut(archive_id)
            .tag_edit
            .replace_text("");
        tx.instant();
        return;
    }

    if rune::is_headless() {
        if let Some(rec) = s.viewers.webarchive.by_id.get_mut(archive_id) {
            rec.tag_draft.clear();
            if let Some(ref mut detail) = rec.detail {
                detail.item.tags.push(cleaned);
            }
        }
        let ui = s.viewers.webarchive.ui_mut(archive_id);
        ui.tag_edit.replace_text("");
        ui.tag_input_open = false;
        tx.instant();
        return;
    }

    if s.conn != ConnState::Open {
        return;
    }

    s.viewers.webarchive.ui_mut(archive_id).tag_busy = true;
    let id_cb = archive_id.to_owned();
    s.rpc.call::<methods::WebArchiveUpdate>(
        (
            archive_id.to_owned(),
            None,
            None,
            Some(vec![cleaned]),
            None,
            None,
            None,
        ),
        move |st, res, tx2| {
            {
                let ui = st.viewers.webarchive.ui_mut(&id_cb);
                ui.tag_busy = false;
            }
            match res {
                Ok(updated) => {
                    if let Some(rec) = st.viewers.webarchive.by_id.get_mut(&id_cb) {
                        rec.tag_draft.clear();
                        if let Some(ref mut detail) = rec.detail {
                            detail.item = updated;
                        }
                    }
                    let ui = st.viewers.webarchive.ui_mut(&id_cb);
                    ui.tag_edit.replace_text("");
                    ui.tag_input_open = false;
                }
                Err(err) => {
                    show_toast(st, &id_cb, ToastTone::Error, err.message, tx2);
                }
            }
            tx2.instant();
        },
    );
    tx.instant();
}

/// Remove a tag pill via `methods::WebArchiveUpdate`.
pub(crate) fn remove_tag(s: &mut State, archive_id: &str, tag: String, tx: &mut Tx) {
    if rune::is_headless() {
        if let Some(rec) = s.viewers.webarchive.by_id.get_mut(archive_id)
            && let Some(ref mut detail) = rec.detail
        {
            detail.item.tags.retain(|t| t != &tag);
        }
        tx.instant();
        return;
    }
    if s.conn != ConnState::Open {
        return;
    }
    s.viewers.webarchive.ui_mut(archive_id).tag_busy = true;
    let id_cb = archive_id.to_owned();
    s.rpc.call::<methods::WebArchiveUpdate>(
        (
            archive_id.to_owned(),
            None,
            None,
            None,
            Some(vec![tag]),
            None,
            None,
        ),
        move |st, res, tx2| {
            st.viewers.webarchive.ui_mut(&id_cb).tag_busy = false;
            match res {
                Ok(updated) => {
                    if let Some(rec) = st.viewers.webarchive.by_id.get_mut(&id_cb)
                        && let Some(ref mut detail) = rec.detail
                    {
                        detail.item = updated;
                    }
                }
                Err(err) => {
                    show_toast(st, &id_cb, ToastTone::Error, err.message, tx2);
                }
            }
            tx2.instant();
        },
    );
    tx.instant();
}

/// Execute confirmed deletion of a snapshot or entire archive via `methods::WebArchiveDelete`.
pub(crate) fn confirm_delete(
    s: &mut State,
    archive_id: &str,
    target: DeleteTarget,
    host: ViewHost,
    tx: &mut Tx,
) {
    let snap_param = match &target {
        DeleteTarget::Archive => None,
        DeleteTarget::Snapshot(sid) => Some(sid.clone()),
    };

    if rune::is_headless() {
        if let Some(ui) = s.viewers.webarchive.ui.get_mut(archive_id) {
            ui.delete_confirm = None;
            ui.deleting = false;
        }
        if snap_param.is_none() {
            release_web_surface(s, archive_id);
            s.viewers.webarchive.by_id.remove(archive_id);
            s.viewers.webarchive.ui.remove(archive_id);
            navigate_back(s, &host, tx);
        }
        tx.instant();
        return;
    }

    if s.conn != ConnState::Open {
        return;
    }

    {
        let ui = s.viewers.webarchive.ui_mut(archive_id);
        ui.deleting = true;
    }

    let id_cb = archive_id.to_owned();
    let is_snapshot = snap_param.is_some();
    s.rpc
        .call::<methods::WebArchiveDelete>((archive_id.to_owned(), snap_param), move |st, res, tx2| {
            if let Some(ui) = st.viewers.webarchive.ui.get_mut(&id_cb) {
                ui.deleting = false;
                ui.delete_confirm = None;
            }
            match res {
                Ok(_) => {
                    if is_snapshot {
                        if let Some(rec) = st.viewers.webarchive.by_id.get_mut(&id_cb) {
                            rec.selected_snapshot_id = None;
                        }
                        show_toast(st, &id_cb, ToastTone::Success, "Snapshot deleted", tx2);
                        fetch_detail(st, id_cb.clone(), None);
                    } else {
                        release_web_surface(st, &id_cb);
                        st.viewers.webarchive.by_id.remove(&id_cb);
                        st.viewers.webarchive.ui.remove(&id_cb);
                        navigate_back(st, &host, tx2);
                    }
                }
                Err(err) => {
                    show_toast(st, &id_cb, ToastTone::Error, err.message, tx2);
                }
            }
            tx2.instant();
        });
    tx.instant();
}

/// Copy `theuth://archives/<id>` to the system clipboard with 1.5 s confirmation feedback.
pub(crate) fn copy_archive_link(s: &mut State, archive_id: &str, tx: &mut Tx) {
    tx.copy(format!("theuth://archives/{archive_id}"));
    let ui = s.viewers.webarchive.ui_mut(archive_id);
    ui.copied_until = Some(Instant::now() + Duration::from_millis(1500));
    tx.wake_after(Duration::from_millis(1500));
    show_toast(s, archive_id, ToastTone::Success, "Copied archive link", tx);
    tx.instant();
}

/// Open an external `http(s)` URL via the OS/tile opener (`openLink(url, { strict: true })`).
pub(crate) fn open_live_url(s: &mut State, archive_id: &str, url: &str, tx: &mut Tx) {
    let trimmed = url.trim();
    if !is_http_url(trimmed) {
        show_toast(
            s,
            archive_id,
            ToastTone::Error,
            "Only http(s) links can be opened",
            tx,
        );
        return;
    }
    if let Err(err) = tx.open_url(trimmed) {
        show_toast(s, archive_id, ToastTone::Error, format!("{err}"), tx);
    }
}

/// Navigate back to Library origin (or `/library?q=type:archive`), matching `archives.$id.tsx`.
pub(crate) fn navigate_back(s: &mut State, host: &ViewHost, tx: &mut Tx) {
    let target = s
        .library
        .origin
        .take()
        .map(|o| o.path)
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "/library?q=type:archive".to_owned());
    navigate_in_host(s, host, &target, tx);
}

/// Display a transient toast notice inside the archive viewer (auto-dismissed after 3.5 s).
pub(crate) fn show_toast(
    s: &mut State,
    archive_id: &str,
    tone: ToastTone,
    message: impl Into<String>,
    tx: &mut Tx,
) {
    let dur = Duration::from_millis(3500);
    s.viewers.webarchive.ui_mut(archive_id).toast = Some((
        ArchiveToast {
            tone,
            message: message.into(),
        },
        Instant::now() + dur,
    ));
    tx.wake_after(dur);
}

/// Adjust `Page` tab zoom (clamped to `50..=200`%) or reset to 100%, applying via `web_eval`.
pub(crate) fn set_page_zoom(s: &mut State, archive_id: &str, next_zoom: u32, tx: &mut Tx) {
    set_page_zoom_for_key(s, archive_id, None, next_zoom, tx);
}

/// Adjust `Page` tab zoom with an optional explicit `web_key` fallback before `Loading` fires.
pub(crate) fn set_page_zoom_for_key(
    s: &mut State,
    archive_id: &str,
    web_key_hint: Option<&str>,
    next_zoom: u32,
    tx: &mut Tx,
) {
    let clamped = next_zoom.clamp(50, 200);
    let ui = s.viewers.webarchive.ui_mut(archive_id);
    if ui.page_zoom == clamped {
        return;
    }
    ui.page_zoom = clamped;
    if ui.active_web_key.is_none()
        && let Some(k) = web_key_hint
    {
        ui.active_web_key = Some(k.to_owned());
    }
    if let Some(ref web_key) = ui.active_web_key {
        let js = format!("document.documentElement.style.zoom = '{clamped}%';");
        crate::web::web_eval(web_key, &js);
    }
    tx.instant();
}

/// Record the live `crate::web` slot key and apply any active page zoom when loading finishes.
pub(crate) fn on_web_loading(s: &mut State, archive_id: &str, web_key: &str, loading: bool) {
    let ui = s.viewers.webarchive.ui_mut(archive_id);
    ui.active_web_key = Some(web_key.to_owned());
    if !loading && ui.page_zoom != 100 {
        let z = ui.page_zoom;
        crate::web::web_eval(
            web_key,
            &format!("document.documentElement.style.zoom = '{z}%';"),
        );
    }
}

/// Adjust `Shot` tab `MediaViewerState` zoom.
pub(crate) fn adjust_shot_zoom(s: &mut State, archive_id: &str, factor: Option<f32>, tx: &mut Tx) {
    let ui = s.viewers.webarchive.ui_mut(archive_id);
    let changed = match factor {
        Some(f) => {
            let center = ui.shot_viewer.layout().primary.stage.center();
            ui.shot_viewer.zoom_at(f, center)
        }
        None => ui.shot_viewer.reset_camera(),
    };
    if changed {
        tx.instant();
    }
}

/// Subscribe-events hook (`viewers::on_event`).
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    if let wire::Event::RpcStream(_) = ev {
        // Re-check any pending detail loads on stream recovery.
        let pending: Vec<(String, Option<String>)> = s
            .viewers
            .webarchive
            .ui
            .iter()
            .filter(|(_, ui)| ui.pending_detail_load)
            .map(|(id, _)| {
                let snap = s
                    .viewers
                    .webarchive
                    .by_id
                    .get(id)
                    .and_then(|r| r.selected_snapshot_id.clone());
                (id.clone(), snap)
            })
            .collect();
        for (id, snap) in pending {
            ensure_loaded(s, &id, snap.as_deref());
        }
    }
}

/// Periodic timer & connection-recovery hook (`viewers::poll`). Returns `true` ONLY when visible
/// state changed so idle windows incur zero frame wakeups.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // 1. Dispatch deferred loads once the RPC connection transitions to Open.
    if s.conn == ConnState::Open && !rune::is_headless() {
        let pending: Vec<(String, Option<String>)> = s
            .viewers
            .webarchive
            .ui
            .iter()
            .filter(|(_, ui)| ui.pending_detail_load)
            .map(|(id, _)| {
                let snap = s
                    .viewers
                    .webarchive
                    .by_id
                    .get(id)
                    .and_then(|r| r.selected_snapshot_id.clone());
                (id.clone(), snap)
            })
            .collect();
        for (id, snap) in pending {
            fetch_detail(s, id, snap);
            changed = true;
        }
    }

    // 2. Track all archives currently mounted in the active route or tiles.
    let mut mounted_archives: BTreeMap<String, Option<String>> = BTreeMap::new();
    if let Route::View(ref path) = s.route
        && let LibraryRoute::WebArchive {
            archive_id,
            snapshot_id,
        } = parse_view_path(path)
    {
        mounted_archives.insert(archive_id, snapshot_id);
    }
    for tile in s.panes.tiles.values() {
        if tile.kind == TileKind::Archive {
            let aid = tile_archive_id(tile);
            if !aid.is_empty() {
                mounted_archives.entry(aid).or_insert_with(|| tile_snapshot_id(tile));
            }
        } else if tile.kind == TileKind::View
            && let Some(p) = tile.props.get("path").and_then(|v| v.as_str())
            && let LibraryRoute::WebArchive {
                archive_id,
                snapshot_id,
            } = parse_view_path(p)
        {
            mounted_archives.entry(archive_id).or_insert(snapshot_id);
        }
    }

    // 2b. Auto-load any newly mounted archive route/tile whose record hasn't been initialized yet.
    if s.conn == ConnState::Open && !rune::is_headless() {
        let missing: Vec<(String, Option<String>)> = mounted_archives
            .iter()
            .filter(|(aid, _)| !s.viewers.webarchive.by_id.contains_key(*aid))
            .map(|(aid, snap)| (aid.clone(), snap.clone()))
            .collect();
        for (aid, snap) in missing {
            ensure_loaded(s, &aid, snap.as_deref());
            changed = true;
        }
    }

    let now_inst = Instant::now();
    let mut next_wake: Option<Duration> = None;
    let keys: Vec<String> = s.viewers.webarchive.ui.keys().cloned().collect();
    for id in keys {
        let is_page_tab = s
            .viewers
            .webarchive
            .by_id
            .get(&id)
            .is_some_and(|r| r.active_tab == ArchiveViewerTab::Page);
        let is_mounted = mounted_archives.contains_key(&id);

        if let Some(ui) = s.viewers.webarchive.ui.get_mut(&id) {
            if ui.active_web_key.is_some() && (!is_mounted || !is_page_tab) {
                ui.active_web_key = None;
            }
            if let Some(until) = ui.copied_until {
                if now_inst >= until {
                    ui.copied_until = None;
                    changed = true;
                } else {
                    let rem = until.saturating_duration_since(now_inst);
                    next_wake = Some(next_wake.map_or(rem, |d| d.min(rem)));
                }
            }
            if let Some((_, until)) = &ui.toast {
                if now_inst >= *until {
                    ui.toast = None;
                    changed = true;
                } else {
                    let rem = until.saturating_duration_since(now_inst);
                    next_wake = Some(next_wake.map_or(rem, |d| d.min(rem)));
                }
            }
        }
    }

    if let Some(wait) = next_wake {
        tx.wake_after(wait.max(Duration::from_millis(50)));
    }

    changed
}

/// Global preview key handler for the active Web Archive viewer (`⌘F` search, `Esc`, `⌘+/⌘-/⌘0` zoom).
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let active_id = match &s.route {
        Route::View(path) => match parse_view_path(path) {
            LibraryRoute::WebArchive { archive_id, .. } => Some(archive_id),
            _ => None,
        },
        _ => None,
    };
    let Some(id) = active_id else {
        return false;
    };

    if k.is_command('f') && !k.mods.shift && !k.mods.alt {
        let ui = s.viewers.webarchive.ui_mut(&id);
        ui.search_open = true;
        tx.focus_when_shown(format!("webarchive/{id}/search-input"), true);
        tx.instant();
        return true;
    }

    if k.key == Key::Escape {
        if let Some(ui) = s.viewers.webarchive.ui.get_mut(&id) {
            if ui.delete_confirm.is_some() {
                ui.delete_confirm = None;
                tx.instant();
                return true;
            }
            if ui.search_open {
                ui.search_open = false;
                ui.search_edit.replace_text("");
                tx.instant();
                return true;
            }
            if ui.tag_input_open {
                ui.tag_input_open = false;
                ui.tag_edit.replace_text("");
                tx.instant();
                return true;
            }
        }
        return false;
    }

    let active_tab = s
        .viewers
        .webarchive
        .by_id
        .get(&id)
        .map(|r| r.active_tab)
        .unwrap_or_default();

    if active_tab == ArchiveViewerTab::Page {
        let cur = s
            .viewers
            .webarchive
            .ui_for(&id)
            .map(|u| u.page_zoom)
            .unwrap_or(100);
        if k.is_command('=') || k.is_command('+') {
            set_page_zoom(s, &id, cur.saturating_add(15), tx);
            return true;
        }
        if k.is_command('-') {
            set_page_zoom(s, &id, cur.saturating_sub(15), tx);
            return true;
        }
        if k.is_command('0') {
            set_page_zoom(s, &id, 100, tx);
            return true;
        }
    } else if active_tab == ArchiveViewerTab::Shot {
        if k.is_command('=') || k.is_command('+') {
            adjust_shot_zoom(s, &id, Some(1.25), tx);
            return true;
        }
        if k.is_command('-') {
            adjust_shot_zoom(s, &id, Some(0.8), tx);
            return true;
        }
        if k.is_command('0') {
            adjust_shot_zoom(s, &id, None, tx);
            return true;
        }
    }

    false
}

/// Frozen top-level viewer entry point called by `library::router::view_route` and `TileKind::Archive`.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    archive_id: &str,
    snapshot_id: Option<&str>,
    host: &ViewHost,
) -> El {
    viewer::view(s, cx, archive_id, snapshot_id, host)
}
