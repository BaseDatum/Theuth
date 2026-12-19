//! Attachment resolution, off-thread image rasterization (`Pixels` cache), upload via
//! `PutAttachment`, and URL/HTML paste helpers for document image & file blocks.
//!
//! Ports `crates/desktop/ui/src/components/editor/noteImages.ts`.

use std::cell::RefCell;
use std::collections::HashMap;

use base64::Engine as _;
use rune::{ImageLimits, Pixels, SvgRasterOptions, Tx};

use crate::app::State;
use crate::wire::methods;

/// Fetch & decode status of an image/file attachment.
#[derive(Clone)]
pub enum ImageLoadState {
    Loading,
    Ready {
        pixels: Pixels,
        natural_w: u32,
        natural_h: u32,
        byte_len: usize,
    },
    Error(String),
}

thread_local! {
    static IMAGE_CACHE: RefCell<HashMap<String, ImageLoadState>> = RefCell::new(HashMap::new());
    static FILE_BYTES_CACHE: RefCell<HashMap<String, Vec<u8>>> = RefCell::new(HashMap::new());
}

fn cache_key(doc_id: &str, url: &str) -> String {
    if is_attachment_path(url) {
        format!("{doc_id}::{url}")
    } else {
        url.to_owned()
    }
}

/// Sanitize a file extension to `[a-z0-9]{1,12}`, returning `fallback` if invalid
/// (`sanitizeExt` in `noteImages.ts`).
pub fn sanitize_ext(ext: &str, fallback: &str) -> String {
    let cleaned: String = ext
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .take(12)
        .collect();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

/// Infer file extension from MIME type and/or filename (`fileExtFor`).
pub fn file_ext_for(mime: &str, filename: &str) -> String {
    if let Some((_, ext)) = filename.rsplit_once('.') {
        let s = sanitize_ext(ext, "");
        if !s.is_empty() {
            return s;
        }
    }
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png".to_owned(),
        "image/jpeg" | "image/jpg" => "jpg".to_owned(),
        "image/gif" => "gif".to_owned(),
        "image/webp" => "webp".to_owned(),
        "image/svg+xml" => "svg".to_owned(),
        "image/avif" => "avif".to_owned(),
        "application/pdf" => "pdf".to_owned(),
        "text/plain" => "txt".to_owned(),
        "text/markdown" => "md".to_owned(),
        "application/json" => "json".to_owned(),
        "text/csv" => "csv".to_owned(),
        "application/zip" => "zip".to_owned(),
        _ => "bin".to_owned(),
    }
}

/// Infer image extension from MIME type and/or filename (`imageExtFor`).
pub fn image_ext_for(mime: &str, filename: &str) -> String {
    let ext = file_ext_for(mime, filename);
    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "avif" | "bmp" | "ico"
    ) {
        ext
    } else {
        "png".to_owned()
    }
}

/// Whether a URL points to a workspace/document attachment (`attachments/<id>`).
pub fn is_attachment_path(url: &str) -> bool {
    let t = url.trim();
    t.starts_with("attachments/")
        || t.starts_with("./attachments/")
        || (!t.contains("://") && !t.starts_with("data:") && !t.is_empty())
}

/// Whether a filename has a recognized image extension (`isImageFilename`).
pub fn is_image_filename(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "avif" | "bmp" | "ico" | "tif" | "tiff"
    )
}

