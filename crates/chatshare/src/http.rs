//! The chat host's HTTP surface (design 251 §3, §6): the router behind `share::chat::ChatHandler`
//! for `chat.<name>.<domain>`.
//!
//! Five routes, nothing else (every other path is `404`):
//! - `GET /c/`: the guest bundle, one identical page for every share (the token is in the URL
//!   fragment and never reaches the server), gzipped when the browser accepts it;
//! - `POST /c/api/open`, `POST /c/api/join`: same-origin JSON, at most [`MAX_API_BODY`] bytes,
//!   handed to [`ChatBackend::api`]; an `open` answer for a share with a key is cut to
//!   `{"key": true, "mode"}` here (`pre_auth`), so nothing about the chat leaks before the key;
//! - `GET /c/ws`: the WebSocket upgrade (same origin), handed to [`ChatBackend::socket`] once
//!   upgraded; it closes within [`STOP_GRACE`] of the mount's stop token;
//! - `GET /c/f/<handle>`: one exposed file, from [`ChatBackend::file`], always under
//!   `Content-Security-Policy: sandbox`.
//!
//! Every response, refusals included, carries the §6 security headers ([`Router::secure`]). The
//! CSP's `script-src` lists the SHA-256 of each inline `<script>` of the embedded page, computed
//! once in [`Router::new`]. Nothing here logs a path, query, header or body: the guest token,
//! grants and keys must never reach a log (T7).

use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use hyper_util::rt::TokioIo;
use share::proxy::{Body, full};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_util::sync::CancellationToken;

/// Largest `/c/api/*` request body (§3).
pub const MAX_API_BODY: usize = 4 * 1024;
/// Largest inbound WebSocket message and frame (§3 per-frame check 3).
pub const MAX_WS_MESSAGE: usize = 64 * 1024;
/// Chat sockets per engine (§3 per-frame check 5); beyond it the upgrade answers `503`.
pub const MAX_ENGINE_SOCKETS: usize = 200;
/// How long a socket may take to write its `closed` frame after the mount's stop token fires
/// before it is dropped (§3 "Close within 1 s").
pub const STOP_GRACE: Duration = Duration::from_millis(500);

/// The upgraded guest WebSocket handed to [`ChatBackend::socket`].
pub type GuestSocket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

/// Which `/c/api/*` call a body belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiCall {
    /// `POST /c/api/open`: `{"token"}`.
    Open,
    /// `POST /c/api/join`: `{"token", "key", "name"}`.
    Join,
}

/// What the router hands on once a request passed its checks (§3). The engine side (lane 1)
/// implements it over `auth.rs`, `socket.rs` and `files.rs`.
#[async_trait::async_trait]
pub trait ChatBackend: Send + Sync + 'static {
    /// A same-origin JSON `POST /c/api/*` body of at most [`MAX_API_BODY`] bytes, not parsed
    /// yet. Answers the status and the JSON body (`{"error": …}` on refusals). Per-IP limits,
    /// the key check and the identical `404 gone` answers (T1) are the backend's. A `200 open`
    /// answer for a share with a key reaches the guest cut to `{"key": true, "mode"}`.
    async fn api(
        &self,
        call: ApiCall,
        body: Bytes,
        visitor: SocketAddr,
    ) -> (StatusCode, serde_json::Value);

    /// One upgraded guest socket, from the first frame (`hello`) on. Must close when `stop`
    /// (the chat mount's stop token) fires; the router drops it [`STOP_GRACE`] later anyway.
    async fn socket(&self, ws: GuestSocket, visitor: SocketAddr, stop: CancellationToken);

    /// `GET`/`HEAD /c/f/<handle>`: the file, or `404`. The router forces the security headers
    /// and `Content-Security-Policy: sandbox` on whatever this answers.
    async fn file(&self, handle: &str, head: bool) -> Response<Body>;
}

/// The chat host's router. `handle` is what the `share::chat::ChatHandler` implementation
/// calls for every request on `chat.<name>.<domain>`.
pub struct Router {
    html: &'static str,
    /// The CSP minus `connect-src`, which names the request's own host.
    csp_head: String,
    backend: Arc<dyn ChatBackend>,
    sockets: Arc<AtomicUsize>,
    /// The page gzipped: given ([`Router::with_gzipped`]) or made once off the runtime on the
    /// first request that accepts gzip.
    gzipped: tokio::sync::OnceCell<Bytes>,
}

/// What a chat-host path asks for; owned, so nothing borrowed from the request crosses an await.
enum Route {
    Page,
    Api(ApiCall),
    Socket,
    File(String),
    NotFound,
}

impl Route {
    /// `rest` is the path plus `?query`; no route reads the query.
    fn of(rest: &str) -> Self {
        let path = rest.split_once('?').map_or(rest, |(p, _)| p);
        match path {
            "/c/" => Self::Page,
            "/c/api/open" => Self::Api(ApiCall::Open),
            "/c/api/join" => Self::Api(ApiCall::Join),
            "/c/ws" => Self::Socket,
            _ => match path.strip_prefix("/c/f/") {
                Some(handle) if is_handle(handle) => Self::File(handle.to_owned()),
                _ => Self::NotFound,
            },
        }
    }
}

