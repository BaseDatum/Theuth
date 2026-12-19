//! WebSocket transport seam and loopback `LocalTransport` (port of `rpc/transport.ts`).
//!
//! Only the loopback daemon transport is implemented here; mesh/relay `LinkTransport`
//! can plug into the [`Transport`] trait later without modifying the RPC client.

use std::fmt;
use std::io;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread::ThreadId;
use std::time::Duration;

use tungstenite::Message;
use tungstenite::WebSocket;

/// Default daemon listener when `engine.json` is absent or lacks `listen`.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:7777";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_IO_TIMEOUT: Duration = Duration::from_secs(5);

static UI_THREAD_ID: OnceLock<ThreadId> = OnceLock::new();

/// Record the live Rune UI thread ID (called once from `app::setup` when not headless) so debug
/// builds assert that blocking endpoint discovery I/O never executes on the UI thread.
pub(crate) fn register_ui_thread() {
    let _ = UI_THREAD_ID.set(std::thread::current().id());
}

fn is_ui_thread() -> bool {
    UI_THREAD_ID
        .get()
        .is_some_and(|&id| id == std::thread::current().id())
}

/// Socket lifecycle as the UI and connection store show it (`transport.ts` `ConnState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ConnState {
    #[default]
    Connecting,
    Open,
    Reconnecting,
    Closed,
}

impl ConnState {
    pub fn as_str(self) -> &'static str {
        match self {
            ConnState::Connecting => "connecting",
            ConnState::Open => "open",
            ConnState::Reconnecting => "reconnecting",
            ConnState::Closed => "closed",
        }
    }
}

impl fmt::Display for ConnState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why the socket last dropped (176 U5), logged to the engine once it is open again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropReason {
    ProbeTimeout,
    SendTimeout,
    ForegroundReset,
    OnClose {
        code: Option<u16>,
        clean: Option<bool>,
    },
}

impl DropReason {
    pub fn on_close_unknown() -> Self {
        Self::OnClose {
            code: None,
            clean: None,
        }
    }
}

impl fmt::Display for DropReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DropReason::ProbeTimeout => f.write_str("probe-timeout"),
            DropReason::SendTimeout => f.write_str("send-timeout"),
            DropReason::ForegroundReset => f.write_str("foreground-reset"),
            DropReason::OnClose {
                code: Some(code),
                clean: Some(clean),
            } => write!(f, "onclose code={code} clean={clean}"),
            DropReason::OnClose { .. } => f.write_str("onclose"),
        }
    }
}

/// Target loopback WebSocket URL and auth token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalEndpoint {
    pub url: String,
    pub token: String,
}

/// Discovered local daemon location from `<data_dir>/engine.json` and `<data_dir>/token`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineLocation {
    pub listen: String,
    pub url: String,
    pub token: String,
}

impl EngineLocation {
    /// `$THEUTH_DATA_DIR` when set and non-empty, else `<home>/.theuth`.
    pub fn data_dir() -> PathBuf {
        if let Some(dir) = std::env::var_os("THEUTH_DATA_DIR")
            && !dir.is_empty()
        {
            return PathBuf::from(dir);
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".theuth")
    }

    /// Read `<data_dir>/token` (required) and `<data_dir>/engine.json`'s `listen`
    /// (optional; falls back to `127.0.0.1:7777`).
    ///
    /// Performs synchronous filesystem I/O and MUST execute exclusively off the Rune UI thread
    /// (inside `Worker::run` on `theuth-rpc` or in the `--live-check` CLI).
    pub fn discover(data_dir: Option<&Path>) -> Result<Self, TransportError> {
        debug_assert!(
            !is_ui_thread(),
            "EngineLocation::discover performs blocking filesystem I/O and must run off the Rune UI thread"
        );
        let owned;
        let dir = match data_dir {
            Some(p) => p,
            None => {
                owned = Self::data_dir();
                owned.as_path()
            }
        };

        let token_path = dir.join("token");
        let raw_token = std::fs::read_to_string(&token_path).map_err(|e| {
            TransportError::Endpoint(format!("failed to read {}: {e}", token_path.display()))
        })?;
        let token = raw_token.trim().to_owned();
        if token.is_empty() {
            return Err(TransportError::Endpoint(format!(
                "no token in {}",
                dir.display()
            )));
        }

        let listen = read_engine_listen(&dir.join("engine.json"))
            .unwrap_or_else(|| DEFAULT_LISTEN.to_owned());
        let url = format!("ws://{listen}/");
        Ok(Self { listen, url, token })
    }

