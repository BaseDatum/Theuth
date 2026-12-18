//! Per-session loopback filtering proxy (`127.0.0.1:0`) for `guard: sandboxed`.
//!
//! Multiplexes three protocols on one per-session loopback TCP port:
//! - **HTTP `CONNECT`** (`https_proxy` / `http_proxy` tunneling)
//! - **Plain HTTP absolute-URI forwarding** (`GET http://host/path HTTP/1.1`)
//! - **SOCKS5 `CONNECT`** (RFC 1928, no-auth, IPv4 / domain `socks5h` / IPv6)
//!
//! For every request, the proxy resolves DNS itself inside the daemon, re-checks
//! both the requested host and **every** resolved IP against the session's
//! [`HostRuleSet`] (closing DNS-rebinding attacks against loopback, RFC 1918,
//! link-local, and `169.254.169.254` IMDS), connects directly to a validated
//! `SocketAddr` (no TOCTOU re-resolution), and logs every denial.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use runtime::SessionId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::rules::{HostEvalResult, HostRuleSet, normalize_host};

/// Maximum HTTP request header size accepted by the proxy.
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
/// Maximum number of recent denial records kept in memory per session proxy.
const MAX_DENIAL_LOG: usize = 256;
/// Upstream TCP connect timeout per validated address.
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Audit record captured whenever the session proxy denies a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyDenial {
    /// Owning session.
    pub session: SessionId,
    /// Protocol (`"http-connect"`, `"http-forward"`, or `"socks5"`).
    pub protocol: &'static str,
    /// Requested target hostname or IP string.
    pub host: String,
    /// Requested target port.
    pub port: u16,
    /// Resolved IP addresses checked (empty if denied pre-DNS).
    pub resolved_ips: Vec<IpAddr>,
    /// Matched deny rule, if any.
    pub matched_rule: Option<String>,
    /// Human-readable denial reason.
    pub reason: String,
}

/// DNS resolver abstraction (production uses `tokio::net::lookup_host`; tests can inject mocks).
#[async_trait]
pub trait HostResolver: Send + Sync {
    /// Resolve `host` for `port` into IP addresses.
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>>;
}

/// System DNS resolver backed by `tokio::net::lookup_host`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemResolver;

#[async_trait]
impl HostResolver for SystemResolver {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
        let addrs = tokio::net::lookup_host((host, port)).await?;
        let mut ips = Vec::new();
        for addr in addrs {
            let ip = addr.ip();
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        Ok(ips)
    }
}

/// Upstream HTTP proxy configuration for chaining authorized requests (232 §17.2 B7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamProxy {
    /// Upstream proxy hostname or IP address.
    pub host: String,
    /// Upstream proxy TCP port.
    pub port: u16,
    /// Optional `Basic <base64>` value for `Proxy-Authorization`.
    pub basic_auth: Option<String>,
}

impl UpstreamProxy {
    /// Parse an HTTP proxy URL (`http://[user[:pass]@]host[:port][/]` or `host:port`).
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            anyhow::bail!("upstream_proxy URL is empty");
        }

        let (rest, default_port) = if let Some(r) = trimmed
            .strip_prefix("http://")
            .or_else(|| trimmed.strip_prefix("HTTP://"))
        {
            (r, 80u16)
        } else if trimmed.contains("://") {
            anyhow::bail!(
                "unsupported upstream_proxy scheme in '{trimmed}' (only http:// proxies are supported)"
            );
        } else {
            (trimmed, 8080u16)
        };

        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let (basic_auth, host_port) = match authority.rsplit_once('@') {
            Some((userinfo, hp)) => {
                let encoded = encode_base64(userinfo.as_bytes());
                (Some(format!("Basic {encoded}")), hp)
            }
            None => (None, authority),
        };

        let Some((host, port)) = parse_authority(host_port, default_port) else {
            anyhow::bail!("invalid upstream_proxy address '{trimmed}'");
        };
        let norm_host = normalize_host(&host);
        if norm_host.is_empty() {
            anyhow::bail!("empty upstream_proxy host in '{trimmed}'");
        }
        Ok(Self {
            host: norm_host,
            port,
            basic_auth,
        })
    }

    /// Resolve effective upstream proxy from explicit `policy.upstream_proxy` or
    /// fallback to daemon `HTTPS_PROXY` / `https_proxy` (§17.2 B7).
    ///
    /// Ignores daemon env proxies pointing at `self_proxy_port` on loopback to avoid self-loops.
    pub fn from_config_or_env(
        configured: Option<&str>,
        self_proxy_port: Option<u16>,
    ) -> anyhow::Result<Option<Self>> {
        if let Some(raw) = configured
            && !raw.trim().is_empty()
        {
            let parsed = Self::parse(raw)?;
            if parsed.points_to_self(self_proxy_port) {
                anyhow::bail!("upstream_proxy points at the session proxy itself");
            }
            return Ok(Some(parsed));
        }

        for key in ["HTTPS_PROXY", "https_proxy"] {
            if let Ok(raw) = std::env::var(key)
                && !raw.trim().is_empty()
            {
                match Self::parse(&raw) {
                    Ok(parsed) if !parsed.points_to_self(self_proxy_port) => {
                        return Ok(Some(parsed));
                    }
                    Ok(_) => continue,
                    Err(err) => {
                        tracing::warn!(env = key, error = %err, "ignoring unparseable daemon proxy env");
                    }
                }
            }
        }
        Ok(None)
    }

    fn points_to_self(&self, self_proxy_port: Option<u16>) -> bool {
        let Some(p) = self_proxy_port else {
            return false;
        };
        if self.port != p {
            return false;
        }
        self.host == "localhost" || self.host == "127.0.0.1" || self.host == "::1"
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

struct ProxyState {
    session: SessionId,
    rules: RwLock<HostRuleSet>,
    resolver: Arc<dyn HostResolver>,
    upstream: RwLock<Option<UpstreamProxy>>,
    denials: Mutex<VecDeque<ProxyDenial>>,
}

impl ProxyState {
    fn record_denial(
        &self,
        protocol: &'static str,
        host: &str,
        port: u16,
        resolved_ips: Vec<IpAddr>,
        eval: &HostEvalResult,
    ) {
        tracing::warn!(
            session = %self.session,
            protocol,
            host,
            port,
            resolved_ips = ?resolved_ips,
            rule = ?eval.matched_rule,
            reason = %eval.reason,
            "guard proxy denied outbound connection"
        );
        let mut log = self.denials.lock();
        if log.len() >= MAX_DENIAL_LOG {
            log.pop_front();
        }
        log.push_back(ProxyDenial {
            session: self.session,
            protocol,
            host: host.to_string(),
            port,
            resolved_ips,
            matched_rule: eval.matched_rule.clone(),
            reason: eval.reason.clone(),
        });
    }
}

/// Running per-session loopback filtering proxy.
pub struct SessionProxy {
    addr: SocketAddr,
    state: Arc<ProxyState>,
    shutdown: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SessionProxy {
    /// Bind a new per-session proxy on `127.0.0.1:0` with the system DNS resolver.
    pub async fn start(session: SessionId, rules: HostRuleSet) -> anyhow::Result<Self> {
        Self::start_with_resolver(session, rules, Arc::new(SystemResolver)).await
    }

    /// Bind a new per-session proxy on `127.0.0.1:0` with a custom [`HostResolver`].
    pub async fn start_with_resolver(
        session: SessionId,
        rules: HostRuleSet,
        resolver: Arc<dyn HostResolver>,
    ) -> anyhow::Result<Self> {
        Self::start_with_options(session, rules, resolver, None).await
    }

    /// Bind a new per-session proxy on `127.0.0.1:0` with a custom [`HostResolver`] and
    /// optional [`UpstreamProxy`] chain target (232 §17.2 B7).
    pub async fn start_with_options(
        session: SessionId,
        rules: HostRuleSet,
        resolver: Arc<dyn HostResolver>,
        upstream: Option<UpstreamProxy>,
    ) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .context("bind guard session proxy on 127.0.0.1:0")?;
        let addr = listener.local_addr().context("query proxy local_addr")?;

        let state = Arc::new(ProxyState {
            session,
            rules: RwLock::new(rules),
            resolver,
            upstream: RwLock::new(upstream),
            denials: Mutex::new(VecDeque::new()),
        });
        let shutdown = CancellationToken::new();

        let accept_state = state.clone();
        let accept_shutdown = shutdown.clone();
        let handle = tokio::spawn(async move {
            accept_loop(listener, accept_state, accept_shutdown).await;
        });

        tracing::info!(session = %session, %addr, "guard session proxy started");

        Ok(Self {
            addr,
            state,
            shutdown,
            task: Mutex::new(Some(handle)),
        })
    }

    /// Local bound socket address (`127.0.0.1:<port>`).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Ephemeral loopback port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Hot-swap the active [`HostRuleSet`] without restarting the listener.
    pub fn update_rules(&self, rules: HostRuleSet) {
        *self.state.rules.write() = rules;
    }

    /// Hot-swap the active [`UpstreamProxy`] chain target without restarting the listener.
    pub fn update_upstream_proxy(&self, upstream: Option<UpstreamProxy>) {
        *self.state.upstream.write() = upstream;
    }

    /// Current configured [`UpstreamProxy`], if any.
    #[must_use]
    pub fn upstream_proxy(&self) -> Option<UpstreamProxy> {
        self.state.upstream.read().clone()
    }

    /// Snapshot recent denial records logged by this proxy.
    #[must_use]
    pub fn recent_denials(&self) -> Vec<ProxyDenial> {
        self.state.denials.lock().iter().cloned().collect()
    }

    /// Stop accepting new connections and cancel the accept task.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
        if let Some(handle) = self.task.lock().take() {
            handle.abort();
        }
    }
}

