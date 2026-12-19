//! Port of `crates/desktop/ui/src/components/chat/ArtifactPanel.tsx`,
//! `crates/desktop/ui/src/components/chat/ArtifactsCard.tsx`,
//! `crates/desktop/ui/src/components/chat/HtmlPage.tsx`, and
//! `crates/desktop/ui/src/components/artifacts/{Viewer,ArchiveView,requirements,sessionLabel}.tsx`.
//!
//! Owned by lane `session-artifacts`.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use rune::{
    Align, Color, Cursor, Cx, El, PdfPreview, Pixels, ScrollSpec, SurfaceFit, Tx, col, el, row,
    spacer, text,
};
use rune_kit::Markdown;

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::session::diagram_frame::{
    DiagramFrameConfig, b64_decode, decode_raster_pixels, format_bytes, save_bytes_dialog,
    svg_preview_el, view_frame_ext,
};
use crate::session::{Entry, EntryKind, SessionSlice, ToolStatus, mermaid_card, model3d_card, typst_card};
use crate::theme::{Tok, radius, sp, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit;
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry,
    DropdownMenuItemProps, SheetProps, SheetSide, badge, button_with, dropdown_menu,
    dropdown_menu_item, sheet_with, tooltip,
};
use crate::wire::{methods, types};

// ---------------------------------------------------------------------------
// Shared Artifact metadata extraction (used by both artifact_card & artifact_panel)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ArtifactMeta {
    pub id: String,
    pub call_id: String,
    pub name: String,
    pub title: String,
    pub kind: String,
    pub mime: String,
    pub bytes: u64,
    pub version: u32,
    pub pages: Option<u32>,
    pub path: Option<String>,
    pub preview: Option<String>,
    pub source_path: Option<String>,
    pub inline_content: Option<String>,
    pub origin: Option<String>,
    pub tool_name: String,
    pub status: ToolStatus,
    pub error_text: Option<String>,
    pub created_ms: u64,
}

impl ArtifactMeta {
    pub fn from_wire(a: &types::Artifact) -> Self {
        Self {
            id: a.id.clone(),
            call_id: a.call_id.clone(),
            name: a.name.clone(),
            title: if a.title.is_empty() {
                a.name.clone()
            } else {
                a.title.clone()
            },
            kind: kind_to_str(a.kind).to_owned(),
            mime: a.mime.clone(),
            bytes: a.bytes,
            version: a.version.max(1),
            pages: a.pages,
            path: Some(a.path.clone()),
            preview: a.preview.clone(),
            source_path: a.source.clone(),
            inline_content: None,
            origin: a.origin.clone(),
            tool_name: "show".into(),
            status: ToolStatus::Done,
            error_text: None,
            created_ms: (a.created_at.max(0) as u64).saturating_mul(1000),
        }
    }

    pub fn is_text_kind(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "markdown" | "text" | "csv" | "svg" | "html" | "mermaid" | "scene" | "typst" | "app"
        )
    }

    pub fn ext(&self) -> &str {
        self.name
            .rsplit_once('.')
            .map(|(_, e)| e)
            .unwrap_or("")
    }

    pub fn lang_hint(&self) -> &str {
        match self.ext().to_ascii_lowercase().as_str() {
            "rs" => "rust",
            "ts" | "tsx" => "typescript",
            "js" | "jsx" | "mjs" | "cjs" => "javascript",
            "py" => "python",
            "json" | "scene3d" => "json",
            "toml" => "toml",
            "yaml" | "yml" => "yaml",
            "html" | "htm" => "html",
            "css" | "scss" => "css",
            "sql" => "sql",
            "sh" | "bash" | "zsh" => "bash",
            "md" | "markdown" => "markdown",
            "svg" | "xml" => "xml",
            "typ" => "typst",
            "mmd" | "mermaid" => "mermaid",
            "c" | "h" => "c",
            "cpp" | "cc" | "hpp" => "cpp",
            "go" => "go",
            "java" => "java",
            "rb" => "ruby",
            "csv" | "tsv" => "csv",
            _ => "text",
        }
    }
}

pub fn kind_to_str(k: types::RpcComposeKind) -> &'static str {
    match k {
        types::RpcComposeKind::Markdown => "markdown",
        types::RpcComposeKind::Text => "text",
        types::RpcComposeKind::Csv => "csv",
        types::RpcComposeKind::Image => "image",
        types::RpcComposeKind::Video => "video",
        types::RpcComposeKind::Audio => "audio",
        types::RpcComposeKind::Svg => "svg",
        types::RpcComposeKind::Pdf => "pdf",
        types::RpcComposeKind::Html => "html",
        types::RpcComposeKind::App => "app",
        types::RpcComposeKind::Archive => "archive",
        types::RpcComposeKind::Mermaid => "mermaid",
        types::RpcComposeKind::Model => "model",
        types::RpcComposeKind::Scene => "scene",
        types::RpcComposeKind::Typst => "typst",
        types::RpcComposeKind::Webarchive => "webarchive",
        types::RpcComposeKind::File => "file",
    }
}

pub fn infer_kind_from_name(name: &str, mime: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "md" | "markdown" => "markdown",
        "csv" | "tsv" => "csv",
        "png" | "jpg" | "jpeg" | "gif" | "webp" => "image",
        "mp4" | "webm" | "mov" | "m4v" => "video",
        "mp3" | "wav" | "ogg" | "m4a" | "flac" | "aac" => "audio",
        "svg" => "svg",
        "pdf" => "pdf",
        "html" | "htm" => "html",
        "mmd" | "mermaid" => "mermaid",
        "typ" => "typst",
        "glb" | "gltf" | "stl" | "3mf" => "model",
        "scene3d" => "scene",
        "zip" | "tar" | "tgz" | "gz" | "bz2" | "tbz2" | "7z" => "archive",
        "openui" => "app",
        _ if mime.starts_with("image/svg") => "svg",
        _ if mime.starts_with("image/") => "image",
        _ if mime == "application/pdf" => "pdf",
        _ if mime.contains("html") => "html",
        _ if mime.starts_with("text/") || mime.contains("json") || mime.contains("xml") => "text",
        _ => "file",
    }
}

