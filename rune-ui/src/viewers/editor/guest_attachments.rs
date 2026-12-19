//! Shared/guest document attachment resolver (LRU cache over `DocGetAttachment`)
//! and compact attachment chip strip.
//!
//! Owned by lane `viewer-editor-chrome`.
//! Port of `crates/desktop/ui/src/components/editor/guestAttachments.ts` plus the
//! compact document attachment strip UI.

#![allow(dead_code, unused_imports, unused_variables)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use base64::Engine as _;
use rune::{
    Cursor, Cx, El, FileDialogOptions, ImageLimits, Pixels, Side, Tx, el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::{radius, text_xs, text_xs_mono, tok, weight};
use crate::ui::{TooltipOptions, tooltip_with};
use crate::wire::methods;

use super::blocks::{DocBlock, DocBlockKind};

/// Default maximum cached attachment payloads across documents (matches `DEFAULT_LRU_MAX` in
/// `guestAttachments.ts`).
pub const DEFAULT_LRU_MAX: usize = 50;

// ---------------------------------------------------------------------------
// URL & MIME helpers (parity with `guestAttachments.ts`)
// ---------------------------------------------------------------------------

/// Returns `true` if `url` is a relative document attachment path (`attachments/<file>`)
/// with no traversal segments and no URL scheme.
pub fn is_attachment_path(url: &str) -> bool {
    if url.is_empty() || url.contains("://") || url.contains('\\') {
        return false;
    }
    if !url.starts_with("attachments/") {
        return false;
    }
    let rest = &url["attachments/".len()..];
    if rest.is_empty() {
        return false;
    }
    !rest.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

/// Returns `true` if `url` should pass through directly without `DocGetAttachment` resolution
/// (external HTTP/HTTPS URLs, data/blob/file URIs, or absolute paths).
pub fn is_passthrough_url(url: &str) -> bool {
    url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("data:")
        || url.starts_with("blob:")
        || url.starts_with("file:")
        || url.starts_with('/')
}

/// Maps a file extension on `path` to a MIME type (mirrors `MIME_BY_EXT` in `guestAttachments.ts`).
pub fn mime_for_path(path: &str) -> &'static str {
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    let ext = clean
        .rsplit('.')
        .next()
        .filter(|e| *e != clean)
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("ts" | "tsx") => "text/typescript",
        Some("zip") => "application/zip",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        _ => "application/octet-stream",
    }
}

/// Returns `true` when `path` resolves to an `image/*` MIME type.
pub fn is_image_path(path: &str) -> bool {
    mime_for_path(path).starts_with("image/")
}

/// Extracts a clean display filename from an attachment path or URL.
pub fn basename_for_url(url: &str) -> String {
    let clean = url.split(['?', '#']).next().unwrap_or(url);
    let last = clean.rsplit('/').next().unwrap_or(clean).trim();
    if last.is_empty() {
        "attachment".to_owned()
    } else {
        last.to_owned()
    }
}

/// Formats a byte size cleanly (`0 B`, `842 B`, `12.4 KB`, `3.2 MB`, `1.1 GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

// ---------------------------------------------------------------------------
// Thread-local insertion-ordered LRU cache (matches `createGuestAttachmentResolver`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CacheKey {
    doc_id: String,
    url: String,
}

impl CacheKey {
    fn new(doc_id: &str, url: &str) -> Self {
        Self {
            doc_id: doc_id.to_owned(),
            url: url.to_owned(),
        }
    }
}

#[derive(Clone)]
struct CachedAttachment {
    bytes: Vec<u8>,
    mime: String,
    pixels: Option<Pixels>,
}

struct AttachmentCache {
    /// Ordered oldest -> newest; capped at `max_entries`.
    entries: Vec<(CacheKey, CachedAttachment)>,
    in_flight: BTreeSet<CacheKey>,
    last_errors: BTreeMap<CacheKey, String>,
    max_entries: usize,
}