impl Drop for SessionProxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn accept_loop(listener: TcpListener, state: Arc<ProxyState>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            res = listener.accept() => {
                match res {
                    Ok((stream, _peer)) => {
                        let conn_state = state.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handle_client(stream, conn_state).await {
                                tracing::debug!(error = %err, "guard proxy client closed");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "guard proxy accept error");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn handle_client(mut stream: TcpStream, state: Arc<ProxyState>) -> anyhow::Result<()> {
    let mut first = [0u8; 1];
    if stream.read_exact(&mut first).await.is_err() {
        return Ok(());
    }
    if first[0] == 0x05 {
        handle_socks5(stream, state).await
    } else {
        handle_http(stream, first[0], state).await
    }
}

enum ConnectOutcome {
    Connected {
        stream: TcpStream,
        /// Any pipelined bytes already read from the upstream proxy after a CONNECT 200 header.
        prefetched: Vec<u8>,
        /// True when `stream` is connected directly to an upstream HTTP proxy (for plain HTTP forward).
        via_http_proxy: Option<UpstreamProxy>,
    },
    Denied(HostEvalResult),
    DnsFailed(String),
    UpstreamFailed(String),
}

enum AuthDecision {
    Allowed { resolved_ips: Vec<IpAddr> },
    Denied(HostEvalResult),
    DnsFailed(String),
}

/// Authorize `(raw_host, port)` against `HostRuleSet`, resolving DNS when available
/// to block DNS-rebinding attacks against private/metadata/Tailscale IPs.
async fn authorize_target(
    state: &ProxyState,
    raw_host: &str,
    port: u16,
    protocol: &'static str,
    has_upstream_proxy: bool,
) -> AuthDecision {
    let host = normalize_host(raw_host);
    if host.is_empty() || port == 0 {
        let eval = HostEvalResult {
            decision: crate::rules::Decision::Deny,
            matched_rule: None,
            reason: "invalid target host or port".to_string(),
        };
        state.record_denial(protocol, raw_host, port, Vec::new(), &eval);
        return AuthDecision::Denied(eval);
    }

    // Fast pre-DNS check for explicit `!rule` denials, literal private/metadata IPs,
    // localhost / metadata hostnames, or disallowed hosts when chaining through an upstream proxy.
    let pre = {
        let rules = state.rules.read();
        rules.evaluate_host(&host, port)
    };
    if !pre.is_allowed()
        && (pre.matched_rule.is_some()
            || host.parse::<IpAddr>().is_ok()
            || access_rules::parse_host_target(&host).is_err()
            || access_rules::is_metadata_host(&host, None)
            || access_rules::is_localhost_name(&host)
            || has_upstream_proxy)
    {
        state.record_denial(protocol, &host, port, Vec::new(), &pre);
        return AuthDecision::Denied(pre);
    }

    // Resolve DNS inside the proxy (or parse IP literal directly).
    let resolved_ips = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![ip]
    } else {
        match state.resolver.resolve(&host, port).await {
            Ok(ips) if !ips.is_empty() => ips,
            Ok(_) => {
                if has_upstream_proxy && pre.is_allowed() {
                    // Corporate proxy-only networks may not expose external DNS locally;
                    // `pre` already validated the hostname against HostRuleSet (non-private, non-denied).
                    return AuthDecision::Allowed {
                        resolved_ips: Vec::new(),
                    };
                }
                return AuthDecision::DnsFailed(format!("no DNS records for {host}"));
            }
            Err(err) => {
                if has_upstream_proxy && pre.is_allowed() {
                    return AuthDecision::Allowed {
                        resolved_ips: Vec::new(),
                    };
                }
                return AuthDecision::DnsFailed(format!("DNS lookup failed for {host}: {err}"));
            }
        }
    };

    // Re-check hostname AND every resolved IP against HostRuleSet (closes DNS rebinding).
    let eval = {
        let rules = state.rules.read();
        rules.evaluate_resolved(&host, port, &resolved_ips)
    };
    if !eval.is_allowed() {
        state.record_denial(protocol, &host, port, resolved_ips, &eval);
        return AuthDecision::Denied(eval);
    }

    AuthDecision::Allowed { resolved_ips }
}

/// Format `host:port` bracketing IPv6 literals for HTTP `CONNECT` / `Host` headers.
fn format_authority(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Connect TCP to an [`UpstreamProxy`].
async fn connect_upstream_proxy(up: &UpstreamProxy) -> Result<TcpStream, String> {
    let target = format_authority(&up.host, up.port);
    match tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, TcpStream::connect(&target)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(err)) => Err(format!("upstream proxy {target}: {err}")),
        Err(_) => Err(format!("upstream proxy {target}: connect timed out")),
    }
}

/// Establish an HTTP `CONNECT` tunnel through `up` to `host:port`.
async fn connect_via_upstream_tunnel(
    up: &UpstreamProxy,
    host: &str,
    port: u16,
) -> Result<(TcpStream, Vec<u8>), String> {
    let mut stream = connect_upstream_proxy(up).await?;
    let authority = format_authority(host, port);
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = &up.basic_auth {
        req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("write upstream CONNECT: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("flush upstream CONNECT: {e}"))?;

    let mut resp = Vec::with_capacity(512);
    let header_end = loop {
        if let Some(pos) = find_header_end(&resp) {
            break pos;
        }
        if resp.len() >= MAX_HTTP_HEADER_BYTES {
            return Err("upstream proxy CONNECT response headers too large".to_string());
        }
        let mut chunk = [0u8; 1024];
        let n = tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| "timed out reading upstream proxy CONNECT response".to_string())?
            .map_err(|e| format!("read upstream proxy CONNECT response: {e}"))?;
        if n == 0 {
            return Err("upstream proxy closed connection during CONNECT".to_string());
        }
        resp.extend_from_slice(&chunk[..n]);
    };

    let head = std::str::from_utf8(&resp[..header_end])
        .map_err(|_| "upstream proxy returned non-UTF-8 headers".to_string())?;
    let status_line = head.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(format!("upstream proxy rejected CONNECT: {status_line}"));
    }

    let prefetched = resp[header_end + 4..].to_vec();
    Ok((stream, prefetched))
}

async fn authorize_and_connect(
    state: &ProxyState,
    raw_host: &str,
    port: u16,
    protocol: &'static str,
    plain_http_forward: bool,
) -> ConnectOutcome {
    let upstream_proxy = state.upstream.read().clone();
    let host = normalize_host(raw_host);

    let resolved_ips =
        match authorize_target(state, raw_host, port, protocol, upstream_proxy.is_some()).await {
            AuthDecision::Allowed { resolved_ips } => resolved_ips,
            AuthDecision::Denied(eval) => return ConnectOutcome::Denied(eval),
            AuthDecision::DnsFailed(msg) => return ConnectOutcome::DnsFailed(msg),
        };

    if let Some(up) = upstream_proxy {
        if plain_http_forward {
            return match connect_upstream_proxy(&up).await {
                Ok(stream) => ConnectOutcome::Connected {
                    stream,
                    prefetched: Vec::new(),
                    via_http_proxy: Some(up),
                },
                Err(err) => ConnectOutcome::UpstreamFailed(err),
            };
        }
        return match connect_via_upstream_tunnel(&up, &host, port).await {
            Ok((stream, prefetched)) => ConnectOutcome::Connected {
                stream,
                prefetched,
                via_http_proxy: None,
            },
            Err(err) => ConnectOutcome::UpstreamFailed(err),
        };
    }

    // Connect directly to a validated SocketAddr (never re-resolve the hostname).
    let mut last_err = String::from("no addresses to connect");
    for ip in resolved_ips {
        let target = SocketAddr::new(ip, port);
        match tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, TcpStream::connect(target)).await {
            Ok(Ok(upstream)) => {
                return ConnectOutcome::Connected {
                    stream: upstream,
                    prefetched: Vec::new(),
                    via_http_proxy: None,
                };
            }
            Ok(Err(err)) => last_err = format!("{target}: {err}"),
            Err(_) => last_err = format!("{target}: connect timed out"),
        }
    }
    ConnectOutcome::UpstreamFailed(last_err)
}

/// Handle RFC 1928 SOCKS5 `CONNECT` (first version byte `0x05` already read).
async fn handle_socks5(mut client: TcpStream, state: Arc<ProxyState>) -> anyhow::Result<()> {
    // Greeting: NMETHODS + METHODS
    let mut nmethods = [0u8; 1];
    client.read_exact(&mut nmethods).await?;
    let mut methods = vec![0u8; usize::from(nmethods[0])];
    client.read_exact(&mut methods).await?;

    if !methods.contains(&0x00) {
        let _ = client.write_all(&[0x05, 0xFF]).await;
        return Ok(());
    }
    client.write_all(&[0x05, 0x00]).await?;

    // Request: VER CMD RSV ATYP
    let mut hdr = [0u8; 4];
    client.read_exact(&mut hdr).await?;
    if hdr[0] != 0x05 {
        return Ok(());
    }
    if hdr[1] != 0x01 {
        // Only CONNECT (0x01) is supported.
        write_socks5_reply(&mut client, 0x07, None).await?;
        return Ok(());
    }

    let host = match hdr[3] {
        0x01 => {
            let mut b = [0u8; 4];
            client.read_exact(&mut b).await?;
            IpAddr::V4(Ipv4Addr::from(b)).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut domain = vec![0u8; usize::from(len[0])];
            client.read_exact(&mut domain).await?;
            match String::from_utf8(domain) {
                Ok(s) => s,
                Err(_) => {
                    write_socks5_reply(&mut client, 0x01, None).await?;
                    return Ok(());
                }
            }
        }
        0x04 => {
            let mut b = [0u8; 16];
            client.read_exact(&mut b).await?;
            IpAddr::V6(std::net::Ipv6Addr::from(b)).to_string()
        }
        _ => {
            write_socks5_reply(&mut client, 0x08, None).await?;
            return Ok(());
        }
    };

    let mut port_bytes = [0u8; 2];
    client.read_exact(&mut port_bytes).await?;
    let port = u16::from_be_bytes(port_bytes);

    match authorize_and_connect(&state, &host, port, "socks5", false).await {
        ConnectOutcome::Connected {
            stream: mut upstream,
            prefetched,
            ..
        } => {
            let bound = upstream.local_addr().ok();
            write_socks5_reply(&mut client, 0x00, bound).await?;
            if !prefetched.is_empty() {
                client.write_all(&prefetched).await?;
            }
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        }
        ConnectOutcome::Denied(_) => {
            // 0x02 = Connection not allowed by ruleset (RFC 1928 §6 / design doc §7).
            write_socks5_reply(&mut client, 0x02, None).await?;
        }
        ConnectOutcome::DnsFailed(_) => {
            write_socks5_reply(&mut client, 0x04, None).await?;
        }
        ConnectOutcome::UpstreamFailed(_) => {
            write_socks5_reply(&mut client, 0x05, None).await?;
        }
    }
    Ok(())
}

async fn write_socks5_reply(
    client: &mut TcpStream,
    rep: u8,
    bound: Option<SocketAddr>,
) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(22);
    buf.push(0x05);
    buf.push(rep);
    buf.push(0x00);
    match bound {
        Some(SocketAddr::V4(v4)) => {
            buf.push(0x01);
            buf.extend_from_slice(&v4.ip().octets());
            buf.extend_from_slice(&v4.port().to_be_bytes());
        }
        Some(SocketAddr::V6(v6)) => {
            buf.push(0x04);
            buf.extend_from_slice(&v6.ip().octets());
            buf.extend_from_slice(&v6.port().to_be_bytes());
        }
        None => {
            buf.push(0x01);
            buf.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        }
    }
    client.write_all(&buf).await?;
    client.flush().await
}

