//! theuth's MCP server over the public share edge (design 237).
//!
//! Registers an in-process [`EdgeMcpHandler`] with `share::mcp::install_handler` at engine boot
//! (independent of `mcp_server.enabled` / port 7788). Enabling exposes `https://mcp.<name>.<domain>/mcp`
//! with an engine-local `thmcp_<64 hex>` bearer token stored via `vault.set_local_secret("mcp/edge-token")`,
//! constant-time bearer comparison, per-IP (/64 for v6) failure rate limiting, browser `Origin`
//! rejection, and rmcp `StreamableHttpService` with `Catalog` transport `"edge"`.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use http::header::{self, HeaderValue};
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use parking_lot::Mutex;
use rand::TryRng as _;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use runtime::Runtime;
use serde::{Deserialize, Serialize};
use share::Expiry;
use share::mcp::{McpHandler, McpShareInfo, ReqBody, RespBody};
use share::receiver::OwnerPress;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::audit::Audit;
use crate::http::{PATH, bearer_matches};
use crate::{Catalog, catalog};

/// Engine-local vault secret name for the edge MCP bearer token (never replicates).
pub const EDGE_TOKEN_SECRET: &str = "mcp/edge-token";
/// Placeholder registered with the vault redactor so tool output scrubs the edge token.
pub const EDGE_TOKEN_PLACEHOLDER: &str = "{{secret:mcp/edge-token}}";
/// Prefix for edge MCP bearer tokens (`thmcp_` + 64 lowercase hex chars).
pub const EDGE_TOKEN_PREFIX: &str = "thmcp_";
/// Audit transport name for calls arriving over the share edge.
pub const EDGE_TRANSPORT: &str = "edge";
/// Auth failures allowed per client IP (/64 for IPv6) within [`RATE_LIMIT_WINDOW`] before 429.
pub const MAX_AUTH_FAILURES_PER_MIN: usize = 20;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const MAX_LIMITER_BUCKETS: usize = 4096;

type Svc = StreamableHttpService<Catalog, LocalSessionManager>;

/// Lifecycle state of this engine's edge MCP exposure (design 237 wire contract).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum McpEdgeState {
    /// No MCP share on this engine.
    Off,
    /// Published, waiting for certificate or mount.
    Pending,
    /// Mounted and reachable.
    Live,
    /// Share exists, but the edge tunnel is down.
    Offline,
}

impl McpEdgeState {
    fn from_share_state(s: &str) -> Self {
        match s {
            "pending" => Self::Pending,
            "live" => Self::Live,
            "offline" => Self::Offline,
            _ => Self::Off,
        }
    }
}

/// `mcp_edge_status` / `mcp_edge_disable` result (design 237 wire contract).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpEdgeStatus {
    /// Lifecycle state on this engine.
    pub state: McpEdgeState,
    /// Public host (`"mcp.sky.tun.zip"`), or `None` when off.
    pub host: Option<String>,
    /// Public MCP URL (`"https://mcp.sky.tun.zip/mcp"`), or `None` when off.
    pub url: Option<String>,
    /// Hosting engine id, or `None` when off.
    pub engine: Option<String>,
    /// Underlying share id, or `None` when off.
    pub share_id: Option<String>,
    /// Expiry timestamp in Unix ms; `None` when off or not live yet.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub expires_ms: Option<u64>,
    /// First-live timestamp in Unix ms; `None` when off or not live yet.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub live_ms: Option<u64>,
    /// Masked token preview (`"thmcp_a1b2…"`), never the full token.
    pub token_preview: Option<String>,
    /// Newest audit line timestamp (Unix ms) with `transport == "edge"`.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_call_ms: Option<u64>,
    /// Whether public sharing is enabled in Settings › Sharing.
    pub sharing_enabled: bool,
    /// Whether a sharing edge is configured.
    pub edge_configured: bool,
}

/// `mcp_edge_enable` result: status plus the bearer token returned once (design 237 wire contract).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpEdgeEnabled {
    /// Current edge MCP status.
    pub status: McpEdgeStatus,
    /// Newly minted bearer token, returned once on enable.
    pub token: String,
}

/// `mcp_edge_rotate_token` / `mcp_edge_reveal_token` result (design 237 wire contract).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpEdgeToken {
    /// Full bearer token (`thmcp_<64 hex>`).
    pub token: String,
    /// Masked preview (`"thmcp_a1b2…"`).
    pub token_preview: String,
}

/// Mint a fresh `thmcp_` + 64 lowercase hex token from the OS CSPRNG (32 random bytes).
pub fn generate_token() -> anyhow::Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    rand::rngs::SysRng
        .try_fill_bytes(&mut *bytes)
        .map_err(|e| anyhow::anyhow!("OS CSPRNG unavailable: {e}"))?;
    Ok(Zeroizing::new(format!(
        "{EDGE_TOKEN_PREFIX}{}",
        hex::encode(bytes.as_slice())
    )))
}