/// Extract structured [`ArtifactMeta`] from a transcript `EntryKind::Tool` (e.g. `show`,
/// `render_visual`, `typst_render`, `model_export`, `scene3d_build`, `archive_list`).
pub fn extract_artifact_meta(entry: &Entry) -> Option<ArtifactMeta> {
    let EntryKind::Tool {
        call_id,
        name: tool_name,
        input,
        output,
        status,
        started_ms,
        meta,
        ..
    } = &entry.kind
    else {
        return None;
    };

    // Look for artifact fields in `meta.artifact`, `meta`, `output.artifact`, `output`, or `input`.
    let meta_art = meta.get("artifact").unwrap_or(meta);
    let out_obj = output.as_ref().and_then(|o| o.get("artifact").or(Some(o)));

    let str_field = |k: &str| -> Option<String> {
        meta_art
            .get(k)
            .and_then(|v| v.as_str())
            .or_else(|| out_obj.and_then(|o| o.get(k)).and_then(|v| v.as_str()))
            .or_else(|| input.get(k).and_then(|v| v.as_str()))
            .map(str::to_owned)
    };
    let u64_field = |k: &str| -> Option<u64> {
        meta_art
            .get(k)
            .and_then(|v| v.as_u64())
            .or_else(|| out_obj.and_then(|o| o.get(k)).and_then(|v| v.as_u64()))
            .or_else(|| input.get(k).and_then(|v| v.as_u64()))
    };

    let id = str_field("id")
        .or_else(|| str_field("artifact"))
        .or_else(|| str_field("artifact_id"))
        .unwrap_or_else(|| call_id.clone());
    let name = str_field("name")
        .or_else(|| {
            str_field("path")
                .map(|p| p.rsplit('/').next().unwrap_or(&p).to_owned())
        })
        .unwrap_or_else(|| match tool_name.as_str() {
            "render_visual" => "visual.html".into(),
            "typst_render" => "document.typ".into(),
            "scene3d_build" => "scene.scene3d".into(),
            "model_export" => "model.glb".into(),
            _ => format!("{tool_name}.txt"),
        });
    let title = str_field("title").unwrap_or_else(|| name.clone());
    let mime = str_field("mime").unwrap_or_else(|| "application/octet-stream".into());
    let kind = str_field("kind")
        .unwrap_or_else(|| infer_kind_from_name(&name, &mime).to_owned());
    let inline_content = str_field("content")
        .or_else(|| str_field("html"))
        .or_else(|| str_field("source_text"))
        .or_else(|| {
            // For `render_visual` / `show` with inline `body` or `code`
            input
                .get("content")
                .or_else(|| input.get("html"))
                .or_else(|| input.get("code"))
                .or_else(|| input.get("spec"))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        });
    let bytes = u64_field("bytes")
        .or_else(|| inline_content.as_ref().map(|c| c.len() as u64))
        .unwrap_or(0);
    let version = u64_field("version").unwrap_or(1).max(1) as u32;
    let pages = u64_field("pages").map(|p| p as u32);
    let path = str_field("path");
    let preview = str_field("preview");
    let source_path = str_field("source");
    let origin = str_field("origin");
    let error_text = if *status == ToolStatus::Error {
        out_obj
            .and_then(|o| {
                o.get("error")
                    .or_else(|| o.get("message"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .or_else(|| o.as_str().map(str::to_owned))
            })
            .or_else(|| Some("Tool execution failed".into()))
    } else {
        None
    };

    Some(ArtifactMeta {
        id,
        call_id: call_id.clone(),
        name,
        title,
        kind,
        mime,
        bytes,
        version,
        pages,
        path,
        preview,
        source_path,
        inline_content,
        origin,
        tool_name: tool_name.clone(),
        status: *status,
        error_text,
        created_ms: if *started_ms > 0 { *started_ms } else { entry.ts_ms },
    })
}

/// Find all versions of an artifact sharing `name` inside `slice`, sorted ascending by version.
pub fn find_artifact_versions(slice: &SessionSlice, name: &str) -> Vec<ArtifactMeta> {
    let mut versions: Vec<ArtifactMeta> = slice
        .entries
        .iter()
        .filter(|e| !e.removed)
        .filter_map(extract_artifact_meta)
        .filter(|a| a.name == name)
        .collect();
    versions.sort_by_key(|a| (a.version, a.created_ms));
    versions
}

/// Kind glyph matching `ArtifactCard.tsx`'s `GLYPH` map for all 17 artifact kinds.
pub fn kind_icon(kind: &str, size: f32, color: Color) -> El {
    match kind {
        "markdown" | "typst" => icons::file_text(size, color),
        "text" | "app" => icons::file_code(size, color),
        "csv" => icons::file_spreadsheet(size, color),
        "image" | "svg" => icons::image(size, color),
        "video" => icons::film(size, color),
        "audio" => icons::audio_lines(size, color),
        "pdf" => icons::book_open(size, color),
        "html" | "webarchive" => icons::globe(size, color),
        "archive" => icons::file_archive(size, color),
        "mermaid" => icons::workflow(size, color),
        "model" | "scene" => icons::box_icon(size, color),
        _ => icons::file(size, color),
    }
}

/// Open (or retarget) the session's `Artifact` tile (`tiles/open.ts` contract `{ callId }`),
/// falling back to `slice.artifact_panel_call_id` sheet when no tiling layout is active.
pub fn show_artifact(s: &mut State, session_id: &str, call_id: &str, title: &str, tx: &mut Tx) {
    if !s.panes.leaves.is_empty() {
        let _ = crate::panes::open_tile(
            s,
            TileKind::Artifact,
            session_id.to_owned(),
            Some(format!("artifact:{session_id}")),
            title.to_owned(),
            serde_json::json!({ "callId": call_id }),
            Some(DropEdge::Right),
            tx,
        );
    } else if let Some(slice) = s.session.slices.get_mut(session_id) {
        slice.artifact_panel_call_id = Some(call_id.to_owned());
    }
}

// ---------------------------------------------------------------------------
// Async RPC caches for ArtifactBytes, GetArtifact, and GetArtifactListing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum BytesState {
    Loading,
    Ready { bytes: Arc<[u8]>, mime: String },
    Error(String),
}

fn bytes_cache() -> &'static Mutex<HashMap<String, BytesState>> {
    static MAP: OnceLock<Mutex<HashMap<String, BytesState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ensure_artifact_bytes(
    s: &State,
    artifact_id: &str,
    session_id: &str,
    rev_key: &str,
) -> BytesState {
    let cache_key = format!("{session_id}:{artifact_id}");
    if let Ok(map) = bytes_cache().lock() {
        if let Some(st) = map.get(&cache_key) {
            return st.clone();
        }
    }
    if let Ok(mut map) = bytes_cache().lock() {
        if map.len() > 64 {
            map.clear();
        }
        map.insert(cache_key.clone(), BytesState::Loading);
    }

    let ck = cache_key;
    let rk = rev_key.to_owned();
    let sid = if session_id.is_empty() {
        None
    } else {
        Some(session_id.to_owned())
    };
    s.rpc.call_map::<methods::ArtifactBytes, BytesState>(
        (artifact_id.to_owned(), sid),
        |payload| match b64_decode(&payload.bytes) {
            Some(raw) => BytesState::Ready {
                bytes: Arc::from(raw),
                mime: payload.mime,
            },
            None => BytesState::Error("Failed to decode artifact base64 payload".into()),
        },
        move |st, res, _tx| {
            let next = match res {
                Ok(ready_or_err) => ready_or_err,
                Err(e) => BytesState::Error(e.message),
            };
            if let Ok(mut map) = bytes_cache().lock() {
                map.insert(ck, next);
            }
            let rev = st.ui.highlighted_index(&rk);
            st.ui.set_highlighted_index(&rk, rev.wrapping_add(1));
        },
    );
    BytesState::Loading
}

#[derive(Clone, Debug)]
enum ListingState {
    Loading,
    Ready(types::ArchiveListing),
    Error(String),
}

fn listing_cache() -> &'static Mutex<HashMap<String, ListingState>> {
    static MAP: OnceLock<Mutex<HashMap<String, ListingState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ensure_archive_listing(s: &State, archive_id: &str, rev_key: &str) -> ListingState {
    if let Ok(map) = listing_cache().lock() {
        if let Some(st) = map.get(archive_id) {
            return st.clone();
        }
    }
    if let Ok(mut map) = listing_cache().lock() {
        map.insert(archive_id.to_owned(), ListingState::Loading);
    }
    let aid = archive_id.to_owned();
    let rk = rev_key.to_owned();
    s.rpc
        .call::<methods::GetArtifactListing>((archive_id.to_owned(), None), move |st, res, _tx| {
            let next = match res {
                Ok(listing) => ListingState::Ready(listing),
                Err(e) => ListingState::Error(e.message),
            };
            if let Ok(mut map) = listing_cache().lock() {
                map.insert(aid, next);
            }
            let rev = st.ui.highlighted_index(&rk);
            st.ui.set_highlighted_index(&rk, rev.wrapping_add(1));
        });
    ListingState::Loading
}

fn pdf_cache() -> &'static Mutex<HashMap<String, Result<Arc<PdfPreview>, String>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Result<Arc<PdfPreview>, String>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pdf_page_cache() -> &'static Mutex<HashMap<(String, usize, u32), Option<Pixels>>> {
    static MAP: OnceLock<Mutex<HashMap<(String, usize, u32), Option<Pixels>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn open_pdf_cached(key: &str, bytes: Arc<[u8]>) -> Result<Arc<PdfPreview>, String> {
    if let Ok(map) = pdf_cache().lock() {
        if let Some(hit) = map.get(key) {
            return hit.clone();
        }
    }
    let opened = PdfPreview::open(bytes)
        .map(Arc::new)
        .map_err(|e| format!("{e:?}"));
    if let Ok(mut map) = pdf_cache().lock() {
        if map.len() > 16 {
            map.clear();
        }
        map.insert(key.to_owned(), opened.clone());
    }
    opened
}

fn raster_pdf_page_cached(key: &str, doc: &PdfPreview, page_idx: usize, max_edge: u32) -> Option<Pixels> {
    let ck = (key.to_owned(), page_idx, max_edge);
    if let Ok(map) = pdf_page_cache().lock() {
        if let Some(hit) = map.get(&ck) {
            return hit.clone();
        }
    }
    let px = doc
        .rasterize(page_idx, max_edge)
        .ok()
        .map(|img| Pixels::from_rgba(img.width, img.height, img.rgba));
    if let Ok(mut map) = pdf_page_cache().lock() {
        if map.len() > 48 {
            map.clear();
        }
        map.insert(ck, px.clone());
    }
    px
}

// ---------------------------------------------------------------------------
// Frozen seam 1: `view_panel` (Artifact tile body & ArtifactPanel sheet body)
// ---------------------------------------------------------------------------

/// Frozen seam (`CONTRACT.md`): full artifact viewer panel for `(session_id, call_id)`.
pub fn view_panel(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    call_id: &str,
) -> El {
    let t = tok(cx);
    let panel_key = format!("artpanel:{session_id}:{call_id}");
    let ver_sel_key = format!("artpanel:ver:{panel_key}");
    let rev_key = format!("artpanel:rev:{panel_key}");
    let _rev = s.ui.highlighted_index(&rev_key);

    // Resolve active artifact from session slice entries (honoring version switcher).
    let active_call_id = s
        .ui
        .highlighted(&ver_sel_key)
        .map(str::to_owned)
        .unwrap_or_else(|| call_id.to_owned());

    let slice = s.session.slices.get(session_id);
    let art_opt = slice.and_then(|sl| {
        sl.entries
            .iter()
            .filter(|e| !e.removed)
            .filter_map(extract_artifact_meta)
            .find(|a| a.call_id == active_call_id || a.id == active_call_id)
            .or_else(|| {
                sl.entries
                    .iter()
                    .filter(|e| !e.removed)
                    .filter_map(extract_artifact_meta)
                    .find(|a| a.call_id == call_id || a.id == call_id)
            })
    });

    let Some(art) = art_opt else {
        return col()
            .key(format!("artpanel:empty:{panel_key}"))
            .w_full()
            .h_full()
            .grow(1.0)
            .center()
            .gap(sp(2.0))
            .padding(sp(6.0))
            .fill(t.bg_page)
            .child(icons::file_search(24.0, t.fg_tertiary))
            .child(
                text("Artifact not found in this session")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text(format!("call_id: {call_id}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    };

    let versions = slice
        .map(|sl| find_artifact_versions(sl, &art.name))
        .unwrap_or_default();

    let src_key = format!("artpanel:src:{panel_key}");
    let copied_key = format!("artpanel:copied:{panel_key}");
    let show_source = s.ui.is_open(&src_key);
    let copied = s.ui.is_open(&copied_key);

    // Resolve payload bytes either from inline_content or via `ArtifactBytes` RPC.
    let bytes_state = if let Some(ref inline) = art.inline_content {
        BytesState::Ready {
            bytes: Arc::from(inline.as_bytes().to_vec()),
            mime: art.mime.clone(),
        }
    } else if matches!(art.kind.as_str(), "typst" | "archive") {
        // Typst opens via TypstDocOpen, Archive opens via GetArtifactListing.
        BytesState::Ready {
            bytes: Arc::from(Vec::new()),
            mime: art.mime.clone(),
        }
    } else {
        ensure_artifact_bytes(s, &art.id, session_id, &rev_key)
    };

    let header = build_panel_header(
        s,
        cx,
        t,
        &panel_key,
        &ver_sel_key,
        &src_key,
        &copied_key,
        &art,
        &versions,
        show_source,
        copied,
        &bytes_state,
        session_id,
    );

    let body = if art.status == ToolStatus::Running {
        col()
            .key(format!("artpanel:run:{panel_key}"))
            .w_full()
            .grow(1.0)
            .center()
            .gap(sp(2.0))
            .child(icons::loader_circle(18.0, t.fg_accent))
            .child(
                text("Generating artifact…")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
    } else if let Some(ref err) = art.error_text {
        col()
            .key(format!("artpanel:err:{panel_key}"))
            .w_full()
            .grow(1.0)
            .padding(sp(4.0))
            .gap(sp(2.0))
            .child(
                row()
                    .items_center()
                    .gap(sp(2.0))
                    .child(icons::alert_triangle(16.0, t.status_danger_fg))
                    .child(
                        text("Artifact error")
                            .font(text_sm(weight::SEMIBOLD))
                            .color(t.status_danger_fg),
                    ),
            )
            .child(
                text(err)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            )
    } else {
        render_artifact_body(
            s,
            cx,
            t,
            &panel_key,
            &art,
            &bytes_state,
            show_source,
            session_id,
        )
    };

    col()
        .key(panel_key)
        .w_full()
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .child(header)
        .child(body)
}

/// Right-side `Sheet` overlay for `slice.artifact_panel_call_id` (non-tiled fallback).
pub fn view_sheet(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let call_id = s
        .session
        .slices
        .get(session_id)
        .and_then(|sl| sl.artifact_panel_call_id.clone());
    let Some(cid) = call_id else {
        return el().key(format!("artsheet:closed:{session_id}"));
    };
    let sid = session_id.to_owned();
    let body = view_panel(s, cx, session_id, &cid);
    sheet_with(
        cx,
        format!("artsheet:{session_id}"),
        true,
        body,
        SheetProps::default()
            .side(SheetSide::Right)
            .width(680.0)
            .gap(0.0)
            .a11y_label("Artifact panel")
            .on_close(move |st, _tx| {
                if let Some(sl) = st.session.slices.get_mut(&sid) {
                    sl.artifact_panel_call_id = None;
                }
            }),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_panel_header(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    panel_key: &str,
    ver_sel_key: &str,
    src_key: &str,
    copied_key: &str,
    art: &ArtifactMeta,
    versions: &[ArtifactMeta],
    show_source: bool,
    copied: bool,
    bytes_state: &BytesState,
    session_id: &str,
) -> El {
    let mut hdr = row()
        .key(format!("artpanel:hdr:{panel_key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.0))
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    // Kind icon + Title + subtitle meta
    let mut meta_parts = vec![art.name.clone(), art.kind.to_ascii_uppercase()];
    if let Some(p) = art.pages {
        meta_parts.push(format!("{p} pages"));
    }
    if art.bytes > 0 {
        meta_parts.push(format_bytes(art.bytes));
    }

    hdr = hdr
        .child(kind_icon(&art.kind, 15.0, t.fg_secondary))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(&art.title)
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(
                    text(meta_parts.join(" · "))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate(),
                ),
        );

    // Version switcher dropdown when multiple versions exist
    if versions.len() > 1 {
        let ver_menu_key = format!("artpanel:vmenu:{panel_key}");
        let trigger = button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::chevron_down(11.0, t.fg_secondary),
                text: format!("v{}", art.version),
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{ver_menu_key}:trig"))
                .has_svg(true),
        )
        .press_on_return();

        let entries: Vec<DropdownEntry> = versions
            .iter()
            .rev()
            .map(|v| {
                let vsk = ver_sel_key.to_owned();
                let cid = v.call_id.clone();
                let active = v.call_id == art.call_id;
                DropdownEntry::Item(dropdown_menu_item(
                    cx,
                    &ver_menu_key,
                    format!("v{}", v.version),
                    format!("v{} · {}", v.version, format_bytes(v.bytes)),
                    DropdownMenuItemProps::default().icon(if active {
                        icons::check(12.0, t.fg_accent)
                    } else {
                        icons::file(12.0, t.fg_tertiary)
                    }),
                    move |st, _tx| {
                        st.ui.set_highlighted(&vsk, cid.clone());
                    },
                ))
            })
            .collect();
        hdr = hdr.child(dropdown_menu(s, cx, &ver_menu_key, trigger, entries));
    } else if art.version > 1 {
        hdr = hdr.child(badge(cx, format!("v{}", art.version), BadgeVariant::Secondary));
    }

    // Preview | Source segmented toggle for text-backed kinds
    if art.is_text_kind() && !matches!(art.kind.as_str(), "typst" | "mermaid") {
        let sk_prev = src_key.to_owned();
        let sk_src = src_key.to_owned();
        let seg = row()
            .key(format!("artpanel:seg:{panel_key}"))
            .items_center()
            .gap(2.0)
            .padding(2.0)
            .radius(radius::SM)
            .fill(t.bg_layer_2)
            .child(
                button_with(
                    cx,
                    ButtonContent::Text("Preview".into()),
                    ButtonProps::new(
                        if !show_source {
                            ButtonVariant::Secondary
                        } else {
                            ButtonVariant::Ghost
                        },
                        ButtonSize::Xs,
                    )
                    .key(format!("artpanel:segp:{panel_key}")),
                )
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.ui.close(&sk_prev);
                }),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::Text("Source".into()),
                    ButtonProps::new(
                        if show_source {
                            ButtonVariant::Secondary
                        } else {
                            ButtonVariant::Ghost
                        },
                        ButtonSize::Xs,
                    )
                    .key(format!("artpanel:segs:{panel_key}")),
                )
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.ui.open(&sk_src);
                }),
            );
        hdr = hdr.child(seg);
    }

    // Copy button (when UTF-8 text is available)
    if let BytesState::Ready { bytes, .. } = bytes_state {
        if art.is_text_kind() && !bytes.is_empty() {
            if let Ok(utf8) = std::str::from_utf8(bytes) {
                let copy_str = utf8.to_owned();
                let ck = copied_key.to_owned();
                hdr = hdr.child(tooltip(
                    button_with(
                        cx,
                        ButtonContent::Icon(if copied {
                            icons::check(13.0, t.status_success_fg)
                        } else {
                            icons::copy(13.0, t.fg_secondary)
                        }),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("artpanel:copy:{panel_key}"))
                            .a11y_label("Copy contents"),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        tx.copy(copy_str.clone());
                        st.ui.open(&ck);
                    }),
                    if copied { "Copied" } else { "Copy" },
                ));
            }
        }
    }

    // Export / Save button
    let dl_name = art.name.clone();
    let dl_ext = art.ext().to_owned();
    let dl_bytes = match bytes_state {
        BytesState::Ready { bytes, .. } if !bytes.is_empty() => Some(bytes.clone()),
        _ => None,
    };
    let art_id_exp = art.id.clone();
    let sid_exp = session_id.to_owned();
    hdr = hdr.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::download(13.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("artpanel:dl:{panel_key}"))
                .a11y_label("Export artifact"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, tx: &mut Tx| {
            if let Some(ref raw) = dl_bytes {
                save_bytes_dialog(tx, &dl_name, "Artifact", &dl_ext, raw.to_vec());
            } else {
                let mut opts = rune::FileDialogOptions::default();
                opts.title = format!("Export {dl_name}");
                opts.file_name = Some(dl_name.clone());
                let aid = art_id_exp.clone();
                let sid = if sid_exp.is_empty() {
                    None
                } else {
                    Some(sid_exp.clone())
                };
                tx.save_file::<State>(opts, move |st2, res, _tx2| {
                    if let Ok(Some(dest)) = res {
                        st2.rpc.fire::<methods::ExportArtifact>((
                            aid.clone(),
                            dest.to_string_lossy().into_owned(),
                            sid.clone(),
                        ));
                    }
                });
                let _ = st;
            }
        }),
        "Export / Save as…",
    ));

    // Open in pane button (when viewing in sheet)
    let sid_pane = session_id.to_owned();
    let cid_pane = art.call_id.clone();
    let title_pane = art.title.clone();
    hdr = hdr.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::panel_right(13.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("artpanel:pane:{panel_key}"))
                .a11y_label("Open in pane"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, tx: &mut Tx| {
            let _ = crate::panes::open_tile(
                st,
                TileKind::Artifact,
                sid_pane.clone(),
                Some(format!("artifact:{sid_pane}")),
                title_pane.clone(),
                serde_json::json!({ "callId": cid_pane }),
                Some(DropEdge::Right),
                tx,
            );
            if let Some(sl) = st.session.slices.get_mut(&sid_pane) {
                sl.artifact_panel_call_id = None;
            }
        }),
        "Open in pane",
    ));

    hdr
}

