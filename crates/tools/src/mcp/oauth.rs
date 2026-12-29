//! Replicated vault-backed OAuth credential store for remote HTTP MCP servers
//! (design doc 05 §3.3, 67 §5.4).
//!
//! Each server's `rmcp` [`StoredCredentials`] JSON lives in the encrypted vault
//! under `oauth/mcp.<server>` (or a deterministic 64-byte hash for names over
//! 60 bytes) via [`crate::secrets::oauth_grants`]. Writes use the vault's
//! versioned CAS precondition (`set_if_version`), and only the hub engine
//! ([`::oauth::is_hub`]) may refresh, update, or clear runtime credentials.
//!
//! When no vault is installed (tests, slimmer plugin sets) or a server name
//! contains characters outside `[A-Za-z0-9_.-]`, storage falls back to a local
//! mode-0600 file `<data_dir>/oauth/mcp/<server>.json` ([`FileStore`]).

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use access_rules::Fence;
use futures::StreamExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, CredentialRefreshGuard, CredentialStore, OAuthAddressPolicy,
    OAuthHttpClient, OAuthHttpClientError, OAuthHttpClientFuture, OAuthHttpRedirectPolicy,
    OAuthHttpRequest, StoredCredentials,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::{Host, Url};

/// Proactive hub-side refresh margin: 5 minutes ahead of expiry (well before
/// `rmcp`'s 30 s `REFRESH_BUFFER_SECS` so refreshed tokens replicate before any
/// non-hub peer enters the refresh window).
pub(super) const PROACTIVE_REFRESH_MARGIN_SECS: u64 = 5 * 60;

/// Per-server mutexes serializing concurrent hub refreshes (default connection,
/// per-env overlay connections, proactive refresher).
static REFRESH_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// Server names we have already warned about falling back to [`FileStore`] due
/// to characters outside `[A-Za-z0-9_.-]`.
static WARNED_INVALID_NAMES: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn refresh_lock(server: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = REFRESH_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(
        map.entry(server.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

fn warn_invalid_name_once(server: &str) {
    let mut warned = WARNED_INVALID_NAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if warned.insert(server.to_owned()) {
        tracing::warn!(
            server = %server,
            "mcp oauth: server name has characters outside [A-Za-z0-9_.-]; falling back to local file store"
        );
    }
}

/// Vault grant namespace for `server` (stored under `oauth/<ns>`).
///
/// Returns `None` when `server` is empty or contains characters outside
/// `[A-Za-z0-9_.-]` (which vault `valid_name` rejects). Names up to 60 bytes
/// map to `mcp.<server>`; longer valid names map deterministically to a 64-byte
/// `mcp.<first-43>.<sha256_hex_16>` key.
pub(super) fn vault_ns(server: &str) -> Option<String> {
    if server.is_empty()
        || !server
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return None;
    }
    if server.len() <= 60 {
        Some(format!("mcp.{server}"))
    } else {
        let digest = hex::encode(Sha256::digest(server.as_bytes()));
        // All bytes are ASCII, so slicing at byte 43 is always a char boundary.
        // 4 ("mcp.") + 43 + 1 (".") + 16 = 64 bytes (vault valid_name max).
        Some(format!("mcp.{}.{}", &server[..43], &digest[..16]))
    }
}

/// Whether the credential store is used for an interactive user `/login` or
/// for runtime MCP connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StoreMode {
    /// Interactive `/login <server>`: any engine may save initial credentials
    /// (which replicate via the vault to the hub and all peers).
    Login,
    /// Runtime connection / proactive refresher: only the hub engine may
    /// refresh, update, or clear shared vault credentials.
    Runtime,
}

/// Vault-backed `rmcp` [`CredentialStore`] with local [`FileStore`] fallback.
pub(super) struct McpCredStore {
    server: String,
    fallback_path: PathBuf,
    mode: StoreMode,
}

impl McpCredStore {
    /// Store for an interactive `/login <server>` flow (writes allowed on any engine).
    pub(super) fn login(server: String, fallback_path: PathBuf) -> Self {
        Self {
            server,
            fallback_path,
            mode: StoreMode::Login,
        }
    }

    /// Store for runtime MCP connections and hub-side proactive refresh
    /// (refresh / save / clear gated to the hub engine).
    pub(super) fn runtime(server: String, fallback_path: PathBuf) -> Self {
        Self {
            server,
            fallback_path,
            mode: StoreMode::Runtime,
        }
    }

    fn file_store(&self) -> FileStore {
        FileStore::new(self.fallback_path.clone())
    }

    /// Resolve the vault backend and grant namespace, if vault storage applies.
    /// Logs once and returns `None` if `self.server` has invalid vault chars.
    fn vault_target(&self) -> Option<(Arc<dyn ::oauth::Grants>, String)> {
        let grants = crate::secrets::oauth_grants()?;
        match vault_ns(&self.server) {
            Some(ns) => Some((grants, ns)),
            None => {
                warn_invalid_name_once(&self.server);
                None
            }
        }
    }
}

/// One JSON file. Used as fallback when no vault is installed or when a server
/// name contains characters outside `[A-Za-z0-9_.-]`.
pub(super) struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub(super) fn new(path: PathBuf) -> FileStore {
        FileStore { path }
    }
}

fn store_err(e: impl std::fmt::Display) -> AuthError {
    AuthError::CredentialStoreError(e.to_string())
}

#[async_trait::async_trait]
impl CredentialStore for FileStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(store_err),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(store_err(e)),
        }
    }

    /// Write-then-rename, owner-only ([`platform::files::write_private`]).
    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(store_err)?;
        }
        let json = serde_json::to_string_pretty(&credentials).map_err(store_err)?;
        platform::files::write_private(&self.path, json.as_bytes()).map_err(store_err)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(store_err(e)),
            _ => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl CredentialStore for McpCredStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let Some((grants, ns)) = self.vault_target() else {
            return self.file_store().load().await;
        };
        if let Some(msg) = crate::secrets::sealed() {
            return Err(AuthError::CredentialStoreError(msg));
        }
        match grants.load(&ns) {
            Some((_, text)) => serde_json::from_str(&text).map(Some).map_err(store_err),
            None => Ok(None),
        }
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        if self.mode == StoreMode::Runtime && !::oauth::is_hub() {
            return Err(AuthError::CredentialStoreError(format!(
                "{}: token expiring; the hub engine refreshes it — retry shortly",
                self.server
            )));
        }
        let guard = refresh_lock(&self.server).lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        if self.mode == StoreMode::Runtime && !::oauth::is_hub() {
            return Err(AuthError::CredentialStoreError(format!(
                "{}: only the hub engine may update shared credentials",
                self.server
            )));
        }
        let Some((grants, ns)) = self.vault_target() else {
            return self.file_store().save(credentials).await;
        };
        if let Some(msg) = crate::secrets::sealed() {
            return Err(AuthError::CredentialStoreError(msg));
        }
        let json = serde_json::to_string_pretty(&credentials).map_err(store_err)?;
        // CAS retry loop matching `oauth::Store::save`: a racing writer moves the version once.
        for _ in 0..2 {
            let expected = grants.load(&ns).map(|(v, _)| v);
            if grants
                .store(&ns, &json, expected)
                .await
                .map_err(store_err)?
            {
                return Ok(());
            }
        }
        Err(AuthError::CredentialStoreError(format!(
            "{}: credentials changed twice while saving; retry",
            self.server
        )))
    }

    async fn clear(&self) -> Result<(), AuthError> {
        if self.mode == StoreMode::Runtime && !::oauth::is_hub() {
            return Err(AuthError::CredentialStoreError(format!(
                "{}: only the hub engine may clear shared credentials",
                self.server
            )));
        }
        let Some((grants, ns)) = self.vault_target() else {
            return self.file_store().clear().await;
        };
        if let Some(msg) = crate::secrets::sealed() {
            return Err(AuthError::CredentialStoreError(msg));
        }
        grants.remove(&ns).await.map_err(store_err)
    }
}

/// Whether stored OAuth credentials exist for `server` (in the vault or as a
/// legacy/fallback file in `auth_dir`).
pub(super) fn has_credentials(server: &str, auth_dir: &Path) -> bool {
    if let (Some(grants), Some(ns)) = (crate::secrets::oauth_grants(), vault_ns(server))
        && grants.load(&ns).is_some()
    {
        return true;
    }
    auth_dir.join(format!("{server}.json")).exists()
}