/// Masked preview (`"thmcp_a1b2…"`), never revealing the full token.
pub fn token_preview(token: &str) -> String {
    let prefix: String = token.chars().take(10).collect();
    format!("{prefix}\u{2026}")
}

/// rmcp server config for an edge MCP host: Host pinned to `[host, host:443]`, no browser origins,
/// 15 s SSE keep-alive, streaming SSE responses (`json_response(false)`), cancelled by `cancel`.
pub fn edge_config(public_host: &str, cancel: CancellationToken) -> StreamableHttpServerConfig {
    let host = share::routes::normalize_host(public_host);
    StreamableHttpServerConfig::default()
        .with_allowed_hosts([host.clone(), format!("{host}:443")])
        .with_allowed_origins(std::iter::empty::<&str>())
        .enforce_origin_validation()
        .with_sse_keep_alive(Some(Duration::from_secs(15)))
        .with_json_response(false)
        .with_cancellation_token(cancel)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum IpKey {
    V4(u32),
    /// IPv6 grouped by `/64` prefix.
    V6Prefix(u64),
}

impl IpKey {
    fn from_ip(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(v4) => Self::V4(v4.to_bits()),
            IpAddr::V6(v6) => {
                let octets = v6.octets();
                let prefix = u64::from_be_bytes([
                    octets[0], octets[1], octets[2], octets[3], octets[4], octets[5], octets[6],
                    octets[7],
                ]);
                Self::V6Prefix(prefix)
            }
        }
    }
}

#[derive(Default)]
struct FailureLimiter {
    buckets: HashMap<IpKey, VecDeque<Instant>>,
}

impl FailureLimiter {
    fn prune_bucket(q: &mut VecDeque<Instant>, now: Instant) {
        while let Some(&front) = q.front() {
            if now.saturating_duration_since(front) >= RATE_LIMIT_WINDOW {
                q.pop_front();
            } else {
                break;
            }
        }
    }

    fn is_limited(&mut self, ip: IpAddr, now: Instant) -> bool {
        let key = IpKey::from_ip(ip);
        let Some(q) = self.buckets.get_mut(&key) else {
            return false;
        };
        Self::prune_bucket(q, now);
        if q.is_empty() {
            self.buckets.remove(&key);
            return false;
        }
        q.len() >= MAX_AUTH_FAILURES_PER_MIN
    }

    fn record_failure(&mut self, ip: IpAddr, now: Instant) {
        let key = IpKey::from_ip(ip);
        if let Some(q) = self.buckets.get_mut(&key) {
            Self::prune_bucket(q, now);
            q.push_back(now);
            return;
        }
        if self.buckets.len() >= MAX_LIMITER_BUCKETS {
            self.buckets.retain(|_, q| {
                Self::prune_bucket(q, now);
                !q.is_empty()
            });
            if self.buckets.len() >= MAX_LIMITER_BUCKETS {
                // Evict the bucket with the oldest most-recent failure.
                if let Some(oldest_key) = self
                    .buckets
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied())
                    .map(|(k, _)| *k)
                {
                    self.buckets.remove(&oldest_key);
                }
            }
        }
        let mut q = VecDeque::new();
        q.push_back(now);
        self.buckets.insert(key, q);
    }
}

struct ActiveEdge {
    share_id: String,
    token: Arc<Zeroizing<String>>,
    svc: Arc<Svc>,
    cancel: CancellationToken,
}