#[allow(clippy::too_many_arguments)]
fn render_artifact_body(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    panel_key: &str,
    art: &ArtifactMeta,
    bytes_state: &BytesState,
    show_source: bool,
    session_id: &str,
) -> El {
    // Dedicated RPC-driven viewers first
    if art.kind == "typst" {
        return typst_card::view_doc_pane(s, cx, &art.id, &art.title, session_id);
    }
    if art.kind == "archive" || art.kind == "webarchive" {
        return view_archive(s, cx, &art.id, None);
    }
    if art.kind == "model" {
        return model3d_card::view_model(
            s,
            cx,
            &art.id,
            &art.name,
            art.preview.as_deref(),
            session_id,
        );
    }

    match bytes_state {
        BytesState::Loading => col()
            .key(format!("artpanel:load:{panel_key}"))
            .w_full()
            .grow(1.0)
            .center()
            .gap(sp(2.0))
            .child(icons::loader_circle(18.0, t.fg_accent))
            .child(
                text("Loading artifact…")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            ),
        BytesState::Error(msg) => col()
            .key(format!("artpanel:loaderr:{panel_key}"))
            .w_full()
            .grow(1.0)
            .center()
            .padding(sp(6.0))
            .gap(sp(2.0))
            .child(icons::alert_triangle(20.0, t.status_danger_fg))
            .child(
                text("Failed to load artifact")
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.status_danger_fg),
            )
            .child(
                text(msg)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            ),
        BytesState::Ready { bytes, mime } => {
            let dark = cx.system_dark();
            if show_source && art.is_text_kind() {
                let text_src = String::from_utf8_lossy(bytes);
                return render_code_view(cx, t, panel_key, art.lang_hint(), &text_src);
            }

            match art.kind.as_str() {
                "markdown" => {
                    let bhash = hash_bytes(bytes);
                    let blen = bytes.len();
                    rune::memo(
                        format!("artpanel:md:{panel_key}"),
                        (art.id.as_str(), bhash, blen, dark, show_source),
                        || {
                            let md = String::from_utf8_lossy(bytes);
                            let kit = theme_kit::kit(cx);
                            col()
                                .w_full()
                                .grow(1.0)
                                .min_w(0.0)
                                .min_h(0.0)
                                .padding(sp(4.0))
                                .scroll(ScrollSpec::default())
                                .child(Markdown::new(md.into_owned()).selectable(true).build(&kit))
                        },
                    )
                }
                "text" | "app" => {
                    let src = String::from_utf8_lossy(bytes);
                    render_code_view(cx, t, panel_key, art.lang_hint(), &src)
                }
                "csv" => {
                    let src = String::from_utf8_lossy(bytes);
                    let sep = if art.ext().eq_ignore_ascii_case("tsv") {
                        '\t'
                    } else {
                        ','
                    };
                    render_csv_table(t, dark, panel_key, &src, sep)
                }
                "mermaid" => {
                    let src = String::from_utf8_lossy(bytes);
                    mermaid_card::view_fill(s, cx, panel_key, &src, session_id, Some(&art.name))
                }
                "svg" => {
                    let svg_src = String::from_utf8_lossy(bytes);
                    let body = svg_preview_el(t, &format!("artpanel:svg:{panel_key}"), &svg_src, 1400);
                    let mut cfg = DiagramFrameConfig::new(panel_key, "SVG", session_id);
                    cfg.name = art.name.trim_end_matches(".svg");
                    cfg.svg = Some(&svg_src);
                    cfg.fill = true;
                    view_frame_ext(s, cx, cfg, body)
                }
                "image" => render_image_viewer(t, dark, panel_key, bytes, &art.name),
                "pdf" => render_pdf_viewer(s, cx, t, panel_key, bytes.clone()),
                "html" => {
                    let html = String::from_utf8_lossy(bytes);
                    view_html_page(s, cx, panel_key, &art.title, &html, session_id, 900.0)
                }
                "scene" => {
                    let src = String::from_utf8_lossy(bytes);
                    model3d_card::view_scene(s, cx, &art.id, &art.name, &src, session_id)
                }
                _ => render_binary_fallback(cx, t, panel_key, art, mime, bytes.clone()),
            }
        }
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn hash_str(s: &str) -> u64 {
    hash_bytes(s.as_bytes())
}

fn render_code_view(cx: &Cx<State>, t: &Tok, key: &str, lang: &str, src: &str) -> El {
    let dark = cx.system_dark();
    let src_hash = hash_str(src);
    rune::memo(
        format!("artpanel:code:{key}"),
        (src_hash, src.len(), lang, dark),
        || {
            let kit = theme_kit::kit(cx);
            // Use rune_kit::Markdown fenced code block for built-in syntax highlighting via `rune_kit::syntax`.
            let fenced = format!("```{lang}\n{src}\n```");
            col()
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .padding(sp(3.0))
                .fill(t.bg_page)
                .scroll(ScrollSpec::default())
                .child(Markdown::new(fenced).selectable(true).build(&kit))
        },
    )
}

fn parse_csv_rows(src: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row_cells = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut chars = src.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cell.push(c);
            }
        } else if c == '"' && cell.is_empty() {
            in_quotes = true;
        } else if c == delim {
            row_cells.push(std::mem::take(&mut cell));
        } else if c == '\n' {
            row_cells.push(std::mem::take(&mut cell));
            if !(row_cells.len() == 1 && row_cells[0].is_empty()) {
                rows.push(std::mem::take(&mut row_cells));
            } else {
                row_cells.clear();
            }
        } else if c != '\r' {
            cell.push(c);
        }
    }
    if !cell.is_empty() || !row_cells.is_empty() {
        row_cells.push(cell);
        rows.push(row_cells);
    }
    rows
}

