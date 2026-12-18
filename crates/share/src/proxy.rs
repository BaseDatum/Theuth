//! The visitor-facing HTTP service (210 §4.2 step 5, §5.6): route by host and longest prefix
//! (`421` for hosts this engine does not route), gate, then reverse-proxy a `port` source or serve
//! a `dir` source. Header policy: strip incoming forwarding headers, set `X-Forwarded-*`, rewrite
//! `Host` to `localhost:<port>`, rewrite `Location`/`Content-Location` whose origin is the
//! upstream. Upgrades (WebSocket) go through `hyper::upgrade::on` + `copy_bidirectional`.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode, Version};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Full, StreamBody};
use hyper_util::rt::TokioIo;
use tokio_util::sync::CancellationToken;

use crate::gate::{Gate, Step};
use crate::model::Source;
use crate::page::{fail, wants_html};
use crate::routes::{Lookup, Mount, Table, normalize_host};
use crate::sources::PortGuard;

/// Body error.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
/// Response body of every visitor answer.
pub type Body = UnsyncBoxBody<Bytes, BoxError>;

/// A fixed body.
pub fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).map_err(|e| match e {}).boxed_unsync()
}

/// A plain-text answer.
pub fn text(status: StatusCode, msg: &str) -> Response<Body> {
    let mut r = Response::new(full(msg.to_owned()));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

/// Exact single non-empty path segment (`/<id>`) at the root of the events receiver host.
fn is_receiver_endpoint_path(rest: &str) -> bool {
    rest.strip_prefix('/')
        .is_some_and(|seg| !seg.is_empty() && !seg.contains('/'))
}

/// Forwarding headers a visitor may not supply (§5.6).
pub const STRIPPED: &[&str] = &[
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-forwarded-prefix",
    "x-forwarded-port",
    "x-real-ip",
];

/// Hop-by-hop headers (RFC 9110 §7.6.1) dropped on both legs unless upgrading.
const HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

fn is_upgrade(h: &HeaderMap) -> bool {
    h.get(header::UPGRADE).is_some()
        && h.get_all(header::CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| {
                v.split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
            })
}

fn strip_hop(h: &mut HeaderMap, keep_upgrade: bool) {
    let named: Vec<HeaderName> = h
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|t| HeaderName::from_bytes(t.trim().as_bytes()).ok())
        .filter(|n| !(keep_upgrade && n == header::UPGRADE))
        .collect();
    for n in named {
        h.remove(n);
    }
    for n in HOP {
        if keep_upgrade && (*n == "connection" || *n == "upgrade") {
            continue;
        }
        h.remove(*n);
    }
}

/// The request-side header policy (§5.6).
pub fn request_headers(
    h: &mut HeaderMap,
    visitor: IpAddr,
    public_host: &str,
    prefix: &str,
    port: u16,
) {
    let upgrade = is_upgrade(h);
    strip_hop(h, upgrade);
    for n in STRIPPED {
        h.remove(*n);
    }
    let set = |h: &mut HeaderMap, n: &'static str, v: &str| {
        if let Ok(v) = HeaderValue::from_str(v) {
            h.insert(n, v);
        }
    };
    // A v4-mapped address (`::ffff:a.b.c.d`) is written as plain IPv4 (E2E1 finding 6).
    set(h, "x-forwarded-for", &visitor.to_canonical().to_string());
    set(h, "x-forwarded-proto", "https");
    set(h, "x-forwarded-host", public_host);
    if !prefix.is_empty() {
        set(h, "x-forwarded-prefix", prefix);
    }
    set(h, "host", &format!("localhost:{port}"));
}

/// Rewrite a `Location`/`Content-Location` whose origin is the upstream to the public URL with the
/// mount prefixed; `None` leaves the value as it is.
pub fn rewrite_location(value: &str, port: u16, public_origin_with_prefix: &str) -> Option<String> {
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        let origin = format!("http://{host}:{port}");
        if let Some(rest) = value.strip_prefix(&origin)
            && (rest.is_empty() || rest.starts_with(['/', '?', '#']))
        {
            let rest = if rest.is_empty() { "/" } else { rest };
            return Some(format!("{public_origin_with_prefix}{rest}"));
        }
    }
    None
}

