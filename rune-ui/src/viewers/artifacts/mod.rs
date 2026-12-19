//! Artifact viewer screen (`/artifacts`, `/artifacts/$callId`).
//!
//! Ports `crates/desktop/ui/src/routes/{artifacts.index,artifacts.$callId}.tsx` and
//! `crates/desktop/ui/src/components/artifacts/{Viewer,ArchiveView,MermaidView,sessionLabel}.tsx`.
//! Reuses existing `crate::web`, `crate::three_d`, `crate::typst_doc`, `rune_kit::{Markdown, Table}`,
//! and `crate::session::{artifact_card, artifact_panel, diagram_frame, media_image, media_player,
//! mermaid_card, model3d_card, surface::openui, typst_card}`.
//!
//! Owned by lane `viewer-artifacts`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod archive_view;
pub mod session_label;
pub mod viewer;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use rune::{Cx, El, FileDialogOptions, Key, KeyEvent, PdfPreview, Pixels, TextEdit, Tx};
use serde_json::json;

use crate::app::{Route, State};
use crate::composer::attach::{AttachKind, AttachRef};
use crate::composer::drafts::NEW_CHAT_DRAFT_KEY;
use crate::composer::pastes;
use crate::composer_meta::money::{fmt_bytes, now_ms, when};
use crate::library::router::{LibraryRoute, ViewHost, navigate_in_host, parse_view_path};
use crate::panes::lib_popout::open_popout;
use crate::panes::lib_tiles;
use crate::panes::{PopoutTarget, TileKind, TileRecord};
use crate::session::artifact_panel::kind_to_str;
use crate::session::diagram_frame::{b64_decode, decode_raster_pixels, rasterize_svg_pixels};
use crate::status::{NoticeItem, NoticeKind};
use crate::whiteboard::add_to_whiteboard;
use crate::whiteboard::model::{Card, CardKind, CardState};
use crate::wire;
use crate::wire::methods;
use crate::wire::types::{
    ArchiveListing, Artifact, ArtifactManifest, ArtifactMatchContext, ArtifactSearchHit,
    RpcComposeKind,
};

/// Maximum CSV/TSV rows displayed in the artifact table (matching `Viewer.tsx` `CSV_CAP = 500`).
pub const CSV_CAP: usize = 500;

/// Maximum raster image edge decoded for inline artifact preview.
const MAX_IMAGE_EDGE: u32 = 2400;

/// Maximum SVG rasterized preview edge.
const MAX_SVG_EDGE: u32 = 1600;

/// Maximum PDF page rasterization edge.
const MAX_PDF_EDGE: u32 = 1600;

/// Pre-parsed CSV/TSV table data computed off the UI thread during RPC decode.
#[derive(Clone, Debug, Default)]
pub struct ParsedCsv {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub total_rows: usize,
    pub truncated: bool,
    pub delimiter: char,
}

/// Decoded artifact payload cached per `call_id` — base64 decoding, UTF-8 conversion, CSV parsing,
/// raster decoding, and PDF opening happen ONCE on the RPC worker thread, NEVER inside `view()`.
#[derive(Clone)]
pub enum DecodedPayload {
    /// Text-based artifacts (Markdown, Text/Code, Html, Mermaid, Scene, App, Typst).
    Text {
        text: String,
        raw_len: usize,
        content_hash: u64,
    },
    /// CSV / TSV table pre-parsed off-thread alongside raw text (for Copy / Source view).
    Csv {
        raw: String,
        parsed: ParsedCsv,
        content_hash: u64,
    },
    /// SVG markup plus pre-rasterized preview pixels.
    Svg {
        svg: String,
        pixels: Option<Pixels>,
        content_hash: u64,
    },
    /// Decoded raster image (PNG, JPEG, WebP, GIF, BMP, …).
    Image {
        pixels: Option<Pixels>,
        mime: String,
        raw_len: usize,
    },
    /// Opened PDF document with first page rasterized off-thread; subsequent pages cached on demand.
    Pdf {
        doc: Arc<PdfPreview>,
        page_count: usize,
        first_page: Option<Pixels>,
        raw_len: usize,
    },
    /// Binary / non-text fallback (or raw bytes for download fallback).
    Binary {
        bytes: Arc<[u8]>,
        mime: String,
    },
}

/// Loading lifecycle for a single artifact's decoded bytes payload.
#[derive(Clone)]
pub enum CachedPayload {
    Loading,
    Ready(DecodedPayload),
    Error(String),
}

/// Loading lifecycle for an archive artifact's member listing (`GetArtifactListing`).
#[derive(Clone)]
pub enum ArchiveListingState {
    Loading,
    Loaded(ArchiveListing),
    Error(String),
}

/// Loading lifecycle for search match context (`ArtifactSearchMatch`).
#[derive(Clone)]
pub enum SearchMatchState {
    Loading,
    Loaded(ArtifactMatchContext),
    Error(String),
}

/// Filter option on the `/artifacts` index screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KindFilter {
    #[default]
    All,
    Kind(RpcComposeKind),
}

#[derive(Default)]
pub struct ArtifactsViewerState {
    // --- Frozen seam fields (`CONTRACT.md` / skeleton) — DO NOT RENAME OR REMOVE ---
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list_error: Option<String>,
    pub list: Vec<Artifact>,
    pub details: BTreeMap<String, ArtifactManifest>,
    pub loading_detail: Option<String>,
    pub query: String,
    pub search_hits: BTreeMap<String, ArtifactSearchHit>,
    pub show_source: bool,
    pub selected_archive_entry: Option<String>,