    pub fn into_endpoint(self) -> LocalEndpoint {
        LocalEndpoint {
            url: self.url,
            token: self.token,
        }
    }
}

fn read_engine_listen(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let listen = val.get("listen")?.as_str()?.trim();
    if listen.is_empty() {
        None
    } else {
        Some(listen.to_owned())
    }
}

/// Format `ws://<listen>/?token=<token>&client=<tag>` with query-safe encoding.
pub fn format_local_url(base_url: &str, token: &str, client: Option<&str>) -> String {
    let base = base_url.split('?').next().unwrap_or(base_url);
    let mut out = String::with_capacity(base.len() + token.len() + 32);
    out.push_str(base);
    if !base.ends_with('/') {
        // Ensure ws://host:port/ has a path before the query string.
        let after_scheme = base.find("://").map(|i| i + 3).unwrap_or(0);
        if !base[after_scheme..].contains('/') {
            out.push('/');
        }
    }
    out.push_str("?token=");
    push_percent_encoded(&mut out, token);
    if let Some(tag) = client
        && !tag.is_empty()
    {
        out.push_str("&client=");
        push_percent_encoded(&mut out, tag);
    }
    out
}

fn push_percent_encoded(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
}

/// Errors produced by a [`Transport`] implementation.
#[derive(Debug)]
pub enum TransportError {
    Endpoint(String),
    Io(io::Error),
    WebSocket(String),
    NotConnected,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Endpoint(msg) => f.write_str(msg),
            TransportError::Io(e) => write!(f, "io error: {e}"),
            TransportError::WebSocket(msg) => write!(f, "websocket error: {msg}"),
            TransportError::NotConnected => f.write_str("not connected"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<io::Error> for TransportError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Outcome of one bounded blocking read on a [`Transport`].
#[derive(Debug)]
pub enum RecvOutcome {
    /// A complete text JSON-RPC frame arrived.
    Text(String),
    /// Read timeout expired; socket is still open so writes and timers can interleave.
    Timeout,
    /// Socket closed or errored; transport is now disconnected.
    Closed(DropReason),
}

/// Transport seam spoken by the RPC client (blocking, owned by the RPC worker thread).
///
/// Matches `transport.ts` semantics: text JSON-RPC in, text out; `reset()` drops a
/// socket immediately without waiting for a close handshake; `loopback()` reports
/// whether the socket is local (desktop loopback sockets do not half-open on foreground).
pub trait Transport: Send + 'static {
    fn loopback(&self) -> bool {
        true
    }

    fn connect(&mut self) -> Result<(), TransportError>;

    fn send(&mut self, text: &str) -> Result<(), TransportError>;

    fn recv(&mut self, timeout: Duration) -> RecvOutcome;

    /// Immediately tear down the current socket without waiting for a close handshake.
    fn reset(&mut self);

    /// Gracefully close the socket for good.
    fn close(&mut self);

    /// Update the loopback endpoint URL/token. Returns `true` if the target URL changed.
    fn set_endpoint(&mut self, _url: String, _token: String) -> bool {
        false
    }
}

type EndpointResolver = Box<dyn Fn() -> Result<LocalEndpoint, TransportError> + Send + 'static>;

enum Resolver {
    Env,
    DataDir(PathBuf),
    Custom(EndpointResolver),
}

impl Resolver {
    fn resolve(&self) -> Result<LocalEndpoint, TransportError> {
        match self {
            Resolver::Env => EngineLocation::discover(None).map(EngineLocation::into_endpoint),
            Resolver::DataDir(dir) => {
                EngineLocation::discover(Some(dir)).map(EngineLocation::into_endpoint)
            }
            Resolver::Custom(f) => f(),
        }
    }
}

/// Blocking loopback WebSocket transport using `tungstenite` over `TcpStream`.
///
/// Authenticates via `?token=<token>&client=<tag>` and refreshes `engine.json` + `token`
/// on every reconnect when constructed with [`LocalTransport::from_env`] or a resolver.
/// Construction performs zero filesystem I/O; [`EngineLocation::discover`] runs lazily
/// inside [`Transport::connect`] on the `theuth-rpc` worker thread (or `--live-check`).
pub struct LocalTransport {
    url: Option<String>,
    client_tag: Option<String>,
    resolver: Option<Resolver>,
    needs_refresh: bool,
    ws: Option<WebSocket<TcpStream>>,
    last_read_timeout: Option<Duration>,
}

impl LocalTransport {
    /// Loopback transport that discovers `~/.theuth/engine.json` and `~/.theuth/token`
    /// lazily before each dial (and refreshes on every reconnect). Performs zero I/O here.
    pub fn from_env(client_tag: Option<String>) -> Self {
        Self {
            url: None,
            client_tag,
            resolver: Some(Resolver::Env),
            needs_refresh: true,
            ws: None,
            last_read_timeout: None,
        }
    }