/// Counts one open chat socket; released on drop.
struct SocketSlot(Arc<AtomicUsize>);

impl Drop for SocketSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Router {
    /// The router serving `html` (the embedded guest bundle) at `/c/`.
    pub fn new(html: &'static str, backend: Arc<dyn ChatBackend>) -> Self {
        Self {
            html,
            csp_head: csp_head(html),
            backend,
            sockets: Arc::new(AtomicUsize::new(0)),
            gzipped: tokio::sync::OnceCell::new(),
        }
    }

    /// Serve `gz`, the gzip of the router's page, to browsers that take gzip instead of
    /// compressing the page on the first such request.
    pub fn with_gzipped(mut self, gz: &'static [u8]) -> Self {
        self.gzipped = tokio::sync::OnceCell::new_with(Some(Bytes::from_static(gz)));
        self
    }

    /// Answer one request; `rest` is the path plus `?query` as `share::chat` passes it. The
    /// future is boxed `Send` here, with concrete lifetimes, so callers that spawn it (hyper,
    /// `async_trait`) never meet rustc's higher-ranked `Send` inference on `&Router`.
    pub fn handle(
        &self,
        req: Request<Body>,
        rest: &str,
        visitor: SocketAddr,
        stop: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Response<Body>> + Send + '_>> {
        let host = request_host(req.headers(), req.uri());
        let method = req.method().clone();
        let gzip = accepts_gzip(req.headers());
        let route = Route::of(rest);
        Box::pin(async move {
            let file = matches!(route, Route::File(_));
            let mut resp = match route {
                Route::Page => self.page(&method, gzip).await,
                Route::Api(call) => self.api(req, call, &host, visitor).await,
                Route::Socket => self.upgrade(req, &host, visitor, stop),
                Route::File(handle) => self.file(&method, handle).await,
                Route::NotFound => plain(StatusCode::NOT_FOUND, "not found"),
            };
            self.secure(resp.headers_mut(), &host, file);
            resp
        })
    }