impl Default for AttachmentCache {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            in_flight: BTreeSet::new(),
            last_errors: BTreeMap::new(),
            max_entries: DEFAULT_LRU_MAX,
        }
    }
}

impl AttachmentCache {
    fn get_and_touch(&mut self, key: &CacheKey) -> Option<CachedAttachment> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let item = self.entries.remove(pos);
        let cloned = item.1.clone();
        self.entries.push(item);
        Some(cloned)
    }

    fn peek(&self, key: &CacheKey) -> Option<&CachedAttachment> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn insert(&mut self, key: CacheKey, entry: CachedAttachment) {
        self.in_flight.remove(&key);
        self.last_errors.remove(&key);
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        }
        self.entries.push((key, entry));
        while self.entries.len() > self.max_entries {
            self.entries.remove(0);
        }
    }

    fn record_failure(&mut self, key: &CacheKey, err: String) {
        // Never cache failures so a subsequent retry re-fetches cleanly.
        self.in_flight.remove(key);
        self.last_errors.insert(key.clone(), err);
    }

    fn clear_doc(&mut self, doc_id: &str) {
        self.entries.retain(|(k, _)| k.doc_id != doc_id);
        self.in_flight.retain(|k| k.doc_id != doc_id);
        self.last_errors.retain(|k, _| k.doc_id != doc_id);
    }

    fn clear_all(&mut self) {
        self.entries.clear();
        self.in_flight.clear();
        self.last_errors.clear();
    }
}

thread_local! {
    static ATTACHMENT_CACHE: RefCell<AttachmentCache> = RefCell::new(AttachmentCache::default());
}

/// Decodes raw image bytes (raster or SVG) into Rune [`Pixels`].
/// Intended to run on a background worker thread via [`crate::bg::spawn_then`].
pub(crate) fn decode_image_bytes(bytes: &[u8], mime: &str) -> Option<Pixels> {
    if bytes.is_empty() {
        return None;
    }
    let is_svg = mime.contains("svg")
        || bytes
            .iter()
            .take(96)
            .position(|&b| b == b'<')
            .is_some_and(|i| bytes[i..].starts_with(b"<svg") || bytes[i..].starts_with(b"<?xml"));
    let rgba = if is_svg {
        rune::svg_rgba_with_options(bytes, &rune::SvgRasterOptions::new(1600)).ok()
    } else {
        rune::raster_rgba_contain(bytes, 2048, 2048, ImageLimits::new()).ok()
    };
    rgba.map(|(w, h, data)| Pixels::from_rgba(w, h, data))
}

/// Decodes a `data:<mime>;base64,<payload>` URL into `(mime, raw_bytes)`.
pub(crate) fn decode_data_uri(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let is_base64 = meta.split(';').any(|p| p.eq_ignore_ascii_case("base64"));
    let mime = meta
        .split(';')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let bytes = if is_base64 {
        let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(cleaned.as_bytes())
            .ok()?
    } else {
        payload.as_bytes().to_vec()
    };
    Some((mime, bytes))
}

/// Looks up cached attachment bytes (updating LRU recency).
pub fn resolve_cached_bytes(doc_id: &str, url: &str) -> Option<Vec<u8>> {
    let key = CacheKey::new(doc_id, url);
    ATTACHMENT_CACHE.with(|c| c.borrow_mut().get_and_touch(&key).map(|e| e.bytes))
}

/// Looks up cached decoded image pixels (updating LRU recency).
pub fn resolve_cached_pixels(doc_id: &str, url: &str) -> Option<Pixels> {
    let key = CacheKey::new(doc_id, url);
    ATTACHMENT_CACHE.with(|c| c.borrow_mut().get_and_touch(&key).and_then(|e| e.pixels))
}

/// Looks up cached byte count without cloning payload bytes.
pub fn resolve_cached_len(doc_id: &str, url: &str) -> Option<usize> {
    let key = CacheKey::new(doc_id, url);
    ATTACHMENT_CACHE.with(|c| c.borrow().peek(&key).map(|e| e.bytes.len()))
}