    /// Loopback transport pointing at a specific data directory (e.g. for tests).
    /// Performs zero filesystem I/O here; discovery runs lazily in [`Transport::connect`].
    pub fn from_data_dir(data_dir: PathBuf, client_tag: Option<String>) -> Self {
        Self {
            url: None,
            client_tag,
            resolver: Some(Resolver::DataDir(data_dir)),
            needs_refresh: true,
            ws: None,
            last_read_timeout: None,
        }
    }

    /// Loopback transport with an explicit initial URL/token and optional reconnect resolver.
    pub fn new(
        url: String,
        token: String,
        client_tag: Option<String>,
        resolver: Option<EndpointResolver>,
    ) -> Self {
        let formatted = format_local_url(&url, &token, client_tag.as_deref());
        Self {
            url: Some(formatted),
            client_tag,
            resolver: resolver.map(Resolver::Custom),
            needs_refresh: false,
            ws: None,
            last_read_timeout: None,
        }
    }

    fn resolve_url(&mut self) -> Result<String, TransportError> {
        if (self.needs_refresh || self.url.is_none())
            && let Some(resolver) = &self.resolver
        {
            match resolver.resolve() {
                Ok(ep) => {
                    self.url = Some(format_local_url(
                        &ep.url,
                        &ep.token,
                        self.client_tag.as_deref(),
                    ));
                    self.needs_refresh = false;
                }
                Err(e) => {
                    // Keep last-known URL if a refresh failed on reconnect (matching transport.ts),
                    // or surface the error if we have never resolved one yet.
                    if self.url.is_none() {
                        return Err(e);
                    }
                    self.needs_refresh = false;
                }
            }
        }
        self.url
            .clone()
            .ok_or_else(|| TransportError::Endpoint("no loopback endpoint configured".into()))
    }
}

impl Transport for LocalTransport {
    fn loopback(&self) -> bool {
        true
    }

    fn set_endpoint(&mut self, url: String, token: String) -> bool {
        let next = format_local_url(&url, &token, self.client_tag.as_deref());
        let changed = self.url.as_deref() != Some(next.as_str());
        self.url = Some(next);
        self.needs_refresh = false;
        changed
    }

    fn connect(&mut self) -> Result<(), TransportError> {
        if self.ws.is_some() {
            return Ok(());
        }
        let full_url = self.resolve_url()?;
        let host_port = extract_ws_host_port(&full_url)?;
        let stream = connect_tcp_with_timeout(&host_port, CONNECT_TIMEOUT)?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(HANDSHAKE_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(HANDSHAKE_IO_TIMEOUT));

        let (ws, _resp) = tungstenite::client(full_url.as_str(), stream).map_err(|e| {
            self.needs_refresh = true;
            TransportError::WebSocket(e.to_string())
        })?;
        self.ws = Some(ws);
        self.last_read_timeout = Some(HANDSHAKE_IO_TIMEOUT);
        Ok(())
    }