impl Drop for ActiveEdge {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Process-wide in-process HTTP handler for `Source::Mcp` mounts on the share edge.
pub struct EdgeMcpHandler {
    rt: OnceLock<Runtime>,
    active: Mutex<Option<ActiveEdge>>,
    limiter: Mutex<FailureLimiter>,
    generation: AtomicU64,
}

impl EdgeMcpHandler {
    fn new() -> Self {
        Self {
            rt: OnceLock::new(),
            active: Mutex::new(None),
            limiter: Mutex::new(FailureLimiter::default()),
            generation: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn with_active_for_test(
        host: &str,
        token: Zeroizing<String>,
        catalog: Catalog,
        cancel: CancellationToken,
    ) -> Self {
        let h = Self::new();
        h.install_active("test-share".into(), host.to_owned(), token, catalog, cancel);
        h
    }

    #[cfg(test)]
    fn install_active(
        &self,
        share_id: String,
        host: String,
        token: Zeroizing<String>,
        catalog: Catalog,
        cancel: CancellationToken,
    ) {
        let svc: Arc<Svc> = Arc::new(StreamableHttpService::new(
            move || Ok(catalog.clone()),
            Arc::new(LocalSessionManager::default()),
            edge_config(&host, cancel.clone()),
        ));
        let mut active = self.active.lock();
        self.generation.fetch_add(1, Ordering::SeqCst);
        let old = active.replace(ActiveEdge {
            share_id,
            token: Arc::new(token),
            svc,
            cancel,
        });
        drop(active);
        // Dropping `old` cancels its CancellationToken and terminates all sessions on the old token.
        drop(old);
    }

    fn install_active_if_unchanged(
        &self,
        expected_gen: u64,
        share_id: String,
        host: String,
        token: Zeroizing<String>,
        catalog: Catalog,
        cancel: CancellationToken,
    ) -> bool {
        let svc: Arc<Svc> = Arc::new(StreamableHttpService::new(
            move || Ok(catalog.clone()),
            Arc::new(LocalSessionManager::default()),
            edge_config(&host, cancel.clone()),
        ));
        let mut active = self.active.lock();
        if self.generation.load(Ordering::SeqCst) != expected_gen {
            cancel.cancel();
            return false;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        let old = active.replace(ActiveEdge {
            share_id,
            token: Arc::new(token),
            svc,
            cancel,
        });
        drop(active);
        // Dropping `old` cancels its CancellationToken and terminates all sessions on the old token.
        drop(old);
        true
    }

    fn clear_active(&self) -> u64 {
        let mut active = self.active.lock();
        let epoch = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let old = active.take();
        drop(active);
        drop(old);
        epoch
    }

    fn active_token(&self) -> Option<Arc<Zeroizing<String>>> {
        self.active.lock().as_ref().map(|a| a.token.clone())
    }

    fn active_share_and_token(&self) -> Option<(String, Arc<Zeroizing<String>>)> {
        self.active
            .lock()
            .as_ref()
            .map(|a| (a.share_id.clone(), a.token.clone()))
    }

    /// Handle one edge request at explicit timestamp `now` (test seam for rate-limiter window).
    async fn handle_at(
        &self,
        req: Request<ReqBody>,
        visitor: SocketAddr,
        now: Instant,
    ) -> Response<RespBody> {
        if req.uri().path() != PATH {
            return share::proxy::text(StatusCode::NOT_FOUND, "not found");
        }
        if req.headers().contains_key(header::ORIGIN) {
            return share::proxy::text(StatusCode::FORBIDDEN, "browser origin not allowed");
        }
        if self.limiter.lock().is_limited(visitor.ip(), now) {
            let mut resp = share::proxy::text(StatusCode::TOO_MANY_REQUESTS, "too many requests");
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
            return resp;
        }
        let snapshot = self
            .active
            .lock()
            .as_ref()
            .map(|a| (a.token.clone(), a.svc.clone(), a.cancel.clone()));
        let Some((token, svc, cancel)) = snapshot else {
            return share::proxy::text(StatusCode::SERVICE_UNAVAILABLE, "edge MCP not enabled");
        };
        if cancel.is_cancelled() {
            return share::proxy::text(StatusCode::SERVICE_UNAVAILABLE, "edge MCP unavailable");
        }
        if !bearer_matches(req.headers(), token.as_str()) {
            self.limiter.lock().record_failure(visitor.ip(), now);
            let mut resp = share::proxy::text(StatusCode::UNAUTHORIZED, "unauthorized");
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"theuth\""),
            );
            return resp;
        }
        if cancel.is_cancelled() {
            return share::proxy::text(StatusCode::SERVICE_UNAVAILABLE, "edge MCP unavailable");
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                share::proxy::text(StatusCode::SERVICE_UNAVAILABLE, "edge MCP unavailable")
            }
            resp = svc.handle(req) => {
                resp.map(|b| b.map_err(|e| match e {}).boxed_unsync())
            }
        }
    }
}

#[async_trait::async_trait]
impl McpHandler for EdgeMcpHandler {
    async fn handle(
        &self,
        req: Request<ReqBody>,
        _rest: &str,
        visitor: SocketAddr,
    ) -> Response<RespBody> {
        self.handle_at(req, visitor, Instant::now()).await
    }

    fn on_stopped(&self) {
        let epoch = self.clear_active();
        if let Some(rt) = self.rt.get().cloned()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _guard = EDGE_LOCK.lock().await;
                if HANDLER
                    .get()
                    .is_some_and(|h| h.generation.load(Ordering::SeqCst) == epoch)
                    && let Some(vault) = secrets::handle(&rt).await
                    && HANDLER
                        .get()
                        .is_some_and(|h| h.generation.load(Ordering::SeqCst) == epoch)
                {
                    let _ = vault.delete_local_prefix(EDGE_TOKEN_SECRET).await;
                }
            });
        }
    }
}

static HANDLER: OnceLock<Arc<EdgeMcpHandler>> = OnceLock::new();
static EDGE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn handler() -> Arc<EdgeMcpHandler> {
    HANDLER
        .get_or_init(|| Arc::new(EdgeMcpHandler::new()))
        .clone()
}

fn share_is_active_id(info: &McpShareInfo, share_id: &str) -> bool {
    McpEdgeState::from_share_state(&info.state) != McpEdgeState::Off
        && info.share_id.as_deref() == Some(share_id)
}