fn render_csv_table(t: &Tok, dark: bool, key: &str, src: &str, delim: char) -> El {
    let src_hash = hash_str(src);
    rune::memo(
        format!("csv:wrap:{key}"),
        (src_hash, src.len(), delim, dark),
        || {
            let parsed = parse_csv_rows(src, delim);
            if parsed.is_empty() {
                return col()
                    .w_full()
                    .grow(1.0)
                    .center()
                    .child(
                        text("Empty table")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    );
            }
            let headers = &parsed[0];
            let body_rows = &parsed[1..];
            let col_count = headers.len().max(1);
            let max_display_rows = body_rows.len().min(500);

            let mut hdr_row = row()
                .key(format!("csv:hdr:{key}"))
                .w_full()
                .min_w(0.0)
                .fill(t.bg_layer_2)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_default);

            for (ci, h) in headers.iter().enumerate() {
                hdr_row = hdr_row.child(
                    el().key(format!("csv:h:{key}:{ci}"))
                        .grow(1.0)
                        .min_w(96.0)
                        .px(sp(2.5))
                        .py(sp(1.5))
                        .child(
                            text(h)
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .truncate(),
                        ),
                );
            }

            let mut rows_col = col()
                .key(format!("csv:rows:{key}"))
                .w_full()
                .min_w(0.0);

            for (ri, r) in body_rows.iter().take(max_display_rows).enumerate() {
                let mut r_el = row()
                    .key(format!("csv:r:{key}:{ri}"))
                    .w_full()
                    .min_w(0.0)
                    .fill(if ri % 2 == 1 {
                        t.bg_layer_1
                    } else {
                        t.bg_page
                    })
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

                for ci in 0..col_count {
                    let val = r.get(ci).map(String::as_str).unwrap_or("");
                    r_el = r_el.child(
                        el().key(format!("csv:c:{key}:{ri}:{ci}"))
                            .grow(1.0)
                            .min_w(96.0)
                            .px(sp(2.5))
                            .py(sp(1.5))
                            .child(
                                text(val)
                                    .font(text_xs_mono(weight::NORMAL))
                                    .color(t.fg_primary)
                                    .truncate(),
                            ),
                    );
                }
                rows_col = rows_col.child(r_el);
            }

            let footer = row()
                .key(format!("csv:foot:{key}"))
                .w_full()
                .items_center()
                .px(sp(3.0))
                .py(sp(1.5))
                .fill(t.bg_layer_1)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(if body_rows.len() > max_display_rows {
                        format!(
                            "Showing {} of {} rows · {} columns",
                            max_display_rows,
                            body_rows.len(),
                            col_count
                        )
                    } else {
                        format!("{} rows · {} columns", body_rows.len(), col_count)
                    })
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
                );

            col()
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .child(hdr_row)
                .child(
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec::default())
                        .child(rows_col),
                )
                .child(footer)
        },
    )
}