/// Remove stored OAuth credentials for `server` from both the vault (when
/// installed) and any legacy/fallback file in `auth_dir`. Used by `/logout`.
pub(super) async fn remove_credentials(server: &str, auth_dir: &Path) -> Result<(), String> {
    if let (Some(grants), Some(ns)) = (crate::secrets::oauth_grants(), vault_ns(server)) {
        if let Some(msg) = crate::secrets::sealed() {
            return Err(msg);
        }
        grants.remove(&ns).await?;
    }
    let path = auth_dir.join(format!("{server}.json"));
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove tokens: {e}")),
        _ => Ok(()),
    }
}

/// Import any existing `<auth_dir>/<server>.json` credential files into the
/// vault as `oauth/mcp.<server>` (when no vault row exists yet) and rename each
/// imported file to `<server>.json.migrated`. Mirrors `oauth::Store::migrate_files`.
///
/// Returns `true` when migration is complete (no vault errors occurred), `false`
/// when the vault is not yet installed, is sealed, or returned a write error so
/// the caller can retry later.
pub(super) async fn migrate_files(auth_dir: &Path) -> bool {
    if crate::secrets::sealed().is_some() {
        return false;
    }
    let Some(grants) = crate::secrets::oauth_grants() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(auth_dir) else {
        return true;
    };
    let mut all_ok = true;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(server) = path
            .file_name()
            .and_then(|f| f.to_str())
            .and_then(|f| f.strip_suffix(".json"))
        else {
            continue;
        };
        let Some(ns) = vault_ns(server) else {
            warn_invalid_name_once(server);
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if serde_json::from_str::<StoredCredentials>(&text).is_err() {
            continue;
        }
        let stored = match grants.load(&ns) {
            Some(_) => Ok(true),
            None => grants.store(&ns, &text, None).await,
        };
        match stored {
            Ok(_) => {
                let mut moved = path.as_os_str().to_owned();
                moved.push(".migrated");
                if let Err(e) = std::fs::rename(&path, &moved) {
                    tracing::warn!("{}: rename after migration: {e}", path.display());
                } else {
                    tracing::info!("mcp oauth: {server} grant moved into the vault (oauth/{ns})");
                }
            }
            Err(e) => {
                tracing::warn!("mcp oauth: migrating {server}: {e}");
                all_ok = false;
            }
        }
    }
    all_ok
}

/// Minimal view of `StoredCredentials` JSON for checking proactive refresh eligibility
/// without adding a direct `oauth2` crate dependency to `tools`.
#[derive(Deserialize)]
struct StoredProbe {
    #[serde(default)]
    token_received_at: Option<u64>,
    #[serde(default)]
    token_response: Option<TokenProbe>,
}

#[derive(Deserialize)]
struct TokenProbe {
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Returns `Some(version)` when `server` has stored credentials with a refresh
/// token whose access token has fewer than `margin_secs` remaining.
/// `version` is the vault row version (`0` for file fallback) so callers can
/// reset error backoff when a fresh login lands.
pub(super) fn due_for_refresh(server: &str, auth_dir: &Path, margin_secs: u64) -> Option<u32> {
    if crate::secrets::sealed().is_some() {
        return None;
    }
    let (version, text) = match (crate::secrets::oauth_grants(), vault_ns(server)) {
        (Some(grants), Some(ns)) => grants.load(&ns)?,
        _ => (
            0,
            std::fs::read_to_string(auth_dir.join(format!("{server}.json"))).ok()?,
        ),
    };
    let probe: StoredProbe = serde_json::from_str(&text).ok()?;
    let tok = probe.token_response?;
    let rt = tok.refresh_token.as_deref()?;
    if rt.is_empty() {
        return None;
    }
    let expires_in = tok.expires_in?;
    let received_at = probe.token_received_at?;
    let elapsed = now_epoch_secs().saturating_sub(received_at);
    let remaining = expires_in.saturating_sub(elapsed);
    (remaining < margin_secs).then_some(version)
}

/// Timeout for outbound MCP OAuth HTTP operations (matches `rmcp`'s default).
const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound on an OAuth HTTP response body (matches `rmcp`'s 1 MiB cap).
const MAX_OAUTH_RESPONSE_BODY_BYTES: usize = 1024 * 1024;
/// Maximum redirects followed for `OAuthHttpRedirectPolicy::Follow` operations.
const MAX_OAUTH_REDIRECTS: usize = 10;

/// Proxy env vars whose hosts are exempted from DNS filtering, matching `rmcp`.
const PROXY_ENV_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Cloud metadata and cluster-API hostnames refused on every MCP OAuth request,
/// even when `web.allow_private_network` is `true`.
const CLOUD_METADATA_HOSTS: &[&str] = &[
    "metadata",
    "metadata.google.internal",
    "metadata.azure.internal",
    "kubernetes.default",
    "kubernetes.default.svc",
    "kubernetes.default.svc.cluster.local",
];

fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Whether `host` is a cloud metadata or cluster-API alias that must always be refused.
pub(super) fn is_cloud_metadata_host(host: &str) -> bool {
    let h = normalize_host(host);
    CLOUD_METADATA_HOSTS.contains(&h.as_str())
}

fn is_cloud_metadata_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_link_local() // 169.254.0.0/16: AWS, GCP, Azure IMDS, EKS Pod Identity, etc.
        || matches!(
            o,
            [100, 100, 100, 200] // Alibaba Cloud IMDS (inside CGNAT 100.64.0.0/10)
                | [192, 0, 0, 192] // Oracle Cloud IMDS
                | [168, 63, 129, 16] // Azure WireServer
        )
}

fn is_cloud_metadata_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_cloud_metadata_ipv4(v4);
    }
    let seg = ip.segments();
    // Deprecated IPv4-compatible `::x.x.x.x` (excluding `::` and `::1`).
    if seg[..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() && !ip.is_unspecified() {
        return is_cloud_metadata_ipv4(Ipv4Addr::from(
            (u32::from(seg[6]) << 16) | u32::from(seg[7]),
        ));
    }
    // NAT64 well-known `64:ff9b::/96` and IPv4-translated `::ffff:0:0/96`.
    if seg[..6] == [0x64, 0xff9b, 0, 0, 0, 0] || seg[..6] == [0, 0, 0, 0, 0xffff, 0] {
        return is_cloud_metadata_ipv4(Ipv4Addr::from(
            (u32::from(seg[6]) << 16) | u32::from(seg[7]),
        ));
    }
    // 6to4 `2002::/16` embeds an IPv4 address in segments 1..3.
    if seg[0] == 0x2002 {
        return is_cloud_metadata_ipv4(Ipv4Addr::from(
            (u32::from(seg[1]) << 16) | u32::from(seg[2]),
        ));
    }
    (seg[0] == 0xfd00 && seg[1] == 0x0ec2) // AWS EC2 IPv6 IMDS `fd00:ec2::/32` (incl. `fd00:ec2::254`)
        || (seg[0] & 0xffc0) == 0xfe80 // IPv6 link-local `fe80::/10`
}

/// Whether `ip` is a cloud metadata or link-local endpoint that must be refused
/// even when private networks are allowed.
///
/// `rmcp`'s [`OAuthAddressPolicy::allowing_private_addresses`] classifies IPv6 ULA
/// (`fc00::/7`) and CGNAT (`100.64.0.0/10`) as private — which would admit AWS IPv6
/// IMDS (`fd00:ec2::254`) and Alibaba IMDS (`100.100.100.200`) — and classifies
/// Oracle IMDS (`192.0.0.192`) and Azure WireServer (`168.63.129.16`) as public.
/// This guard refuses all of them unconditionally.
pub(super) fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_cloud_metadata_ipv4(v4),
        IpAddr::V6(v6) => is_cloud_metadata_ipv6(v6),
    }
}

/// Combined address policy for MCP OAuth HTTP operations: `rmcp`'s
/// [`OAuthAddressPolicy`] (with private ranges opted in when `allow_private` is
/// `true`) layered with theuth's unconditional cloud metadata guard.
#[derive(Clone, Copy, Debug)]
pub(super) struct McpOAuthPolicy {
    inner: OAuthAddressPolicy,
    allow_private: bool,
}