    // --- Additional lane-internal state (all `Default`) ---
    /// Full `Artifact` records fetched via `GetArtifact` (keyed by `call_id`).
    pub artifacts_by_call: BTreeMap<String, Artifact>,
    /// Per-`call_id` fetch error from `GetArtifact`.
    pub detail_errors: BTreeMap<String, String>,
    /// Monotonic version bumped whenever `list` or filters change (for `virtual_rows_version`).
    pub list_version: u64,
    /// Search input on `/artifacts` index.
    pub list_search_edit: TextEdit,
    /// Selected kind filter chip on `/artifacts` index.
    pub kind_filter: KindFilter,
    /// Keyboard-highlighted row index on `/artifacts` index.
    pub list_selected_idx: Option<usize>,
    /// Decoded primary payload per `call_id` (base64 decoded off-thread on load).
    pub payload_cache: BTreeMap<String, CachedPayload>,
    /// Decoded Forma-Pipe `.fp` / sidecar `source` text per `call_id` (`Model` Source tab).
    pub source_payload_cache: BTreeMap<String, CachedPayload>,
    /// Archive member listings (`GetArtifactListing`) per `call_id`.
    pub archive_listings: BTreeMap<String, ArchiveListingState>,
    /// Path filter input inside `ArchiveView`.
    pub archive_filter_edit: TextEdit,
    /// Collapsed folder paths inside `ArchiveView`.
    pub archive_closed_dirs: BTreeSet<String>,
    /// Optional search query carried in from Library search (for `ArtifactSearchMatch`).
    pub search_match_query: Option<String>,
    /// Loaded `ArtifactSearchMatch` context per `(call_id, query)`.
    pub search_matches: BTreeMap<(String, String), SearchMatchState>,
    /// Details side-rail open override (`None` = responsive default, `Some(b)` = user toggled).
    pub rail_open_override: Option<bool>,
    /// Current 0-based page index for PDF artifacts, keyed by `call_id`.
    pub pdf_page_by_call: BTreeMap<String, usize>,
    /// Cached rasterized PDF pages `(call_id, page_idx) -> Pixels`.
    pub pdf_page_pixels: BTreeMap<(String, usize), Pixels>,
    /// SVG zoom scale (`1.0..=5.0`) per `call_id` (desktop `Zoom` control parity).
    pub svg_zoom_by_call: BTreeMap<String, f32>,
    /// Per-call toggle for viewing raw source on HTML/Markdown/SVG/App/Model/Scene artifacts.
    pub source_view_calls: BTreeSet<String>,
    /// Target artifact `call_id` for the "Attach to chat…" picker dialog (`ArtifactCard.tsx:278`).
    pub chat_picker_call_id: Option<String>,
    /// Search query inside the "Attach to chat…" picker dialog.
    pub chat_picker_query: TextEdit,
    /// True once we have kicked off a lazy `ListSecretConnections` check for "Send with Bitwarden…".
    pub bw_check_started: bool,
    /// Call ID of the currently viewed detail route (for keyboard handling in `on_key`).
    pub active_call_id: Option<String>,
    /// Most recent toast notice counter for unique ids.
    pub toast_seq: u64,
}

pub fn start(_s: &mut State) {}

/// Load the global artifact list via `methods::ListArtifacts` if not already loaded or in flight.
pub fn ensure_list_loaded(s: &mut State) {
    if s.viewers.artifacts.list_loaded || s.viewers.artifacts.list_loading {
        return;
    }
    fetch_list(s);
}

/// Force-refresh the artifact list via `methods::ListArtifacts`.
pub fn refresh_list(s: &mut State) {
    if s.viewers.artifacts.list_loading {
        return;
    }
    fetch_list(s);
}

fn fetch_list(s: &mut State) {
    s.viewers.artifacts.list_loading = true;
    s.viewers.artifacts.list_error = None;
    s.rpc.call::<methods::ListArtifacts>(
        (None, None, None, None, None),
        |s, res, _tx| {
            s.viewers.artifacts.list_loading = false;
            match res {
                Ok(items) => {
                    s.viewers.artifacts.list_loaded = true;
                    s.viewers.artifacts.list_error = None;
                    for a in &items {
                        s.viewers
                            .artifacts
                            .artifacts_by_call
                            .insert(a.call_id.clone(), a.clone());
                    }
                    s.viewers.artifacts.list = items;
                    s.viewers.artifacts.list_version =
                        s.viewers.artifacts.list_version.wrapping_add(1);
                }
                Err(err) => {
                    s.viewers.artifacts.list_error = Some(err.to_string());
                }
            }
        },
    );
}

/// Load artifact metadata + decoded payload (and archive listing / search match when relevant).
///
/// Frozen seam (`CONTRACT.md`): called from `library::router::on_route_enter` and detail views.
pub fn ensure_loaded(s: &mut State, call_id: &str) {
    let call_id_owned = call_id.to_owned();
    s.viewers.artifacts.active_call_id = Some(call_id_owned.clone());

    // Ensure list is loaded in background so the version switcher (`versions` of same name/session)
    // has sibling versions available, matching `Viewer.tsx:287-295`.
    ensure_list_loaded(s);

    // Lazily check secret connections once so "Send with Bitwarden…" appears when connected
    // (`ArtifactCard.tsx:261`), even if the user has not visited `/secrets` yet.
    if !s.viewers.artifacts.bw_check_started
        && !s.viewers.secrets.loaded
        && s.viewers.secrets.connections.is_empty()
    {
        s.viewers.artifacts.bw_check_started = true;
        s.rpc.call::<methods::ListSecretConnections>((), |s, res, _tx| {
            if let Ok(conns) = res {
                s.viewers.secrets.connections = conns;
            }
        });
    }

    // If we already have the Artifact metadata in cache or list, trigger payload/listing fetch now.
    if let Some(art) = find_artifact(s, call_id).cloned() {
        ensure_content_for_artifact(s, &art);
        if let Some(q) = s.viewers.artifacts.search_match_query.clone() {
            if !q.trim().is_empty() {
                ensure_search_match_loaded(s, call_id, &q);
            }
        }
        return;
    }

    if s.viewers.artifacts.loading_detail.as_deref() == Some(call_id) {
        return;
    }
    s.viewers.artifacts.loading_detail = Some(call_id_owned.clone());
    s.viewers.artifacts.detail_errors.remove(call_id);

    let cid = call_id_owned.clone();
    s.rpc
        .call::<methods::GetArtifact>((call_id_owned, None), move |s, res, _tx| {
            if s.viewers.artifacts.loading_detail.as_deref() == Some(cid.as_str()) {
                s.viewers.artifacts.loading_detail = None;
            }
            match res {
                Ok(art) => {
                    s.viewers.artifacts.detail_errors.remove(&cid);
                    s.viewers
                        .artifacts
                        .artifacts_by_call
                        .insert(art.call_id.clone(), art.clone());
                    // Upsert into `list` if already loaded so version switcher sees it.
                    if let Some(slot) = s
                        .viewers
                        .artifacts
                        .list
                        .iter_mut()
                        .find(|a| a.call_id == art.call_id)
                    {
                        *slot = art.clone();
                    }
                    ensure_content_for_artifact(s, &art);
                    if let Some(q) = s.viewers.artifacts.search_match_query.clone() {
                        if !q.trim().is_empty() {
                            ensure_search_match_loaded(s, &art.call_id, &q);
                        }
                    }
                }
                Err(err) => {
                    s.viewers
                        .artifacts
                        .detail_errors
                        .insert(cid.clone(), err.to_string());
                }
            }
        });
}