fn render_image_viewer(t: &Tok, dark: bool, key: &str, bytes: &[u8], name: &str) -> El {
    let bhash = hash_bytes(bytes);
    rune::memo(
        format!("img:wrap:{key}"),
        (bhash, bytes.len(), dark, name),
        || {
            if let Some(px) = decode_raster_pixels(bytes, 1600, 1200) {
                let (pw, ph) = px.size();
                col()
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .min_h(0.0)
                    .center()
                    .gap(sp(2.0))
                    .padding(sp(4.0))
                    .fill(t.bg_layer_1)
                    .scroll(ScrollSpec::default())
                    .child(
                        el().key(format!("img:px:{key}"))
                            .w((pw as f32).min(960.0))
                            .h((ph as f32).min(720.0))
                            .radius(radius::SM)
                            .clip_rounded(radius::SM)
                            .pixels_fit(&px, SurfaceFit::Fit),
                    )
                    .child(
                        text(format!("{name} · {pw} × {ph} px"))
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
            } else {
                col()
                    .w_full()
                    .grow(1.0)
                    .center()
                    .gap(sp(2.0))
                    .child(icons::image(24.0, t.fg_tertiary))
                    .child(
                        text("Unable to decode image preview")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
            }
        },
    )
}

fn render_pdf_viewer(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    bytes: Arc<[u8]>,
) -> El {
    let page_key = format!("pdf:page:{key}");
    match open_pdf_cached(key, bytes) {
        Ok(doc) => {
            let count = doc.page_count().max(1);
            let cur = s.ui.highlighted_index(&page_key).min(count - 1);
            let pk_prev = page_key.clone();
            let pk_next = page_key.clone();

            let nav = row()
                .key(format!("pdf:nav:{key}"))
                .w_full()
                .items_center()
                .gap(sp(2.0))
                .px(sp(3.0))
                .py(sp(1.5))
                .fill(t.bg_layer_2)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(icons::book_open(13.0, t.fg_secondary))
                .child(
                    text("PDF Preview")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::chevron_left(12.0, t.fg_secondary)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("pdf:prev:{key}"))
                            .disabled(cur == 0)
                            .a11y_label("Previous PDF page"),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let c = st.ui.highlighted_index(&pk_prev);
                        st.ui.set_highlighted_index(&pk_prev, c.saturating_sub(1));
                    }),
                )
                .child(
                    text(format!("{} / {}", cur + 1, count))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::chevron_right(12.0, t.fg_secondary)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("pdf:next:{key}"))
                            .disabled(cur + 1 >= count)
                            .a11y_label("Next PDF page"),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let c = st.ui.highlighted_index(&pk_next);
                        st.ui.set_highlighted_index(&pk_next, (c + 1).min(count - 1));
                    }),
                );

            let stage = if let Some(px) = raster_pdf_page_cached(key, &doc, cur, 1400) {
                let (pw, ph) = px.size();
                let scale = (720.0 / (pw as f32).max(1.0)).min(1.0);
                el().key(format!("pdf:pg:{key}:{cur}"))
                    .w((pw as f32) * scale)
                    .h((ph as f32) * scale)
                    .radius(radius::SM)
                    .clip_rounded(radius::SM)
                    .border(1.0, t.border_subtle)
                    .fill(t.bg_page)
                    .pixels_fit(&px, SurfaceFit::Fit)
            } else {
                col()
                    .center()
                    .padding(sp(6.0))
                    .child(
                        text(format!("Unable to rasterize page {}", cur + 1))
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
            };

            col()
                .key(format!("pdf:wrap:{key}"))
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .child(nav)
                .child(
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .items_center()
                        .padding(sp(4.0))
                        .fill(t.bg_layer_1)
                        .scroll(ScrollSpec::default())
                        .child(stage),
                )
        }
        Err(err) => col()
            .key(format!("pdf:err:{key}"))
            .w_full()
            .grow(1.0)
            .center()
            .gap(sp(2.0))
            .padding(sp(6.0))
            .child(icons::book_open(22.0, t.fg_tertiary))
            .child(
                text("PDF preview unavailable")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text(err)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            ),
    }
}