/// Returns `true` if a `DocGetAttachment` fetch is currently in flight for `(doc_id, url)`.
pub fn is_loading(doc_id: &str, url: &str) -> bool {
    let key = CacheKey::new(doc_id, url);
    ATTACHMENT_CACHE.with(|c| c.borrow().in_flight.contains(&key))
}

/// Returns the last fetch error message (if the previous attempt failed), without preventing retry.
pub fn last_error(doc_id: &str, url: &str) -> Option<String> {
    let key = CacheKey::new(doc_id, url);
    ATTACHMENT_CACHE.with(|c| c.borrow().last_errors.get(&key).cloned())
}

/// Inserts pre-decoded attachment bytes into the LRU cache (useful for seeding or tests).
pub fn put_cached_bytes(doc_id: &str, url: &str, bytes: Vec<u8>, pixels: Option<Pixels>) {
    let key = CacheKey::new(doc_id, url);
    let mime = mime_for_path(url).to_owned();
    ATTACHMENT_CACHE.with(|c| {
        c.borrow_mut()
            .insert(key, CachedAttachment { bytes, mime, pixels });
    });
}

/// Clears all cached attachments for a single document (e.g. when a doc unmounts).
pub fn clear_cache_for_doc(doc_id: &str) {
    ATTACHMENT_CACHE.with(|c| c.borrow_mut().clear_doc(doc_id));
}

/// Clears the entire attachment LRU cache.
pub fn clear_all_cache() {
    ATTACHMENT_CACHE.with(|c| c.borrow_mut().clear_all());
}

/// Fetches a document attachment via `DocGetAttachment` (`doc.get_attachment`), decodes base64
/// and rasterizes image payloads off-thread, and stores the result in the 50-entry LRU cache.
///
/// Deduplicates concurrent in-flight requests and never caches failures.
pub fn fetch_attachment(s: &State, doc_id: &str, url: &str) {
    if rune::is_headless() || doc_id.is_empty() || !is_attachment_path(url) {
        return;
    }
    let key = CacheKey::new(doc_id, url);
    let should_dispatch = ATTACHMENT_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.peek(&key).is_some() || cache.in_flight.contains(&key) {
            return false;
        }
        cache.last_errors.remove(&key);
        cache.in_flight.insert(key.clone());
        true
    });
    if !should_dispatch {
        return;
    }

    let doc_owned = doc_id.to_owned();
    let url_owned = url.to_owned();
    let mime = mime_for_path(url).to_owned();
    let decode_img = mime.starts_with("image/");

    s.rpc.call::<methods::DocGetAttachment>(
        (doc_owned.clone(), url_owned.clone()),
        move |_s, res, tx| {
            let key_done = CacheKey::new(&doc_owned, &url_owned);
            match res {
                Ok(b64_payload) => {
                    let mime_bg = mime.clone();
                    let key_bg = key_done.clone();
                    crate::bg::spawn_then(
                        "theuth-doc-attachment-decode",
                        move || -> Result<(Vec<u8>, Option<Pixels>), String> {
                            let cleaned: String = b64_payload
                                .chars()
                                .filter(|c| !c.is_whitespace())
                                .collect();
                            let bytes = base64::engine::general_purpose::STANDARD
                                .decode(cleaned.as_bytes())
                                .map_err(|e| format!("Invalid attachment base64: {e}"))?;
                            let pixels = if decode_img {
                                decode_image_bytes(&bytes, &mime_bg)
                            } else {
                                None
                            };
                            Ok((bytes, pixels))
                        },
                        move |_st_app, decoded_res, tx2| {
                            ATTACHMENT_CACHE.with(|c| {
                                let mut cache = c.borrow_mut();
                                match decoded_res {
                                    Ok((bytes, pixels)) => {
                                        cache.insert(
                                            key_bg,
                                            CachedAttachment {
                                                bytes,
                                                mime: mime.clone(),
                                                pixels,
                                            },
                                        );
                                    }
                                    Err(err) => {
                                        cache.record_failure(&key_bg, err);
                                    }
                                }
                            });
                            tx2.instant();
                        },
                    );
                }
                Err(err) => {
                    ATTACHMENT_CACHE.with(|c| {
                        c.borrow_mut()
                            .record_failure(&key_done, format!("Attachment fetch failed: {err}"));
                    });
                    tx.instant();
                }
            }
        },
    );
}