/// Trigger the appropriate content fetch for an artifact based on its `RpcComposeKind`.
pub fn ensure_content_for_artifact(s: &mut State, art: &Artifact) {
    match art.kind {
        RpcComposeKind::Archive => {
            ensure_archive_listing_loaded(s, &art.call_id);
        }
        RpcComposeKind::Webarchive => {
            crate::viewers::webarchive::ensure_loaded(s, &art.call_id, None);
        }
        RpcComposeKind::Typst | RpcComposeKind::Model => {
            // `typst_card` and `model3d_card` manage their own live compilation/loading via RPC.
            // If the user switches a `Model` to Source view, `ensure_source_payload_loaded` fetches `a.source`.
        }
        RpcComposeKind::Video | RpcComposeKind::Audio => {
            // `media_player::view` streams/handles media directly from the artifact path/id.
        }
        RpcComposeKind::File if is_media_mime(&art.mime) => {
            // Audio/video stored with kind=File delegates to `media_player::view`.
        }
        _ => {
            ensure_payload_for_artifact(s, art);
        }
    }
}

/// Fetch and decode an artifact's bytes ONCE on the RPC worker thread (never in `view()`).
pub fn ensure_payload_for_artifact(s: &mut State, art: &Artifact) {
    if matches!(
        s.viewers.artifacts.payload_cache.get(&art.call_id),
        Some(CachedPayload::Loading | CachedPayload::Ready(_))
    ) {
        return;
    }

    s.viewers
        .artifacts
        .payload_cache
        .insert(art.call_id.clone(), CachedPayload::Loading);

    let call_id = art.call_id.clone();
    let artifact_ref = if !art.path.is_empty() {
        art.path.clone()
    } else {
        art.id.clone()
    };
    let session_opt = (!session_label::is_export_session(&art.session))
        .then(|| art.session.clone());
    let kind = art.kind;
    let name = art.name.clone();
    let mime_hint = art.mime.clone();

    let kind_fallback = kind;
    let name_fallback = name.clone();
    let mime_fallback = mime_hint.clone();
    let cid_done = call_id.clone();

    s.rpc.call_map::<methods::ArtifactBytes, Result<DecodedPayload, String>>(
        (artifact_ref.clone(), session_opt.clone()),
        move |res| {
            let raw = b64_decode(&res.bytes)
                .ok_or_else(|| "Failed to decode artifact base64 payload".to_owned())?;
            let mime = if res.mime.is_empty() {
                mime_hint
            } else {
                res.mime
            };
            decode_bytes_for_kind(raw, kind, &name, &mime)
        },
        move |s, res, _tx| match res {
            Ok(Ok(decoded)) => {
                s.viewers
                    .artifacts
                    .payload_cache
                    .insert(cid_done, CachedPayload::Ready(decoded));
            }
            Ok(Err(msg)) => {
                s.viewers
                    .artifacts
                    .payload_cache
                    .insert(cid_done, CachedPayload::Error(msg));
            }
            Err(_rpc_err) => {
                // Fallback to `methods::GetAttachment` (matching `model3d_card.rs:1612-1630`
                // and `artifact_panel.rs` when `artifact_bytes` rejects an older/attachment id).
                let cid2 = cid_done.clone();
                s.rpc.call_map::<methods::GetAttachment, Result<DecodedPayload, String>>(
                    (artifact_ref, session_opt),
                    move |b64| {
                        let raw = b64_decode(&b64)
                            .ok_or_else(|| "Failed to decode attachment base64 payload".to_owned())?;
                        decode_bytes_for_kind(raw, kind_fallback, &name_fallback, &mime_fallback)
                    },
                    move |s, res2, _tx| match res2 {
                        Ok(Ok(decoded)) => {
                            s.viewers
                                .artifacts
                                .payload_cache
                                .insert(cid2, CachedPayload::Ready(decoded));
                        }
                        Ok(Err(msg)) => {
                            s.viewers
                                .artifacts
                                .payload_cache
                                .insert(cid2, CachedPayload::Error(msg));
                        }
                        Err(err2) => {
                            s.viewers
                                .artifacts
                                .payload_cache
                                .insert(cid2, CachedPayload::Error(err2.to_string()));
                        }
                    },
                );
            }
        },
    );
}

/// Fetch and decode the optional sidecar `source` blob (e.g., Forma-Pipe `.fp` script for a `Model`).
pub fn ensure_source_payload_loaded(s: &mut State, art: &Artifact) {
    let Some(source_id) = art.source.as_deref().filter(|id| !id.is_empty()) else {
        return;
    };
    if matches!(
        s.viewers.artifacts.source_payload_cache.get(&art.call_id),
        Some(CachedPayload::Loading | CachedPayload::Ready(_))
    ) {
        return;
    }
    s.viewers
        .artifacts
        .source_payload_cache
        .insert(art.call_id.clone(), CachedPayload::Loading);

    let call_id = art.call_id.clone();
    let src_id = source_id.to_owned();
    let session_opt = (!session_label::is_export_session(&art.session))
        .then(|| art.session.clone());

    s.rpc.call_map::<methods::ArtifactBytes, Result<DecodedPayload, String>>(
        (src_id.clone(), session_opt.clone()),
        move |res| {
            let raw = b64_decode(&res.bytes)
                .ok_or_else(|| "Failed to decode source base64 payload".to_owned())?;
            let raw_len = raw.len();
            let text = String::from_utf8_lossy(&raw).into_owned();
            let content_hash = hash_str(&text);
            Ok(DecodedPayload::Text {
                text,
                raw_len,
                content_hash,
            })
        },
        move |s, res, _tx| match res {
            Ok(Ok(decoded)) => {
                s.viewers
                    .artifacts
                    .source_payload_cache
                    .insert(call_id, CachedPayload::Ready(decoded));
            }
            Ok(Err(msg)) => {
                s.viewers
                    .artifacts
                    .source_payload_cache
                    .insert(call_id, CachedPayload::Error(msg));
            }
            Err(_) => {
                let cid2 = call_id.clone();
                s.rpc.call_map::<methods::GetAttachment, Result<DecodedPayload, String>>(
                    (src_id, session_opt),
                    move |b64| {
                        let raw = b64_decode(&b64)
                            .ok_or_else(|| "Failed to decode source attachment".to_owned())?;
                        let raw_len = raw.len();
                        let text = String::from_utf8_lossy(&raw).into_owned();
                        let content_hash = hash_str(&text);
                        Ok(DecodedPayload::Text {
                            text,
                            raw_len,
                            content_hash,
                        })
                    },
                    move |s, res2, _tx| match res2 {
                        Ok(Ok(decoded)) => {
                            s.viewers
                                .artifacts
                                .source_payload_cache
                                .insert(cid2, CachedPayload::Ready(decoded));
                        }
                        Ok(Err(msg)) => {
                            s.viewers
                                .artifacts
                                .source_payload_cache
                                .insert(cid2, CachedPayload::Error(msg));
                        }
                        Err(err2) => {
                            s.viewers
                                .artifacts
                                .source_payload_cache
                                .insert(cid2, CachedPayload::Error(err2.to_string()));
                        }
                    },
                );
            }
        },
    );
}