/// Register the process-wide edge MCP handler with `share::mcp` at engine boot.
///
/// Always runs in [`crate::boot`], independent of `mcp_server.enabled`.
pub fn boot(rt: &Runtime) {
    let h = handler();
    let _ = h.rt.set(rt.clone());
    if !share::mcp::install_handler(h) {
        tracing::debug!("mcp-server: share MCP handler was already installed");
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let rt = rt.clone();
        handle.spawn(async move {
            let vault_rx = tokio::select! {
                () = rt.shutdown.cancelled() => return,
                rx = secrets::watch(&rt) => rx,
            };
            scrub_stale_token_when_open(rt, vault_rx).await;
        });
    }
}

/// Wait for `vault_rx` to open (or shutdown / unavailable) without holding `EDGE_LOCK`, then
/// remove any stale edge bearer token left over while Edge MCP is off.
async fn scrub_stale_token_when_open(
    rt: Runtime,
    mut vault_rx: tokio::sync::watch::Receiver<secrets::VaultState>,
) {
    let Some(vault) = (tokio::select! {
        () = rt.shutdown.cancelled() => None,
        v = secrets::wait_unsealed(&mut vault_rx) => v,
    }) else {
        return;
    };
    let _guard = EDGE_LOCK.lock().await;
    if share::mcp::status().await.state == "off" && !vault.is_sealed() {
        let _ = vault.delete_local_prefix(EDGE_TOKEN_SECRET).await;
    }
}

fn status_from_share(
    rt: &Runtime,
    info: McpShareInfo,
    token_preview: Option<String>,
) -> McpEdgeStatus {
    let state = McpEdgeState::from_share_state(&info.state);
    let last_call_ms = Audit::new(&rt.data_dir).last_call_ms(EDGE_TRANSPORT);
    if state == McpEdgeState::Off {
        return McpEdgeStatus {
            state: McpEdgeState::Off,
            host: None,
            url: None,
            engine: None,
            share_id: None,
            expires_ms: None,
            live_ms: None,
            token_preview: None,
            last_call_ms,
            sharing_enabled: info.sharing_enabled,
            edge_configured: info.edge_configured,
        };
    }
    McpEdgeStatus {
        state,
        host: info.host,
        url: info.url,
        engine: info.engine,
        share_id: info.share_id,
        expires_ms: info.expires_ms,
        live_ms: info.live_ms,
        token_preview,
        last_call_ms,
        sharing_enabled: info.sharing_enabled,
        edge_configured: info.edge_configured,
    }
}

async fn load_token(rt: &Runtime) -> Option<Zeroizing<String>> {
    if let Some(t) = handler().active_token() {
        return Some(Zeroizing::new((*t).as_str().to_owned()));
    }
    let vault = secrets::handle(rt).await?;
    let bytes = vault.local_secret(EDGE_TOKEN_SECRET).await.ok()??;
    let s = String::from_utf8(bytes.to_vec()).ok()?;
    let tok = Zeroizing::new(s);
    vault.remember_external(EDGE_TOKEN_PLACEHOLDER, &tok);
    Some(tok)
}

async fn persist_token(vault: &secrets::Vault, token: &Zeroizing<String>) -> anyhow::Result<()> {
    vault
        .set_local_secret(EDGE_TOKEN_SECRET, token.as_bytes())
        .await?;
    vault.remember_external(EDGE_TOKEN_PLACEHOLDER, token.as_str());
    Ok(())
}

/// `mcp_edge_status() -> McpEdgeStatus`.
pub async fn status(rt: &Runtime) -> McpEdgeStatus {
    let info = share::mcp::status().await;
    let state = McpEdgeState::from_share_state(&info.state);
    let preview = if state == McpEdgeState::Off {
        None
    } else {
        load_token(rt).await.map(|t| token_preview(&t))
    };
    status_from_share(rt, info, preview)
}