impl McpOAuthPolicy {
    pub(super) fn new(base_url: &Url, allow_private: bool) -> Self {
        let base = OAuthAddressPolicy::new(base_url);
        let inner = if allow_private {
            base.allowing_private_addresses()
        } else {
            base
        };
        Self {
            inner,
            allow_private,
        }
    }

    #[cfg(test)]
    pub(super) fn allows_private(&self) -> bool {
        self.allow_private
    }

    /// Check a request or redirect target URL before connecting.
    ///
    /// Cloud metadata hostnames and IP literals are always rejected, even if the
    /// configured `base_url` itself named one. Otherwise delegates to `rmcp`'s
    /// [`OAuthAddressPolicy::allows_url`].
    pub(super) fn allows_url(&self, url: &Url) -> bool {
        let Some(host) = url.host() else {
            return false;
        };
        match host {
            Host::Domain(domain) if is_cloud_metadata_host(domain) => return false,
            Host::Ipv4(v4) if is_cloud_metadata_ipv4(v4) => return false,
            Host::Ipv6(v6) if is_cloud_metadata_ipv6(v6) => return false,
            _ => {}
        }
        self.inner.allows_url(url)
    }

    /// Check a resolved DNS address.
    pub(super) fn allows_resolved_ip(&self, ip: IpAddr) -> bool {
        !is_cloud_metadata_ip(ip) && self.inner.allows_resolved_ip(ip)
    }
}

#[derive(Debug, thiserror::Error)]
enum McpOAuthHttpError {
    #[error("MCP OAuth HTTP response body exceeds {0} bytes")]
    ResponseBodyTooLarge(usize),
    #[error("MCP OAuth request exceeded {0} redirects")]
    TooManyRedirects(usize),
    #[error("MCP OAuth request to `{0}` rejected: address not allowed for this resource")]
    DisallowedAddress(Url),
    #[error("MCP OAuth request to `{0}` rejected by environment guard: {1}")]
    GuardDenied(Url, String),
}

struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| {
                    Box::new(std::io::Error::other(format!(
                        "DNS resolve failed for `{host}`: {e}"
                    ))) as Box<dyn std::error::Error + Send + Sync>
                })?
                .collect();
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

#[derive(Clone)]
struct McpOAuthResolver {
    policy: McpOAuthPolicy,
    unfiltered_hosts: Arc<[String]>,
    lookup: Arc<dyn Resolve>,
    overlay: Option<Arc<crate::spawn_wrap::SessionOverlay>>,
}

impl McpOAuthResolver {
    fn new(
        policy: McpOAuthPolicy,
        lookup: Arc<dyn Resolve>,
        overlay: Option<Arc<crate::spawn_wrap::SessionOverlay>>,
    ) -> Self {
        Self {
            policy,
            unfiltered_hosts: Arc::new([]),
            lookup,
            overlay,
        }
    }

    fn with_proxy_hosts(mut self, proxies: impl IntoIterator<Item = String>) -> Self {
        let proxy_hosts = proxies.into_iter().filter_map(|proxy| {
            let proxy = if proxy.contains("://") {
                proxy
            } else {
                format!("http://{proxy}")
            };
            Url::parse(&proxy).ok()?.host_str().map(normalize_host)
        });
        self.unfiltered_hosts = self
            .unfiltered_hosts
            .iter()
            .cloned()
            .chain(proxy_hosts)
            .collect();
        self
    }
}