/// The response-side header policy.
pub fn response_headers(h: &mut HeaderMap, port: u16, m: &Mount, upgraded: bool) {
    strip_hop(h, upgraded);
    for name in [header::LOCATION, header::CONTENT_LOCATION] {
        if let Some(v) = h.get(&name).and_then(|v| v.to_str().ok())
            && let Some(new) = rewrite_location(v, port, &m.origin_with_prefix())
            && let Ok(v) = HeaderValue::from_str(&new)
        {
            h.insert(name, v);
        }
    }
}

/// The visitor service of one engine.
pub struct Proxy {
    /// Routes.
    pub table: Arc<Table>,
    /// `port` checks.
    pub ports: PortGuard,
    /// Interstitial and password gate.
    pub gate: Arc<Gate>,
}

/// The in-process handlers of the mounts that dispatch before the gate.
#[derive(Clone, Default)]
struct Handlers {
    receiver: Option<Arc<dyn crate::receiver::ReceiverHandler>>,
    mcp: Option<Arc<dyn crate::mcp::McpHandler>>,
    chat: Option<Arc<dyn crate::chat::ChatHandler>>,
}

impl Handlers {
    fn installed() -> Self {
        Self {
            receiver: crate::receiver::handler(),
            mcp: crate::mcp::handler(),
            chat: crate::chat::handler(),
        }
    }
}