/// Handle HTTP `CONNECT` tunneling and plain HTTP absolute-URI forwarding.
async fn handle_http(
    mut client: TcpStream,
    first_byte: u8,
    state: Arc<ProxyState>,
) -> anyhow::Result<()> {
    let mut buf = Vec::with_capacity(1024);
    buf.push(first_byte);

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        // Reject bare LF immediately so requests delimited with LF-only don't hang or smuggle (B6).
        if has_bare_lf(&buf) {
            write_http_error(
                &mut client,
                400,
                "Bad Request",
                "bare LF not allowed in HTTP headers",
            )
            .await?;
            return Ok(());
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            write_http_error(
                &mut client,
                431,
                "Request Header Fields Too Large",
                "headers too large",
            )
            .await?;
            return Ok(());
        }
        let mut chunk = [0u8; 2048];
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    if has_bare_cr_or_lf_or_nul(&buf[..header_end]) {
        write_http_error(
            &mut client,
            400,
            "Bad Request",
            "invalid line ending or NUL in HTTP headers",
        )
        .await?;
        return Ok(());
    }

    let head = match std::str::from_utf8(&buf[..header_end]) {
        Ok(s) => s,
        Err(_) => {
            write_http_error(&mut client, 400, "Bad Request", "invalid UTF-8 headers").await?;
            return Ok(());
        }
    };
    let leftover = &buf[header_end + 4..];

    let mut lines = head.split("\r\n");
    let Some(req_line) = lines.next() else {
        write_http_error(&mut client, 400, "Bad Request", "empty request").await?;
        return Ok(());
    };
    let mut parts = req_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        write_http_error(&mut client, 400, "Bad Request", "malformed request line").await?;
        return Ok(());
    };
    if method.is_empty()
        || !method.bytes().all(is_http_token_byte)
        || target.is_empty()
        || target.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        write_http_error(&mut client, 400, "Bad Request", "malformed request line").await?;
        return Ok(());
    }
    if !version.starts_with("HTTP/1.") {
        write_http_error(
            &mut client,
            505,
            "HTTP Version Not Supported",
            "only HTTP/1.x supported",
        )
        .await?;
        return Ok(());
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_authority(target, 443) else {
            write_http_error(&mut client, 400, "Bad Request", "invalid CONNECT target").await?;
            return Ok(());
        };
        match authorize_and_connect(&state, &host, port, "http-connect", false).await {
            ConnectOutcome::Connected {
                stream: mut upstream,
                prefetched,
                ..
            } => {
                client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await?;
                if !prefetched.is_empty() {
                    client.write_all(&prefetched).await?;
                }
                client.flush().await?;
                if !leftover.is_empty() {
                    upstream.write_all(leftover).await?;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            }
            ConnectOutcome::Denied(eval) => {
                write_http_error(&mut client, 403, "Forbidden", &eval.reason).await?;
            }
            ConnectOutcome::DnsFailed(msg) | ConnectOutcome::UpstreamFailed(msg) => {
                write_http_error(&mut client, 502, "Bad Gateway", &msg).await?;
            }
        }
        return Ok(());
    }

    // Plain HTTP absolute-URI forward (e.g. `GET http://example.com:8080/path HTTP/1.1`).
    let Some((host, port, origin_path, _raw_authority)) = parse_http_absolute_uri(target) else {
        write_http_error(
            &mut client,
            400,
            "Bad Request",
            "expected http:// absolute-URI or CONNECT",
        )
        .await?;
        return Ok(());
    };

    // Validate header lines and single-request framing BEFORE connecting upstream (B6).
    let mut forwarded_headers: Vec<&str> = Vec::new();
    let mut content_length: Option<u64> = None;
    let mut is_chunked = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, val)) = line.split_once(':') else {
            write_http_error(
                &mut client,
                400,
                "Bad Request",
                "malformed HTTP header line",
            )
            .await?;
            return Ok(());
        };
        if name.is_empty() || !name.bytes().all(is_http_token_byte) {
            write_http_error(&mut client, 400, "Bad Request", "invalid HTTP header name").await?;
            return Ok(());
        }
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "proxy-connection"
                | "proxy-authorization"
                | "connection"
                | "keep-alive"
                | "host"
                | "upgrade"
        ) {
            // Strip hop-by-hop headers and any client Host header (always overwritten with the
            // checked authority below, B6).
            continue;
        }
        if lower == "content-length" {
            let trimmed = val.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                write_http_error(&mut client, 400, "Bad Request", "invalid Content-Length").await?;
                return Ok(());
            }
            let Ok(parsed_len) = trimmed.parse::<u64>() else {
                write_http_error(
                    &mut client,
                    400,
                    "Bad Request",
                    "Content-Length out of range",
                )
                .await?;
                return Ok(());
            };
            if content_length.is_some() {
                write_http_error(
                    &mut client,
                    400,
                    "Bad Request",
                    "duplicate Content-Length header",
                )
                .await?;
                return Ok(());
            }
            content_length = Some(parsed_len);
        } else if lower == "transfer-encoding" {
            let trimmed = val.trim().to_ascii_lowercase();
            if trimmed != "chunked" || is_chunked {
                write_http_error(
                    &mut client,
                    400,
                    "Bad Request",
                    "unsupported or duplicate Transfer-Encoding",
                )
                .await?;
                return Ok(());
            }
            is_chunked = true;
        }
        forwarded_headers.push(line);
    }

    if is_chunked && content_length.is_some() {
        write_http_error(
            &mut client,
            400,
            "Bad Request",
            "conflicting Content-Length and Transfer-Encoding",
        )
        .await?;
        return Ok(());
    }

    let framing = if is_chunked {
        BodyFraming::Chunked
    } else if let Some(len) = content_length {
        BodyFraming::ContentLength(len)
    } else {
        BodyFraming::None
    };

    let norm_host = normalize_host(&host);
    let checked_authority = if port == 80 {
        if norm_host.contains(':') {
            format!("[{norm_host}]")
        } else {
            norm_host.clone()
        }
    } else {
        format_authority(&norm_host, port)
    };

    match authorize_and_connect(&state, &host, port, "http-forward", true).await {
        ConnectOutcome::Connected {
            stream: mut upstream,
            via_http_proxy,
            ..
        } => {
            let mut rewritten = String::with_capacity(head.len() + 128);
            if via_http_proxy.is_some() {
                // Chain absolute-URI HTTP request directly to the upstream HTTP proxy using the
                // checked authority (never raw client Host or fragments).
                rewritten.push_str(&format!(
                    "{method} http://{checked_authority}{origin_path} {version}\r\n"
                ));
            } else {
                rewritten.push_str(&format!("{method} {origin_path} {version}\r\n"));
            }
            // Always overwrite Host with the checked authority (B6).
            rewritten.push_str(&format!("Host: {checked_authority}\r\n"));
            for line in forwarded_headers {
                rewritten.push_str(line);
                rewritten.push_str("\r\n");
            }
            if let Some(up) = &via_http_proxy {
                if let Some(auth) = &up.basic_auth {
                    rewritten.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
                }
                rewritten.push_str("Proxy-Connection: close\r\n");
            }
            // Force single request + Connection: close; never bidirectionally pipe plain HTTP (B6).
            rewritten.push_str("Connection: close\r\n\r\n");

            upstream.write_all(rewritten.as_bytes()).await?;
            match framing {
                BodyFraming::None => {
                    // Do NOT forward any pipelined leftover bytes after a 0-body request.
                }
                BodyFraming::ContentLength(len) => {
                    forward_fixed_body(&mut client, leftover, len, &mut upstream).await?;
                }
                BodyFraming::Chunked => {
                    if let Err(err) =
                        forward_chunked_body(&mut client, leftover, &mut upstream).await
                    {
                        tracing::debug!(error = %err, "invalid chunked request body rejected");
                        let _ = upstream.shutdown().await;
                        let _ = write_http_error(
                            &mut client,
                            400,
                            "Bad Request",
                            "malformed chunked request body",
                        )
                        .await;
                        return Ok(());
                    }
                }
            }
            upstream.flush().await?;
            // Half-close write side to upstream so no second pipelined request can ever be sent.
            let _ = upstream.shutdown().await;
            // Strictly one-way response copy (upstream -> client); no copy_bidirectional.
            let _ = tokio::io::copy(&mut upstream, &mut client).await;
            let _ = client.shutdown().await;
        }
        ConnectOutcome::Denied(eval) => {
            write_http_error(&mut client, 403, "Forbidden", &eval.reason).await?;
        }
        ConnectOutcome::DnsFailed(msg) | ConnectOutcome::UpstreamFailed(msg) => {
            write_http_error(&mut client, 502, "Bad Gateway", &msg).await?;
        }
    }

    Ok(())
}

