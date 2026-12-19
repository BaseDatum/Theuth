//! Custom `theuth-page` URI scheme serving inline HTML artifacts and local files.
//!
//! Mirrors `crates/desktop/src/pages.rs`:
//! - Inline HTML (`WebSource::Html`) is stored in-memory under a fresh unguessable token and
//!   served at `theuth-page://localhost/<token>/index.html` (or `http://theuth-page.localhost/...`
//!   on Windows).
//! - Local files (`WebSource::File`) are served asynchronously off the UI thread (so WebKit's
//!   main-thread `WKURLSchemeHandler` never blocks on disk IO), with relative subresources
//!   strictly confined to the file's canonical parent directory.
//! - Every response sets `Content-Type`, `X-Content-Type-Options: nosniff`, and
//!   `Cache-Control: no-store`.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use wry::http::{Method, Request, Response, StatusCode, header};
use wry::{RequestAsyncResponder, WebViewId};

/// Custom protocol scheme registered on every `wry::WebViewBuilder`.
pub const SCHEME: &str = "theuth-page";

const MAX_ENTRIES: usize = 128;
const MAX_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone)]
enum EntryBody {
    /// Pre-bootstrapped inline HTML bytes kept in memory.
    InlineHtml(Arc<[u8]>),
    /// Local entry file on disk + its canonical root directory for relative subresources.
    LocalFile {
        entry_file: PathBuf,
        root_dir: Option<PathBuf>,
        bootstrapped_entry: Option<Arc<[u8]>>,
        entry_name: String,
    },
}

struct PageEntry {
    body: EntryBody,
    bytes: usize,
}

#[derive(Default)]
struct PageStore {
    entries: HashMap<String, PageEntry>,
    order: VecDeque<String>,
    total_bytes: usize,
}

static STORE: OnceLock<Mutex<PageStore>> = OnceLock::new();
static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn store() -> &'static Mutex<PageStore> {
    STORE.get_or_init(|| Mutex::new(PageStore::default()))
}

/// Generate a fresh 128-bit hex token (unguessable across puts, zero external RNG dependency).
fn next_token() -> String {
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let pid = u64::from(std::process::id());
    // Mix via SplitMix64 into two 64-bit halves.
    let mut a = (nanos as u64) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (pid << 17);
    let mut b = ((nanos >> 64) as u64)
        ^ seq.wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (&seq as *const u64 as u64);
    a = splitmix64(a);
    b = splitmix64(b ^ a.rotate_left(29));
    format!("{a:016x}{b:016x}")
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Build the platform-appropriate URL for `token` and relative `file_name`.
pub fn page_url(token: &str, file_name: &str) -> String {
    let encoded_name = percent_encode_segment(file_name);
    #[cfg(target_os = "windows")]
    {
        format!("http://{SCHEME}.localhost/{token}/{encoded_name}")
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!("{SCHEME}://localhost/{token}/{encoded_name}")
    }
}

/// Returns `true` if `url` belongs to our `theuth-page` custom protocol.
pub fn is_page_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with(&format!("{SCHEME}://"))
        || lower.starts_with(&format!("http://{SCHEME}.localhost/"))
        || lower.starts_with(&format!("https://{SCHEME}.localhost/"))
}

/// Store inline HTML bytes and return `(token, url)`.
pub fn put_html(html: String) -> (String, String) {
    let token = next_token();
    let bytes: Arc<[u8]> = Arc::from(html.into_bytes());
    let len = bytes.len();
    insert_entry(
        token.clone(),
        PageEntry {
            body: EntryBody::InlineHtml(bytes),
            bytes: len,
        },
    );
    let url = page_url(&token, "index.html");
    (token, url)
}

/// Register a local file (with optional pre-bootstrapped HTML bytes for the entry file) and return
/// `(token, url)`.
pub fn put_file(path: PathBuf, bootstrapped_entry: Option<String>) -> (String, String) {
    let token = next_token();
    let entry_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("index.html")
        .to_owned();
    let root_dir = path.parent().map(Path::to_path_buf);
    let boot = bootstrapped_entry.map(|s| Arc::<[u8]>::from(s.into_bytes()));
    let len = boot.as_ref().map_or(0, |b| b.len());
    insert_entry(
        token.clone(),
        PageEntry {
            body: EntryBody::LocalFile {
                entry_file: path,
                root_dir,
                bootstrapped_entry: boot,
                entry_name: entry_name.clone(),
            },
            bytes: len,
        },
    );
    let url = page_url(&token, &entry_name);
    (token, url)
}