/// Parse a pasted string as a single bare `http://` or `https://` URL (`parseSingleBareUrl`).
pub fn parse_single_bare_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let rest = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))?;
        if rest.contains('.') || rest.starts_with("localhost") {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// Check whether clipboard HTML carries semantic formatting beyond plain text (`hasMeaningfulHtml`).
pub fn has_meaningful_html(html: &str) -> bool {
    let lc = html.to_ascii_lowercase();
    for tag in [
        "<a ", "<strong", "<b", "<em", "<i", "<u", "<code", "<pre", "<ul", "<ol", "<li", "<h1",
        "<h2", "<h3", "<blockquote", "<table", "<img",
    ] {
        if lc.contains(tag) {
            return true;
        }
    }
    false
}

/// Read current load status for `(doc_id, url)`.
pub fn get_image_state(doc_id: &str, url: &str) -> Option<ImageLoadState> {
    let key = cache_key(doc_id, url);
    IMAGE_CACHE.with(|c| c.borrow().get(&key).cloned())
}

/// Clear a failed entry so the user can retry loading an image.
pub fn retry_image(s: &mut State, doc_id: &str, url: &str) {
    let key = cache_key(doc_id, url);
    IMAGE_CACHE.with(|c| {
        c.borrow_mut().remove(&key);
    });
    ensure_image(s, doc_id, url);
}

/// Frozen seam (`CONTRACT.md`): fetch and rasterize an image attachment (or `data:` URL) for
/// `doc_id` if not already cached or in flight.
///
/// Uses `methods::DocGetAttachment` (falling back to `methods::GetAttachment`) and decodes
/// off-thread via `crate::bg::spawn_then` into `rune::Pixels`.
pub fn ensure_image(s: &mut State, doc_id: &str, attachment_id: &str) {
    let trimmed = attachment_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = cache_key(doc_id, trimmed);
    let already = IMAGE_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.contains_key(&key) {
            true
        } else {
            map.insert(key.clone(), ImageLoadState::Loading);
            false
        }
    });
    if already {
        return;
    }

    // Handle inline data: URLs directly without an RPC round-trip.
    if let Some(after_data) = trimmed.strip_prefix("data:") {
        if let Some((meta, payload)) = after_data.split_once(',') {
            let is_b64 = meta.contains(";base64");
            let is_svg = meta.contains("image/svg");
            let bytes = if is_b64 {
                base64::engine::general_purpose::STANDARD
                    .decode(payload.trim())
                    .ok()
            } else {
                Some(payload.as_bytes().to_vec())
            };
            if let Some(raw) = bytes {
                dispatch_rasterize(s, key, raw, is_svg);
                return;
            }
        }
        IMAGE_CACHE.with(|c| {
            c.borrow_mut()
                .insert(key, ImageLoadState::Error("Invalid data URL".to_owned()));
        });
        return;
    }

    // External http(s) URLs: fetch bytes and rasterize off the UI thread (`noteImages.ts`).
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if rune::is_headless() {
            IMAGE_CACHE.with(|c| {
                c.borrow_mut().insert(
                    key,
                    ImageLoadState::Error("External image fetch disabled in headless mode".to_owned()),
                );
            });
            return;
        }
        let url_bg = trimmed.to_owned();
        let is_svg = url_bg
            .split(['?', '#'])
            .next()
            .unwrap_or(&url_bg)
            .to_ascii_lowercase()
            .ends_with(".svg");
        let key_apply = key.clone();
        if crate::bg::handle().is_some() {
            crate::bg::spawn_then(
                "theuth-editor-http-image",
                move || fetch_remote_image_and_rasterize(&url_bg, is_svg),
                move |s2, result, tx2| {
                    match result {
                        Ok((byte_len, raster)) => apply_raster_result(&key_apply, byte_len, Ok(raster)),
                        Err(msg) => apply_raster_result(&key_apply, 0, Err(msg)),
                    }
                    bump_image_rev(s2, tx2);
                },
            );
        } else {
            let result = fetch_remote_image_and_rasterize(&url_bg, is_svg);
            match result {
                Ok((byte_len, raster)) => apply_raster_result(&key, byte_len, Ok(raster)),
                Err(msg) => apply_raster_result(&key, 0, Err(msg)),
            }
            let rev = s.ui.highlighted_index("editor-image-rev");
            s.ui.set_highlighted_index("editor-image-rev", rev.wrapping_add(1));
        }
        return;
    }

    // Engine attachment: call DocGetAttachment first, fallback to GetAttachment on error.
    let rel_path = trimmed.trim_start_matches("./").to_owned();
    let is_svg = rel_path.to_ascii_lowercase().ends_with(".svg");
    let key_primary = key.clone();
    let rel_fallback = rel_path.clone();

    s.rpc.call::<methods::DocGetAttachment>(
        (doc_id.to_owned(), rel_path),
        move |s2, res, tx2| match res {
            Ok(b64) => decode_b64_and_rasterize(s2, key_primary, b64, is_svg, tx2),
            Err(_) => {
                let key_fb = key_primary.clone();
                s2.rpc.call::<methods::GetAttachment>(
                    (rel_fallback.clone(), None),
                    move |s3, res2, tx3| match res2 {
                        Ok(b64) => decode_b64_and_rasterize(s3, key_fb, b64, is_svg, tx3),
                        Err(err) => {
                            IMAGE_CACHE.with(|c| {
                                c.borrow_mut()
                                    .insert(key_fb, ImageLoadState::Error(err.to_string()));
                            });
                            bump_image_rev(s3, tx3);
                        }
                    },
                );
            }
        },
    );
}