fn render_binary_fallback(
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    art: &ArtifactMeta,
    mime: &str,
    bytes: Arc<[u8]>,
) -> El {
    let dl_name = art.name.clone();
    let dl_ext = art.ext().to_owned();
    col()
        .key(format!("bin:wrap:{key}"))
        .w_full()
        .grow(1.0)
        .center()
        .gap(sp(3.0))
        .padding(sp(6.0))
        .child(kind_icon(&art.kind, 32.0, t.fg_tertiary))
        .child(
            text(&art.name)
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(
            text(format!("{mime} · {}", format_bytes(bytes.len() as u64)))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::download(13.0, t.primary_foreground),
                    text: "Download file".into(),
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key(format!("bin:dl:{key}"))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                save_bytes_dialog(tx, &dl_name, "File", &dl_ext, bytes.to_vec());
            }),
        )
}

// ---------------------------------------------------------------------------
// HtmlPage structured preview + Source toggle (port of `HtmlPage.tsx`)
// ---------------------------------------------------------------------------

/// Structured native HTML preview + Page/Source segmented toggle (`HtmlPage.tsx`).
pub fn view_html_page(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    title: &str,
    html: &str,
    _session_id: &str,
    max_height: f32,
) -> El {
    let t = tok(cx);
    let src_key = format!("html:src:{key}");
    let show_src = s.ui.is_open(&src_key);

    let extracted_title = extract_html_tag(html, "title").unwrap_or_else(|| title.to_owned());
    let has_script = html.contains("<script");
    let has_style = html.contains("<style");
    let has_svg = html.contains("<svg");

    let sk_page = src_key.clone();
    let sk_src = src_key.clone();
    let html_copy = html.to_owned();
    let html_dl = html.to_owned();
    let dl_stem = extracted_title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();

    let bar = row()
        .key(format!("html:bar:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(1.5))
        .px(sp(3.0))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::globe(13.0, t.fg_accent))
        .child(
            text(&extracted_title)
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(if has_script {
            badge(cx, "Interactive HTML", BadgeVariant::Outline)
        } else {
            badge(cx, "HTML", BadgeVariant::Secondary)
        })
        .child(spacer())
        .child(
            row()
                .items_center()
                .gap(2.0)
                .padding(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_3)
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Page".into()),
                        ButtonProps::new(
                            if !show_src {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("html:tabp:{key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.close(&sk_page);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Source".into()),
                        ButtonProps::new(
                            if show_src {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("html:tabs:{key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.open(&sk_src);
                    }),
                ),
        )
        .child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::copy(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("html:copy:{key}"))
                    .a11y_label("Copy HTML"),
            )
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                tx.copy(html_copy.clone());
            }),
            "Copy HTML",
        ))
        .child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::download(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("html:dl:{key}"))
                    .a11y_label("Save HTML"),
            )
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                save_bytes_dialog(
                    tx,
                    &format!("{}.html", if dl_stem.is_empty() { "page" } else { &dl_stem }),
                    "HTML Page",
                    "html",
                    html_dl.as_bytes().to_vec(),
                );
            }),
            "Save HTML…",
        ));

    let dark = cx.system_dark();
    let body = if show_src {
        render_code_view(cx, t, &format!("htmlsrc:{key}"), "html", html)
    } else {
        // Render embedded inline <svg> if present, plus clean Markdown projection of HTML prose.
        let html_hash = hash_str(html);
        rune::memo(
            format!("html:prevwrap:{key}"),
            (html_hash, html.len(), dark, max_height.to_bits(), has_svg, has_style),
            || {
                let mut preview_col = col()
                    .key(format!("html:prev:{key}"))
                    .w_full()
                    .min_w(0.0)
                    .padding(sp(4.0))
                    .gap(sp(2.5))
                    .fill(t.bg_page);

                if has_svg {
                    if let Some(svg_frag) = extract_raw_svg(html) {
                        preview_col = preview_col.child(
                            col()
                                .w_full()
                                .center()
                                .padding(sp(2.0))
                                .radius(radius::SM)
                                .border(1.0, t.border_subtle)
                                .fill(t.bg_layer_1)
                                .child(svg_preview_el(t, &format!("html:svg:{key}"), &svg_frag, 960)),
                        );
                    }
                }

                let prose_md = html_to_readable_markdown(html);
                if !prose_md.trim().is_empty() {
                    let kit = theme_kit::kit(cx);
                    preview_col =
                        preview_col.child(Markdown::new(prose_md).selectable(true).build(&kit));
                } else {
                    preview_col = preview_col.child(
                        row()
                            .items_center()
                            .gap(sp(2.0))
                            .child(icons::code(14.0, t.fg_tertiary))
                            .child(
                                text(format!(
                                    "Self-contained HTML document ({}{})",
                                    format_bytes(html.len() as u64),
                                    if has_style { ", styled" } else { "" }
                                ))
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary),
                            ),
                    );
                }

                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .max_h(max_height)
                    .scroll(ScrollSpec::default())
                    .child(preview_col)
            },
        )
    };

    col()
        .key(format!("html:card:{key}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(bar)
        .child(body)
}

fn extract_html_tag(html: &str, tag: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start_idx = lower.find(&open)?;
    let content_start = lower[start_idx..].find('>')? + start_idx + 1;
    let content_end = lower[content_start..].find(&close)? + content_start;
    let inner = html[content_start..content_end].trim();
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_owned())
    }
}