/// Drop a previously stored page token, freeing its memory.
pub fn drop_token(token: &str) {
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(removed) = guard.entries.remove(token) {
        guard.total_bytes = guard.total_bytes.saturating_sub(removed.bytes);
    }
    guard.order.retain(|k| k != token);
}

fn insert_entry(token: String, entry: PageEntry) {
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    while (guard.entries.len() >= MAX_ENTRIES || guard.total_bytes + entry.bytes > MAX_BYTES)
        && let Some(oldest) = guard.order.pop_front()
    {
        if let Some(evicted) = guard.entries.remove(&oldest) {
            guard.total_bytes = guard.total_bytes.saturating_sub(evicted.bytes);
        }
    }
    guard.total_bytes = guard.total_bytes.saturating_add(entry.bytes);
    guard.entries.insert(token.clone(), entry);
    guard.order.push_back(token);
}

/// Asynchronous custom protocol handler for `wry::WebViewBuilder::with_asynchronous_custom_protocol`.
///
/// In-memory HTML responds synchronously in microseconds; disk reads for `WebSource::File` run on
/// a worker thread so the UI thread is never blocked.
pub fn handle_async_request(
    _webview_id: WebViewId<'_>,
    request: Request<Vec<u8>>,
    responder: RequestAsyncResponder,
) {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        responder.respond(status_response(StatusCode::METHOD_NOT_ALLOWED));
        return;
    }

    let raw_path = request.uri().path();
    let trimmed = raw_path.trim_start_matches('/');
    let (token, rel_raw) = match trimmed.split_once('/') {
        Some((t, r)) => (t, r),
        None => (trimmed, ""),
    };

    if token.is_empty() {
        responder.respond(status_response(StatusCode::NOT_FOUND));
        return;
    }

    let body = {
        let guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.get(token).map(|e| e.body.clone())
    };

    let Some(body) = body else {
        responder.respond(status_response(StatusCode::NOT_FOUND));
        return;
    };

    let is_head = request.method() == Method::HEAD;

    match body {
        EntryBody::InlineHtml(bytes) => {
            if !rel_raw.is_empty() && rel_raw != "index.html" {
                responder.respond(status_response(StatusCode::NOT_FOUND));
                return;
            }
            let payload = if is_head {
                Cow::Borrowed(&[][..])
            } else {
                Cow::Owned(bytes.to_vec())
            };
            responder.respond(ok_response("text/html; charset=utf-8", payload));
        }
        EntryBody::LocalFile {
            entry_file,
            root_dir,
            bootstrapped_entry,
            entry_name,
        } => {
            let decoded_rel = percent_decode(rel_raw);
            let is_entry = decoded_rel.is_empty() || decoded_rel == entry_name;
            if is_entry && let Some(boot) = bootstrapped_entry {
                let payload = if is_head {
                    Cow::Borrowed(&[][..])
                } else {
                    Cow::Owned(boot.to_vec())
                };
                responder.respond(ok_response(mime_for_path(&entry_file), payload));
                return;
            }

            // Read disk files off the main thread so WKURLSchemeHandler never blocks the UI loop.
            std::thread::spawn(move || {
                let target = if is_entry {
                    Some(entry_file)
                } else if let Some(root) = root_dir {
                    resolve_confined_path(&root, &decoded_rel)
                } else {
                    None
                };

                let Some(path) = target else {
                    responder.respond(status_response(StatusCode::FORBIDDEN));
                    return;
                };

                let mime = mime_for_path(&path);
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        let payload = if is_head {
                            Cow::Borrowed(&[][..])
                        } else {
                            Cow::Owned(bytes)
                        };
                        responder.respond(ok_response(mime, payload));
                    }
                    Err(_) => responder.respond(status_response(StatusCode::NOT_FOUND)),
                }
            });
        }
    }
}

/// Resolve `rel` safely inside `root`, rejecting any `..` / absolute / symlink escape outside
/// `canonicalize(root)`.
fn resolve_confined_path(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel_path = Path::new(rel);
    let mut joined = root.to_path_buf();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => joined.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let canon_root = std::fs::canonicalize(root).ok()?;
    let canon_target = std::fs::canonicalize(&joined).ok()?;
    if canon_target.starts_with(&canon_root) {
        Some(canon_target)
    } else {
        None
    }
}

fn ok_response(content_type: &'static str, body: Cow<'static, [u8]>) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
}

fn status_response(status: StatusCode) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Cow::Borrowed(&[][..]))
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
}

fn mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("pdf") => "application/pdf",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        _ => "application/octet-stream",
    }
}

fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