/// Auto-prefetch all `<image url="...">` blocks in `doc_id`'s `"document-store"` fragment once
/// per `(doc_id, channel.revision)`. Safe to call on `bump_revision`, `ensure_verified`, or scene
/// seeding with zero redundant work on unchanged revisions.
pub fn prefetch_doc_images(s: &mut State, doc_id: &str) {
    thread_local! {
        static PREFETCHED_REV: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
    }
    let urls: Vec<String> = {
        let Some(ch) = s.doc_sync.channels.get(doc_id) else {
            return;
        };
        let rev = ch.revision;
        let already = PREFETCHED_REV.with(|m| m.borrow().get(doc_id).copied() == Some(rev));
        if already {
            return;
        }
        let mut found = Vec::new();
        collect_doc_image_urls(&ch.doc, &mut found);
        PREFETCHED_REV.with(|m| {
            let mut map = m.borrow_mut();
            if map.len() >= 128 && !map.contains_key(doc_id) {
                map.clear();
            }
            map.insert(doc_id.to_owned(), rev);
        });
        found
    };
    for url in urls {
        ensure_image(s, doc_id, &url);
    }
}

fn collect_doc_image_urls(doc: &yrs::Doc, out: &mut Vec<String>) {
    use yrs::{ReadTxn, Transact, Xml, XmlFragment, XmlOut};

    fn walk<T: ReadTxn>(txn: &T, el: &yrs::XmlElementRef, out: &mut Vec<String>) {
        if matches!(el.try_tag().map(|t| &**t), Some("image")) {
            if let Some(url) = el.get_attribute(txn, "url").map(|v| v.to_string(txn)) {
                let trimmed = url.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
            }
        }
        for child in el.children(txn) {
            if let XmlOut::Element(sub) = child {
                walk(txn, &sub, out);
            }
        }
    }

    let frag = doc.get_or_insert_xml_fragment("document-store");
    let txn = doc.transact();
    for child in frag.children(&txn) {
        if let XmlOut::Element(el) = child {
            walk(&txn, &el, out);
        }
    }
}

fn decode_b64_and_rasterize(
    s: &mut State,
    key: String,
    b64: String,
    is_svg: bool,
    tx: &mut Tx,
) {
    let trimmed = b64.trim();
    let payload = if let Some(after_data) = trimmed.strip_prefix("data:") {
        after_data
            .split_once(',')
            .map(|(_, p)| p.trim())
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let clean: String = if payload.contains(['\n', '\r', ' ']) {
        payload.chars().filter(|c| !c.is_whitespace()).collect()
    } else {
        payload.to_owned()
    };
    match base64::engine::general_purpose::STANDARD.decode(&clean) {
        Ok(bytes) => {
            tx.live_only();
            dispatch_rasterize(s, key, bytes, is_svg);
        }
        Err(e) => {
            IMAGE_CACHE.with(|c| {
                c.borrow_mut()
                    .insert(key, ImageLoadState::Error(format!("Base64 decode failed: {e}")));
            });
            bump_image_rev(s, tx);
        }
    }
}

fn dispatch_rasterize(s: &mut State, key: String, bytes: Vec<u8>, is_svg: bool) {
    let byte_len = bytes.len();
    if crate::bg::handle().is_some() && !rune::is_headless() {
        let key_apply = key.clone();
        crate::bg::spawn_then(
            "theuth-editor-image",
            move || rasterize_image_bytes(&bytes, is_svg),
            move |s2, result, tx2| {
                apply_raster_result(&key_apply, byte_len, result);
                bump_image_rev(s2, tx2);
            },
        );
    } else {
        let result = rasterize_image_bytes(&bytes, is_svg);
        apply_raster_result(&key, byte_len, result);
        let rev = s.ui.highlighted_index("editor-image-rev");
        s.ui.set_highlighted_index("editor-image-rev", rev.wrapping_add(1));
    }
}

fn fetch_remote_bytes(url: &str) -> Result<Vec<u8>, String> {
    let output = std::process::Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "15",
            "--max-filesize",
            "20971520",
            "--proto",
            "=http,https",
            "--",
            url,
        ])
        .output()
        .map_err(|e| format!("Failed to fetch remote image: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            format!("HTTP image fetch failed (exit {})", output.status)
        } else {
            msg.to_owned()
        });
    }
    if output.stdout.is_empty() {
        return Err("Remote image returned empty body".to_owned());
    }
    Ok(output.stdout)
}