    fn send(&mut self, text: &str) -> Result<(), TransportError> {
        let ws = self.ws.as_mut().ok_or(TransportError::NotConnected)?;
        ws.send(Message::Text(text.to_owned().into())).map_err(|e| {
            self.needs_refresh = true;
            TransportError::WebSocket(e.to_string())
        })
    }

    fn recv(&mut self, timeout: Duration) -> RecvOutcome {
        let Some(ws) = self.ws.as_mut() else {
            return RecvOutcome::Closed(DropReason::on_close_unknown());
        };
        if self.last_read_timeout != Some(timeout) {
            let _ = ws.get_ref().set_read_timeout(Some(timeout));
            self.last_read_timeout = Some(timeout);
        }
        loop {
            match ws.read() {
                Ok(Message::Text(s)) => return RecvOutcome::Text(s.to_string()),
                Ok(Message::Ping(_)) => {
                    // tungstenite queues the Pong reply automatically; flush it promptly.
                    let _ = ws.flush();
                }
                Ok(Message::Pong(_)) | Ok(Message::Binary(_)) | Ok(Message::Frame(_)) => {}
                Ok(Message::Close(frame)) => {
                    let code = frame.as_ref().map(|f| u16::from(f.code));
                    self.ws = None;
                    self.last_read_timeout = None;
                    self.needs_refresh = true;
                    return RecvOutcome::Closed(DropReason::OnClose {
                        code,
                        clean: Some(true),
                    });
                }
                Err(tungstenite::Error::Io(ref e))
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return RecvOutcome::Timeout;
                }
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    self.ws = None;
                    self.last_read_timeout = None;
                    self.needs_refresh = true;
                    return RecvOutcome::Closed(DropReason::OnClose {
                        code: Some(1006),
                        clean: Some(false),
                    });
                }
                Err(_) => {
                    self.ws = None;
                    self.last_read_timeout = None;
                    self.needs_refresh = true;
                    return RecvOutcome::Closed(DropReason::OnClose {
                        code: Some(1006),
                        clean: Some(false),
                    });
                }
            }
        }
    }

    fn reset(&mut self) {
        self.needs_refresh = true;
        self.last_read_timeout = None;
        if let Some(ws) = self.ws.take() {
            let _ = ws.get_ref().shutdown(Shutdown::Both);
        }
    }

    fn close(&mut self) {
        self.last_read_timeout = None;
        if let Some(mut ws) = self.ws.take() {
            let _ = ws.close(None);
            let _ = ws.flush();
            let _ = ws.get_ref().shutdown(Shutdown::Both);
        }
    }
}

fn extract_ws_host_port(url: &str) -> Result<String, TransportError> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| TransportError::Endpoint(format!("unsupported local ws url: {url}")))?;
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(TransportError::Endpoint(format!(
            "missing host in ws url: {url}"
        )));
    }
    // IPv6 literal with port `[::1]:7777` vs without `[::1]`, or IPv4/host `127.0.0.1:7777`.
    if let Some(after_bracket) = authority.strip_prefix('[') {
        if after_bracket.contains("]:") {
            Ok(authority.to_owned())
        } else {
            Ok(format!("{authority}:80"))
        }
    } else if authority.contains(':') {
        Ok(authority.to_owned())
    } else {
        Ok(format!("{authority}:80"))
    }
}

fn connect_tcp_with_timeout(host_port: &str, timeout: Duration) -> Result<TcpStream, TransportError> {
    let addrs: Vec<_> = host_port
        .to_socket_addrs()
        .map_err(TransportError::Io)?
        .collect();
    if addrs.is_empty() {
        return Err(TransportError::Endpoint(format!(
            "could not resolve {host_port}"
        )));
    }
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = Some(e),
        }
    }
    Err(TransportError::Io(last_err.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::ConnectionRefused, "connect failed")
    })))
}