impl Resolve for McpOAuthResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let this = self.clone();
        Box::pin(async move {
            let host = normalize_host(name.as_str());
            if is_cloud_metadata_host(&host) {
                tracing::warn!("rejecting cloud metadata host `{host}` for MCP OAuth requests");
                return Err(format!(
                    "cloud metadata host `{host}` is not allowed for MCP OAuth requests"
                )
                .into());
            }
            let resolved: Vec<SocketAddr> = this.lookup.resolve(name).await?.collect();
            if this.unfiltered_hosts.contains(&host) {
                let safe: Vec<SocketAddr> = resolved
                    .into_iter()
                    .filter(|addr| !is_cloud_metadata_ip(addr.ip()))
                    .collect();
                if safe.is_empty() {
                    tracing::warn!(
                        "rejecting every resolved address of proxy host `{host}` for MCP OAuth requests"
                    );
                    return Err(format!(
                        "no address of proxy host `{host}` is allowed for MCP OAuth requests"
                    )
                    .into());
                }
                return Ok(Box::new(safe.into_iter()) as Addrs);
            }

            let allowed: Vec<SocketAddr> = resolved
                .into_iter()
                .filter(|addr| this.policy.allows_resolved_ip(addr.ip()))
                .collect();
            if allowed.is_empty() {
                tracing::warn!(
                    allow_private = this.policy.allow_private,
                    "rejecting every resolved address of `{host}` for MCP OAuth requests"
                );
                return Err(format!(
                    "no address of `{host}` is allowed for MCP OAuth requests from this resource"
                )
                .into());
            }
            if let Some(overlay) = &this.overlay {
                let ips: Vec<IpAddr> = allowed.iter().map(SocketAddr::ip).collect();
                if let Err(msg) =
                    crate::guard_gate::check_resolved_ips_for_overlay(overlay, &host, None, &ips)
                {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        msg,
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

/// [`OAuthHttpClient`] used by every theuth MCP [`AuthorizationManager`] path
/// (login discovery, dynamic client registration, code exchange, runtime refresh,
/// and hub-side proactive refresh).
///
/// Honors `OAuthHttpRedirectPolicy::Stop` vs `Follow`, filters DNS answers and
/// IP literals through [`McpOAuthPolicy`], unconditionally refuses cloud metadata
/// endpoints, and layers session guard-fence checks when connecting under a
/// guarded environment overlay.
pub(super) struct McpOAuthHttpClient {
    follow_redirects: reqwest::Client,
    stop_redirects: reqwest::Client,
    policy: McpOAuthPolicy,
    overlay: Option<Arc<crate::spawn_wrap::SessionOverlay>>,
}

impl McpOAuthHttpClient {
    fn build(
        policy: McpOAuthPolicy,
        resolver: McpOAuthResolver,
        overlay: Option<Arc<crate::spawn_wrap::SessionOverlay>>,
        proxy_url: Option<&str>,
    ) -> Result<Self, AuthError> {
        let resolver = Arc::new(resolver);
        let build_client = |redirect: reqwest::redirect::Policy| {
            let mut builder = reqwest::Client::builder()
                .timeout(OAUTH_HTTP_TIMEOUT)
                .redirect(redirect);
            if let Some(proxy_url) = proxy_url {
                let proxy = reqwest::Proxy::all(proxy_url)
                    .map_err(|e| AuthError::InternalError(e.to_string()))?;
                builder = builder.proxy(proxy);
            } else {
                builder = builder.dns_resolver(Arc::clone(&resolver));
            }
            builder
                .build()
                .map_err(|e| AuthError::InternalError(e.to_string()))
        };

        let ov_redirect = overlay.clone();
        let follow = reqwest::redirect::Policy::custom(move |attempt| {
            if !policy.allows_url(attempt.url()) {
                let err = McpOAuthHttpError::DisallowedAddress(attempt.url().clone());
                tracing::warn!("{err}");
                attempt.error(err)
            } else if let Some(ov) = &ov_redirect
                && let Err(msg) =
                    crate::guard_gate::check_url_for_overlay(ov, attempt.url().as_str())
            {
                let err = McpOAuthHttpError::GuardDenied(attempt.url().clone(), msg);
                tracing::warn!("{err}");
                attempt.error(err)
            } else if attempt.previous().len() >= MAX_OAUTH_REDIRECTS {
                attempt.error(McpOAuthHttpError::TooManyRedirects(MAX_OAUTH_REDIRECTS))
            } else {
                attempt.follow()
            }
        });

        Ok(Self {
            follow_redirects: build_client(follow)?,
            stop_redirects: build_client(reqwest::redirect::Policy::none())?,
            policy,
            overlay,
        })
    }

    pub(super) fn new(
        base_url: &Url,
        allow_private: bool,
        overlay: Option<(runtime::SessionId, &crate::spawn_wrap::SessionOverlay)>,
    ) -> Result<Self, AuthError> {
        let policy = McpOAuthPolicy::new(base_url, allow_private);
        let (active_overlay, proxy_url) = match overlay {
            Some((session, ov))
                if ov.guarded && crate::guard_gate::effective_fence(ov) != Fence::Open =>
            {
                let proxy = crate::spawn_wrap::spawn_wrap().and_then(|w| w.proxy_url(session));
                (Some(Arc::new(ov.clone())), proxy)
            }
            _ => (None, None),
        };
        let resolver =
            McpOAuthResolver::new(policy, Arc::new(SystemResolver), active_overlay.clone())
                .with_proxy_hosts(
                    PROXY_ENV_VARS
                        .iter()
                        .filter_map(|var| std::env::var(var).ok()),
                );
        Self::build(policy, resolver, active_overlay, proxy_url.as_deref())
    }

    #[cfg(test)]
    fn with_lookup(
        base_url: &Url,
        allow_private: bool,
        lookup: Arc<dyn Resolve>,
    ) -> Result<Self, AuthError> {
        let policy = McpOAuthPolicy::new(base_url, allow_private);
        let resolver = McpOAuthResolver::new(policy, lookup, None);
        Self::build(policy, resolver, None, None)
    }
}

impl McpOAuthHttpClient {
    async fn execute_http(
        &self,
        request: http::Request<Vec<u8>>,
        redirect_policy: OAuthHttpRedirectPolicy,
        timeout: Option<Duration>,
    ) -> Result<http::Response<Vec<u8>>, OAuthHttpClientError> {
        let client = match redirect_policy {
            OAuthHttpRedirectPolicy::Follow => &self.follow_redirects,
            OAuthHttpRedirectPolicy::Stop => &self.stop_redirects,
            _ => &self.stop_redirects,
        };
        let mut request =
            reqwest::Request::try_from(request).map_err(|e| Box::new(e) as OAuthHttpClientError)?;
        if let Some(timeout) = timeout {
            *request.timeout_mut() = Some(timeout);
        }
        if !self.policy.allows_url(request.url()) {
            let err = McpOAuthHttpError::DisallowedAddress(request.url().clone());
            tracing::warn!("{err}");
            return Err(Box::new(err) as OAuthHttpClientError);
        }
        if let Some(overlay) = &self.overlay
            && let Err(msg) =
                crate::guard_gate::check_url_for_overlay(overlay, request.url().as_str())
        {
            let err = McpOAuthHttpError::GuardDenied(request.url().clone(), msg);
            tracing::warn!("{err}");
            return Err(Box::new(err) as OAuthHttpClientError);
        }
        let response = client
            .execute(request)
            .await
            .map_err(|e| Box::new(e) as OAuthHttpClientError)?;

        let mut builder = http::Response::builder()
            .status(response.status())
            .version(response.version());
        for (name, value) in response.headers() {
            builder = builder.header(name, value);
        }
        let mut body = Vec::new();
        let mut body_stream = response.bytes_stream();
        while let Some(chunk) = body_stream.next().await {
            let chunk = chunk.map_err(|e| Box::new(e) as OAuthHttpClientError)?;
            if chunk.len() > MAX_OAUTH_RESPONSE_BODY_BYTES - body.len() {
                return Err(Box::new(McpOAuthHttpError::ResponseBodyTooLarge(
                    MAX_OAUTH_RESPONSE_BODY_BYTES,
                )) as OAuthHttpClientError);
            }
            body.extend_from_slice(&chunk);
        }
        builder
            .body(body)
            .map_err(|e| Box::new(e) as OAuthHttpClientError)
    }
}

impl OAuthHttpClient for McpOAuthHttpClient {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let OAuthHttpRequest {
                request,
                redirect_policy,
                timeout,
                ..
            } = request;
            self.execute_http(request, redirect_policy, timeout).await
        })
    }
}

/// Build an `rmcp` [`AuthorizationManager`] for `base_url` whose OAuth HTTP client
/// enforces `allow_private` (from `web.allow_private_network` / per-server override),
/// unconditionally blocks cloud metadata endpoints, preserves loopback access for
/// loopback servers, and applies any guarded session overlay.
pub(super) async fn authorization_manager(
    base_url: &str,
    allow_private: bool,
    overlay: Option<(runtime::SessionId, &crate::spawn_wrap::SessionOverlay)>,
) -> Result<AuthorizationManager, AuthError> {
    let parsed = Url::parse(base_url).map_err(|e| {
        AuthError::AuthorizationFailed(format!("invalid MCP server URL `{base_url}`: {e}"))
    })?;
    let client = McpOAuthHttpClient::new(&parsed, allow_private, overlay)?;
    if !client.policy.allows_url(&parsed) {
        return Err(AuthError::AuthorizationFailed(format!(
            "MCP OAuth base URL `{parsed}` is not allowed"
        )));
    }
    AuthorizationManager::new_with_oauth_http_client(parsed, Arc::new(client)).await
}

#[cfg(test)]
pub(crate) mod tests {
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rmcp::transport::auth::{AuthorizationManager, AuthorizationMetadata};

    use super::*;

    /// In-memory `oauth::Grants` implementation with versioned CAS semantics.
    #[derive(Default)]
    pub(crate) struct MemGrants {
        rows: Mutex<HashMap<String, (u32, String)>>,
    }

    impl MemGrants {
        pub(crate) fn version(&self, ns: &str) -> Option<u32> {
            self.rows.lock().unwrap().get(ns).map(|(v, _)| *v)
        }

        /// The stored grant JSON of `ns` (empty when none).
        pub(crate) fn load_json(&self, ns: &str) -> String {
            self.rows
                .lock()
                .unwrap()
                .get(ns)
                .map(|(_, j)| j.clone())
                .unwrap_or_default()
        }
    }

    #[async_trait::async_trait]
    impl ::oauth::Grants for MemGrants {
        fn load(&self, ns: &str) -> Option<(u32, String)> {
            self.rows.lock().unwrap().get(ns).cloned()
        }

        async fn store(&self, ns: &str, json: &str, expected: Option<u32>) -> Result<bool, String> {
            let mut rows = self.rows.lock().unwrap();
            let current = rows.get(ns).map(|(v, _)| *v);
            if current != expected {
                return Ok(false);
            }
            let next = current.unwrap_or(0) + 1;
            rows.insert(ns.to_owned(), (next, json.to_owned()));
            Ok(true)
        }

        async fn remove(&self, ns: &str) -> Result<(), String> {
            self.rows.lock().unwrap().remove(ns);
            Ok(())
        }
    }

    struct SealedSecrets(String);

    impl crate::secrets::Secrets for SealedSecrets {
        fn expand(&self, _args: &mut serde_json::Value) -> Result<usize, String> {
            Err(self.0.clone())
        }

        fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
            Cow::Borrowed(text)
        }

        fn redact_value(&self, _v: &mut serde_json::Value) {}

        fn sealed(&self) -> Option<String> {
            Some(self.0.clone())
        }
    }

    fn sample_creds(
        client_id: &str,
        access: &str,
        refresh: Option<&str>,
        expires_in: Option<u64>,
        received_at: Option<u64>,
    ) -> StoredCredentials {
        let mut token = serde_json::json!({
            "access_token": access,
            "token_type": "Bearer",
        });
        if let Some(rt) = refresh {
            token["refresh_token"] = serde_json::json!(rt);
        }
        if let Some(exp) = expires_in {
            token["expires_in"] = serde_json::json!(exp);
        }
        serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "token_response": token,
            "granted_scopes": ["read"],
            "token_received_at": received_at,
            "issuer": "https://auth.example.com",
        }))
        .expect("valid StoredCredentials JSON")
    }

    #[tokio::test]
    async fn vault_store_load_save_clear_round_trip() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("linear.json");

        let login = McpCredStore::login("linear".into(), path.clone());
        let runtime = McpCredStore::runtime("linear".into(), path.clone());

        assert!(runtime.load().await.unwrap().is_none());
        assert!(!has_credentials("linear", dir.path()));

        let creds = sample_creds(
            "cid-1",
            "tok-1",
            Some("ref-1"),
            Some(3600),
            Some(now_epoch_secs()),
        );
        login.save(creds).await.unwrap();
        assert_eq!(grants.version("mcp.linear"), Some(1));
        assert!(!path.exists(), "vault store must not write local file");
        assert!(has_credentials("linear", dir.path()));

        let loaded = runtime.load().await.unwrap().expect("loaded from vault");
        assert_eq!(loaded.client_id, "cid-1");

        // Hub runtime store can update via CAS and bump version 1 -> 2.
        let creds2 = sample_creds(
            "cid-1",
            "tok-2",
            Some("ref-2"),
            Some(3600),
            Some(now_epoch_secs()),
        );
        runtime.save(creds2).await.unwrap();
        assert_eq!(grants.version("mcp.linear"), Some(2));

        // Hub runtime store can clear.
        runtime.clear().await.unwrap();
        assert!(runtime.load().await.unwrap().is_none());
        assert!(!has_credentials("linear", dir.path()));
    }

    #[tokio::test]
    async fn non_hub_runtime_store_suppresses_refresh_before_http_and_fails_softly() {
        let grants = Arc::new(MemGrants::default());
        let mut grants_guard = crate::secrets::test_grants_override(grants.clone());
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");

        // Seed an expired grant (received 2 hours ago, expires_in 60 s) with a refresh token.
        let expired = sample_creds(
            "client-1",
            "expired-access-token",
            Some("rotating-refresh-token"),
            Some(60),
            Some(now_epoch_secs().saturating_sub(7200)),
        );
        McpCredStore::login("remote".into(), path.clone())
            .save(expired)
            .await
            .unwrap();

        // Bind a real loopback listener to prove ZERO HTTP refresh requests are sent.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let probe = tokio::spawn(async move {
            while let Ok((_sock, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        grants_guard.set_hub(false);
        let mut manager = AuthorizationManager::new(format!("http://{addr}/mcp"))
            .await
            .unwrap();
        let meta: AuthorizationMetadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": format!("http://{addr}/authorize"),
            "token_endpoint": format!("http://{addr}/token"),
            "issuer": "https://auth.example.com",
        }))
        .unwrap();
        manager.set_metadata(meta);
        manager.set_credential_store(McpCredStore::runtime("remote".into(), path));
        assert!(manager.initialize_from_store().await.unwrap());

        let err = manager.get_access_token().await.unwrap_err();
        probe.abort();

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "non-hub must never contact the token endpoint"
        );
        match err {
            AuthError::CredentialStoreError(msg) => {
                assert!(
                    msg.contains("hub"),
                    "expected hub-refresh message, got: {msg}"
                );
            }
            other => panic!("expected soft CredentialStoreError, got {other:?}"),
        }
        // Grant must remain intact in the vault.
        assert_eq!(grants.version("mcp.remote"), Some(1));
    }

    #[tokio::test]
    async fn non_hub_login_store_allows_save_while_runtime_refuses_save_and_clear() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(false);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("linear.json");

        let login = McpCredStore::login("linear".into(), path.clone());
        let runtime = McpCredStore::runtime("linear".into(), path);

        let creds = sample_creds(
            "cid-1",
            "tok-1",
            Some("ref-1"),
            Some(3600),
            Some(now_epoch_secs()),
        );
        login
            .save(creds.clone())
            .await
            .expect("non-hub interactive login may save initial grant");
        assert_eq!(grants.version("mcp.linear"), Some(1));

        // Runtime save and clear are refused on non-hub.
        assert!(matches!(
            runtime.save(creds).await,
            Err(AuthError::CredentialStoreError(_))
        ));
        assert!(matches!(
            runtime.clear().await,
            Err(AuthError::CredentialStoreError(_))
        ));
        assert!(matches!(
            runtime.acquire_refresh_guard().await,
            Err(AuthError::CredentialStoreError(_))
        ));
        assert_eq!(
            grants.version("mcp.linear"),
            Some(1),
            "shared grant must remain untouched"
        );
    }

    #[tokio::test]
    async fn sealed_vault_returns_credential_store_error_not_none() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants).with_hub(true);
        let _sealed_guard = crate::secrets::test_override(Arc::new(SealedSecrets(
            "the vault is sealed on sky-cloud — unlock it".into(),
        )));
        let dir = tempfile::tempdir().unwrap();
        let runtime = McpCredStore::runtime("linear".into(), dir.path().join("linear.json"));

        match runtime.load().await {
            Err(AuthError::CredentialStoreError(msg)) => {
                assert!(msg.contains("sealed"), "got: {msg}");
            }
            other => panic!("expected CredentialStoreError while sealed, got: {other:?}"),
        }
        assert!(
            !migrate_files(dir.path()).await,
            "migration must defer while vault is sealed"
        );
    }

    #[tokio::test]
    async fn migration_imports_legacy_file_and_renames_to_migrated() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();

        let linear_path = dir.path().join("linear.json");
        let existing_path = dir.path().join("existing.json");
        let invalid_path = dir.path().join("bad name!.json");
        let already_migrated = dir.path().join("old.json.migrated");

        let linear_creds = sample_creds(
            "cid-linear",
            "tok-linear",
            Some("ref-linear"),
            Some(3600),
            Some(100),
        );
        let legacy_existing =
            sample_creds("cid-old", "tok-old", Some("ref-old"), Some(3600), Some(100));
        let vault_existing =
            sample_creds("cid-new", "tok-new", Some("ref-new"), Some(3600), Some(200));

        std::fs::write(
            &linear_path,
            serde_json::to_string_pretty(&linear_creds).unwrap(),
        )
        .unwrap();
        std::fs::write(
            &existing_path,
            serde_json::to_string_pretty(&legacy_existing).unwrap(),
        )
        .unwrap();
        std::fs::write(
            &invalid_path,
            serde_json::to_string_pretty(&linear_creds).unwrap(),
        )
        .unwrap();
        std::fs::write(&already_migrated, "{}").unwrap();

        // Pre-populate `existing` in the vault so migration must NOT overwrite it.
        McpCredStore::login("existing".into(), existing_path.clone())
            .save(vault_existing)
            .await
            .unwrap();

        assert!(migrate_files(dir.path()).await);

        // `linear.json` imported into `mcp.linear` and renamed to `linear.json.migrated`.
        assert!(!linear_path.exists());
        assert!(dir.path().join("linear.json.migrated").exists());
        let loaded = McpCredStore::runtime("linear".into(), linear_path)
            .load()
            .await
            .unwrap()
            .expect("migrated grant in vault");
        assert_eq!(loaded.client_id, "cid-linear");

        // `existing.json` renamed to `.migrated` without overwriting the newer vault row.
        assert!(!existing_path.exists());
        assert!(dir.path().join("existing.json.migrated").exists());
        let kept = McpCredStore::runtime("existing".into(), existing_path)
            .load()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.client_id, "cid-new");
        assert_eq!(grants.version("mcp.existing"), Some(1));

        // Invalid-name file is left untouched for the FileStore fallback.
        assert!(invalid_path.exists());
        assert!(!dir.path().join("bad name!.json.migrated").exists());
        assert!(already_migrated.exists());
    }

    #[tokio::test]
    async fn invalid_server_name_falls_back_to_file_store() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("my server!.json");

        assert!(vault_ns("my server!").is_none());
        assert!(vault_ns("foo/bar").is_none());
        assert!(vault_ns("").is_none());

        let store = McpCredStore::login("my server!".into(), path.clone());
        let creds = sample_creds("cid-fs", "tok-fs", None, None, None);
        store.save(creds).await.unwrap();

        assert!(
            path.exists(),
            "invalid vault name must fall back to FileStore"
        );
        assert!(grants.rows.lock().unwrap().is_empty());
        assert!(has_credentials("my server!", dir.path()));

        let loaded = McpCredStore::runtime("my server!".into(), path.clone())
            .load()
            .await
            .unwrap()
            .expect("loaded from fallback file");
        assert_eq!(loaded.client_id, "cid-fs");

        remove_credentials("my server!", dir.path()).await.unwrap();
        assert!(!path.exists());
        assert!(!has_credentials("my server!", dir.path()));
    }

    #[test]
    fn long_server_name_hashes_within_64_char_vault_limit() {
        assert_eq!(vault_ns("linear").as_deref(), Some("mcp.linear"));

        let sixty = "a".repeat(60);
        let ns60 = vault_ns(&sixty).unwrap();
        assert_eq!(ns60.len(), 64);
        assert_eq!(ns60, format!("mcp.{sixty}"));

        let long_a = format!("{}alpha", "x".repeat(60));
        let long_b = format!("{}bravo", "x".repeat(60));
        let ns_a = vault_ns(&long_a).unwrap();
        let ns_b = vault_ns(&long_b).unwrap();
        assert_eq!(ns_a.len(), 64);
        assert_eq!(ns_b.len(), 64);
        assert_ne!(ns_a, ns_b);
        assert!(ns_a.starts_with("mcp."));
        assert!(
            ns_a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        );
    }

    #[tokio::test]
    async fn due_for_refresh_checks_expiry_and_refresh_token() {
        let grants = Arc::new(MemGrants::default());
        let _grants_guard = crate::secrets::test_grants_override(grants).with_hub(true);
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let now = now_epoch_secs();

        // Expiring in 120s (< 300s margin) with refresh token -> due (version 1).
        McpCredStore::login("soon".into(), dir.path().join("soon.json"))
            .save(sample_creds("c", "a", Some("r"), Some(120), Some(now)))
            .await
            .unwrap();
        assert_eq!(
            due_for_refresh("soon", dir.path(), PROACTIVE_REFRESH_MARGIN_SECS),
            Some(1)
        );

        // Expiring in 3600s (> 300s margin) -> not due.
        McpCredStore::login("fresh".into(), dir.path().join("fresh.json"))
            .save(sample_creds("c", "a", Some("r"), Some(3600), Some(now)))
            .await
            .unwrap();
        assert_eq!(
            due_for_refresh("fresh", dir.path(), PROACTIVE_REFRESH_MARGIN_SECS),
            None
        );

        // Expiring in 10s without refresh token -> not due.
        McpCredStore::login("no_rt".into(), dir.path().join("no_rt.json"))
            .save(sample_creds("c", "a", None, Some(10), Some(now)))
            .await
            .unwrap();
        assert_eq!(
            due_for_refresh("no_rt", dir.path(), PROACTIVE_REFRESH_MARGIN_SECS),
            None
        );
    }

    #[tokio::test]
    async fn hub_runtime_store_refreshes_and_saves_new_token_to_vault() {
        use axum::{Json, Router, routing::post};

        let grants = Arc::new(MemGrants::default());
        let mut grants_guard = crate::secrets::test_grants_override(grants.clone());
        let _secrets = crate::secrets::test_secrets_read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");

        // Seed an expired grant with a refresh token.
        let expired = sample_creds(
            "client-1",
            "expired-access",
            Some("old-refresh"),
            Some(60),
            Some(now_epoch_secs().saturating_sub(7200)),
        );
        McpCredStore::login("remote".into(), path.clone())
            .save(expired)
            .await
            .unwrap();
        assert_eq!(grants.version("mcp.remote"), Some(1));

        // Fake OAuth token endpoint serving a rotated token pair.
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let app = Router::new().route(
            "/token",
            post(move || {
                let hits_srv = Arc::clone(&hits_srv);
                async move {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "access_token": "fresh-access-token",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "refresh_token": "rotated-refresh-token",
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        grants_guard.set_hub(true);
        let mut manager = AuthorizationManager::new(format!("http://{addr}/mcp"))
            .await
            .unwrap();
        // Use an unfiltered reqwest::Client so loopback HTTP is allowed (matching `connect()`).
        manager.with_client(reqwest::Client::new()).unwrap();
        let meta: AuthorizationMetadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": format!("http://{addr}/authorize"),
            "token_endpoint": format!("http://{addr}/token"),
            "issuer": "https://auth.example.com",
        }))
        .unwrap();
        manager.set_metadata(meta);
        manager.set_credential_store(McpCredStore::runtime("remote".into(), path.clone()));
        assert!(manager.initialize_from_store().await.unwrap());

        let token = manager.get_access_token().await.unwrap();
        srv.abort();

        assert_eq!(token, "fresh-access-token");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            grants.version("mcp.remote"),
            Some(2),
            "refreshed grant must be saved into the vault via CAS"
        );

        // A non-hub peer reading the replicated vault immediately sees the fresh token
        // without contacting the token endpoint.
        grants_guard.set_hub(false);
        let mut peer_mgr = AuthorizationManager::new(format!("http://{addr}/mcp"))
            .await
            .unwrap();
        peer_mgr.set_credential_store(McpCredStore::runtime("remote".into(), path));
        assert_eq!(
            peer_mgr.get_access_token().await.unwrap(),
            "fresh-access-token"
        );
    }

    #[derive(Default)]
    struct StaticLookup(Mutex<HashMap<String, Vec<IpAddr>>>);

    impl StaticLookup {
        fn with(entries: &[(&str, &[&str])]) -> Arc<Self> {
            let map = entries
                .iter()
                .map(|(host, ips)| {
                    let parsed = ips.iter().map(|ip| ip.parse().unwrap()).collect();
                    ((*host).to_owned(), parsed)
                })
                .collect();
            Arc::new(Self(Mutex::new(map)))
        }
    }

    impl Resolve for StaticLookup {
        fn resolve(&self, name: Name) -> Resolving {
            let ips = self
                .0
                .lock()
                .unwrap()
                .get(name.as_str())
                .cloned()
                .unwrap_or_default();
            let addrs: Vec<SocketAddr> = ips.into_iter().map(|ip| (ip, 0).into()).collect();
            Box::pin(async move { Ok(Box::new(addrs.into_iter()) as Addrs) })
        }
    }

    #[test]
    fn oauth_policy_toggles_private_addresses_keeps_loopback_and_blocks_cloud_metadata() {
        let base = Url::parse("https://observe.privatebase.io/api/default/mcp").unwrap();
        let allow = McpOAuthPolicy::new(&base, true);
        let deny = McpOAuthPolicy::new(&base, false);
        assert!(allow.allows_private());
        assert!(!deny.allows_private());

        // Public addresses are allowed either way.
        let public_ip: IpAddr = "93.184.216.34".parse().unwrap();
        assert!(allow.allows_resolved_ip(public_ip));
        assert!(deny.allows_resolved_ip(public_ip));

        // Private ranges (RFC 1918, CGNAT, IPv6 ULA) follow the setting.
        for ip in [
            "10.114.60.192",
            "192.168.1.10",
            "172.16.0.5",
            "100.64.0.1",
            "fd12:3456::1",
        ] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert!(allow.allows_resolved_ip(parsed), "{ip} should be allowed");
            assert!(!deny.allows_resolved_ip(parsed), "{ip} should be refused");
        }

        // Non-loopback base URL still refuses loopback even when private is allowed.
        for ip in ["127.0.0.1", "::1"] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert!(!allow.allows_resolved_ip(parsed), "{ip} must stay refused");
            assert!(!deny.allows_resolved_ip(parsed), "{ip} must stay refused");
        }

        // Cloud metadata endpoints (including AWS IPv6 fd00:ec2::254, Alibaba, Oracle,
        // Azure WireServer, link-local and embedded IPv4 spellings) are ALWAYS refused.
        for ip in [
            "169.254.169.254",
            "169.254.170.2",
            "fd00:ec2::254",
            "100.100.100.200",
            "192.0.0.192",
            "168.63.129.16",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "2002:a9fe:a9fe::",
            "::ffff:0:169.254.169.254",
            "fe80::1",
        ] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert!(
                !allow.allows_resolved_ip(parsed),
                "cloud metadata IP {ip} must be refused even when private is allowed"
            );
            assert!(!deny.allows_resolved_ip(parsed));
        }

        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://100.100.100.200/latest/meta-data/",
            "http://192.0.0.192/opc/v2/instance/",
            "http://168.63.129.16/metadata/instance",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://metadata/latest/meta-data/",
            "http://metadata.azure.internal/",
            "https://kubernetes.default.svc/api",
        ] {
            let parsed = Url::parse(url).unwrap();
            assert!(
                !allow.allows_url(&parsed),
                "cloud metadata URL {url} must be refused even when private is allowed"
            );
            assert!(!deny.allows_url(&parsed));
        }

        // Cloud metadata base URL itself is refused even when private is allowed.
        for imds_base in [
            "http://169.254.169.254/mcp",
            "http://[fd00:ec2::254]/mcp",
            "http://metadata.google.internal/mcp",
        ] {
            let parsed = Url::parse(imds_base).unwrap();
            assert!(!McpOAuthPolicy::new(&parsed, true).allows_url(&parsed));
        }

        // Loopback base URLs keep working regardless of `allow_private`.
        for lb in ["http://127.0.0.1:8080/mcp", "http://localhost:8080/mcp"] {
            let parsed = Url::parse(lb).unwrap();
            for allow_private in [false, true] {
                let policy = McpOAuthPolicy::new(&parsed, allow_private);
                assert!(policy.allows_url(&parsed));
                assert!(policy.allows_resolved_ip("127.0.0.1".parse().unwrap()));
                assert!(policy.allows_resolved_ip("::1".parse().unwrap()));
                assert!(!policy.allows_resolved_ip("169.254.169.254".parse().unwrap()));
                assert!(!policy.allows_resolved_ip("fd00:ec2::254".parse().unwrap()));
            }
        }
    }

    #[tokio::test]
    async fn oauth_resolver_filters_private_loopback_and_cloud_metadata_dns_answers() {
        let base = Url::parse("https://observe.privatebase.io/api/default/mcp").unwrap();
        let lookup = StaticLookup::with(&[
            ("observe.privatebase.io", &["10.114.60.192"]),
            ("public.example", &["93.184.216.34"]),
            ("imds-v4.test", &["169.254.169.254"]),
            ("imds-v6.test", &["fd00:ec2::254"]),
            ("imds-ali.test", &["100.100.100.200"]),
            ("loopback.test", &["127.0.0.1"]),
            (
                "mixed.test",
                &["169.254.169.254", "fd00:ec2::254", "10.114.60.192"],
            ),
        ]);

        async fn resolve_ips(
            resolver: &McpOAuthResolver,
            host: &str,
        ) -> Result<Vec<IpAddr>, String> {
            resolver
                .resolve(host.parse().unwrap())
                .await
                .map(|addrs| addrs.map(|a| a.ip()).collect::<Vec<_>>())
                .map_err(|e| e.to_string())
        }

        let allow_resolver =
            McpOAuthResolver::new(McpOAuthPolicy::new(&base, true), lookup.clone(), None);
        assert_eq!(
            resolve_ips(&allow_resolver, "observe.privatebase.io")
                .await
                .unwrap(),
            vec!["10.114.60.192".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(
            resolve_ips(&allow_resolver, "mixed.test").await.unwrap(),
            vec!["10.114.60.192".parse::<IpAddr>().unwrap()]
        );
        for blocked in [
            "imds-v4.test",
            "imds-v6.test",
            "imds-ali.test",
            "loopback.test",
            "metadata.google.internal",
        ] {
            assert!(
                resolve_ips(&allow_resolver, blocked).await.is_err(),
                "{blocked} must be rejected"
            );
        }

        let deny_resolver = McpOAuthResolver::new(McpOAuthPolicy::new(&base, false), lookup, None);
        assert!(
            resolve_ips(&deny_resolver, "observe.privatebase.io")
                .await
                .is_err()
        );
        assert!(resolve_ips(&deny_resolver, "mixed.test").await.is_err());
        assert_eq!(
            resolve_ips(&deny_resolver, "public.example").await.unwrap(),
            vec!["93.184.216.34".parse::<IpAddr>().unwrap()]
        );
    }

    #[tokio::test]
    async fn oauth_http_client_refuses_cloud_metadata_literals_and_redirects_even_when_private_allowed()
     {
        use axum::{Router, http::StatusCode, http::header, routing::get};

        let redirect_target_v6 = "http://[fd00:ec2::254]/latest/meta-data/";
        let redirect_target_v4 = "http://169.254.169.254/latest/meta-data/";
        let app = Router::new()
            .route(
                "/to-v6",
                get(move || async move {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, redirect_target_v6)],
                    )
                }),
            )
            .route(
                "/to-v4",
                get(move || async move {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, redirect_target_v4)],
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = Url::parse(&format!("http://{addr}/mcp")).unwrap();
        let client = McpOAuthHttpClient::new(&base, true, None).unwrap();

        let make_req = |url: &str| {
            http::Request::builder()
                .method("GET")
                .uri(url)
                .body(Vec::new())
                .unwrap()
        };

        for direct in [
            "http://169.254.169.254/token",
            "http://[fd00:ec2::254]/token",
            "http://100.100.100.200/token",
            "http://192.0.0.192/token",
            "http://168.63.129.16/token",
            "http://metadata.google.internal/token",
        ] {
            let err = client
                .execute_http(
                    make_req(direct),
                    OAuthHttpRedirectPolicy::Stop,
                    Some(Duration::from_secs(5)),
                )
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("address not allowed"),
                "expected disallowed address for {direct}, got: {err}"
            );
        }

        for path in ["/to-v6", "/to-v4"] {
            let url = format!("http://{addr}{path}");
            let err = client
                .execute_http(
                    make_req(&url),
                    OAuthHttpRedirectPolicy::Follow,
                    Some(Duration::from_secs(5)),
                )
                .await
                .unwrap_err();
            let mut chain = String::new();
            let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err.as_ref());
            while let Some(e) = cur {
                chain.push_str(&e.to_string());
                chain.push_str(" | ");
                cur = e.source();
            }
            assert!(
                chain.contains("address not allowed"),
                "expected disallowed redirect for {path}, got: {chain}"
            );
        }

        srv.abort();
    }

    #[tokio::test]
    async fn oauth_manager_private_policy_applies_to_discovery_dcr_token_exchange_and_refresh() {
        use axum::{
            Json, Router,
            body::Bytes,
            routing::{get, post},
        };
        use rmcp::transport::auth::{
            AuthorizationRequest, AuthorizationSession, InMemoryCredentialStore,
        };

        /// Test transport that enforces [`McpOAuthPolicy`] against a simulated
        /// private DNS answer (`10.114.60.192`) for `observe.privatebase.io` and
        /// forwards permitted requests to a local `127.0.0.1:<port>` test server.
        struct PrivateSimOAuthClient {
            policy: McpOAuthPolicy,
            simulated_ip: IpAddr,
            target_port: u16,
            http: reqwest::Client,
        }

        impl OAuthHttpClient for PrivateSimOAuthClient {
            fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
                let policy = self.policy;
                let simulated_ip = self.simulated_ip;
                let target_port = self.target_port;
                let http = self.http.clone();
                Box::pin(async move {
                    let req = reqwest::Request::try_from(request.request)
                        .map_err(|e| Box::new(e) as OAuthHttpClientError)?;
                    if !policy.allows_url(req.url()) || !policy.allows_resolved_ip(simulated_ip) {
                        return Err(
                            Box::new(McpOAuthHttpError::DisallowedAddress(req.url().clone()))
                                as OAuthHttpClientError,
                        );
                    }
                    let mut rewritten = req.url().clone();
                    rewritten.set_host(Some("127.0.0.1")).unwrap();
                    rewritten.set_port(Some(target_port)).unwrap();
                    let mut req = req;
                    *req.url_mut() = rewritten;
                    let resp = http
                        .execute(req)
                        .await
                        .map_err(|e| Box::new(e) as OAuthHttpClientError)?;
                    let mut builder = http::Response::builder()
                        .status(resp.status())
                        .version(resp.version());
                    for (k, v) in resp.headers() {
                        builder = builder.header(k, v);
                    }
                    let body = resp
                        .bytes()
                        .await
                        .map_err(|e| Box::new(e) as OAuthHttpClientError)?
                        .to_vec();
                    builder
                        .body(body)
                        .map_err(|e| Box::new(e) as OAuthHttpClientError)
                })
            }
        }

        let prm_hits = Arc::new(AtomicUsize::new(0));
        let as_hits = Arc::new(AtomicUsize::new(0));
        let reg_hits = Arc::new(AtomicUsize::new(0));
        let exchange_hits = Arc::new(AtomicUsize::new(0));
        let refresh_hits = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let spawn_idp = |origin: String| {
            let prm_hits = Arc::clone(&prm_hits);
            let as_hits = Arc::clone(&as_hits);
            let reg_hits = Arc::clone(&reg_hits);
            let exchange_hits = Arc::clone(&exchange_hits);
            let refresh_hits = Arc::clone(&refresh_hits);
            let prm_origin = origin.clone();
            let as_origin = origin;
            Router::new()
                .route(
                    "/.well-known/oauth-protected-resource",
                    get(move || {
                        let prm_hits = Arc::clone(&prm_hits);
                        let origin = prm_origin.clone();
                        async move {
                            prm_hits.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "resource": format!("{origin}/api/default/mcp"),
                                "authorization_servers": [origin],
                            }))
                        }
                    }),
                )
                .route(
                    "/.well-known/oauth-authorization-server",
                    get(move || {
                        let as_hits = Arc::clone(&as_hits);
                        let origin = as_origin.clone();
                        async move {
                            as_hits.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "issuer": origin,
                                "authorization_endpoint": format!("{origin}/authorize"),
                                "token_endpoint": format!("{origin}/token"),
                                "registration_endpoint": format!("{origin}/register"),
                                "response_types_supported": ["code"],
                                "grant_types_supported": ["authorization_code", "refresh_token"],
                                "code_challenge_methods_supported": ["S256"],
                            }))
                        }
                    }),
                )
                .route(
                    "/register",
                    post(move || {
                        let reg_hits = Arc::clone(&reg_hits);
                        async move {
                            reg_hits.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "client_id": "dcr-private-client",
                                "redirect_uris": ["http://127.0.0.1:8765/callback"],
                            }))
                        }
                    }),
                )
                .route(
                    "/token",
                    post(move |body: Bytes| {
                        let exchange_hits = Arc::clone(&exchange_hits);
                        let refresh_hits = Arc::clone(&refresh_hits);
                        async move {
                            let body_str = String::from_utf8_lossy(&body);
                            if body_str.contains("grant_type=refresh_token") {
                                refresh_hits.fetch_add(1, Ordering::SeqCst);
                                Json(serde_json::json!({
                                    "access_token": "refreshed-private-access",
                                    "token_type": "Bearer",
                                    "expires_in": 3600,
                                    "refresh_token": "rotated-private-refresh",
                                }))
                            } else {
                                exchange_hits.fetch_add(1, Ordering::SeqCst);
                                Json(serde_json::json!({
                                    "access_token": "initial-private-access",
                                    "token_type": "Bearer",
                                    "expires_in": 3600,
                                    "refresh_token": "initial-private-refresh",
                                }))
                            }
                        }
                    }),
                )
        };

        let private_origin = format!("http://observe.privatebase.io:{port}");
        let private_base = Url::parse(&format!("{private_origin}/api/default/mcp")).unwrap();
        let srv =
            tokio::spawn(axum::serve(listener, spawn_idp(private_origin.clone())).into_future());

        // 1. With `allow_private = false`, resolving `observe.privatebase.io` -> `10.114.60.192`
        //    blocks OAuth HTTP requests with zero hits to the server.
        let deny_lookup = StaticLookup::with(&[("observe.privatebase.io", &["10.114.60.192"])]);
        let deny_client =
            McpOAuthHttpClient::with_lookup(&private_base, false, deny_lookup).unwrap();
        let deny_req = http::Request::builder()
            .method("GET")
            .uri(format!(
                "{private_origin}/.well-known/oauth-protected-resource"
            ))
            .body(Vec::new())
            .unwrap();
        assert!(
            deny_client
                .execute_http(deny_req, OAuthHttpRedirectPolicy::Stop, None)
                .await
                .is_err(),
            "private IP resolution must be refused when allow_private is false"
        );
        assert_eq!(prm_hits.load(Ordering::SeqCst), 0);

        // Also verify `AuthorizationManager` using the deny policy rejects discovery / DCR / token.
        let deny_sim = Arc::new(PrivateSimOAuthClient {
            policy: McpOAuthPolicy::new(&private_base, false),
            simulated_ip: "10.114.60.192".parse().unwrap(),
            target_port: port,
            http: reqwest::Client::new(),
        });
        let deny_mgr =
            AuthorizationManager::new_with_oauth_http_client(private_base.clone(), deny_sim)
                .await
                .unwrap();
        let deny_err = deny_mgr.resolve_metadata().await;
        assert!(
            deny_err.is_err() || prm_hits.load(Ordering::SeqCst) == 0,
            "deny manager must not reach private server"
        );
        assert_eq!(prm_hits.load(Ordering::SeqCst), 0);
        assert_eq!(as_hits.load(Ordering::SeqCst), 0);

        // 2. With `allow_private = true`, all 4 OAuth paths succeed against the private host:
        //    discovery (PRM + AS) -> dynamic client registration -> code exchange -> token refresh.
        let allow_store = InMemoryCredentialStore::new();
        let allow_sim = Arc::new(PrivateSimOAuthClient {
            policy: McpOAuthPolicy::new(&private_base, true),
            simulated_ip: "10.114.60.192".parse().unwrap(),
            target_port: port,
            http: reqwest::Client::new(),
        });
        let mut allow_mgr = AuthorizationManager::new_with_oauth_http_client(
            private_base.clone(),
            Arc::clone(&allow_sim) as Arc<dyn OAuthHttpClient>,
        )
        .await
        .unwrap();
        allow_mgr.set_credential_store(allow_store.clone());
        let resolved = allow_mgr.resolve_metadata().await.unwrap();
        allow_mgr.set_metadata(resolved.metadata);
        let req =
            AuthorizationRequest::new("http://127.0.0.1:8765/callback").with_client_name("theuth");
        let session = AuthorizationSession::new(allow_mgr, req)
            .await
            .map_err(|(_, e)| e)
            .unwrap();
        let auth_url = Url::parse(session.get_authorization_url()).unwrap();
        let state = auth_url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.into_owned())
            .unwrap();
        let cb_url = format!("http://127.0.0.1:8765/callback?code=test-code&state={state}");
        session.handle_callback_url(&cb_url).await.unwrap();

        let mut refresh_mgr = AuthorizationManager::new_with_oauth_http_client(
            private_base.clone(),
            allow_sim as Arc<dyn OAuthHttpClient>,
        )
        .await
        .unwrap();
        refresh_mgr.set_credential_store(allow_store);
        assert!(refresh_mgr.initialize_from_store().await.unwrap());
        refresh_mgr.refresh_token().await.unwrap();
        assert_eq!(
            refresh_mgr.get_access_token().await.unwrap(),
            "refreshed-private-access"
        );
        assert!(prm_hits.load(Ordering::SeqCst) >= 1, "PRM discovery hit");
        assert!(as_hits.load(Ordering::SeqCst) >= 1, "AS discovery hit");
        assert_eq!(reg_hits.load(Ordering::SeqCst), 1, "DCR hit");
        assert_eq!(
            exchange_hits.load(Ordering::SeqCst),
            1,
            "token exchange hit"
        );
        assert_eq!(refresh_hits.load(Ordering::SeqCst), 1, "token refresh hit");
        srv.abort();

        // 3. Loopback base URL completes the full discovery -> DCR -> exchange -> refresh flow
        //    through `authorization_manager(..., false, None)` even when private networks are off.
        let lb_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let lb_port = lb_listener.local_addr().unwrap().port();
        let lb_origin = format!("http://127.0.0.1:{lb_port}");
        let lb_url = format!("{lb_origin}/api/default/mcp");
        let lb_srv =
            tokio::spawn(axum::serve(lb_listener, spawn_idp(lb_origin.clone())).into_future());
        let lb_store = InMemoryCredentialStore::new();
        let mut lb_mgr = authorization_manager(&lb_url, false, None).await.unwrap();
        lb_mgr.set_credential_store(lb_store.clone());
        let lb_resolved = lb_mgr.resolve_metadata().await.unwrap();
        lb_mgr.set_metadata(lb_resolved.metadata);
        let lb_req =
            AuthorizationRequest::new("http://127.0.0.1:8765/callback").with_client_name("theuth");
        let lb_session = AuthorizationSession::new(lb_mgr, lb_req)
            .await
            .map_err(|(_, e)| e)
            .unwrap();
        let lb_auth_url = Url::parse(lb_session.get_authorization_url()).unwrap();
        let lb_state = lb_auth_url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.into_owned())
            .unwrap();
        let lb_cb = format!("http://127.0.0.1:8765/callback?code=lb-code&state={lb_state}");
        lb_session.handle_callback_url(&lb_cb).await.unwrap();

        let mut lb_refresh_mgr = authorization_manager(&lb_url, false, None).await.unwrap();
        lb_refresh_mgr.set_credential_store(lb_store);
        assert!(lb_refresh_mgr.initialize_from_store().await.unwrap());
        lb_refresh_mgr.refresh_token().await.unwrap();
        assert_eq!(
            lb_refresh_mgr.get_access_token().await.unwrap(),
            "refreshed-private-access"
        );
        lb_srv.abort();
    }
}