/// `mcp_edge_enable(expiry, name) -> McpEdgeEnabled` (owner human press required by caller).
///
/// Runs `share::mcp::precheck` (sharing on, edge configured and attached, terms accepted)
/// before minting any token or publishing a share.
pub async fn enable(
    rt: &Runtime,
    press: OwnerPress,
    expiry: Option<Expiry>,
    name: Option<String>,
) -> anyhow::Result<McpEdgeEnabled> {
    let _guard = EDGE_LOCK.lock().await;
    // Run publish_precheck BEFORE vault / token minting so terms/switch/edge refusals surface
    // immediately with the exact same error shape as share_publish.
    share::mcp::precheck(name.as_deref()).await?;
    let vault = secrets::handle(rt)
        .await
        .ok_or_else(|| anyhow::anyhow!("secrets vault unavailable"))?;
    if vault.is_sealed() {
        anyhow::bail!("the vault is sealed — unlock it before exposing MCP over the edge");
    }
    let edge_catalog = catalog(rt, EDGE_TRANSPORT).await?;

    let info = share::mcp::enable(press, expiry, name).await?;
    let h = handler();
    let gen_snapshot = h.generation.load(Ordering::SeqCst);
    let share_id = info
        .share_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("edge MCP share did not return a share id"))?;
    let host = info
        .host
        .clone()
        .ok_or_else(|| anyhow::anyhow!("edge MCP share did not return a host"))?;

    // If share::mcp::enable returned an already-active share for which we already hold a token,
    // keep the live token and sessions intact.
    if let Some((cur_id, cur_tok)) = h.active_share_and_token()
        && cur_id == share_id
    {
        let preview = token_preview(&cur_tok);
        let status = status_from_share(rt, info, Some(preview));
        return Ok(McpEdgeEnabled {
            status,
            token: cur_tok.as_str().to_owned(),
        });
    }

    let tok = match generate_token() {
        Ok(t) => t,
        Err(e) => {
            let _ = share::mcp::disable().await;
            return Err(e);
        }
    };
    if let Err(e) = persist_token(&vault, &tok).await {
        let _ = share::mcp::disable().await;
        return Err(e);
    }

    let token_plain = tok.as_str().to_owned();
    let preview = token_preview(&tok);
    let current = share::mcp::status().await;
    if !share_is_active_id(&current, &share_id)
        || !h.install_active_if_unchanged(
            gen_snapshot,
            share_id,
            host,
            tok,
            edge_catalog,
            CancellationToken::new(),
        )
    {
        h.clear_active();
        let _ = vault.delete_local_prefix(EDGE_TOKEN_SECRET).await;
        anyhow::bail!("edge MCP share stopped while enabling");
    }
    let status = status_from_share(rt, current, Some(preview));
    Ok(McpEdgeEnabled {
        status,
        token: token_plain,
    })
}

/// `mcp_edge_disable() -> McpEdgeStatus` (never gated; idempotent).
pub async fn disable(rt: &Runtime) -> anyhow::Result<McpEdgeStatus> {
    let _guard = EDGE_LOCK.lock().await;
    handler().clear_active();
    if let Some(vault) = secrets::handle(rt).await
        && let Err(e) = vault.delete_local_prefix(EDGE_TOKEN_SECRET).await
    {
        tracing::warn!(error = %e, "mcp-server: failed to delete edge token from vault");
    }
    let info = match share::mcp::disable().await {
        Ok(info) => info,
        Err(e) => {
            // If sharing isn't running, still report off cleanly.
            let current = share::mcp::status().await;
            if McpEdgeState::from_share_state(&current.state) == McpEdgeState::Off {
                current
            } else {
                return Err(e);
            }
        }
    };
    Ok(status_from_share(rt, info, None))
}

/// `mcp_edge_rotate_token() -> McpEdgeToken` (owner human press required by caller).
///
/// Mints a new token while the share stays live, persists it, and cancels + replaces the edge
/// service's `CancellationToken` so every remote session on the old token drops immediately.
pub async fn rotate_token(rt: &Runtime, _press: OwnerPress) -> anyhow::Result<McpEdgeToken> {
    let _guard = EDGE_LOCK.lock().await;
    let info = share::mcp::status().await;
    let h = handler();
    let gen_snapshot = h.generation.load(Ordering::SeqCst);
    if McpEdgeState::from_share_state(&info.state) == McpEdgeState::Off {
        anyhow::bail!("Edge MCP is not enabled");
    }
    let share_id = info
        .share_id
        .ok_or_else(|| anyhow::anyhow!("Edge MCP is not enabled"))?;
    let host = info
        .host
        .ok_or_else(|| anyhow::anyhow!("Edge MCP is not enabled"))?;
    let vault = secrets::handle(rt)
        .await
        .ok_or_else(|| anyhow::anyhow!("secrets vault unavailable"))?;
    if vault.is_sealed() {
        anyhow::bail!("the vault is sealed — unlock it before rotating the edge MCP token");
    }
    let edge_catalog = catalog(rt, EDGE_TRANSPORT).await?;

    let tok = generate_token()?;
    persist_token(&vault, &tok).await?;
    let token_plain = tok.as_str().to_owned();
    let preview = token_preview(&tok);
    let current = share::mcp::status().await;
    if !share_is_active_id(&current, &share_id)
        || !h.install_active_if_unchanged(
            gen_snapshot,
            share_id,
            host,
            tok,
            edge_catalog,
            CancellationToken::new(),
        )
    {
        h.clear_active();
        let _ = vault.delete_local_prefix(EDGE_TOKEN_SECRET).await;
        anyhow::bail!("Edge MCP share stopped while rotating token");
    }
    Ok(McpEdgeToken {
        token: token_plain,
        token_preview: preview,
    })
}