/// Prompts the user for a save location and writes attachment bytes off-thread.
/// Fetches via `DocGetAttachment` on demand when the attachment is not yet in the LRU cache.
pub fn save_attachment(s: &State, doc_id: &str, url: &str, suggested_name: &str, tx: &mut Tx) {
    let file_name = if suggested_name.trim().is_empty() {
        basename_for_url(url)
    } else {
        suggested_name.trim().to_owned()
    };
    let mut opts = FileDialogOptions::new();
    opts.title = "Save attachment".to_owned();
    opts.file_name = Some(file_name);

    let doc_owned = doc_id.to_owned();
    let url_owned = url.to_owned();
    tx.save_file::<State>(opts, move |st_app, res, tx2| {
        tx2.live_only();
        let Ok(Some(dest)) = res else {
            return;
        };

        // 1. Check LRU cache first.
        if let Some(bytes) = resolve_cached_bytes(&doc_owned, &url_owned) {
            write_bytes_bg(dest, bytes);
            return;
        }

        // 2. Data URI? Decode and write directly.
        if url_owned.starts_with("data:") {
            let uri_bg = url_owned.clone();
            crate::bg::spawn_then(
                "theuth-save-data-attachment",
                move || {
                    let (_, bytes) = decode_data_uri(&uri_bg)
                        .ok_or_else(|| "Invalid data URI attachment".to_owned())?;
                    std::fs::write(&dest, bytes)
                        .map_err(|err| format!("Save attachment failed: {err}"))
                },
                move |app_st, write_res, tx3| {
                    if let Err(msg) = write_res {
                        app_st.new_chat.status_notice = Some(msg);
                    }
                    tx3.instant();
                },
            );
            return;
        }

        // 3. Local filesystem path?
        if let Some(local_path) = url_owned.strip_prefix("file://").or_else(|| {
            if url_owned.starts_with('/') {
                Some(url_owned.as_str())
            } else {
                None
            }
        }) {
            let src = PathBuf::from(local_path);
            crate::bg::spawn_then(
                "theuth-copy-local-attachment",
                move || {
                    let bytes = std::fs::read(&src)
                        .map_err(|err| format!("Read attachment failed: {err}"))?;
                    std::fs::write(&dest, bytes)
                        .map_err(|err| format!("Save attachment failed: {err}"))
                },
                move |app_st, write_res, tx3| {
                    if let Err(msg) = write_res {
                        app_st.new_chat.status_notice = Some(msg);
                    }
                    tx3.instant();
                },
            );
            return;
        }

        // 4. Relative document attachment -> fetch via `DocGetAttachment` and save.
        if !rune::is_headless() && is_attachment_path(&url_owned) && !doc_owned.is_empty() {
            let doc_rpc = doc_owned.clone();
            let url_rpc = url_owned.clone();
            let mime = mime_for_path(&url_owned).to_owned();
            let decode_img = mime.starts_with("image/");
            st_app.rpc.call::<methods::DocGetAttachment>(
                (doc_rpc.clone(), url_rpc.clone()),
                move |_s, rpc_res, _tx3| match rpc_res {
                    Ok(b64_payload) => {
                        let key_bg = CacheKey::new(&doc_rpc, &url_rpc);
                        let mime_bg = mime.clone();
                        crate::bg::spawn_then(
                            "theuth-save-doc-attachment",
                            move || -> Result<(Vec<u8>, Option<Pixels>), String> {
                                let cleaned: String = b64_payload
                                    .chars()
                                    .filter(|c| !c.is_whitespace())
                                    .collect();
                                let bytes = base64::engine::general_purpose::STANDARD
                                    .decode(cleaned.as_bytes())
                                    .map_err(|e| format!("Invalid attachment base64: {e}"))?;
                                std::fs::write(&dest, &bytes)
                                    .map_err(|err| format!("Save attachment failed: {err}"))?;
                                let pixels = if decode_img {
                                    decode_image_bytes(&bytes, &mime_bg)
                                } else {
                                    None
                                };
                                Ok((bytes, pixels))
                            },
                            move |app_st, write_res, tx4| {
                                match write_res {
                                    Ok((bytes, pixels)) => {
                                        ATTACHMENT_CACHE.with(|c| {
                                            c.borrow_mut().insert(
                                                key_bg,
                                                CachedAttachment {
                                                    bytes,
                                                    mime: mime.clone(),
                                                    pixels,
                                                },
                                            );
                                        });
                                    }
                                    Err(msg) => {
                                        app_st.new_chat.status_notice = Some(msg);
                                    }
                                }
                                tx4.instant();
                            },
                        );
                    }
                    Err(err) => {
                        let msg = format!("Download attachment failed: {err}");
                        ATTACHMENT_CACHE.with(|c| {
                            c.borrow_mut()
                                .record_failure(&CacheKey::new(&doc_rpc, &url_rpc), msg);
                        });
                    }
                },
            );
        }
    });
}