/// Fetch archive member listing via `methods::GetArtifactListing`.
pub fn ensure_archive_listing_loaded(s: &mut State, call_id: &str) {
    if matches!(
        s.viewers.artifacts.archive_listings.get(call_id),
        Some(ArchiveListingState::Loading | ArchiveListingState::Loaded(_))
    ) {
        return;
    }
    let Some(art) = find_artifact(s, call_id).cloned() else {
        return;
    };
    let session_opt = (!session_label::is_export_session(&art.session))
        .then(|| art.session.clone());
    let cid = call_id.to_owned();
    s.viewers
        .artifacts
        .archive_listings
        .insert(cid.clone(), ArchiveListingState::Loading);

    s.rpc.call::<methods::GetArtifactListing>(
        (art.call_id, session_opt),
        move |s, res, _tx| match res {
            Ok(listing) => {
                s.viewers
                    .artifacts
                    .archive_listings
                    .insert(cid, ArchiveListingState::Loaded(listing));
            }
            Err(err) => {
                s.viewers
                    .artifacts
                    .archive_listings
                    .insert(cid, ArchiveListingState::Error(err.to_string()));
            }
        },
    );
}

/// Fetch matched-text highlight context via `methods::ArtifactSearchMatch`.
pub fn ensure_search_match_loaded(s: &mut State, call_id: &str, query: &str) {
    let q = query.trim();
    if q.is_empty() {
        return;
    }
    let key = (call_id.to_owned(), q.to_owned());
    if matches!(
        s.viewers.artifacts.search_matches.get(&key),
        Some(SearchMatchState::Loading | SearchMatchState::Loaded(_))
    ) {
        return;
    }
    s.viewers
        .artifacts
        .search_matches
        .insert(key.clone(), SearchMatchState::Loading);

    let key_done = key.clone();
    s.rpc.call::<methods::ArtifactSearchMatch>(
        (call_id.to_owned(), q.to_owned()),
        move |s, res, _tx| match res {
            Ok(ctx) => {
                s.viewers
                    .artifacts
                    .search_matches
                    .insert(key_done, SearchMatchState::Loaded(ctx));
            }
            Err(err) => {
                s.viewers
                    .artifacts
                    .search_matches
                    .insert(key_done, SearchMatchState::Error(err.to_string()));
            }
        },
    );
}

/// Rasterize a PDF page off the UI thread when navigating beyond page 0.
pub fn ensure_pdf_page_rasterized(s: &mut State, call_id: &str, page_idx: usize) {
    let key = (call_id.to_owned(), page_idx);
    if s.viewers.artifacts.pdf_page_pixels.contains_key(&key) {
        return;
    }
    let doc = match s.viewers.artifacts.payload_cache.get(call_id) {
        Some(CachedPayload::Ready(DecodedPayload::Pdf { doc, page_count, .. }))
            if page_idx < *page_count =>
        {
            Arc::clone(doc)
        }
        _ => return,
    };
    let cid = call_id.to_owned();
    crate::bg::spawn_then(
        "artifacts-pdf-rasterize",
        move || {
            doc.rasterize(page_idx, MAX_PDF_EDGE)
                .ok()
                .map(|img| Pixels::from_rgba(img.width, img.height, img.rgba))
        },
        move |s, maybe_px, _tx| {
            if let Some(px) = maybe_px {
                s.viewers
                    .artifacts
                    .pdf_page_pixels
                    .insert((cid, page_idx), px);
            }
        },
    );
}

/// Decode raw artifact bytes into the appropriate `DecodedPayload` on a background worker thread.
fn decode_bytes_for_kind(
    raw: Vec<u8>,
    kind: RpcComposeKind,
    name: &str,
    mime: &str,
) -> Result<DecodedPayload, String> {
    let raw_len = raw.len();
    match kind {
        RpcComposeKind::Markdown
        | RpcComposeKind::Text
        | RpcComposeKind::Html
        | RpcComposeKind::Mermaid
        | RpcComposeKind::Scene
        | RpcComposeKind::App
        | RpcComposeKind::Typst => {
            let text = String::from_utf8_lossy(&raw).into_owned();
            let content_hash = hash_str(&text);
            Ok(DecodedPayload::Text {
                text,
                raw_len,
                content_hash,
            })
        }
        RpcComposeKind::Csv => {
            let text = String::from_utf8_lossy(&raw).into_owned();
            let tsv = name.to_ascii_lowercase().ends_with(".tsv")
                || mime.eq_ignore_ascii_case("text/tab-separated-values");
            let parsed = parse_csv(&text, tsv, CSV_CAP);
            let content_hash = hash_str(&text);
            Ok(DecodedPayload::Csv {
                raw: text,
                parsed,
                content_hash,
            })
        }
        RpcComposeKind::Svg => {
            let svg = String::from_utf8_lossy(&raw).into_owned();
            let pixels = rasterize_svg_pixels(&svg, MAX_SVG_EDGE);
            let content_hash = hash_str(&svg);
            Ok(DecodedPayload::Svg {
                svg,
                pixels,
                content_hash,
            })
        }
        RpcComposeKind::Image => {
            let pixels = decode_raster_pixels(&raw, MAX_IMAGE_EDGE, MAX_IMAGE_EDGE);
            Ok(DecodedPayload::Image {
                pixels,
                mime: mime.to_owned(),
                raw_len,
            })
        }
        RpcComposeKind::Pdf => {
            let arc: Arc<[u8]> = Arc::from(raw);
            let doc = PdfPreview::open(Arc::clone(&arc))
                .map(Arc::new)
                .map_err(|e| format!("Failed to open PDF: {e:?}"))?;
            let page_count = doc.page_count();
            let first_page = if page_count > 0 {
                doc.rasterize(0, MAX_PDF_EDGE)
                    .ok()
                    .map(|img| Pixels::from_rgba(img.width, img.height, img.rgba))
            } else {
                None
            };
            Ok(DecodedPayload::Pdf {
                doc,
                page_count,
                first_page,
                raw_len,
            })
        }
        _ => Ok(DecodedPayload::Binary {
            bytes: Arc::from(raw),
            mime: mime.to_owned(),
        }),
    }
}