fn extract_raw_svg(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<svg")?;
    let end = lower[start..].find("</svg>")? + start + 6;
    Some(html[start..end].to_owned())
}

fn html_to_readable_markdown(html: &str) -> String {
    // Strip <script>, <style>, <svg>, <head> blocks and convert core structural tags to Markdown.
    let mut cleaned = html.to_owned();
    for tag in ["script", "style", "head", "svg"] {
        loop {
            let lower = cleaned.to_ascii_lowercase();
            let Some(s) = lower.find(&format!("<{tag}")) else { break };
            let end_tag = format!("</{tag}>");
            if let Some(e_rel) = lower[s..].find(&end_tag) {
                cleaned.replace_range(s..s + e_rel + end_tag.len(), "\n");
            } else {
                break;
            }
        }
    }
    let mut out = String::with_capacity(cleaned.len().min(8192));
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in cleaned.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else if ch == '>' && in_tag {
            in_tag = false;
            let name = tag_buf
                .trim()
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            match name.as_str() {
                "h1" => out.push_str("\n# "),
                "h2" => out.push_str("\n## "),
                "h3" => out.push_str("\n### "),
                "li" => out.push_str("\n- "),
                "p" | "div" | "tr" | "br" | "br/" | "section" | "article" => out.push('\n'),
                "td" | "th" => out.push_str("  "),
                _ => {}
            }
        } else if !in_tag {
            out.push(ch);
        } else {
            tag_buf.push(ch);
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&nbsp;", " ")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

// ---------------------------------------------------------------------------
// Frozen seam 2: `view_archive` (port of `components/artifacts/ArchiveView.tsx`)
// ---------------------------------------------------------------------------

/// Frozen seam (`CONTRACT.md`): archive member tree & web-archive snapshot viewer.
pub fn view_archive(
    s: &State,
    cx: &mut Cx<State>,
    archive_id: &str,
    snapshot_id: Option<&str>,
) -> El {
    let t = tok(cx);
    let rev_key = format!("arch:rev:{archive_id}");
    let _rev = s.ui.highlighted_index(&rev_key);
    let state = ensure_archive_listing(s, archive_id, &rev_key);

    let header = row()
        .key(format!("arch:hdr:{archive_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.0))
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::file_archive(15.0, t.fg_accent))
        .child(
            text(format!("Archive {archive_id}"))
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(if let Some(snap) = snapshot_id {
            badge(cx, format!("snapshot {snap}"), BadgeVariant::Outline)
        } else {
            el()
        })
        .child(spacer());

    let body = match state {
        ListingState::Loading => col()
            .key(format!("arch:load:{archive_id}"))
            .w_full()
            .grow(1.0)
            .center()
            .gap(sp(2.0))
            .child(icons::loader_circle(18.0, t.fg_accent))
            .child(
                text("Reading archive listing…")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            ),
        ListingState::Error(err) => col()
            .key(format!("arch:err:{archive_id}"))
            .w_full()
            .grow(1.0)
            .center()
            .padding(sp(6.0))
            .gap(sp(2.0))
            .child(icons::alert_triangle(20.0, t.status_danger_fg))
            .child(
                text("Archive listing unavailable")
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.status_danger_fg),
            )
            .child(
                text(err)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            ),
        ListingState::Ready(listing) => render_archive_tree(s, cx, t, archive_id, &listing),
    };

    col()
        .key(format!("arch:root:{archive_id}"))
        .w_full()
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .child(header)
        .child(body)
}

fn render_archive_tree(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    archive_id: &str,
    listing: &types::ArchiveListing,
) -> El {
    // Summary bar (format, entries count, total size, encrypted/truncated warnings, manifest badge)
    let mut summary = row()
        .key(format!("arch:sum:{archive_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if let Some(ref fmt) = listing.format {
        summary = summary.child(badge(cx, fmt.to_ascii_uppercase(), BadgeVariant::Secondary));
    }
    summary = summary.child(
        text(format!(
            "{} items · {}",
            listing.total_entries,
            format_bytes(listing.total_size)
        ))
        .font(text_xs_mono(weight::NORMAL))
        .color(t.fg_secondary),
    );
    if listing.encrypted > 0 {
        summary = summary.child(badge(
            cx,
            format!("{} encrypted", listing.encrypted),
            BadgeVariant::Destructive,
        ));
    }
    if listing.truncated {
        summary = summary.child(badge(
            cx,
            format!("first {} shown", listing.entries.len()),
            BadgeVariant::Outline,
        ));
    }
    if let Some(ref manifest) = listing.manifest {
        summary = summary
            .child(spacer())
            .child(badge(cx, format!("manifest: {manifest}"), BadgeVariant::Outline));
    }

    // Group entries by top-level directory for collapsible tree browsing.
    let mut folders: BTreeMap<String, Vec<&types::ArchiveEntry>> = BTreeMap::new();
    for entry in &listing.entries {
        let trimmed = entry.path.trim_start_matches("./").trim_start_matches('/');
        let folder = trimmed
            .split_once('/')
            .map(|(dir, _)| dir.to_owned())
            .unwrap_or_else(|| ".".into());
        folders.entry(folder).or_default().push(entry);
    }

    let mut list = col()
        .key(format!("arch:list:{archive_id}"))
        .w_full()
        .min_w(0.0)
        .padding(sp(2.0))
        .gap(2.0);

    for (folder, entries) in &folders {
        if folder != "." {
            let fkey = format!("arch:fold:{archive_id}:{folder}");
            let collapsed = s.ui.is_open(&fkey);
            let fk = fkey.clone();
            let folder_size: u64 = entries.iter().map(|e| e.size).sum();

            list = list.child(
                row()
                    .key(format!("arch:dir:{archive_id}:{folder}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(sp(2.0))
                    .px(sp(2.0))
                    .py(sp(1.5))
                    .radius(radius::SM)
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .child(if collapsed {
                        icons::chevron_right(12.0, t.fg_tertiary)
                    } else {
                        icons::chevron_down(12.0, t.fg_tertiary)
                    })
                    .child(if collapsed {
                        icons::folder(13.0, t.fg_accent)
                    } else {
                        icons::folder_open(13.0, t.fg_accent)
                    })
                    .child(
                        text(folder)
                            .font(text_xs_mono(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate(),
                    )
                    .child(spacer())
                    .child(
                        text(format!("{} files · {}", entries.len(), format_bytes(folder_size)))
                            .font(text_px(10.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.toggle(&fk);
                    }),
            );

            if collapsed {
                continue;
            }
        }

        for (idx, e) in entries.iter().enumerate() {
            if e.is_dir {
                continue;
            }
            let indent = if folder == "." { sp(2.0) } else { sp(7.0) };
            let display = if folder == "." {
                e.path.as_str()
            } else {
                e.path
                    .trim_start_matches("./")
                    .trim_start_matches('/')
                    .strip_prefix(folder)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .unwrap_or(&e.path)
            };
            list = list.child(
                row()
                    .key(format!("arch:item:{archive_id}:{folder}:{idx}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(sp(2.0))
                    .pl(indent)
                    .pr(sp(2.0))
                    .py(sp(1.0))
                    .radius(radius::SM)
                    .hover_fill(t.bg_layer_1)
                    .child(kind_icon(infer_kind_from_name(display, ""), 12.0, t.fg_tertiary))
                    .child(
                        text(display)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate(),
                    )
                    .child(spacer())
                    .child(
                        text(format_bytes(e.size))
                            .font(text_px(10.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        }
    }

    col()
        .key(format!("arch:tree:{archive_id}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(summary)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

// ---------------------------------------------------------------------------
// ArtifactsCard tray (port of `components/chat/ArtifactsCard.tsx`)
// ---------------------------------------------------------------------------

/// Session artifacts summary tray card (`ArtifactsCard.tsx`): shows newest artifact row
/// and expandable list of all artifacts produced in `session_id`.
pub fn view_artifacts_card(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let Some(slice) = s.session.slices.get(session_id) else {
        return el().key(format!("arttray:none:{session_id}"));
    };

    // Keep latest version per artifact name, sorted newest first.
    let mut by_name: HashMap<String, ArtifactMeta> = HashMap::new();
    for a in slice
        .entries
        .iter()
        .filter(|e| !e.removed)
        .filter_map(extract_artifact_meta)
    {
        by_name
            .entry(a.name.clone())
            .and_modify(|prev| {
                if a.version >= prev.version {
                    *prev = a.clone();
                }
            })
            .or_insert(a);
    }
    if by_name.is_empty() {
        return el().key(format!("arttray:empty:{session_id}"));
    }

    let mut items: Vec<ArtifactMeta> = by_name.into_values().collect();
    items.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));

    let open_key = format!("arttray:open:{session_id}");
    let expanded = s.ui.is_open(&open_key);
    let ok = open_key.clone();

    let header = row()
        .key(format!("arttray:hdr:{session_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.0))
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(if expanded {
            icons::chevron_down(12.0, t.fg_tertiary)
        } else {
            icons::chevron_right(12.0, t.fg_tertiary)
        })
        .child(icons::layers(13.0, t.fg_secondary))
        .child(
            text(format!(
                "Artifacts ({})",
                items.len()
            ))
            .font(text_xs(weight::SEMIBOLD))
            .color(t.fg_primary),
        )
        .child(spacer())
        .child(
            text(items[0].title.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            st.ui.toggle(&ok);
        });

    let mut card = col()
        .key(format!("arttray:card:{session_id}"))
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1)
        .child(header);

    if expanded {
        let mut list = col()
            .key(format!("arttray:list:{session_id}"))
            .w_full()
            .min_w(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .padding(sp(1.5))
            .gap(2.0);

        for a in &items {
            let sid = session_id.to_owned();
            let cid = a.call_id.clone();
            let ttl = a.title.clone();
            list = list.child(
                row()
                    .key(format!("arttray:row:{session_id}:{}", a.call_id))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(sp(2.0))
                    .px(sp(2.0))
                    .py(sp(1.5))
                    .radius(radius::SM)
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .child(kind_icon(&a.kind, 13.0, t.fg_secondary))
                    .child(
                        text(&a.title)
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary)
                            .truncate(),
                    )
                    .child(if a.version > 1 {
                        badge(cx, format!("v{}", a.version), BadgeVariant::Secondary)
                    } else {
                        el()
                    })
                    .child(spacer())
                    .child(
                        text(format_bytes(a.bytes))
                            .font(text_px(10.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        show_artifact(st, &sid, &cid, &ttl, tx);
                    }),
            );
        }
        card = card.child(list);
    }

    card
}