    /// The §6 headers, forced on every response. A `/c/f/<handle>` answer gets the sandbox CSP.
    fn secure(&self, h: &mut HeaderMap, host: &str, file: bool) {
        let csp = if file {
            HeaderValue::from_static(
                "sandbox; default-src 'none'; img-src 'self'; media-src 'self'",
            )
        } else {
            HeaderValue::from_str(&format!(
                "{}; connect-src 'self' wss://{host}",
                self.csp_head
            ))
            .unwrap_or_else(|_| HeaderValue::from_static("default-src 'none'"))
        };
        h.insert(header::CONTENT_SECURITY_POLICY, csp);
        let fixed: [(HeaderName, &'static str); 8] = [
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                HeaderName::from_static("cross-origin-opener-policy"),
                "same-origin",
            ),
            (
                HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
            (
                HeaderName::from_static("permissions-policy"),
                "camera=(), microphone=(), geolocation=(), usb=(), payment=()",
            ),
            (HeaderName::from_static("x-robots-tag"), "noindex, nofollow"),
            (header::CACHE_CONTROL, "no-store"),
            (header::STRICT_TRANSPORT_SECURITY, "max-age=31536000"),
        ];
        for (name, value) in fixed {
            h.insert(name, HeaderValue::from_static(value));
        }
        h.remove(header::SET_COOKIE);
    }

    /// The guest page; gzipped when `gzip` (the request accepts it). `Vary: Accept-Encoding` either
    /// way, so nothing between here and the browser serves one encoding for the other.
    async fn page(&self, method: &Method, gzip: bool) -> Response<Body> {
        if method != Method::GET && method != Method::HEAD {
            return plain(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        }
        let gzipped = if gzip { self.gzipped().await } else { None };
        let page = gzipped
            .clone()
            .unwrap_or_else(|| Bytes::from_static(self.html.as_bytes()));
        let len = page.len();
        let mut r = Response::new(full(if method == Method::HEAD {
            Bytes::new()
        } else {
            page
        }));
        let h = r.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        h.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
        if gzipped.is_some() {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        r
    }

    /// The page gzipped, compressed once on a blocking thread; `None` if that failed (the
    /// identity page is served then).
    async fn gzipped(&self) -> Option<Bytes> {
        let html = self.html;
        let gz = self
            .gzipped
            .get_or_init(|| async move {
                tokio::task::spawn_blocking(move || gzip_bytes(html.as_bytes()))
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            })
            .await;
        (!gz.is_empty()).then(|| gz.clone())
    }

    async fn api(
        &self,
        req: Request<Body>,
        call: ApiCall,
        host: &str,
        visitor: SocketAddr,
    ) -> Response<Body> {
        if let Some(refused) = refuse_api(req.method(), req.headers(), host) {
            return refused;
        }
        let body = match read_capped(req.into_body(), MAX_API_BODY).await {
            Ok(b) => b,
            Err(Capped::TooLarge) => return json(StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            Err(Capped::Broken) => return json(StatusCode::BAD_REQUEST, "bad_request"),
        };
        let (status, mut value) = self.backend.api(call, body, visitor).await;
        if call == ApiCall::Open && status == StatusCode::OK {
            value = pre_auth(value);
        }
        let mut r = Response::new(full(value.to_string()));
        *r.status_mut() = status;
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        r
    }

    fn upgrade(
        &self,
        mut req: Request<Body>,
        host: &str,
        visitor: SocketAddr,
        stop: CancellationToken,
    ) -> Response<Body> {
        if req.method() != Method::GET {
            return plain(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        }
        let h = req.headers();
        let Some(key) = websocket_key(h) else {
            return plain(StatusCode::BAD_REQUEST, "expected a WebSocket upgrade");
        };
        if !same_origin_ws(h, host) {
            return plain(StatusCode::FORBIDDEN, "forbidden");
        }
        if stop.is_cancelled() {
            return plain(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
        }
        let taken = self.sockets.fetch_add(1, Ordering::AcqRel);
        let slot = SocketSlot(self.sockets.clone());
        if taken >= MAX_ENGINE_SOCKETS {
            return plain(StatusCode::SERVICE_UNAVAILABLE, "too many guests");
        }
        let accept = derive_accept_key(key.as_bytes());
        let on = hyper::upgrade::on(&mut req);
        let backend = self.backend.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let Ok(up) = on.await else { return };
            let cfg = WebSocketConfig::default()
                .max_message_size(Some(MAX_WS_MESSAGE))
                .max_frame_size(Some(MAX_WS_MESSAGE));
            let ws =
                WebSocketStream::from_raw_socket(TokioIo::new(up), Role::Server, Some(cfg)).await;
            let serve = backend.socket(ws, visitor, stop.clone());
            tokio::pin!(serve);
            tokio::select! {
                () = &mut serve => {}
                () = stop.cancelled() => {
                    let _ = tokio::time::timeout(STOP_GRACE, serve).await;
                }
            }
        });
        let mut r = Response::new(full(Bytes::new()));
        *r.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        let h = r.headers_mut();
        h.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        if let Ok(v) = HeaderValue::from_str(&accept) {
            h.insert(header::SEC_WEBSOCKET_ACCEPT, v);
        }
        r
    }

    async fn file(&self, method: &Method, handle: String) -> Response<Body> {
        if method != Method::GET && method != Method::HEAD {
            return plain(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        }
        let backend = self.backend.clone();
        backend.file(&handle, method == Method::HEAD).await
    }
}

/// `default-src 'none'; script-src <hashes>; …` without `connect-src` (§6 T4).
fn csp_head(html: &str) -> String {
    let hashes = inline_script_hashes(html);
    let script_src = if hashes.is_empty() {
        "'none'".to_owned()
    } else {
        hashes
            .iter()
            .map(|h| format!("'sha256-{h}'"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!(
        "default-src 'none'; script-src {script_src}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:; font-src 'self' data:; worker-src 'self' blob:; \
         frame-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    )
}

/// Base64 SHA-256 of the text of every inline `<script>` (one without `src`) in `html`, in page
/// order, as a CSP `'sha256-…'` source wants it: the bytes between `>` and `</script>` as the
/// browser hashes them, after the HTML parser's normalisation ([`as_parsed`]).
fn inline_script_hashes(html: &str) -> Vec<String> {
    use sha2::Digest as _;
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(open) = lower[at..].find("<script").map(|i| at + i) {
        let Some(tag_end) = lower[open..].find('>').map(|i| open + i) else {
            break;
        };
        let Some(close) = lower[tag_end..].find("</script").map(|i| tag_end + i) else {
            break;
        };
        let attrs = &lower[open + "<script".len()..tag_end];
        if !has_src(attrs) {
            let text = as_parsed(&html.as_bytes()[tag_end + 1..close]);
            let digest = sha2::Sha256::digest(&text);
            out.push(data_encoding::BASE64.encode(&digest));
        }
        at = close + "</script".len();
    }
    out
}

/// Script text as the HTML parser hands it to the browser: CRLF and lone CR become LF (input
/// stream preprocessing) and NUL becomes U+FFFD (script data state). Hashing the raw bytes instead
/// pins a script the browser never sees, and the CSP blocks the page's own script. The guest
/// bundle build refuses both bytes, so this is the borrowed path in practice.
fn as_parsed(raw: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !raw.iter().any(|&b| b == 0 || b == b'\r') {
        return std::borrow::Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter().copied().peekable();
    while let Some(b) = bytes.next() {
        match b {
            0 => out.extend_from_slice("\u{FFFD}".as_bytes()),
            b'\r' => {
                bytes.next_if_eq(&b'\n');
                out.push(b'\n');
            }
            b => out.push(b),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// A lowercased `<script …>` attribute string has a `src` attribute.
fn has_src(attrs: &str) -> bool {
    attrs
        .split(|c: char| c.is_ascii_whitespace())
        .any(|a| a == "src" || a.starts_with("src="))
}

/// The request's host as the proxy routed it: `:authority` (h2) or `Host`, lowercased, without
/// port and trailing dot.
fn request_host(h: &HeaderMap, uri: &http::Uri) -> String {
    let raw = uri
        .authority()
        .map(|a| a.as_str().to_owned())
        .or_else(|| {
            h.get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    share::routes::normalize_host(&raw)
}

/// `Origin` is exactly `https://<host>`.
fn origin_is(h: &HeaderMap, host: &str) -> bool {
    !host.is_empty()
        && h.get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|o| o.eq_ignore_ascii_case(&format!("https://{host}")))
}

/// §3 / T6: a POST must say `Sec-Fetch-Site: same-origin` and come from `https://<host>`.
fn same_origin_post(h: &HeaderMap, host: &str) -> bool {
    h.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("same-origin")
        && origin_is(h, host)
}

/// T6: a WebSocket handshake must come from `https://<host>`; a `Sec-Fetch-Site` header, when
/// the browser sends one, must say `same-origin`.
fn same_origin_ws(h: &HeaderMap, host: &str) -> bool {
    let site_ok = h
        .get("sec-fetch-site")
        .is_none_or(|v| v.to_str().ok() == Some("same-origin"));
    site_ok && origin_is(h, host)
}

/// Why [`read_capped`] gave up.
enum Capped {
    TooLarge,
    Broken,
}

/// The whole body, or [`Capped::TooLarge`] as soon as it passes `max` bytes.
async fn read_capped(mut body: Body, max: usize) -> Result<Bytes, Capped> {
    let mut buf = bytes::BytesMut::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| Capped::Broken)?;
        if let Ok(data) = frame.into_data() {
            if buf.len() + data.len() > max {
                return Err(Capped::TooLarge);
            }
            buf.extend_from_slice(&data);
        }
    }
    Ok(buf.freeze())
}

/// Why a `/c/api/*` request is refused before its body is read, if it is (§3, T6).
fn refuse_api(method: &Method, h: &HeaderMap, host: &str) -> Option<Response<Body>> {
    if method != Method::POST {
        return Some(json(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"));
    }
    if !same_origin_post(h, host) {
        return Some(json(StatusCode::FORBIDDEN, "forbidden"));
    }
    if !is_json(h) {
        return Some(json(StatusCode::UNSUPPORTED_MEDIA_TYPE, "bad_request"));
    }
    let declared = h
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_API_BODY as u64) {
        return Some(json(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
    }
    None
}

fn is_json(h: &HeaderMap) -> bool {
    h.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
}

/// The `Sec-WebSocket-Key` of a well-formed version-13 upgrade request.
fn websocket_key(h: &HeaderMap) -> Option<String> {
    let upgrade = h
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let connection = h
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case("upgrade"));
    let version = h
        .get(header::SEC_WEBSOCKET_VERSION)
        .and_then(|v| v.to_str().ok())
        == Some("13");
    let key = h
        .get(header::SEC_WEBSOCKET_KEY)
        .and_then(|v| v.to_str().ok())
        .filter(|k| !k.is_empty())?;
    (upgrade && connection && version).then(|| key.to_owned())
}

/// A `/c/f/` handle: one segment of base64url characters (128-bit capabilities are 22).
fn is_handle(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// §6 T1: what a guest learns from `open` before its key is accepted. A share without a key
/// (`"key": false`) answers in full: the link alone grants access. Any other answer (a key, or a
/// backend that did not say) is cut to `{"key": true, "mode"}`: no title, id, expiry or count.
fn pre_auth(open: serde_json::Value) -> serde_json::Value {
    if open.get("key").and_then(serde_json::Value::as_bool) == Some(false) {
        return open;
    }
    let mode = open
        .get("mode")
        .filter(|m| m.is_string())
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    serde_json::json!({ "key": true, "mode": mode })
}

/// Whether `Accept-Encoding` takes `gzip` (or `x-gzip`) with a non-zero `q`.
fn accepts_gzip(h: &HeaderMap) -> bool {
    h.get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            let coding = parts.next().unwrap_or_default();
            (coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip"))
                && parts.all(|p| {
                    let Some((k, q)) = p.split_once('=') else {
                        return true;
                    };
                    !k.trim().eq_ignore_ascii_case("q")
                        || q.trim().parse::<f32>().is_ok_and(|q| q > 0.0)
                })
        })
}

fn gzip_bytes(raw: &[u8]) -> Option<Bytes> {
    use std::io::Write as _;
    let mut enc = flate2::write::GzEncoder::new(
        Vec::with_capacity(raw.len() / 3),
        flate2::Compression::default(),
    );
    enc.write_all(raw).ok()?;
    enc.finish().ok().map(Bytes::from)
}

fn plain(status: StatusCode, msg: &'static str) -> Response<Body> {
    let mut r = Response::new(full(Bytes::from_static(msg.as_bytes())));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

fn json(status: StatusCode, error: &'static str) -> Response<Body> {
    let mut r = Response::new(full(serde_json::json!({ "error": error }).to_string()));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

    const HOST: &str = "chat.sky.tun.zip";
    const PAGE: &str = "<!doctype html><html><head><script type=\"module\">import('x')</script>\
        <script src=\"/c/assets/a.js\"></script></head><body><SCRIPT>alert(1)</SCRIPT></body></html>";

    #[derive(Default)]
    struct Fake {
        calls: std::sync::Mutex<Vec<(ApiCall, Bytes)>>,
        ignore_stop: bool,
        /// The `200` answer to `open`; `None` answers `404 gone` to every call.
        open: Option<serde_json::Value>,
    }

    #[async_trait::async_trait]
    impl ChatBackend for Fake {
        async fn api(
            &self,
            call: ApiCall,
            body: Bytes,
            _visitor: SocketAddr,
        ) -> (StatusCode, serde_json::Value) {
            self.calls.lock().unwrap().push((call, body));
            match (&self.open, call) {
                (Some(open), ApiCall::Open) => (StatusCode::OK, open.clone()),
                _ => (StatusCode::NOT_FOUND, serde_json::json!({"error": "gone"})),
            }
        }

        async fn socket(&self, mut ws: GuestSocket, _visitor: SocketAddr, stop: CancellationToken) {
            if self.ignore_stop {
                // Holds the socket and never looks at `stop`.
                std::future::pending::<()>().await;
            }
            loop {
                tokio::select! {
                    m = ws.next() => match m {
                        Some(Ok(Message::Text(t))) => {
                            let _ = ws.send(Message::Text(t)).await;
                        }
                        _ => return,
                    },
                    () = stop.cancelled() => {
                        let _ = ws.close(None).await;
                        return;
                    }
                }
            }
        }

        async fn file(&self, _handle: &str, _head: bool) -> Response<Body> {
            let mut r = Response::new(full("img"));
            r.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src *"),
            );
            r
        }
    }

    fn router(fake: Fake) -> (Router, Arc<Fake>) {
        let fake = Arc::new(fake);
        (Router::new(PAGE, fake.clone()), fake)
    }

    fn visitor() -> SocketAddr {
        "198.51.100.7:4000".parse().unwrap()
    }

    fn req(method: Method, path: &str, headers: &[(&str, &str)], body: Bytes) -> Request<Body> {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(full(body)).unwrap()
    }

    async fn call(r: &Router, rq: Request<Body>) -> Response<Body> {
        let rest = rq
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_owned())
            .unwrap();
        r.handle(rq, &rest, visitor(), CancellationToken::new())
            .await
    }

    const SAME: &[(&str, &str)] = &[
        ("origin", "https://chat.sky.tun.zip"),
        ("sec-fetch-site", "same-origin"),
        ("content-type", "application/json"),
    ];

    #[test]
    fn csp_hashes_exactly_the_inline_scripts() {
        use sha2::Digest as _;
        let want: Vec<String> = ["import('x')", "alert(1)"]
            .iter()
            .map(|s| data_encoding::BASE64.encode(&sha2::Sha256::digest(s.as_bytes())))
            .collect();
        assert_eq!(inline_script_hashes(PAGE), want);
        let csp = csp_head(PAGE);
        assert!(
            csp.contains(&format!(
                "script-src 'sha256-{}' 'sha256-{}';",
                want[0], want[1]
            )),
            "{csp}"
        );
        assert!(csp_head("<p>no scripts</p>").contains("script-src 'none';"));
    }

    /// An inline script as the browser hashes it for CSP: the HTML parser's input normalisation
    /// turns CRLF and lone CR into LF, and in script data a NUL becomes U+FFFD.
    fn browser_text(raw: &str) -> String {
        raw.replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\0', "\u{FFFD}")
    }

    fn sha256_b64(s: &str) -> String {
        use sha2::Digest as _;
        data_encoding::BASE64.encode(&sha2::Sha256::digest(s.as_bytes()))
    }

    /// A raw NUL (a minifier's template literal) or CR in the script must not leave the CSP
    /// pinning bytes the browser never hashes: the page's only script would be blocked.
    #[test]
    fn csp_hashes_the_script_as_the_html_parser_leaves_it() {
        let script = "const k=(a,b)=>`\0${a}\0${b}`;\r\nlet c=1;\rgo(k)\r";
        let page = format!("<!doctype html><script type=\"module\">{script}</script><p>\0\r</p>");
        assert_eq!(
            inline_script_hashes(&page),
            vec![sha256_b64(&browser_text(script))]
        );
        assert_eq!(
            inline_script_hashes("<script>a()</script>"),
            vec![sha256_b64("a()")]
        );
    }

    /// The page `/c/` serves pins its own inline module script as the browser will hash it.
    #[tokio::test]
    async fn served_guest_page_pins_its_script_as_parsed() {
        let html = crate::backend::guest_html();
        let r = Router::new(html, Arc::new(Fake::default()));
        let resp = call(&r, req(Method::GET, "/c/", &[], Bytes::new())).await;
        let csp = resp.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .to_owned();
        let open = html.find("<script type=\"module\"").unwrap();
        let start = open + html[open..].find('>').unwrap() + 1;
        let end = start + html[start..].find("</script>").unwrap();
        let want = format!(
            "script-src 'sha256-{}';",
            sha256_b64(&browser_text(&html[start..end]))
        );
        assert!(csp.contains(&want), "want {want}\n got {csp}");
    }

    /// 251 §6: every response, refusals and 404s included, carries the security headers; files
    /// get the sandbox CSP whatever the backend set; nothing sets a cookie.
    #[tokio::test]
    async fn security_headers_on_every_response() {
        let (r, _) = router(Fake::default());
        let cases = [
            req(Method::GET, "/c/", &[], Bytes::new()),
            req(Method::GET, "/c/?utm=x", &[], Bytes::new()),
            req(Method::GET, "/", &[], Bytes::new()),
            req(Method::GET, "/c", &[], Bytes::new()),
            req(Method::GET, "/c/api/open", &[], Bytes::new()),
            req(
                Method::POST,
                "/c/api/open",
                &[("origin", "https://evil.example")],
                Bytes::new(),
            ),
            req(Method::POST, "/c/api/join", SAME, Bytes::from_static(b"{}")),
            req(Method::GET, "/c/ws", &[], Bytes::new()),
            req(Method::GET, "/c/f/AbC_-9", &[], Bytes::new()),
            req(Method::GET, "/c/f/../../etc/passwd", &[], Bytes::new()),
        ];
        for rq in cases {
            let path = rq.uri().to_string();
            let resp = call(&r, rq).await;
            let h = resp.headers();
            let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
            if path.starts_with("/c/f/AbC") {
                assert!(csp.starts_with("sandbox"), "{path}: {csp}");
            } else {
                assert!(
                    csp.starts_with("default-src 'none'; script-src 'sha256-"),
                    "{path}: {csp}"
                );
                assert!(
                    csp.ends_with("connect-src 'self' wss://chat.sky.tun.zip"),
                    "{path}: {csp}"
                );
                assert!(csp.contains("frame-ancestors 'none'"), "{path}");
            }
            assert_eq!(h[header::REFERRER_POLICY], "no-referrer", "{path}");
            assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{path}");
            assert_eq!(h["cross-origin-opener-policy"], "same-origin", "{path}");
            assert_eq!(h["cross-origin-resource-policy"], "same-origin", "{path}");
            assert!(
                h["permissions-policy"]
                    .to_str()
                    .unwrap()
                    .contains("camera=()"),
                "{path}"
            );
            assert_eq!(h["x-robots-tag"], "noindex, nofollow", "{path}");
            assert_eq!(h[header::CACHE_CONTROL], "no-store", "{path}");
            assert_eq!(
                h[header::STRICT_TRANSPORT_SECURITY],
                "max-age=31536000",
                "{path}"
            );
            assert!(h.get(header::SET_COOKIE).is_none(), "{path}");
        }
    }

    /// #8: the page goes out gzipped to a browser that accepts gzip, as is otherwise, and the
    /// gzip decodes to exactly the embedded page.
    #[tokio::test]
    async fn page_is_gzipped_when_accepted() {
        use std::io::Read as _;
        let (r, _) = router(Fake::default());
        for ae in ["gzip, deflate, br", "br;q=1.0, gzip;q=0.8", "GZIP"] {
            let resp = call(
                &r,
                req(Method::GET, "/c/", &[("accept-encoding", ae)], Bytes::new()),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "{ae}");
            let h = resp.headers().clone();
            assert_eq!(h[header::CONTENT_ENCODING], "gzip", "{ae}");
            assert_eq!(h[header::VARY], "accept-encoding", "{ae}");
            let gz = resp.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                h[header::CONTENT_LENGTH],
                gz.len().to_string().as_str(),
                "{ae}"
            );
            let mut page = String::new();
            flate2::read::GzDecoder::new(&gz[..])
                .read_to_string(&mut page)
                .unwrap();
            assert_eq!(page, PAGE, "{ae}");
        }
        for ae in [
            None,
            Some("br"),
            Some("gzip;q=0"),
            Some("identity"),
            Some("gzipx"),
        ] {
            let headers: Vec<(&str, &str)> =
                ae.map(|v| ("accept-encoding", v)).into_iter().collect();
            let resp = call(&r, req(Method::GET, "/c/", &headers, Bytes::new())).await;
            assert!(
                resp.headers().get(header::CONTENT_ENCODING).is_none(),
                "{ae:?}"
            );
            assert_eq!(resp.headers()[header::VARY], "accept-encoding", "{ae:?}");
            assert_eq!(
                resp.into_body().collect().await.unwrap().to_bytes(),
                PAGE,
                "{ae:?}"
            );
        }
    }

    /// #6 (§6 T1): before its key is accepted a guest learns only that a key is needed and the
    /// mode: the backend's title, share id, expiry and anything else never reach the page. A
    /// share without a key answers in full.
    #[tokio::test]
    async fn open_before_the_key_carries_no_title() {
        let full_answer = |key: serde_json::Value| {
            serde_json::json!({
                "share": "cs_1", "mode": "observe", "key": key, "title": "Payroll for Q3",
                "expires_ms": 9, "messages": 12,
            })
        };
        async fn open(r: &Router) -> (String, serde_json::Value) {
            let rq = req(
                Method::POST,
                "/c/api/open",
                SAME,
                Bytes::from_static(br#"{"token":"t"}"#),
            );
            let resp = call(r, rq).await;
            assert_eq!(resp.status(), StatusCode::OK);
            let b = resp.into_body().collect().await.unwrap().to_bytes();
            (
                String::from_utf8(b.to_vec()).unwrap(),
                serde_json::from_slice(&b).unwrap(),
            )
        }
        // A key, or an answer that does not say `"key": false`: cut to `{key, mode}`.
        for key in [
            serde_json::json!(true),
            serde_json::Value::Null,
            serde_json::json!("yes"),
        ] {
            let (r, _) = router(Fake {
                open: Some(full_answer(key.clone())),
                ..Fake::default()
            });
            let (raw, v) = open(&r).await;
            assert_eq!(
                v,
                serde_json::json!({"key": true, "mode": "observe"}),
                "{key}"
            );
            assert!(
                !raw.contains("Payroll") && !raw.contains("cs_1"),
                "{key}: {raw}"
            );
        }
        let (r, _) = router(Fake {
            open: Some(
                serde_json::json!({"key": true, "mode": {"x": "Payroll"}, "title": "Payroll"}),
            ),
            ..Fake::default()
        });
        assert_eq!(
            open(&r).await.1,
            serde_json::json!({"key": true, "mode": null})
        );
        // No key: the link alone admits, so the answer passes as is.
        let (r, _) = router(Fake {
            open: Some(full_answer(serde_json::json!(false))),
            ..Fake::default()
        });
        assert_eq!(open(&r).await.1, full_answer(serde_json::json!(false)));
    }

    #[tokio::test]
    async fn page_routes_and_404s() {
        let (r, _) = router(Fake::default());
        let resp = call(&r, req(Method::GET, "/c/", &[], Bytes::new())).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert_eq!(resp.into_body().collect().await.unwrap().to_bytes(), PAGE);
        for p in [
            "/",
            "/c",
            "/c/index.html",
            "/c/api/",
            "/c/api/other",
            "/c/assets/a.js",
            "/c/f/",
            "/c/f/a/b",
            "/x/c/",
        ] {
            let resp = call(&r, req(Method::GET, p, &[], Bytes::new())).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{p}");
        }
        let resp = call(&r, req(Method::GET, "/c/api/open", &[], Bytes::new())).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        let resp = call(&r, req(Method::POST, "/c/", SAME, Bytes::new())).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    /// T6: `/c/api/*` takes only same-origin JSON POSTs of at most 4 KiB.
    #[tokio::test]
    async fn api_requires_same_origin_json_and_a_small_body() {
        let (r, fake) = router(Fake::default());
        let body = || Bytes::from_static(br#"{"token":"t"}"#);
        let refused: [(&[(&str, &str)], StatusCode); 5] = [
            (
                &[
                    ("origin", "https://evil.example"),
                    ("sec-fetch-site", "cross-site"),
                    ("content-type", "application/json"),
                ],
                StatusCode::FORBIDDEN,
            ),
            (
                &[
                    ("origin", "https://chat.sky.tun.zip"),
                    ("sec-fetch-site", "same-site"),
                    ("content-type", "application/json"),
                ],
                StatusCode::FORBIDDEN,
            ),
            (
                &[
                    ("origin", "https://chat.sky.tun.zip"),
                    ("content-type", "application/json"),
                ],
                StatusCode::FORBIDDEN,
            ),
            (
                &[
                    ("origin", "https://other.sky.tun.zip"),
                    ("sec-fetch-site", "same-origin"),
                    ("content-type", "application/json"),
                ],
                StatusCode::FORBIDDEN,
            ),
            (
                &[
                    ("origin", "https://chat.sky.tun.zip"),
                    ("sec-fetch-site", "same-origin"),
                    ("content-type", "text/plain"),
                ],
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
        ];
        for (headers, want) in refused {
            let resp = call(&r, req(Method::POST, "/c/api/open", headers, body())).await;
            assert_eq!(resp.status(), want, "{headers:?}");
        }
        let big = Bytes::from(vec![b' '; MAX_API_BODY + 1]);
        let resp = call(&r, req(Method::POST, "/c/api/join", SAME, big.clone())).await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        // Streamed without a length: still capped.
        let chunks = futures::stream::iter(
            big.chunks(512)
                .map(|c| {
                    Ok::<_, share::proxy::BoxError>(hyper::body::Frame::data(
                        Bytes::copy_from_slice(c),
                    ))
                })
                .collect::<Vec<_>>(),
        );
        let mut streamed = req(Method::POST, "/c/api/join", SAME, Bytes::new());
        *streamed.body_mut() = http_body_util::StreamBody::new(chunks).boxed_unsync();
        let resp = call(&r, streamed).await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(
            fake.calls.lock().unwrap().is_empty(),
            "no refused body reached the backend"
        );

        let resp = call(&r, req(Method::POST, "/c/api/open", SAME, body())).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            resp.into_body().collect().await.unwrap().to_bytes(),
            r#"{"error":"gone"}"#
        );
        let resp = call(
            &r,
            req(
                Method::POST,
                "/c/api/join",
                &[
                    ("content-type", "application/json; charset=utf-8"),
                    SAME[0],
                    SAME[1],
                ],
                body(),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], (ApiCall::Open, body()));
        assert_eq!(calls[1].0, ApiCall::Join);
    }

    /// Serve `r` on one in-memory HTTP/1.1 connection with upgrades; `stop` is the mount's token.
    fn serve(r: Arc<Router>, stop: CancellationToken) -> tokio::io::DuplexStream {
        let (client, server) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(move |rq: Request<hyper::body::Incoming>| {
                let (r, stop) = (r.clone(), stop.clone());
                async move {
                    let rest = rq
                        .uri()
                        .path_and_query()
                        .map(|p| p.as_str().to_owned())
                        .unwrap();
                    let rq = rq.map(|b| b.map_err(Into::into).boxed_unsync());
                    Ok::<_, std::convert::Infallible>(r.handle(rq, &rest, visitor(), stop).await)
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(server), svc)
                .with_upgrades()
                .await;
        });
        client
    }

    fn ws_request(origin: Option<&str>) -> http::Request<()> {
        let mut rq = format!("ws://{HOST}/c/ws").into_client_request().unwrap();
        if let Some(o) = origin {
            rq.headers_mut()
                .insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        rq
    }

    /// T6 and §3: the WebSocket upgrade needs the chat origin, reaches the backend, and closes
    /// when the mount's stop token fires: at once when the backend honours it, within
    /// [`STOP_GRACE`] when it does not.
    #[tokio::test]
    async fn ws_upgrade_same_origin_reaches_backend_and_closes_on_stop() {
        for ignore_stop in [false, true] {
            let (r, _) = router(Fake {
                ignore_stop,
                ..Fake::default()
            });
            let r = Arc::new(r);
            let stop = CancellationToken::new();

            let refused = tokio_tungstenite::client_async(
                ws_request(Some("https://evil.example")),
                serve(r.clone(), stop.clone()),
            )
            .await;
            match refused {
                Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                    assert_eq!(resp.status(), StatusCode::FORBIDDEN)
                }
                other => panic!("cross-origin upgrade not refused: {:?}", other.map(|_| ())),
            }
            assert!(
                tokio_tungstenite::client_async(ws_request(None), serve(r.clone(), stop.clone()))
                    .await
                    .is_err(),
                "an upgrade without Origin is refused"
            );

            let (mut ws, resp) = tokio_tungstenite::client_async(
                ws_request(Some("https://chat.sky.tun.zip")),
                serve(r.clone(), stop.clone()),
            )
            .await
            .unwrap();
            assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
            assert_eq!(resp.headers()[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(r.sockets.load(Ordering::SeqCst), 1);
            if !ignore_stop {
                ws.send(Message::text("hi")).await.unwrap();
                let echoed = ws.next().await.unwrap().unwrap();
                assert_eq!(echoed, Message::text("hi"));
            }
            let t0 = tokio::time::Instant::now();
            stop.cancel();
            let ended = tokio::time::timeout(Duration::from_secs(1), async {
                while let Some(Ok(m)) = ws.next().await {
                    if m.is_close() {
                        break;
                    }
                }
            })
            .await;
            assert!(
                ended.is_ok(),
                "socket open 1 s after stop (ignore_stop {ignore_stop})"
            );
            assert!(t0.elapsed() <= STOP_GRACE + Duration::from_millis(200));
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.sockets.load(Ordering::SeqCst), 0, "slot released");

            // After stop: no new socket.
            let late = tokio_tungstenite::client_async(
                ws_request(Some("https://chat.sky.tun.zip")),
                serve(r.clone(), stop.clone()),
            )
            .await;
            assert!(late.is_err());
        }
    }

    #[tokio::test]
    async fn ws_engine_cap_answers_503() {
        let (r, _) = router(Fake::default());
        r.sockets.store(MAX_ENGINE_SOCKETS, Ordering::SeqCst);
        let r = Arc::new(r);
        let refused = tokio_tungstenite::client_async(
            ws_request(Some("https://chat.sky.tun.zip")),
            serve(r.clone(), CancellationToken::new()),
        )
        .await;
        match refused {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE)
            }
            other => panic!("cap not enforced: {:?}", other.map(|_| ())),
        }
        assert_eq!(r.sockets.load(Ordering::SeqCst), MAX_ENGINE_SOCKETS);
    }
}