/// RFC 4180 CSV/TSV parser ported from `crates/desktop/ui/src/lib/csv.ts`.
///
/// Handles quoted fields, doubled `""` escapes, embedded newlines, CRLF, leading UTF-8 BOM,
/// and delimiter sniffing (`,`, `;`, `\t`, `|`) when `tsv == false`.
pub fn parse_csv(text: &str, tsv: bool, max_rows: usize) -> ParsedCsv {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    if clean.trim().is_empty() {
        return ParsedCsv {
            headers: Vec::new(),
            rows: Vec::new(),
            total_rows: 0,
            truncated: false,
            delimiter: if tsv { '\t' } else { ',' },
        };
    }

    let delimiter = if tsv { '\t' } else { sniff_delimiter(clean) };

    let mut all_rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = clean.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            row.push(std::mem::take(&mut field));
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            if !(row.len() == 1 && row[0].is_empty()) {
                all_rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else if ch == '\n' {
            row.push(std::mem::take(&mut field));
            if !(row.len() == 1 && row[0].is_empty()) {
                all_rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            field.push(ch);
        }
    }

    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if !(row.len() == 1 && row[0].is_empty()) {
            all_rows.push(row);
        }
    }

    if all_rows.is_empty() {
        return ParsedCsv {
            headers: Vec::new(),
            rows: Vec::new(),
            total_rows: 0,
            truncated: false,
            delimiter,
        };
    }

    let headers = all_rows.remove(0);
    let total_rows = all_rows.len();
    let truncated = total_rows > max_rows;
    if truncated {
        all_rows.truncate(max_rows);
    }

    ParsedCsv {
        headers,
        rows: all_rows,
        total_rows,
        truncated,
        delimiter,
    }
}

fn sniff_delimiter(text: &str) -> char {
    let first_line = text.lines().next().unwrap_or("");
    let candidates = [',', '\t', ';', '|'];
    let mut best = ',';
    let mut best_count = 0usize;
    for cand in candidates {
        let mut count = 0usize;
        let mut in_quotes = false;
        for ch in first_line.chars() {
            if ch == '"' {
                in_quotes = !in_quotes;
            } else if !in_quotes && ch == cand {
                count += 1;
            }
        }
        if count > best_count {
            best_count = count;
            best = cand;
        }
    }
    best
}

/// Look up an artifact by `call_id` (falling back to `id` match) across `artifacts_by_call` and `list`.
pub fn find_artifact<'a>(s: &'a State, call_id: &str) -> Option<&'a Artifact> {
    if let Some(a) = s.viewers.artifacts.artifacts_by_call.get(call_id) {
        return Some(a);
    }
    s.viewers
        .artifacts
        .list
        .iter()
        .find(|a| a.call_id == call_id || a.id == call_id)
}

/// Find all versions of an artifact (same `session` and `name`), ordered newest first (`version DESC`).
///
/// Mirrors `versions` memo in `Viewer.tsx:287-295`.
pub fn versions_of<'a>(s: &'a State, art: &'a Artifact) -> Vec<&'a Artifact> {
    let mut out: Vec<&Artifact> = s
        .viewers
        .artifacts
        .list
        .iter()
        .filter(|x| x.session == art.session && x.name == art.name)
        .collect();
    if !out.iter().any(|x| x.call_id == art.call_id) {
        out.push(art);
    }
    out.sort_by(|a, b| {
        b.version
            .cmp(&a.version)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    out
}

/// Filtered artifact list for the `/artifacts` index view.
pub fn filtered_list(s: &State) -> Vec<&Artifact> {
    let st = &s.viewers.artifacts;
    let needle = st.list_search_edit.text.trim().to_lowercase();
    let mut items: Vec<&Artifact> = st
        .list
        .iter()
        .filter(|a| match st.kind_filter {
            KindFilter::All => true,
            KindFilter::Kind(k) => a.kind == k,
        })
        .filter(|a| {
            if needle.is_empty() {
                return true;
            }
            a.title.to_lowercase().contains(&needle)
                || a.name.to_lowercase().contains(&needle)
                || a.mime.to_lowercase().contains(&needle)
                || kind_to_str(a.kind).contains(&needle)
                || session_label::label_for_session(&a.session, &s.sidebar.store.sessions)
                    .to_lowercase()
                    .contains(&needle)
        })
        .collect();
    items.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.rowid.unwrap_or(0).cmp(&a.rowid.unwrap_or(0)))
    });
    items
}

/// Save/export an artifact to a user-chosen path via native Save dialog + `methods::ExportArtifact`.
pub fn export_artifact(s: &mut State, art: &Artifact, tx: &mut Tx) {
    let mut opts = FileDialogOptions::default();
    opts.title = format!("Save {}", art.name);
    opts.file_name = Some(art.name.clone());
    if let Some(ext) = ext_of(&art.name) {
        opts.filters = vec![(ext.to_uppercase(), vec![ext.to_owned()])];
    }

    let art_id = art.id.clone();
    let art_call_id = art.call_id.clone();
    let art_name = art.name.clone();
    let sess = (!session_label::is_export_session(&art.session)).then(|| art.session.clone());

    tx.save_file::<State>(opts, move |s, res, _tx| {
        let Ok(Some(dest_path)) = res else {
            return;
        };
        let dest_str = dest_path.to_string_lossy().into_owned();
        let name_ok = art_name.clone();
        let call_fallback = art_call_id.clone();
        let dest_fallback = dest_path.clone();

        s.rpc.call::<methods::ExportArtifact>(
            (art_id, dest_str, sess),
            move |s, rpc_res, _tx| match rpc_res {
                Ok(saved_path) => {
                    push_toast(
                        s,
                        NoticeKind::Done,
                        format!("Saved {name_ok} to {saved_path}"),
                    );
                }
                Err(err) => {
                    // Fallback: if we already have decoded raw/text bytes cached, write locally.
                    if let Some(bytes) = cached_raw_bytes(s, &call_fallback) {
                        crate::bg::write_file(dest_fallback, bytes);
                        push_toast(s, NoticeKind::Done, format!("Saved {name_ok}"));
                    } else {
                        push_toast(
                            s,
                            NoticeKind::Error,
                            format!("Export failed: {err}"),
                        );
                    }
                }
            },
        );
    });
}