/// Upstream connect (port checks, TCP connect and HTTP/1.1 handshake) deadline.
pub const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Upstream response-head deadline (the design's 60 s idle upstream, §7.5).
pub const UPSTREAM_HEAD_TIMEOUT: Duration = Duration::from_secs(60);

impl Proxy {
    /// Answer one visitor request that arrived on a TLS connection whose SNI was `sni`. A request
    /// whose `Host`/`:authority` this engine does not route, or that belongs to another name than
    /// the SNI's (a coalesced h2 connection), gets `421` (§5.4) and the browser retries on a
    /// connection of its own.
    pub async fn handle<B>(&self, req: Request<B>, visitor: SocketAddr, sni: &str) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        self.handle_with_handlers(req, visitor, sni, Handlers::installed())
            .await
    }

    #[cfg(test)]
    async fn handle_with_receiver<B>(
        &self,
        req: Request<B>,
        visitor: SocketAddr,
        sni: &str,
        receiver: Option<Arc<dyn crate::receiver::ReceiverHandler>>,
    ) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let handlers = Handlers {
            receiver,
            ..Handlers::default()
        };
        self.handle_with_handlers(req, visitor, sni, handlers).await
    }

    async fn handle_with_handlers<B>(
        &self,
        req: Request<B>,
        visitor: SocketAddr,
        sni: &str,
        handlers: Handlers,
    ) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let host = req
            .uri()
            .authority()
            .map(|a| a.as_str().to_owned())
            .or_else(|| {
                req.headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        let nav = wants_html(req.headers());
        let shown = normalize_host(&host);
        let (m, rest) = match self.table.lookup(&host, req.uri().path()) {
            Lookup::Misdirected => {
                return fail(
                    StatusCode::MISDIRECTED_REQUEST,
                    "misdirected request",
                    nav,
                    Some(&shown),
                );
            }
            Lookup::NotFound => {
                return fail(StatusCode::NOT_FOUND, "not found", nav, Some(&shown));
            }
            Lookup::Found(m, rest) => (m, rest),
        };
        if m.name_of(sni).is_none() || m.name_of(sni) != m.name_of(&host) {
            return fail(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected request",
                nav,
                Some(&shown),
            );
        }
        // §7.4: stopping the share resets what is still streaming for it (bodies, upgrades).
        let stop = self.table.stop_token(&m.share);
        if matches!(m.source, Source::Receiver) {
            if !is_receiver_endpoint_path(&rest) {
                return fail(StatusCode::NOT_FOUND, "not found", nav, Some(&shown));
            }
            let rest = match req.uri().query() {
                Some(q) => format!("{rest}?{q}"),
                None => rest,
            };
            let req = req.map(|b| b.map_err(Into::into).boxed_unsync());
            let resp = match handlers.receiver {
                Some(h) => h.handle(req, &rest, visitor).await,
                None => text(StatusCode::SERVICE_UNAVAILABLE, "receiver not ready"),
            };
            return resp.map(|b| until_stopped(b, stop));
        }
        if matches!(m.source, Source::Mcp) {
            let rest = match req.uri().query() {
                Some(q) => format!("{rest}?{q}"),
                None => rest,
            };
            let req = req.map(|b| b.map_err(Into::into).boxed_unsync());
            let resp = match handlers.mcp {
                Some(h) => h.handle(req, &rest, visitor).await,
                None => text(StatusCode::SERVICE_UNAVAILABLE, "MCP server not ready"),
            };
            return resp.map(|b| until_stopped(b, stop));
        }
        if matches!(m.source, Source::Chat) {
            // 251 §6 T7: the share layer never logs the path or query of the chat host. The
            // handler gets the stop token so an upgraded guest socket closes when the mount
            // leaves the route table.
            let rest = match req.uri().query() {
                Some(q) => format!("{rest}?{q}"),
                None => rest,
            };
            let req = req.map(|b| b.map_err(Into::into).boxed_unsync());
            let resp = match handlers.chat {
                Some(h) => h.handle(req, &rest, visitor, stop.clone()).await,
                None => text(StatusCode::SERVICE_UNAVAILABLE, "chat sharing not ready"),
            };
            return resp.map(|b| until_stopped(b, stop));
        }
        let resp = match self.gate.step(&m, &rest, req.method(), req.headers()) {
            Step::Pass => match &m.source {
                Source::Port(port) => {
                    self.forward(req, &m, *port, rest, visitor.ip(), stop.clone())
                        .await
                }
                Source::Dir(_) => serve_dir(&m, &rest, req.method(), req.headers()).await,
                Source::Receiver => unreachable!("receiver mounts return before the gate"),
                Source::Mcp => unreachable!("MCP mounts return before the gate"),
                Source::Chat => unreachable!("chat mounts return before the gate"),
            },
            Step::Respond(r) => r,
            Step::Continue => self.gate.proceed(&m, req.headers()),
            Step::Login => self.gate.login(&m, visitor.ip(), req).await,
        };
        resp.map(|b| until_stopped(b, stop))
    }

    async fn forward<B>(
        &self,
        mut req: Request<B>,
        m: &Mount,
        port: u16,
        rest: String,
        visitor: IpAddr,
        stop: CancellationToken,
    ) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let nav = wants_html(req.headers());
        let shown = format!("{}{}", normalize_host(&m.host), m.prefix);
        let fail = |status, msg: &str| fail(status, msg, nav, Some(&shown));
        let connect = async {
            let stream = self.ports.connect(port).await.map_err(|e| e.to_string())?;
            let _ = stream.set_nodelay(true);
            hyper::client::conn::http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|e| e.to_string())
        };
        let (mut sender, conn) = match tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, connect).await
        {
            Ok(Ok(x)) => x,
            Ok(Err(e)) => return fail(StatusCode::BAD_GATEWAY, &e),
            Err(_) => {
                return fail(
                    StatusCode::GATEWAY_TIMEOUT,
                    "the app did not answer in time",
                );
            }
        };
        let upgrade = is_upgrade(req.headers());
        let visitor_up = upgrade.then(|| hyper::upgrade::on(&mut req));
        let (mut parts, body) = req.into_parts();
        let pq = match parts.uri.query() {
            Some(q) => format!("{rest}?{q}"),
            None => rest,
        };
        parts.uri = match pq.parse() {
            Ok(u) => u,
            Err(_) => return fail(StatusCode::BAD_REQUEST, "bad path"),
        };
        parts.version = Version::HTTP_11;
        request_headers(
            &mut parts.headers,
            visitor,
            &normalize_host(&m.host),
            &m.prefix,
            port,
        );
        let req = Request::from_parts(parts, body.map_err(Into::into).boxed_unsync());
        tokio::spawn(async move {
            let _ = conn.with_upgrades().await;
        });
        let mut resp =
            match tokio::time::timeout(UPSTREAM_HEAD_TIMEOUT, sender.send_request(req)).await {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => return fail(StatusCode::BAD_GATEWAY, &e.to_string()),
                Err(_) => {
                    return fail(
                        StatusCode::GATEWAY_TIMEOUT,
                        "the app did not answer in time",
                    );
                }
            };
        let upgraded = resp.status() == StatusCode::SWITCHING_PROTOCOLS;
        if upgraded && let Some(visitor_up) = visitor_up {
            let upstream_up = hyper::upgrade::on(&mut resp);
            tokio::spawn(async move {
                let copy = async {
                    if let (Ok(v), Ok(u)) = tokio::join!(visitor_up, upstream_up) {
                        let _ = tokio::io::copy_bidirectional(
                            &mut TokioIo::new(v),
                            &mut TokioIo::new(u),
                        )
                        .await;
                    }
                };
                // Stopping the share drops both halves (§7.4).
                tokio::select! {
                    () = copy => {}
                    () = stop.cancelled() => {}
                }
            });
        }
        response_headers(resp.headers_mut(), port, m, upgraded);
        resp.map(|b| b.map_err(Into::into).boxed_unsync())
    }
}