/// `mcp_edge_reveal_token() -> McpEdgeToken` (owner human press required by caller).
pub async fn reveal_token(rt: &Runtime, _press: OwnerPress) -> anyhow::Result<McpEdgeToken> {
    let _guard = EDGE_LOCK.lock().await;
    let info = share::mcp::status().await;
    if McpEdgeState::from_share_state(&info.state) == McpEdgeState::Off {
        anyhow::bail!("Edge MCP is not enabled");
    }
    let tok = load_token(rt)
        .await
        .ok_or_else(|| anyhow::anyhow!("Edge MCP token is not available"))?;
    let preview = token_preview(&tok);
    Ok(McpEdgeToken {
        token: tok.as_str().to_owned(),
        token_preview: preview,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http::Method;
    use http_body_util::Full;
    use serde_json::{Value, json};

    struct DummyRpc;

    #[async_trait::async_trait]
    impl crate::Rpc for DummyRpc {
        async fn call(&self, _method: &str, _params: Vec<Value>) -> Result<Value, crate::RpcError> {
            Ok(json!([]))
        }
    }

    async fn test_catalog(dir: &std::path::Path) -> (Catalog, Arc<secrets::Vault>) {
        let vault = Arc::new(
            secrets::Vault::open(dir, secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let cat = Catalog::new(
            Arc::new(DummyRpc),
            EDGE_TRANSPORT,
            Audit::new(dir),
            vault.clone(),
        );
        (cat, vault)
    }

    fn req_with(
        method: Method,
        uri: &str,
        host: &str,
        auth: Option<&str>,
        origin: Option<&str>,
        body: &'static [u8],
    ) -> Request<ReqBody> {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(a) = auth {
            b = b.header(header::AUTHORIZATION, a);
        }
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(
            Full::new(Bytes::from_static(body))
                .map_err(|e| match e {})
                .boxed_unsync(),
        )
        .unwrap()
    }

    #[test]
    fn token_format_preview_and_uniqueness() {
        let t1 = generate_token().unwrap();
        let t2 = generate_token().unwrap();
        assert_ne!(t1.as_str(), t2.as_str());
        assert!(t1.starts_with("thmcp_"), "{:?}", t1.as_str());
        assert_eq!(t1.len(), 6 + 64);
        assert!(
            t1[6..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "must be lowercase hex"
        );
        let p = token_preview(&t1);
        assert_eq!(p, format!("{}\u{2026}", &t1[..10]));
        assert_eq!(p.chars().count(), 11);
    }

    #[tokio::test]
    async fn edge_handler_auth_origin_path_and_rate_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (cat, vault) = test_catalog(dir.path()).await;
        let tok = generate_token().unwrap();
        vault
            .set_local_secret(EDGE_TOKEN_SECRET, tok.as_bytes())
            .await
            .unwrap();
        vault.remember_external(EDGE_TOKEN_PLACEHOLDER, &tok);
        assert_eq!(
            vault.redact(&format!("leaked {}", tok.as_str())),
            format!("leaked {EDGE_TOKEN_PLACEHOLDER}")
        );

        let cancel = CancellationToken::new();
        let h = EdgeMcpHandler::with_active_for_test(
            "mcp.sky.tun.zip",
            tok.clone(),
            cat,
            cancel.clone(),
        );
        let visitor: SocketAddr = "203.0.113.10:40000".parse().unwrap();
        let t0 = Instant::now();

        // Wrong path -> 404 (even without auth).
        let r = h
            .handle_at(
                req_with(Method::POST, "/other", "mcp.sky.tun.zip", None, None, b"{}"),
                visitor,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);

        // Root path -> 404.
        let r = h
            .handle_at(
                req_with(Method::GET, "/", "mcp.sky.tun.zip", None, None, b""),
                visitor,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);

        // Origin header -> 403 even with a valid bearer token.
        let valid_auth = format!("Bearer {}", tok.as_str());
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip",
                    Some(&valid_auth),
                    Some("https://evil.example"),
                    b"{}",
                ),
                visitor,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // Missing auth -> 401 with WWW-Authenticate header.
        let r = h
            .handle_at(
                req_with(Method::POST, "/mcp", "mcp.sky.tun.zip", None, None, b"{}"),
                visitor,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            r.headers()
                .get(header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer realm=\"theuth\"")
        );

        // Wrong token (same length, differs in last char) -> 401.
        let mut wrong = tok.as_str().to_owned();
        let last = wrong.pop().unwrap();
        wrong.push(if last == '0' { '1' } else { '0' });
        let wrong_auth = format!("Bearer {wrong}");
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip",
                    Some(&wrong_auth),
                    None,
                    b"{}",
                ),
                visitor,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

        // Already recorded 2 failures for `visitor`; 18 more reach 20 failures -> 21st is 429.
        for _ in 0..18 {
            let r = h
                .handle_at(
                    req_with(
                        Method::POST,
                        "/mcp",
                        "mcp.sky.tun.zip",
                        Some(&wrong_auth),
                        None,
                        b"{}",
                    ),
                    visitor,
                    t0,
                )
                .await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        // 21st request (even with valid token) -> 429.
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip",
                    Some(&valid_auth),
                    None,
                    b"{}",
                ),
                visitor,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);

        // After the 60s window expires, the IP is unblocked and valid auth reaches rmcp.
        let init_body = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip",
                    Some(&valid_auth),
                    None,
                    init_body,
                ),
                visitor,
                t0 + Duration::from_secs(61),
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);

        // Host with :443 is allowed; mismatched Host header is rejected with 403 by rmcp.
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip:443",
                    Some(&valid_auth),
                    None,
                    init_body,
                ),
                visitor,
                t0 + Duration::from_secs(61),
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "evil.example.com",
                    Some(&valid_auth),
                    None,
                    init_body,
                ),
                visitor,
                t0 + Duration::from_secs(61),
            )
            .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // IPv6 /64 grouping: 20 failures across distinct host bits in the same /64 trigger 429.
        let v6_prefix = "2001:db8:abcd:1234";
        for i in 1u16..=20 {
            let addr: SocketAddr = format!("[{v6_prefix}::{i:x}]:50000").parse().unwrap();
            let r = h
                .handle_at(
                    req_with(
                        Method::POST,
                        "/mcp",
                        "mcp.sky.tun.zip",
                        Some(&wrong_auth),
                        None,
                        b"{}",
                    ),
                    addr,
                    t0,
                )
                .await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        let same_64: SocketAddr = format!("[{v6_prefix}::ffff]:50000").parse().unwrap();
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip",
                    Some(&valid_auth),
                    None,
                    init_body,
                ),
                same_64,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);

        // Different IPv6 /64 is unaffected.
        let other_64: SocketAddr = "[2001:db8:abcd:5678::1]:50000".parse().unwrap();
        let r = h
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip",
                    Some(&valid_auth),
                    None,
                    init_body,
                ),
                other_64,
                t0,
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);

        // Replacing active cancels old CancellationToken; clearing cancels new one.
        let cancel2 = CancellationToken::new();
        let tok2 = generate_token().unwrap();
        let (cat2, _) = test_catalog(dir.path()).await;
        h.install_active(
            "test-share".into(),
            "mcp.sky.tun.zip".into(),
            tok2,
            cat2,
            cancel2.clone(),
        );
        assert!(cancel.is_cancelled());
        assert!(!cancel2.is_cancelled());
        h.clear_active();
        assert!(cancel2.is_cancelled());
    }

    #[test]
    fn wire_types_match_design_237_contract() {
        let status = McpEdgeStatus {
            state: McpEdgeState::Live,
            host: Some("mcp.sky.tun.zip".into()),
            url: Some("https://mcp.sky.tun.zip/mcp".into()),
            engine: Some("eng-1".into()),
            share_id: Some("sh-1".into()),
            expires_ms: Some(1_700_000_000_000),
            live_ms: Some(1_699_999_000_000),
            token_preview: Some("thmcp_a1b2\u{2026}".into()),
            last_call_ms: Some(1_699_999_500_000),
            sharing_enabled: true,
            edge_configured: true,
        };
        let v = serde_json::to_value(&status).unwrap();
        assert_eq!(v["state"], "live");
        assert_eq!(v["host"], "mcp.sky.tun.zip");
        assert_eq!(v["url"], "https://mcp.sky.tun.zip/mcp");
        assert_eq!(v["engine"], "eng-1");
        assert_eq!(v["share_id"], "sh-1");
        assert_eq!(v["expires_ms"], 1_700_000_000_000u64);
        assert_eq!(v["live_ms"], 1_699_999_000_000u64);
        assert_eq!(v["token_preview"], "thmcp_a1b2\u{2026}");
        assert_eq!(v["last_call_ms"], 1_699_999_500_000u64);
        assert_eq!(v["sharing_enabled"], true);
        assert_eq!(v["edge_configured"], true);
        assert_eq!(v.as_object().unwrap().len(), 11);

        for (st, s) in [
            (McpEdgeState::Off, "\"off\""),
            (McpEdgeState::Pending, "\"pending\""),
            (McpEdgeState::Live, "\"live\""),
            (McpEdgeState::Offline, "\"offline\""),
        ] {
            assert_eq!(serde_json::to_string(&st).unwrap(), s);
            assert_eq!(serde_json::from_str::<McpEdgeState>(s).unwrap(), st);
        }
    }

    #[test]
    fn limiter_existing_key_does_not_evict_at_capacity() {
        let mut limiter = FailureLimiter::default();
        let t0 = Instant::now();
        for i in 0..MAX_LIMITER_BUCKETS {
            let ip = IpAddr::V4(std::net::Ipv4Addr::new(
                10,
                0,
                ((i >> 8) & 0xff) as u8,
                (i & 0xff) as u8,
            ));
            limiter.record_failure(ip, t0 + Duration::from_millis(i as u64));
        }
        assert_eq!(limiter.buckets.len(), MAX_LIMITER_BUCKETS);

        let oldest = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 0));
        let existing = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1));
        assert!(limiter.buckets.contains_key(&IpKey::from_ip(oldest)));

        // Recording another failure for an already-tracked key must NOT evict the oldest bucket.
        limiter.record_failure(existing, t0 + Duration::from_secs(10));
        assert_eq!(limiter.buckets.len(), MAX_LIMITER_BUCKETS);
        assert!(limiter.buckets.contains_key(&IpKey::from_ip(oldest)));
        assert_eq!(limiter.buckets[&IpKey::from_ip(existing)].len(), 2);

        // Recording a failure for a brand-new key at capacity evicts the oldest bucket.
        let fresh = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 1));
        limiter.record_failure(fresh, t0 + Duration::from_secs(10));
        assert_eq!(limiter.buckets.len(), MAX_LIMITER_BUCKETS);
        assert!(!limiter.buckets.contains_key(&IpKey::from_ip(oldest)));
        assert!(limiter.buckets.contains_key(&IpKey::from_ip(fresh)));
    }

    struct PendingBody {
        polled: Arc<tokio::sync::Notify>,
    }

    impl hyper::body::Body for PendingBody {
        type Data = Bytes;
        type Error = Box<dyn std::error::Error + Send + Sync>;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
            self.polled.notify_one();
            std::task::Poll::Pending
        }
    }

    #[tokio::test]
    async fn cancelled_request_rejected_before_and_during_handle() {
        let dir = tempfile::tempdir().unwrap();
        let (cat, _) = test_catalog(dir.path()).await;
        let tok = generate_token().unwrap();
        let valid_auth = format!("Bearer {}", tok.as_str());
        let visitor: SocketAddr = "203.0.113.11:40000".parse().unwrap();
        let t0 = Instant::now();

        // 1. Pre-cancelled token is rejected immediately without reaching rmcp.
        let cancel1 = CancellationToken::new();
        let h1 = EdgeMcpHandler::with_active_for_test(
            "mcp.sky.tun.zip",
            tok.clone(),
            cat.clone(),
            cancel1.clone(),
        );
        cancel1.cancel();
        let init_body = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
        let resp = h1
            .handle_at(
                req_with(
                    Method::POST,
                    "/mcp",
                    "mcp.sky.tun.zip",
                    Some(&valid_auth),
                    None,
                    init_body,
                ),
                visitor,
                t0,
            )
            .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        // 2. An in-flight request inside `svc.handle` is aborted when `clear_active()` cancels it.
        let cancel2 = CancellationToken::new();
        let h2 = Arc::new(EdgeMcpHandler::with_active_for_test(
            "mcp.sky.tun.zip",
            tok,
            cat,
            cancel2,
        ));
        let polled = Arc::new(tokio::sync::Notify::new());
        let req = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header(header::HOST, "mcp.sky.tun.zip")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, &valid_auth)
            .body(
                PendingBody {
                    polled: polled.clone(),
                }
                .boxed_unsync(),
            )
            .unwrap();

        let h2_task = h2.clone();
        let task = tokio::spawn(async move { h2_task.handle_at(req, visitor, t0).await });
        polled.notified().await;
        h2.clear_active();
        let resp = task.await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn edge_config_enforces_origin_validation() {
        let dir = tempfile::tempdir().unwrap();
        let (cat, _) = test_catalog(dir.path()).await;
        let svc: Svc = StreamableHttpService::new(
            move || Ok(cat.clone()),
            Arc::new(LocalSessionManager::default()),
            edge_config("mcp.sky.tun.zip", CancellationToken::new()),
        );
        let init_body = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
        let resp = svc
            .handle(req_with(
                Method::POST,
                "/mcp",
                "mcp.sky.tun.zip",
                None,
                Some("https://evil.example"),
                init_body,
            ))
            .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn install_active_if_unchanged_rejects_stale_generation() {
        let dir = tempfile::tempdir().unwrap();
        let (cat, _) = test_catalog(dir.path()).await;
        let h = EdgeMcpHandler::new();
        let gen_before = h.generation.load(Ordering::SeqCst);
        h.clear_active();

        let stale_cancel = CancellationToken::new();
        let installed = h.install_active_if_unchanged(
            gen_before,
            "sh-1".into(),
            "mcp.sky.tun.zip".into(),
            generate_token().unwrap(),
            cat.clone(),
            stale_cancel.clone(),
        );
        assert!(!installed);
        assert!(stale_cancel.is_cancelled());
        assert!(h.active_token().is_none());

        let gen_current = h.generation.load(Ordering::SeqCst);
        let live_cancel = CancellationToken::new();
        let installed = h.install_active_if_unchanged(
            gen_current,
            "sh-1".into(),
            "mcp.sky.tun.zip".into(),
            generate_token().unwrap(),
            cat,
            live_cancel.clone(),
        );
        assert!(installed);
        assert!(!live_cancel.is_cancelled());
        assert!(h.active_token().is_some());
    }
}