fn cached_raw_bytes(s: &State, call_id: &str) -> Option<Vec<u8>> {
    match s.viewers.artifacts.payload_cache.get(call_id) {
        Some(CachedPayload::Ready(DecodedPayload::Text { text, .. })) => {
            Some(text.as_bytes().to_vec())
        }
        Some(CachedPayload::Ready(DecodedPayload::Csv { raw, .. })) => {
            Some(raw.as_bytes().to_vec())
        }
        Some(CachedPayload::Ready(DecodedPayload::Svg { svg, .. })) => {
            Some(svg.as_bytes().to_vec())
        }
        Some(CachedPayload::Ready(DecodedPayload::Binary { bytes, .. })) => Some(bytes.to_vec()),
        _ => None,
    }
}

/// Reveal an artifact's backing file in Finder / Explorer (`tx.reveal_path`).
pub fn reveal_in_finder(s: &mut State, art: &Artifact, tx: &mut Tx) {
    let target = art.origin.as_deref().filter(|p| !p.is_empty()).unwrap_or(&art.path);
    if target.is_empty() {
        push_toast(s, NoticeKind::Warn, "No local file path available");
        return;
    }
    if let Err(err) = tx.reveal_path(Path::new(target)) {
        if tx.open_path(Path::new(target)).is_err() {
            push_toast(s, NoticeKind::Error, format!("Could not reveal file: {err:?}"));
        }
    }
}

/// Kinds whose bytes are UTF-8 text and offer `Copy` in `ArtifactMenu` (`ArtifactCard.tsx:95-113`).
pub fn is_text_kind(kind: RpcComposeKind) -> bool {
    matches!(
        kind,
        RpcComposeKind::Markdown
            | RpcComposeKind::Text
            | RpcComposeKind::Csv
            | RpcComposeKind::Html
            | RpcComposeKind::App
            | RpcComposeKind::Mermaid
            | RpcComposeKind::Typst
    )
}

/// Kinds that can be placed onto a whiteboard (`ArtifactCard.tsx:275`).
pub fn is_boardable_kind(kind: RpcComposeKind) -> bool {
    matches!(
        kind,
        RpcComposeKind::Html
            | RpcComposeKind::Image
            | RpcComposeKind::Svg
            | RpcComposeKind::Markdown
            | RpcComposeKind::Text
            | RpcComposeKind::Csv
            | RpcComposeKind::Mermaid
    )
}

/// Build the canonical `[attached artifact ...]` reference matching `lib/attach.ts:toRef`.
pub fn artifact_attach_ref(art: &Artifact) -> AttachRef {
    let kind_str = kind_to_str(art.kind);
    let mut parts = vec![kind_str.to_owned(), format!("v{}", art.version)];
    if let Some(pages) = art.pages {
        parts.push(format!("{pages} pages"));
    }
    parts.push(fmt_bytes(art.bytes));
    let title = if !art.title.trim().is_empty() {
        art.title.clone()
    } else if !art.name.trim().is_empty() {
        art.name.clone()
    } else {
        "Untitled artifact".to_owned()
    };
    AttachRef {
        kind: AttachKind::Artifact,
        id: art.call_id.clone(),
        title,
        meta: parts.join(" · "),
    }
}

/// Attach `art` as a reference chip to `target_session` (`None` = new chat draft), optionally
/// navigating to that chat (used by `Attach to this chat` and `Attach to chat…`).
pub fn attach_artifact_to_chat(
    s: &mut State,
    art: &Artifact,
    target_session: Option<&str>,
    navigate_to_chat: bool,
    tx: &mut Tx,
) {
    let r = artifact_attach_ref(art);
    let draft_key = target_session
        .filter(|sid| !session_label::is_export_session(sid))
        .unwrap_or(NEW_CHAT_DRAFT_KEY);

    let mut draft = s.composer.drafts.get(draft_key);
    let floor = pastes::shelf_floor(s.composer.drafts.shelf_mut(draft_key));
    let paste_ref = pastes::AttachRef {
        kind: r.kind.as_str().to_owned(),
        id: r.id.clone(),
        title: r.title.clone(),
        subtitle: (!r.meta.is_empty()).then(|| r.meta.clone()),
        marker: r.marker(),
    };
    let _ = pastes::attach_ref(paste_ref, &mut draft.pastes, floor);
    s.composer.drafts.set(draft_key, draft);

    let title = r.title.clone();
    s.attach.add_ref(r);

    if navigate_to_chat {
        let route = match target_session.filter(|sid| !session_label::is_export_session(sid)) {
            Some(sid) => {
                crate::session::ensure_loaded(s, sid);
                Route::Session(sid.to_owned())
            }
            None => Route::NewChat,
        };
        crate::app::navigate(s, route, tx);
    }

    push_toast(s, NoticeKind::Info, format!("Attached \"{title}\" to chat"));
}

/// Copy a text artifact's UTF-8 contents to the clipboard (`ArtifactCard.tsx:300-310`).
pub fn copy_artifact_text(s: &mut State, art: &Artifact, tx: &mut Tx) {
    let cached = match s.viewers.artifacts.payload_cache.get(&art.call_id) {
        Some(CachedPayload::Ready(DecodedPayload::Text { text, .. })) => Some(text.clone()),
        Some(CachedPayload::Ready(DecodedPayload::Csv { raw, .. })) => Some(raw.clone()),
        Some(CachedPayload::Ready(DecodedPayload::Svg { svg, .. })) => Some(svg.clone()),
        _ => None,
    };
    if let Some(txt) = cached {
        tx.copy(txt);
        push_toast(s, NoticeKind::Info, "Copied to clipboard");
        return;
    }

    let art_ref = if !art.path.is_empty() {
        art.path.clone()
    } else {
        art.id.clone()
    };
    let sess = (!session_label::is_export_session(&art.session)).then(|| art.session.clone());
    s.rpc
        .call::<methods::ArtifactBytes>((art_ref, sess), |s, res, tx| match res {
            Ok(payload) => match b64_decode(&payload.bytes) {
                Some(raw) => match String::from_utf8(raw) {
                    Ok(txt) => {
                        tx.copy(txt);
                        push_toast(s, NoticeKind::Info, "Copied to clipboard");
                    }
                    Err(_) => {
                        push_toast(s, NoticeKind::Error, "Artifact is not valid UTF-8 text");
                    }
                },
                None => {
                    push_toast(s, NoticeKind::Error, "Could not decode artifact bytes");
                }
            },
            Err(err) => {
                push_toast(s, NoticeKind::Error, format!("Could not copy: {err}"));
            }
        });
}