fn fetch_remote_image_and_rasterize(
    url: &str,
    is_svg: bool,
) -> Result<(usize, (u32, u32, Vec<u8>)), String> {
    let bytes = fetch_remote_bytes(url)?;
    let len = bytes.len();
    let raster = rasterize_image_bytes(&bytes, is_svg)?;
    Ok((len, raster))
}

fn rasterize_image_bytes(bytes: &[u8], is_svg: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let looks_svg = is_svg
        || bytes
            .iter()
            .take(256)
            .copied()
            .collect::<Vec<_>>()
            .windows(4)
            .any(|w| w.eq_ignore_ascii_case(b"<svg"));

    if looks_svg {
        rune::svg_rgba_with_options(bytes, &SvgRasterOptions::new(1600))
            .map_err(|e| format!("SVG raster failed: {e:?}"))
    } else {
        rune::raster_rgba_contain(bytes, 2048, 2048, ImageLimits::new())
            .map_err(|e| format!("Image decode failed: {e:?}"))
    }
}

fn apply_raster_result(key: &str, byte_len: usize, result: Result<(u32, u32, Vec<u8>), String>) {
    let state = match result {
        Ok((w, h, rgba)) => ImageLoadState::Ready {
            pixels: Pixels::from_rgba(w, h, rgba),
            natural_w: w,
            natural_h: h,
            byte_len,
        },
        Err(msg) => ImageLoadState::Error(msg),
    };
    IMAGE_CACHE.with(|c| {
        c.borrow_mut().insert(key.to_owned(), state);
    });
}

fn bump_image_rev(s: &mut State, tx: &mut Tx) {
    let rev = s.ui.highlighted_index("editor-image-rev");
    s.ui.set_highlighted_index("editor-image-rev", rev.wrapping_add(1));
    tx.instant();
}

/// Upload raw file/image bytes to the engine via `methods::PutAttachment` and invoke `on_done`
/// with the returned attachment path (e.g. `"attachments/<hash>.<ext>"`).
pub fn upload_attachment_bytes(
    s: &mut State,
    bytes: &[u8],
    ext: &str,
    on_done: impl FnOnce(&mut State, Result<String, String>, &mut Tx) + Send + 'static,
) {
    let clean_ext = sanitize_ext(ext, "bin");
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    s.rpc
        .call::<methods::PutAttachment>((b64, clean_ext), move |s2, res, tx2| {
            let mapped = res.map_err(|e| e.to_string());
            on_done(s2, mapped, tx2);
        });
}

/// Download a file attachment's raw bytes via `DocGetAttachment` / `GetAttachment` (or off-thread
/// HTTP(S) fetch for remote URLs) and invoke `on_done`.
pub fn fetch_file_bytes(
    s: &mut State,
    doc_id: &str,
    url: &str,
    on_done: impl FnOnce(&mut State, Result<Vec<u8>, String>, &mut Tx) + Send + 'static,
) {
    let trimmed = url.trim();
    let key = cache_key(doc_id, trimmed);
    if let Some(cached) = FILE_BYTES_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        let mut dummy_done = Some(on_done);
        if let Some(cb) = dummy_done.take() {
            if crate::bg::handle().is_some() {
                crate::bg::spawn_then(
                    "theuth-file-cache-hit",
                    move || cached,
                    move |s2, bytes, tx2| cb(s2, Ok(bytes), tx2),
                );
            }
        }
        return;
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let url_bg = trimmed.to_owned();
        let key_store = key.clone();
        if crate::bg::handle().is_some() {
            crate::bg::spawn_then(
                "theuth-editor-http-file",
                move || fetch_remote_bytes(&url_bg),
                move |s2, res, tx2| {
                    if let Ok(ref bytes) = res {
                        FILE_BYTES_CACHE.with(|c| {
                            c.borrow_mut().insert(key_store, bytes.clone());
                        });
                    }
                    on_done(s2, res, tx2);
                },
            );
        }
        return;
    }

    let rel_path = trimmed.trim_start_matches("./").to_owned();
    let key_store = key.clone();
    s.rpc.call::<methods::DocGetAttachment>(
        (doc_id.to_owned(), rel_path),
        move |s2, res, tx2| match res {
            Ok(b64) => match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
                Ok(bytes) => {
                    FILE_BYTES_CACHE.with(|c| {
                        c.borrow_mut().insert(key_store, bytes.clone());
                    });
                    on_done(s2, Ok(bytes), tx2);
                }
                Err(e) => on_done(s2, Err(format!("Base64 decode failed: {e}")), tx2),
            },
            Err(err) => on_done(s2, Err(err.to_string()), tx2),
        },
    );
}