fn write_bytes_bg(dest: PathBuf, bytes: Vec<u8>) {
    crate::bg::spawn_then(
        "theuth-write-attachment",
        move || std::fs::write(&dest, bytes).map_err(|e| format!("Save attachment failed: {e}")),
        move |app_st, res, tx| {
            if let Err(msg) = res {
                app_st.new_chat.status_notice = Some(msg);
            }
            tx.instant();
        },
    );
}

// ---------------------------------------------------------------------------
// Document attachment extraction
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct AttachmentChip {
    block_id: String,
    url: String,
    name: String,
    size: Option<u64>,
    is_image: bool,
}

fn collect_attachments(blocks: &[DocBlock], out: &mut Vec<AttachmentChip>) {
    for block in blocks {
        match &block.kind {
            DocBlockKind::File { url, name, size } => {
                if !url.is_empty() || !name.is_empty() {
                    let display_name = if name.trim().is_empty() {
                        basename_for_url(url)
                    } else {
                        name.trim().to_owned()
                    };
                    out.push(AttachmentChip {
                        block_id: block.id.clone(),
                        url: url.clone(),
                        name: display_name,
                        size: (*size > 0).then_some(*size),
                        is_image: is_image_path(url) || is_image_path(name),
                    });
                }
            }
            DocBlockKind::Image { url, caption } if is_attachment_path(url) => {
                let display_name = if !caption.trim().is_empty() {
                    caption.trim().to_owned()
                } else {
                    basename_for_url(url)
                };
                out.push(AttachmentChip {
                    block_id: block.id.clone(),
                    url: url.clone(),
                    name: display_name,
                    size: None,
                    is_image: true,
                });
            }
            _ => {}
        }
        if !block.children.is_empty() {
            collect_attachments(&block.children, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Frozen seam: compact attachment chip strip `view`
// ---------------------------------------------------------------------------

/// Renders the compact attachment chip strip for shared/guest-attached files on `doc_id`.
///
/// Returns `None` when the document has no file blocks or guest attachment images.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let doc = s.viewers.editor.docs.get(doc_id)?;
    let mut items = Vec::new();
    collect_attachments(&doc.blocks, &mut items);
    if items.is_empty() {
        return None;
    }

    let t = tok(cx);
    let count = items.len();
    let base_key = format!("editor-guest-attachments:{doc_id}");

    let header_badge = row()
        .key(format!("{base_key}/badge"))
        .items_center()
        .gap(4.0)
        .shrink_by(0.0)
        .child(icons::paperclip(12.0, t.fg_tertiary))
        .child(
            text("Attachments")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_tertiary),
        )
        .child(
            el()
                .px(5.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(
                    text(count.to_string())
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );

    let mut strip = row()
        .key(format!("{base_key}/strip"))
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .scroll_x();

    for (idx, item) in items.into_iter().enumerate() {
        let cached_len = resolve_cached_len(doc_id, &item.url);
        let loading = is_loading(doc_id, &item.url);
        let err = last_error(doc_id, &item.url);

        let size_label = if loading {
            Some("Loading…".to_owned())
        } else if err.is_some() {
            Some("Retry".to_owned())
        } else {
            item.size
                .or_else(|| cached_len.map(|n| n as u64))
                .map(format_bytes)
        };

        let icon_color = if err.is_some() {
            t.status_danger_fg
        } else if item.is_image {
            t.fg_accent
        } else {
            t.fg_secondary
        };
        let chip_icon = if item.is_image {
            icons::image(12.0, icon_color)
        } else {
            icons::file(12.0, icon_color)
        };

        let chip_border = if err.is_some() {
            t.status_danger_border
        } else {
            t.border_subtle
        };
        let chip_fill = if err.is_some() {
            t.status_danger_bg
        } else {
            t.bg_layer_2
        };

        let doc_click = doc_id.to_owned();
        let url_click = item.url.clone();
        let name_click = item.name.clone();
        let is_img = item.is_image;

        let mut chip_body = row()
            .key(format!("{base_key}/chip-{idx}-{}", item.block_id))
            .role("button")
            .label(format!("Attachment {}", item.name))
            .shrink_by(0.0)
            .items_center()
            .gap(5.0)
            .h(24.0)
            .px(8.0)
            .radius(radius::MD)
            .fill(chip_fill)
            .border(1.0, chip_border)
            .hover(t.bg_layer_3)
            .hover_border(t.border_default)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if is_img {
                    super::image_lightbox::open_for_doc(s, &doc_click, &url_click, tx);
                } else if is_attachment_path(&url_click)
                    && resolve_cached_bytes(&doc_click, &url_click).is_none()
                    && !is_loading(&doc_click, &url_click)
                {
                    fetch_attachment(s, &doc_click, &url_click);
                    save_attachment(s, &doc_click, &url_click, &name_click, tx);
                } else {
                    save_attachment(s, &doc_click, &url_click, &name_click, tx);
                }
            })
            .child(chip_icon)
            .child(
                text(item.name.clone())
                    .font(text_xs(weight::MEDIUM))
                    .color(if err.is_some() {
                        t.status_danger_fg
                    } else {
                        t.fg_primary
                    })
                    .max_w(160.0)
                    .truncate(),
            );

        if let Some(sz) = size_label {
            chip_body = chip_body.child(
                text(sz)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(if err.is_some() {
                        t.status_danger_fg
                    } else {
                        t.fg_tertiary
                    }),
            );
        }

        // Compact download action button inside each chip.
        let doc_dl = doc_id.to_owned();
        let url_dl = item.url.clone();
        let name_dl = item.name.clone();
        let dl_btn = el()
            .key(format!("{base_key}/dl-{idx}-{}", item.block_id))
            .role("button")
            .label(format!("Download {}", item.name))
            .size(18.0, 18.0)
            .center()
            .radius(radius::SM)
            .hover(t.bg_layer_1)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                save_attachment(s, &doc_dl, &url_dl, &name_dl, tx);
            })
            .child(icons::download(11.0, t.fg_tertiary));

        chip_body = chip_body.child(dl_btn);

        let tip = if let Some(ref e) = err {
            format!("{} — {} (click to retry)", item.name, e)
        } else if is_img {
            format!("{} — click to preview", item.name)
        } else {
            format!("{} — click to download", item.name)
        };

        strip = strip.child(tooltip_with(
            chip_body,
            tip,
            TooltipOptions::default().side(Side::Bottom).delay_secs(0.35),
        ));
    }

    Some(
        row()
            .key(base_key)
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(12.0)
            .py(6.0)
            .fill(t.bg_layer_1.alpha(0.75))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(header_badge)
            .child(strip),
    )
}