fn build_board_card_from_text(art: &Artifact, raw_text: &str) -> Card {
    const EXCERPT_MAX: usize = 16_000;
    let title: String = if art.title.trim().is_empty() {
        art.name.chars().take(120).collect()
    } else {
        art.title.chars().take(120).collect()
    };
    let clipped: String = raw_text.chars().take(EXCERPT_MAX).collect();
    if art.kind == RpcComposeKind::Mermaid {
        Card {
            id: String::new(),
            kind: CardKind::Diagram {
                lang: "mermaid".to_owned(),
            },
            x: 0.0,
            y: 0.0,
            w: 360.0,
            h: 260.0,
            z: 0,
            title,
            body: clipped,
            colour: None,
            frame_id: None,
            state: CardState::Idle,
        }
    } else {
        let end = clipped.lines().count().max(1) as u32;
        let lang = (art.kind == RpcComposeKind::Markdown).then(|| "markdown".to_owned());
        Card {
            id: String::new(),
            kind: CardKind::Excerpt {
                path: art.path.clone(),
                start: 1,
                end,
                lang,
            },
            x: 0.0,
            y: 0.0,
            w: 420.0,
            h: 300.0,
            z: 0,
            title,
            body: clipped,
            colour: None,
            frame_id: None,
            state: CardState::Idle,
        }
    }
}

/// Open the reusable "Add to whiteboard…" dialog for a boardable artifact
/// (`ArtifactCard.tsx:280-287` + `place-elsewhere.ts:cardFromArtifact`).
pub fn add_artifact_to_whiteboard(s: &mut State, art: &Artifact) {
    let display_name = if art.title.trim().is_empty() {
        art.name.clone()
    } else {
        art.title.clone()
    };
    let title: String = display_name.chars().take(120).collect();

    match art.kind {
        RpcComposeKind::Html => {
            let card = Card {
                id: String::new(),
                kind: CardKind::Page {
                    doc_id: format!("{}:{}", art.session, art.call_id),
                },
                x: 0.0,
                y: 0.0,
                w: 360.0,
                h: 270.0,
                z: 0,
                title,
                body: String::new(),
                colour: None,
                frame_id: None,
                state: CardState::Idle,
            };
            add_to_whiteboard::open_dialog(s, display_name, card);
        }
        RpcComposeKind::Image | RpcComposeKind::Svg => {
            let card = Card {
                id: String::new(),
                kind: CardKind::Image {
                    blob_id: None,
                    url: Some(format!("artifact://{}/{}", art.session, art.call_id)),
                    caption: String::new(),
                },
                x: 0.0,
                y: 0.0,
                w: 320.0,
                h: 240.0,
                z: 0,
                title,
                body: String::new(),
                colour: None,
                frame_id: None,
                state: CardState::Idle,
            };
            add_to_whiteboard::open_dialog(s, display_name, card);
        }
        RpcComposeKind::Markdown
        | RpcComposeKind::Text
        | RpcComposeKind::Csv
        | RpcComposeKind::Mermaid => {
            let cached = match s.viewers.artifacts.payload_cache.get(&art.call_id) {
                Some(CachedPayload::Ready(DecodedPayload::Text { text, .. })) => Some(text.clone()),
                Some(CachedPayload::Ready(DecodedPayload::Csv { raw, .. })) => Some(raw.clone()),
                _ => None,
            };
            if let Some(raw_text) = cached {
                let card = build_board_card_from_text(art, &raw_text);
                add_to_whiteboard::open_dialog(s, display_name, card);
                return;
            }
            let art_cb = art.clone();
            let name_cb = display_name;
            let sess =
                (!session_label::is_export_session(&art.session)).then(|| art.session.clone());
            let art_ref = if !art.path.is_empty() {
                art.path.clone()
            } else {
                art.id.clone()
            };
            s.rpc.call::<methods::ArtifactBytes>(
                (art_ref, sess),
                move |s, res, _tx| match res {
                    Ok(payload) => match b64_decode(&payload.bytes)
                        .and_then(|raw| String::from_utf8(raw).ok())
                    {
                        Some(raw_text) => {
                            let card = build_board_card_from_text(&art_cb, &raw_text);
                            add_to_whiteboard::open_dialog(s, name_cb, card);
                        }
                        None => {
                            push_toast(
                                s,
                                NoticeKind::Error,
                                "Could not decode artifact text for whiteboard",
                            );
                        }
                    },
                    Err(err) => {
                        push_toast(
                            s,
                            NoticeKind::Error,
                            format!("Could not load artifact for whiteboard: {err}"),
                        );
                    }
                },
            );
        }
        _ => {}
    }
}

/// Pop an artifact out into its own secondary native window (`PopoutTarget::Tile`).
pub fn popout_artifact(s: &mut State, art: &Artifact, tx: &mut Tx) {
    let title = if art.title.trim().is_empty() {
        art.name.clone()
    } else {
        art.title.clone()
    };
    let host_sess = if session_label::is_export_session(&art.session) {
        String::new()
    } else {
        art.session.clone()
    };
    let tid = lib_tiles::tile_id(TileKind::View, &host_sess, Some(&format!("artifact:{}", art.call_id)));
    let route_path = format!("/artifacts/{}", art.call_id);
    s.panes.tiles.entry(tid.clone()).or_insert_with(|| TileRecord {
        id: tid.clone(),
        kind: TileKind::View,
        host_session: host_sess,
        key: format!("artifact:{}", art.call_id),
        title,
        subtitle: Some(art.name.clone()),
        props: json!({
            "path": route_path,
            "callId": art.call_id,
        }),
        arrived_at_ms: 0.0,
    });
    open_popout(s, PopoutTarget::Tile(tid), tx);
}