/// `body`, ending in an error once `stop` fires: hyper resets the h2 stream (or closes the
/// HTTP/1.1 connection) instead of finishing a response for a share that was stopped. Size
/// hint and end-of-stream are the inner body's, so framing (`Content-Length`) is unchanged.
pub fn until_stopped(body: Body, stop: CancellationToken) -> Body {
    use hyper::body::Body as _;
    if body.is_end_stream() {
        return body;
    }
    UntilStopped {
        inner: body,
        stop: Box::pin(stop.cancelled_owned()),
    }
    .boxed_unsync()
}

struct UntilStopped {
    inner: Body,
    stop: std::pin::Pin<Box<tokio_util::sync::WaitForCancellationFutureOwned>>,
}

impl hyper::body::Body for UntilStopped {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, BoxError>>> {
        if self.stop.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Some(Err("the share was stopped".into())));
        }
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

/// Serve a file of a `dir` source (§5.6, F-m8): full bodies with an `ETag` from size and mtime.
/// Opened below the mount's pinned root only ([`crate::sources::DirPin::open`]).
async fn serve_dir(m: &Mount, rest: &str, method: &Method, headers: &HeaderMap) -> Response<Body> {
    let nav = wants_html(headers);
    let shown = format!("{}{}", normalize_host(&m.host), m.prefix);
    if method != Method::GET && method != Method::HEAD {
        return fail(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed",
            nav,
            Some(&shown),
        );
    }
    let Some(pin) = m.dir.clone() else {
        return fail(StatusCode::NOT_FOUND, "not found", nav, Some(&shown));
    };
    let rest = rest.to_owned();
    let opened = tokio::task::spawn_blocking(move || {
        let (canon, f) = pin.open(&rest)?;
        let meta = f.metadata().ok()?;
        Some((canon, f, meta))
    })
    .await
    .ok()
    .flatten();
    let Some((canon, f, meta)) = opened else {
        return fail(StatusCode::NOT_FOUND, "not found", nav, Some(&shown));
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let etag = format!("\"{:x}-{:x}\"", meta.len(), mtime);
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        let mut r = Response::new(full(Bytes::new()));
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        return r;
    }
    let mime = mime_guess::from_path(&canon).first_or_octet_stream();
    let body = if method == Method::HEAD {
        full(Bytes::new())
    } else {
        let stream = tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(f));
        StreamBody::new(futures::StreamExt::map(stream, |r| {
            r.map(hyper::body::Frame::data)
                .map_err(|e| Box::new(e) as BoxError)
        }))
        .boxed_unsync()
    };
    let mut r = Response::new(body);
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(mime.as_ref()) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.len()));
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Access;
    use crate::sources::{NoOwnPorts, NotTheuth};

    fn mount(host: &str, prefix: &str, source: Source) -> Mount {
        let dir = match &source {
            Source::Dir(d) => {
                crate::sources::pin_root(d, std::path::Path::new("/nonexistent"), None).ok()
            }
            Source::Port(_) | Source::Receiver | Source::Mcp | Source::Chat => None,
        };
        Mount {
            share: "s1".into(),
            host: host.into(),
            prefix: prefix.into(),
            source,
            access: Access::Public,
            interstitial: false,
            domain: "tun.zip".into(),
            dir,
        }
    }

    #[test]
    fn header_policy() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("6.6.6.6"));
        h.insert("forwarded", HeaderValue::from_static("for=6.6.6.6"));
        h.insert("x-real-ip", HeaderValue::from_static("6.6.6.6"));
        h.insert(
            "connection",
            HeaderValue::from_static("keep-alive, x-secret"),
        );
        h.insert("x-secret", HeaderValue::from_static("1"));
        h.insert("host", HeaderValue::from_static("app.sky.tun.zip"));
        request_headers(
            &mut h,
            "203.0.113.9".parse().unwrap(),
            "app.sky.tun.zip",
            "",
            5173,
        );
        assert_eq!(h["x-forwarded-for"], "203.0.113.9");
        assert_eq!(h["x-forwarded-proto"], "https");
        assert_eq!(h["x-forwarded-host"], "app.sky.tun.zip");
        assert_eq!(h["host"], "localhost:5173");
        assert!(h.get("forwarded").is_none() && h.get("x-real-ip").is_none());
        assert!(h.get("connection").is_none() && h.get("x-secret").is_none());
        assert!(h.get("x-forwarded-prefix").is_none());

        let mut up = HeaderMap::new();
        up.insert("connection", HeaderValue::from_static("Upgrade"));
        up.insert("upgrade", HeaderValue::from_static("websocket"));
        request_headers(&mut up, "::1".parse().unwrap(), "h", "/p", 1);
        assert_eq!(up["upgrade"], "websocket");
        assert_eq!(up["x-forwarded-prefix"], "/p");

        let mut mapped = HeaderMap::new();
        request_headers(
            &mut mapped,
            "::ffff:188.251.216.205".parse().unwrap(),
            "h",
            "",
            1,
        );
        assert_eq!(mapped["x-forwarded-for"], "188.251.216.205");
        let mut v6 = HeaderMap::new();
        request_headers(&mut v6, "2001:db8::7".parse().unwrap(), "h", "", 1);
        assert_eq!(v6["x-forwarded-for"], "2001:db8::7");
    }

    #[test]
    fn location_rewrite() {
        let o = "https://app.sky.tun.zip";
        assert_eq!(
            rewrite_location("http://localhost:5173/login?x=1", 5173, o).as_deref(),
            Some("https://app.sky.tun.zip/login?x=1")
        );
        assert_eq!(
            rewrite_location("http://127.0.0.1:5173", 5173, "https://sky.tun.zip/docs").as_deref(),
            Some("https://sky.tun.zip/docs/")
        );
        assert_eq!(rewrite_location("http://localhost:51730/x", 5173, o), None);
        assert_eq!(rewrite_location("https://example.org/", 5173, o), None);
        assert_eq!(rewrite_location("/relative", 5173, o), None);
    }

    fn proxy(table: Arc<Table>) -> Proxy {
        Proxy {
            table,
            ports: PortGuard {
                own: Arc::new(NoOwnPorts),
                process: Arc::new(NotTheuth),
            },
            gate: Arc::new(Gate::new(cookie::Key::generate())),
        }
    }

    fn get(host: &str, path: &str) -> Request<Full<Bytes>> {
        Request::builder()
            .uri(path)
            .header("host", host)
            .body(Full::new(Bytes::new()))
            .unwrap()
    }

    #[tokio::test]
    async fn misdirected_and_dir_and_upstream() {
        let tmp = tempfile::Builder::new().prefix("share").tempdir().unwrap();
        std::fs::write(tmp.path().join("index.html"), "<h1>hi</h1>").unwrap();
        let table = Arc::new(Table::default());
        table.insert(mount(
            "sky.tun.zip",
            "/docs",
            Source::Dir(tmp.path().to_str().unwrap().into()),
        ));

        // An upstream that echoes the headers it saw and redirects to its own origin.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (s, _) = l.accept().await.unwrap();
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(
                        |req: Request<hyper::body::Incoming>| async move {
                            let seen = format!(
                                "{}|{}|{}",
                                req.headers()["host"].to_str().unwrap(),
                                req.headers()["x-forwarded-for"].to_str().unwrap(),
                                req.uri()
                            );
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(302)
                                    .header("location", format!("http://localhost:{port}/next"))
                                    .body(Full::new(Bytes::from(seen)))
                                    .unwrap(),
                            )
                        },
                    );
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(s), svc)
                        .await;
                });
            }
        });
        table.insert(Mount {
            share: "s2".into(),
            ..mount("app.sky.tun.zip", "", Source::Port(port))
        });
        let p = proxy(table);
        let v: SocketAddr = "198.51.100.7:4000".parse().unwrap();

        let r = p
            .handle(get("docs.sky.tun.zip", "/"), v, "sky.tun.zip")
            .await;
        assert_eq!(r.status(), StatusCode::MISDIRECTED_REQUEST);
        let r = p
            .handle(get("sky.tun.zip", "/other"), v, "sky.tun.zip")
            .await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        // m5: a routed host of another name than the connection's SNI is misdirected.
        let r = p
            .handle(get("sky.tun.zip", "/docs/"), v, "other.tun.zip")
            .await;
        assert_eq!(r.status(), StatusCode::MISDIRECTED_REQUEST);
        let r = p
            .handle(get("sky.tun.zip", "/docs/"), v, "app.sky.tun.zip")
            .await;
        assert_eq!(r.status(), StatusCode::OK, "same name, coalesced sub-label");
        let r = p
            .handle(get("sky.tun.zip", "/docs/"), v, "sky.tun.zip")
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            r.into_body().collect().await.unwrap().to_bytes(),
            "<h1>hi</h1>"
        );

        let mut req = get("app.sky.tun.zip", "/a?b=1");
        req.headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_static("6.6.6.6"));
        let r = p.handle(req, v, "app.sky.tun.zip").await;
        assert_eq!(r.status(), StatusCode::FOUND);
        assert_eq!(r.headers()["location"], "https://app.sky.tun.zip/next");
        let body = r.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, format!("localhost:{port}|198.51.100.7|/a?b=1"));
    }

    struct EchoReceiver;

    #[async_trait::async_trait]
    impl crate::receiver::ReceiverHandler for EchoReceiver {
        async fn handle(
            &self,
            req: crate::receiver::Request<crate::receiver::ReqBody>,
            rest: &str,
            visitor: SocketAddr,
        ) -> crate::receiver::Response<crate::receiver::RespBody> {
            let method = req.method().as_str().to_owned();
            let body = req.into_body().collect().await.unwrap().to_bytes();
            let msg = format!(
                "{method}|{rest}|{visitor}|{}",
                String::from_utf8_lossy(&body)
            );
            text(StatusCode::ACCEPTED, &msg)
        }
    }

    #[tokio::test]
    async fn receiver_routes_to_handler_bypasses_gate_and_returns_503_when_missing() {
        let table = Arc::new(Table::default());
        // Deliberately turn interstitial + password on to prove receiver bypasses gate.step.
        table.insert(Mount {
            share: "rx".into(),
            host: "events.sky.tun.zip".into(),
            prefix: String::new(),
            source: Source::Receiver,
            access: Access::Password,
            interstitial: true,
            domain: "tun.zip".into(),
            dir: None,
        });
        let p = proxy(table.clone());
        let v: SocketAddr = "198.51.100.42:54321".parse().unwrap();

        let post = |path: &str, body: &'static str| {
            Request::builder()
                .method(Method::POST)
                .uri(path)
                .header("host", "events.sky.tun.zip")
                .header("accept", "text/html")
                .body(Full::new(Bytes::from_static(body.as_bytes())))
                .unwrap()
        };

        // No handler installed -> 503 "receiver not ready".
        let r = p
            .handle_with_receiver(
                post("/k7Qx2mPa9rTe4vWb", "hi"),
                v,
                "events.sky.tun.zip",
                None,
            )
            .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            r.into_body().collect().await.unwrap().to_bytes(),
            "receiver not ready"
        );

        // Installed handler receives rest (with and without query), visitor, and body; bypasses gate.
        let h: Arc<dyn crate::receiver::ReceiverHandler> = Arc::new(EchoReceiver);
        let r = p
            .handle_with_receiver(
                post("/k7Qx2mPa9rTe4vWb?src=gh", "{\"ok\":true}"),
                v,
                "events.sky.tun.zip",
                Some(h.clone()),
            )
            .await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        assert_eq!(
            r.into_body().collect().await.unwrap().to_bytes(),
            "POST|/k7Qx2mPa9rTe4vWb?src=gh|198.51.100.42:54321|{\"ok\":true}"
        );

        let r = p
            .handle_with_receiver(
                post("/k7Qx2mPa9rTe4vWb", "plain"),
                v,
                "sky.tun.zip",
                Some(h.clone()),
            )
            .await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        assert_eq!(
            r.into_body().collect().await.unwrap().to_bytes(),
            "POST|/k7Qx2mPa9rTe4vWb|198.51.100.42:54321|plain"
        );

        // SNI/Host mismatch still returns 421 before calling the handler.
        let r = p
            .handle_with_receiver(
                post("/k7Qx2mPa9rTe4vWb", "bad"),
                v,
                "other.tun.zip",
                Some(h.clone()),
            )
            .await;
        assert_eq!(r.status(), StatusCode::MISDIRECTED_REQUEST);

        // Root, nested, trailing-slash, and legacy /e/<id> paths return 404 (exact single segment only).
        for bad in ["/", "/e/k7Qx2mPa9rTe4vWb", "/k7Qx2mPa9rTe4vWb/", "/a/b"] {
            let r = p
                .handle_with_receiver(post(bad, "bad"), v, "events.sky.tun.zip", Some(h.clone()))
                .await;
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "path {bad}");
        }

        // Stopping the receiver share cancels in-flight response bodies via until_stopped.
        let r = p
            .handle_with_receiver(
                post("/k7Qx2mPa9rTe4vWb", "hi"),
                v,
                "events.sky.tun.zip",
                Some(h),
            )
            .await;
        assert!(table.remove("rx"));
        assert!(r.into_body().collect().await.is_err());
    }

    struct EchoMcp;

    #[async_trait::async_trait]
    impl crate::mcp::McpHandler for EchoMcp {
        async fn handle(
            &self,
            req: Request<crate::mcp::ReqBody>,
            rest: &str,
            visitor: SocketAddr,
        ) -> Response<crate::mcp::RespBody> {
            let method = req.method().clone();
            let body = req.into_body().collect().await.unwrap().to_bytes();
            let msg = format!(
                "{method}|{rest}|{visitor}|{}",
                String::from_utf8_lossy(&body)
            );
            text(StatusCode::OK, &msg)
        }
    }

    #[tokio::test]
    async fn mcp_routes_to_handler_bypasses_gate_returns_503_when_missing_and_stops_body() {
        let table = Arc::new(Table::default());
        table.insert(Mount {
            share: "mcp1".into(),
            host: "mcp.sky.tun.zip".into(),
            prefix: String::new(),
            source: Source::Mcp,
            access: Access::Password,
            interstitial: true,
            domain: "tun.zip".into(),
            dir: None,
        });
        let p = proxy(table.clone());
        let v: SocketAddr = "198.51.100.42:54321".parse().unwrap();

        let post = |path: &str, body: &'static str| {
            Request::builder()
                .method(Method::POST)
                .uri(path)
                .header("host", "mcp.sky.tun.zip")
                .header("accept", "text/html")
                .body(Full::new(Bytes::from_static(body.as_bytes())))
                .unwrap()
        };

        // No handler installed -> 503.
        let r = p
            .handle_with_handlers(
                post("/mcp", "hi"),
                v,
                "mcp.sky.tun.zip",
                Handlers::default(),
            )
            .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Installed handler receives request directly, bypassing gate.
        let h: Arc<dyn crate::mcp::McpHandler> = Arc::new(EchoMcp);
        let r = p
            .handle_with_handlers(
                post("/mcp?a=1", "{\"jsonrpc\":\"2.0\"}"),
                v,
                "mcp.sky.tun.zip",
                Handlers {
                    mcp: Some(h.clone()),
                    ..Handlers::default()
                },
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            r.into_body().collect().await.unwrap().to_bytes(),
            "POST|/mcp?a=1|198.51.100.42:54321|{\"jsonrpc\":\"2.0\"}"
        );

        // Stopping the share cancels in-flight response bodies via until_stopped.
        let r = p
            .handle_with_handlers(
                post("/mcp", "hi"),
                v,
                "mcp.sky.tun.zip",
                Handlers {
                    mcp: Some(h),
                    ..Handlers::default()
                },
            )
            .await;
        assert!(table.remove("mcp1"));
        assert!(r.into_body().collect().await.is_err());
    }

    /// Echoes `rest` for plain requests; upgrades `/c/ws` and echoes bytes on the upgraded
    /// stream until the mount's stop token fires.
    struct UpgradeChat;

    #[async_trait::async_trait]
    impl crate::chat::ChatHandler for UpgradeChat {
        async fn handle(
            &self,
            mut req: Request<crate::chat::ReqBody>,
            rest: &str,
            visitor: SocketAddr,
            stop: CancellationToken,
        ) -> Response<crate::chat::RespBody> {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            if rest != "/c/ws" {
                return text(StatusCode::OK, &format!("{rest}|{visitor}"));
            }
            let on = hyper::upgrade::on(&mut req);
            tokio::spawn(async move {
                let Ok(up) = on.await else { return };
                let mut io = TokioIo::new(up);
                let echo = async {
                    let mut buf = [0u8; 64];
                    loop {
                        let n = io.read(&mut buf).await?;
                        if n == 0 {
                            return Ok::<_, std::io::Error>(());
                        }
                        io.write_all(&buf[..n]).await?;
                    }
                };
                tokio::select! {
                    _ = echo => {}
                    () = stop.cancelled() => {}
                }
            });
            let mut r = Response::new(full(Bytes::new()));
            *r.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
            r.headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            r.headers_mut()
                .insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            r
        }

        async fn has_live(&self) -> bool {
            true
        }
    }

    /// 251 riskiest unknown #1: a chat mount bypasses the gate (503 without a handler), hands
    /// the handler `rest` with the query, and a WebSocket-style upgrade through the visitor
    /// server reaches the in-process handler, carries bytes both ways, and closes within a
    /// second once the mount's stop token fires.
    #[tokio::test]
    async fn chat_upgrade_reaches_handler_and_closes_on_mount_stop() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let table = Arc::new(Table::default());
        table.insert(Mount {
            share: "chat1".into(),
            host: "chat.sky.tun.zip".into(),
            prefix: String::new(),
            source: Source::Chat,
            // Deliberately gated: a chat mount never reaches the gate.
            access: Access::Password,
            interstitial: true,
            domain: "tun.zip".into(),
            dir: None,
        });
        let p = Arc::new(proxy(table.clone()));
        let v: SocketAddr = "198.51.100.42:54321".parse().unwrap();
        let sni = "chat.sky.tun.zip";

        let r = p
            .handle_with_handlers(get(sni, "/c/"), v, sni, Handlers::default())
            .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);

        let h: Arc<dyn crate::chat::ChatHandler> = Arc::new(UpgradeChat);
        let with = Handlers {
            chat: Some(h.clone()),
            ..Handlers::default()
        };
        let r = p
            .handle_with_handlers(get(sni, "/c/api/open?x=1"), v, sni, with.clone())
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            r.into_body().collect().await.unwrap().to_bytes(),
            "/c/api/open?x=1|198.51.100.42:54321"
        );

        // A real HTTP/1.1 connection through the visitor server, so hyper's OnUpgrade is there.
        let (client, server) = tokio::io::duplex(1 << 16);
        tokio::spawn(crate::visitor::serve_http(server, move |req| {
            let (p, with) = (p.clone(), with.clone());
            async move { p.handle_with_handlers(req, v, sni, with).await }
        }));
        let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(client))
            .await
            .unwrap();
        tokio::spawn(conn.with_upgrades());
        let req = Request::get("/c/ws")
            .header(header::HOST, sni)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .body(http_body_util::Empty::<Bytes>::new())
            .unwrap();
        let mut resp = send.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        let mut io = TokioIo::new(hyper::upgrade::on(&mut resp).await.unwrap());
        io.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        io.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        assert!(table.remove("chat1"));
        let mut rest = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(1), io.read_to_end(&mut rest)).await;
        assert!(
            closed.is_ok(),
            "the upgraded socket outlived the mount by over 1 s"
        );
        assert!(rest.is_empty());
    }
}