enum BodyFraming {
    None,
    ContentLength(u64),
    Chunked,
}

async fn forward_fixed_body(
    client: &mut TcpStream,
    leftover: &[u8],
    len: u64,
    upstream: &mut TcpStream,
) -> std::io::Result<()> {
    let from_leftover = usize::try_from(len)
        .unwrap_or(usize::MAX)
        .min(leftover.len());
    if from_leftover > 0 {
        upstream.write_all(&leftover[..from_leftover]).await?;
    }
    let remaining = len.saturating_sub(from_leftover as u64);
    if remaining > 0 {
        let mut limited = client.take(remaining);
        tokio::io::copy(&mut limited, upstream).await?;
    }
    Ok(())
}

async fn forward_chunked_body(
    client: &mut TcpStream,
    initial: &[u8],
    upstream: &mut TcpStream,
) -> anyhow::Result<()> {
    const MAX_CHUNK_LINE: usize = 8 * 1024;
    let mut buf = initial.to_vec();

    loop {
        // Read chunk-size line terminated strictly by CRLF.
        let line_end = read_crlf_line(client, &mut buf, MAX_CHUNK_LINE).await?;
        let line_bytes = buf[..line_end].to_vec();
        buf.drain(..line_end + 2);

        if has_bare_cr_or_lf_or_nul(&line_bytes) {
            anyhow::bail!("bare CR/LF in chunk size line");
        }
        let line_str = std::str::from_utf8(&line_bytes)
            .map_err(|_| anyhow::anyhow!("non-UTF-8 chunk size line"))?;
        let size_hex = line_str.split(';').next().unwrap_or("").trim();
        if size_hex.is_empty() || !size_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            anyhow::bail!("invalid chunk size '{size_hex}'");
        }
        let chunk_size = u64::from_str_radix(size_hex, 16)
            .map_err(|_| anyhow::anyhow!("chunk size overflow"))?;

        upstream.write_all(&line_bytes).await?;
        upstream.write_all(b"\r\n").await?;

        if chunk_size == 0 {
            // Read optional trailer lines until empty line CRLF, then stop immediately.
            let mut trailer_bytes = 0usize;
            loop {
                let t_end = read_crlf_line(client, &mut buf, MAX_HTTP_HEADER_BYTES).await?;
                let t_line = buf[..t_end].to_vec();
                buf.drain(..t_end + 2);
                if has_bare_cr_or_lf_or_nul(&t_line) {
                    anyhow::bail!("bare CR/LF in chunk trailer");
                }
                trailer_bytes = trailer_bytes.saturating_add(t_line.len() + 2);
                if trailer_bytes > MAX_HTTP_HEADER_BYTES {
                    anyhow::bail!("chunk trailers too large");
                }
                upstream.write_all(&t_line).await?;
                upstream.write_all(b"\r\n").await?;
                if t_line.is_empty() {
                    return Ok(());
                }
            }
        }

        // Forward exact `chunk_size` bytes of chunk data.
        let mut remaining = chunk_size;
        while remaining > 0 {
            if buf.is_empty() {
                let mut tmp = [0u8; 4096];
                let n = client.read(&mut tmp).await?;
                if n == 0 {
                    anyhow::bail!("unexpected EOF in chunk body");
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let take = usize::try_from(remaining)
                .unwrap_or(usize::MAX)
                .min(buf.len());
            upstream.write_all(&buf[..take]).await?;
            buf.drain(..take);
            remaining -= take as u64;
        }

        // Require exact trailing CRLF after chunk data.
        while buf.len() < 2 {
            let mut tmp = [0u8; 64];
            let n = client.read(&mut tmp).await?;
            if n == 0 {
                anyhow::bail!("unexpected EOF expecting chunk CRLF");
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        if &buf[..2] != b"\r\n" {
            anyhow::bail!("missing CRLF after chunk body");
        }
        buf.drain(..2);
        upstream.write_all(b"\r\n").await?;
    }
}

async fn read_crlf_line(
    client: &mut TcpStream,
    buf: &mut Vec<u8>,
    max_len: usize,
) -> anyhow::Result<usize> {
    loop {
        if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
            return Ok(pos);
        }
        if has_bare_lf(buf) {
            anyhow::bail!("bare LF in chunk framing");
        }
        if buf.len() >= max_len {
            anyhow::bail!("chunk line exceeds maximum length");
        }
        let mut tmp = [0u8; 1024];
        let n = client.read(&mut tmp).await?;
        if n == 0 {
            anyhow::bail!("unexpected EOF reading chunk line");
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn has_bare_lf(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\n' && (i == 0 || bytes[i - 1] != b'\r'))
}

fn has_bare_cr_or_lf_or_nul(bytes: &[u8]) -> bool {
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0 {
            return true;
        }
        if b == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            return true;
        }
        if b == b'\r' && (i + 1 >= bytes.len() || bytes[i + 1] != b'\n') {
            return true;
        }
    }
    false
}

async fn write_http_error(
    client: &mut TcpStream,
    code: u16,
    reason_phrase: &str,
    body: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {code} {reason_phrase}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    client.write_all(resp.as_bytes()).await?;
    client.flush().await
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Parse `host:port`, `[ipv6]:port`, or bare `host` (using `default_port`).
fn parse_authority(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let auth = authority.trim();
    if auth.is_empty()
        || auth.contains('@')
        || auth.contains('/')
        || auth.contains('?')
        || auth.contains('#')
        || auth.contains('\\')
        || auth.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    if let Some(after_open) = auth.strip_prefix('[') {
        let close = after_open.find(']')?;
        let host = &after_open[..close];
        let rest = &after_open[close + 1..];
        let port = if rest.is_empty() {
            default_port
        } else {
            let p: u16 = rest.strip_prefix(':')?.parse().ok()?;
            if p == 0 {
                return None;
            }
            p
        };
        return Some((host.to_string(), port));
    }

    let colons = auth.bytes().filter(|&b| b == b':').count();
    if colons == 0 {
        return Some((auth.to_string(), default_port));
    }
    if colons == 1 {
        let (h, p_str) = auth.split_once(':')?;
        if h.is_empty() {
            return None;
        }
        let p: u16 = p_str.parse().ok()?;
        if p == 0 {
            return None;
        }
        return Some((h.to_string(), p));
    }
    // Bare IPv6 without brackets
    Some((auth.to_string(), default_port))
}

/// Parse `http://host[:port][/path?query][#fragment]` into `(host, port, origin_path, authority)`.
///
/// Strips any `#fragment` before splitting authority and path/query (B6).
fn parse_http_absolute_uri(uri: &str) -> Option<(String, u16, String, String)> {
    if uri.len() < 7 || !uri[..7].eq_ignore_ascii_case("http://") {
        return None;
    }
    let rest_with_frag = &uri[7..];
    // Strip `#fragment` before parsing authority or origin_path (RFC 3986 §3 / B6).
    let rest = rest_with_frag.split('#').next().unwrap_or(rest_with_frag);
    let (authority, origin_path) = match rest.find(['/', '?']) {
        Some(idx) => {
            let auth = &rest[..idx];
            let tail = &rest[idx..];
            let path = if tail.starts_with('?') {
                format!("/{tail}")
            } else {
                tail.to_string()
            };
            (auth, path)
        }
        None => (rest, "/".to_string()),
    };
    let (host, port) = parse_authority(authority, 80)?;
    Some((host, port, origin_path, authority.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct StaticResolver(HashMap<String, Vec<IpAddr>>);

    #[async_trait]
    impl HostResolver for StaticResolver {
        async fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
            self.0
                .get(&host.to_ascii_lowercase())
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "nxdomain"))
        }
    }

    async fn spawn_echo_http_server() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let body = format!("echo:{first}");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn http_connect_and_plain_http_allow_and_deny_incl_rebinding() {
        let upstream = spawn_echo_http_server().await;
        let port = upstream.port();

        let mut dns = HashMap::new();
        dns.insert(
            "rebind.example.com".to_string(),
            vec!["169.254.169.254".parse().unwrap()],
        );
        dns.insert(
            "allowed.local.test".to_string(),
            vec!["127.0.0.1".parse().unwrap()],
        );

        let rules = HostRuleSet::parse_all([
            "*.example.com:443",
            &format!("127.0.0.1:{port}"),
            &format!("allowed.local.test:{port}"),
        ])
        .unwrap();

        let proxy = SessionProxy::start_with_resolver(
            SessionId::new(),
            rules,
            Arc::new(StaticResolver(dns)),
        )
        .await
        .unwrap();

        // 1. DNS rebinding (`rebind.example.com:443` -> `169.254.169.254`) must return 403!
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(
            b"CONNECT rebind.example.com:443 HTTP/1.1\r\nHost: rebind.example.com:443\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");
        assert!(resp.contains("private/metadata"));

        // 2. Direct IMDS CONNECT must return 403!
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"CONNECT 169.254.169.254:80 HTTP/1.1\r\nHost: 169.254.169.254:80\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");

        // 3. Allowed CONNECT tunnels to local upstream server.
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        let connect = format!(
            "CONNECT allowed.local.test:{port} HTTP/1.1\r\nHost: allowed.local.test:{port}\r\n\r\n"
        );
        s.write_all(connect.as_bytes()).await.unwrap();
        let mut hdr = [0u8; 64];
        let n = s.read(&mut hdr).await.unwrap();
        assert!(
            std::str::from_utf8(&hdr[..n])
                .unwrap()
                .starts_with("HTTP/1.1 200 Connection Established")
        );
        s.write_all(b"GET /tunnel HTTP/1.1\r\nHost: allowed.local.test\r\n\r\n")
            .await
            .unwrap();
        let mut body = String::new();
        s.read_to_string(&mut body).await.unwrap();
        assert!(body.contains("echo:GET /tunnel HTTP/1.1"), "got: {body}");

        // 4. Plain HTTP absolute-URI forward works for allowed target and blocks denied target.
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        let req = format!(
            "GET http://allowed.local.test:{port}/hello?x=1 HTTP/1.1\r\nHost: allowed.local.test:{port}\r\nProxy-Connection: keep-alive\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("echo:GET /hello?x=1 HTTP/1.1"), "got: {resp}");

        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"GET http://169.254.169.254/latest/meta-data/ HTTP/1.1\r\nHost: 169.254.169.254\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");

        // Denials were logged.
        let denials = proxy.recent_denials();
        assert_eq!(denials.len(), 3);
        assert_eq!(denials[0].host, "rebind.example.com");
        assert_eq!(
            denials[0].resolved_ips,
            vec!["169.254.169.254".parse::<IpAddr>().unwrap()]
        );

        proxy.shutdown();
    }

    #[tokio::test]
    async fn socks5_connect_allows_valid_and_blocks_rebinding_with_0x02() {
        let upstream = spawn_echo_http_server().await;
        let port = upstream.port();

        let mut dns = HashMap::new();
        dns.insert(
            "evil.example.com".to_string(),
            vec!["127.0.0.1".parse().unwrap()],
        );
        dns.insert(
            "ok.local.test".to_string(),
            vec!["127.0.0.1".parse().unwrap()],
        );

        let rules = HostRuleSet::parse_all([
            "*.example.com",
            &format!("127.0.0.1:{port}"),
            &format!("ok.local.test:{port}"),
        ])
        .unwrap();

        let proxy = SessionProxy::start_with_resolver(
            SessionId::new(),
            rules,
            Arc::new(StaticResolver(dns)),
        )
        .await
        .unwrap();

        // 1. SOCKS5 domain rebinding to 127.0.0.1:8080 (not allowed port!) -> 0x02 denied.
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut greet = [0u8; 2];
        s.read_exact(&mut greet).await.unwrap();
        assert_eq!(greet, [0x05, 0x00]);

        let domain = b"evil.example.com";
        let mut req = vec![0x05, 0x01, 0x00, 0x03, domain.len() as u8];
        req.extend_from_slice(domain);
        req.extend_from_slice(&8080u16.to_be_bytes());
        s.write_all(&req).await.unwrap();

        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[0], 0x05);
        assert_eq!(rep[1], 0x02, "expected SOCKS5 0x02 Connection not allowed");

        // 2. SOCKS5 allowed domain -> 0x00 success and relays HTTP request.
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        s.read_exact(&mut greet).await.unwrap();
        assert_eq!(greet, [0x05, 0x00]);

        let domain = b"ok.local.test";
        let mut req = vec![0x05, 0x01, 0x00, 0x03, domain.len() as u8];
        req.extend_from_slice(domain);
        req.extend_from_slice(&port.to_be_bytes());
        s.write_all(&req).await.unwrap();

        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[0], 0x05);
        assert_eq!(rep[1], 0x00, "expected SOCKS5 0x00 succeeded");

        s.write_all(b"GET /socks5 HTTP/1.1\r\nHost: ok.local.test\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("echo:GET /socks5 HTTP/1.1"), "got: {resp}");

        proxy.shutdown();
    }

    #[tokio::test]
    async fn upstream_proxy_chains_connect_and_plain_http_after_policy_check() {
        // Fake corporate upstream proxy on loopback that records requests and serves
        // 200 Connection Established for CONNECT (followed by echo) and echoes plain HTTP.
        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_bg = seen.clone();

        tokio::spawn(async move {
            while let Ok((mut s, _)) = up_listener.accept().await {
                let seen_conn = seen_bg.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let first_line = req.lines().next().unwrap_or("").to_string();
                    seen_conn.lock().push(req.clone());

                    if first_line.starts_with("CONNECT ") {
                        let _ = s
                            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .await;
                        let mut inner = [0u8; 1024];
                        let m = s.read(&mut inner).await.unwrap_or(0);
                        let inner_req = String::from_utf8_lossy(&inner[..m]);
                        let body = format!("tunneled:{}", inner_req.lines().next().unwrap_or(""));
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    } else {
                        let body = format!("chained:{first_line}");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        let up = UpstreamProxy::parse(&format!("http://alice:secret@127.0.0.1:{}", up_addr.port()))
            .unwrap();
        assert_eq!(up.basic_auth.as_deref(), Some("Basic YWxpY2U6c2VjcmV0"));

        let rules = HostRuleSet::parse_all(["api.example.com:443", "api.example.com:80"]).unwrap();
        let proxy = SessionProxy::start_with_options(
            SessionId::new(),
            rules,
            Arc::new(StaticResolver(HashMap::new())), // no local DNS -> chains after host check
            Some(up),
        )
        .await
        .unwrap();

        // 1. Denied host must return 403 and NEVER contact upstream proxy.
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"CONNECT evil.org:443 HTTP/1.1\r\nHost: evil.org:443\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");
        assert!(
            seen.lock().is_empty(),
            "denied host must not touch upstream proxy"
        );

        // 2. Allowed CONNECT chains through upstream proxy with Proxy-Authorization.
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\n\r\n")
            .await
            .unwrap();
        let mut hdr = [0u8; 64];
        let n = s.read(&mut hdr).await.unwrap();
        assert!(
            std::str::from_utf8(&hdr[..n])
                .unwrap()
                .starts_with("HTTP/1.1 200 Connection Established")
        );
        s.write_all(b"GET /v1/data HTTP/1.1\r\nHost: api.example.com\r\n\r\n")
            .await
            .unwrap();
        let mut body = String::new();
        s.read_to_string(&mut body).await.unwrap();
        assert!(
            body.contains("tunneled:GET /v1/data HTTP/1.1"),
            "got: {body}"
        );

        // 3. Allowed plain HTTP chains absolute-URI request through upstream proxy.
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"GET http://api.example.com/status HTTP/1.1\r\nHost: api.example.com\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(
            resp.contains("chained:GET http://api.example.com/status HTTP/1.1"),
            "got: {resp}"
        );

        let recorded = seen.lock().clone();
        assert_eq!(recorded.len(), 2);
        assert!(recorded[0].contains("CONNECT api.example.com:443 HTTP/1.1"));
        assert!(recorded[0].contains("Proxy-Authorization: Basic YWxpY2U6c2VjcmV0"));
        assert!(recorded[1].contains("GET http://api.example.com/status HTTP/1.1"));
        assert!(recorded[1].contains("Proxy-Authorization: Basic YWxpY2U6c2VjcmV0"));

        proxy.shutdown();
    }

    #[tokio::test]
    async fn b6_plain_http_overwrites_host_blocks_pipelining_rejects_bare_lf_and_strips_fragment() {
        // Upstream proxy / origin recorder that captures EVERY byte received on each connection.
        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_bg = seen.clone();

        tokio::spawn(async move {
            while let Ok((mut s, _)) = up_listener.accept().await {
                let seen_conn = seen_bg.clone();
                tokio::spawn(async move {
                    let mut all = Vec::new();
                    let _ =
                        tokio::time::timeout(Duration::from_millis(300), s.read_to_end(&mut all))
                            .await;
                    let req = String::from_utf8_lossy(&all).into_owned();
                    seen_conn.lock().push(req);
                    let resp =
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                    let _ = s.write_all(resp.as_bytes()).await;
                    let _ = s.shutdown().await;
                });
            }
        });

        let up = UpstreamProxy::parse(&format!("http://127.0.0.1:{}", up_addr.port())).unwrap();
        let rules = HostRuleSet::parse_all(["api.example.com:80", "api.example.com:443"]).unwrap();
        let proxy = SessionProxy::start_with_options(
            SessionId::new(),
            rules,
            Arc::new(StaticResolver(HashMap::new())),
            Some(up),
        )
        .await
        .unwrap();

        // 1. Mismatched client Host header MUST be overwritten with the checked authority,
        //    and a pipelined second request MUST NOT be forwarded to the upstream proxy!
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(
            b"GET http://api.example.com/safe HTTP/1.1\r\nHost: 169.254.169.254\r\nConnection: keep-alive\r\n\r\nGET http://evil.internal/smuggled HTTP/1.1\r\nHost: evil.internal\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "got: {resp}");

        // 2. Bare LF in header block MUST be rejected with 400 Bad Request (never reaches upstream).
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"GET http://api.example.com/lf HTTP/1.1\nHost: api.example.com\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 400 Bad Request"), "got: {resp}");

        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"GET http://api.example.com/lf2 HTTP/1.1\r\nX-A: 1\nX-B: 2\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 400 Bad Request"), "got: {resp}");

        // 3. `#` fragment authority confusion MUST strip `#...` before parsing authority -> 403!
        let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
        s.write_all(b"GET http://169.254.169.254#@api.example.com/ HTTP/1.1\r\nHost: api.example.com\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");

        // 4. Numeric/short/hex IPv4 forms in CONNECT MUST be denied with 403!
        for target in ["2852039166:80", "127.1:80", "0x7f.1:80"] {
            let mut s = TcpStream::connect(proxy.local_addr()).await.unwrap();
            let req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
            s.write_all(req.as_bytes()).await.unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).await.unwrap();
            assert!(
                resp.starts_with("HTTP/1.1 403 Forbidden"),
                "target {target} must be denied, got: {resp}"
            );
        }

        // Verify what the upstream proxy actually received: ONLY request #1, with overwritten Host,
        // Connection: close, and ZERO smuggled bytes!
        let recorded = seen.lock().clone();
        assert_eq!(
            recorded.len(),
            1,
            "only the first request should reach upstream: {recorded:?}"
        );
        assert!(
            recorded[0].contains("Host: api.example.com\r\n"),
            "Host must be overwritten with checked authority: {:?}",
            recorded[0]
        );
        assert!(
            !recorded[0].contains("169.254.169.254"),
            "mismatched client Host must not be forwarded: {:?}",
            recorded[0]
        );
        assert!(
            !recorded[0].contains("evil.internal") && !recorded[0].contains("smuggled"),
            "pipelined second request must never be forwarded: {:?}",
            recorded[0]
        );
        assert!(
            recorded[0].contains("Connection: close\r\n"),
            "plain HTTP forward must force Connection: close: {:?}",
            recorded[0]
        );

        proxy.shutdown();
    }
}