/// Push a transient status toast notice via `crate::status::store::push_notice`.
pub fn push_toast(s: &mut State, kind: NoticeKind, msg: impl Into<String>) {
    s.viewers.artifacts.toast_seq = s.viewers.artifacts.toast_seq.wrapping_add(1);
    let seq = s.viewers.artifacts.toast_seq;
    let now = now_ms();
    let lifetime = crate::status::store::default_lifetime_ms(kind).unwrap_or(3_500);
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: format!("artifact-toast-{seq}"),
            kind,
            text: msg.into(),
            detail: None,
            created_ms: now,
            expires_ms: Some(now.saturating_add(lifetime)),
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Format a Unix timestamp in seconds as a compact date string (`YYYY-MM-DD` / `when`).
pub fn format_unix_date(ts_secs: i64) -> String {
    if ts_secs <= 0 {
        return "—".to_owned();
    }
    when((ts_secs as u64).saturating_mul(1_000), now_ms())
}

/// Extract lowercase file extension (without leading dot), matching `extOf` in `Viewer.tsx:207`.
pub fn ext_of(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    if dot == 0 || dot + 1 >= name.len() {
        return None;
    }
    Some(&name[dot + 1..])
}

/// True when `mime` is an audio or video MIME type.
pub fn is_media_mime(mime: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m.starts_with("video/") || m.starts_with("audio/")
}

/// Deterministic FNV-1a 64-bit hash for memoization keys.
pub fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Handle live `Event::ArtifactShown` updates from the engine.
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    if let wire::Event::ArtifactShown(shown) = ev {
        let art = shown.artifact.clone();
        let cid = art.call_id.clone();
        s.viewers
            .artifacts
            .artifacts_by_call
            .insert(cid.clone(), art.clone());
        s.viewers.artifacts.detail_errors.remove(&cid);
        // Invalidate cached payload/listing so re-shown artifacts refresh cleanly.
        s.viewers.artifacts.payload_cache.remove(&cid);
        s.viewers.artifacts.archive_listings.remove(&cid);

        if let Some(slot) = s
            .viewers
            .artifacts
            .list
            .iter_mut()
            .find(|x| x.call_id == cid)
        {
            *slot = art;
        } else {
            s.viewers.artifacts.list.insert(0, art);
        }
        s.viewers.artifacts.list_version = s.viewers.artifacts.list_version.wrapping_add(1);
    }
}

/// Keyboard navigation on `/artifacts` list and `/artifacts/:id` detail.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Route::View(ref path) = s.route else {
        return false;
    };
    let route = parse_view_path(path);

    match route {
        LibraryRoute::ArtifactsList => {
            if k.key == Key::Escape {
                if !s.viewers.artifacts.list_search_edit.text.is_empty()
                    || s.viewers.artifacts.kind_filter != KindFilter::All
                {
                    s.viewers.artifacts.list_search_edit = TextEdit::default();
                    s.viewers.artifacts.kind_filter = KindFilter::All;
                    s.viewers.artifacts.list_version =
                        s.viewers.artifacts.list_version.wrapping_add(1);
                    return true;
                }
                return false;
            }
            let items: Vec<String> = filtered_list(s)
                .into_iter()
                .map(|a| a.call_id.clone())
                .collect();
            if items.is_empty() {
                return false;
            }
            match k.key {
                Key::Down => {
                    let next = match s.viewers.artifacts.list_selected_idx {
                        None => 0,
                        Some(i) => (i + 1).min(items.len() - 1),
                    };
                    s.viewers.artifacts.list_selected_idx = Some(next);
                    return true;
                }
                Key::Up => {
                    let prev = match s.viewers.artifacts.list_selected_idx {
                        None => 0,
                        Some(i) => i.saturating_sub(1),
                    };
                    s.viewers.artifacts.list_selected_idx = Some(prev);
                    return true;
                }
                Key::Enter => {
                    if let Some(idx) = s.viewers.artifacts.list_selected_idx {
                        if let Some(cid) = items.get(idx) {
                            navigate_in_host(
                                s,
                                &ViewHost::FullWindow,
                                &format!("/artifacts/{cid}"),
                                tx,
                            );
                            return true;
                        }
                    }
                }
                _ => {}
            }
            false
        }
        LibraryRoute::ArtifactDetail { call_id } => {
            if k.key == Key::Escape {
                if s.viewers.artifacts.chat_picker_call_id.is_some() {
                    s.viewers.artifacts.chat_picker_call_id = None;
                    s.viewers.artifacts.chat_picker_query = TextEdit::default();
                    return true;
                }
                return false;
            }
            // PDF pagination with Left/Right or PageUp/PageDown.
            if let Some(CachedPayload::Ready(DecodedPayload::Pdf { page_count, .. })) =
                s.viewers.artifacts.payload_cache.get(&call_id)
            {
                let count = *page_count;
                if count > 1 {
                    let cur = s
                        .viewers
                        .artifacts
                        .pdf_page_by_call
                        .get(&call_id)
                        .copied()
                        .unwrap_or(0);
                    match k.key {
                        Key::PageDown | Key::Right => {
                            let next = (cur + 1).min(count - 1);
                            if next != cur {
                                s.viewers
                                    .artifacts
                                    .pdf_page_by_call
                                    .insert(call_id.clone(), next);
                                ensure_pdf_page_rasterized(s, &call_id, next);
                                return true;
                            }
                        }
                        Key::PageUp | Key::Left => {
                            let prev = cur.saturating_sub(1);
                            if prev != cur {
                                s.viewers
                                    .artifacts
                                    .pdf_page_by_call
                                    .insert(call_id.clone(), prev);
                                ensure_pdf_page_rasterized(s, &call_id, prev);
                                return true;
                            }
                        }
                        _ => {}
                    }
                }
            }
            // SVG zoom with Cmd+0 / Cmd+= / Cmd+-
            if let Some(CachedPayload::Ready(DecodedPayload::Svg { .. })) =
                s.viewers.artifacts.payload_cache.get(&call_id)
            {
                let cur = s
                    .viewers
                    .artifacts
                    .svg_zoom_by_call
                    .get(&call_id)
                    .copied()
                    .unwrap_or(1.0);
                match k.key {
                    Key::Command('0') => {
                        s.viewers.artifacts.svg_zoom_by_call.insert(call_id, 1.0);
                        return true;
                    }
                    Key::Command('+' | '=') => {
                        let next = (cur + 0.25).clamp(0.5, 5.0);
                        s.viewers.artifacts.svg_zoom_by_call.insert(call_id, next);
                        return true;
                    }
                    Key::Command('-') => {
                        let next = (cur - 0.25).clamp(0.5, 5.0);
                        s.viewers.artifacts.svg_zoom_by_call.insert(call_id, next);
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }
        _ => false,
    }
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    viewer::view_list(s, cx, host)
}

pub fn view_detail(s: &State, cx: &mut Cx<State>, call_id: &str, host: &ViewHost) -> El {
    viewer::view_detail(s, cx, call_id, host)
}
