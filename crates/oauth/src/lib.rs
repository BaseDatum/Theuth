//! OAuth login plumbing shared by the agent (provider logins) and the tools
//! plugin (MCP server logins); design doc 05.
//!
//! - [`tile`]: [`begin`], the one helper every harness-started flow opens its authorize URL
//!   through (system browser, or theuth's browser tile when `oauth_in_tile` is on).
//! - [`callback`]: one-shot loopback redirect listener, one per port.
//! - [`Logins`]: the login tasks waiting on a browser, one per provider or server.
//! - [`pkce`]: S256 verifier/challenge + CSRF state.
//! - [`Provider`] / [`PROVIDERS`]: authorization-code providers as data.
//! - [`Store`]: grants as vault rows `oauth/<ns>` through [`Grants`] (67 §5.4;
//!   `<data_dir>/oauth/<ns>.json` files when no vault is wired), login and
//!   refresh — the refresh runs only on the hub engine ([`set_hub`]).
//!
//! No UI, no genai, no rmcp: callers map [`Tokens`] onto their own request
//! types.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;

pub mod tile;
pub use tile::{Pending, Phase, Start, TileHost, begin, begin_with, set_host};

/// How long a started login waits for the browser.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// Refresh when this close to expiry on demand ([`Store::access`]).
const REFRESH_MARGIN_SECS: u64 = 60;
/// Proactive hub refresh margin (5 minutes): refresh grants well ahead of
/// [`REFRESH_MARGIN_SECS`] so replicated tokens arrive on non-hub peers before
/// they enter the on-demand error window.
pub const PROACTIVE_REFRESH_MARGIN_SECS: u64 = 300;
/// How long a non-hub [`Store::access`] polls the vault for a hub refresh
/// before returning the hub-refresh retry error.
const NON_HUB_WAIT: Duration = Duration::from_secs(3);
/// Poll interval during [`NON_HUB_WAIT`].
const NON_HUB_POLL: Duration = Duration::from_millis(250);
/// Minimum sleep between proactive refresher passes.
const REFRESHER_MIN_TICK: Duration = Duration::from_secs(10);
/// Maximum sleep between proactive refresher passes.
const REFRESHER_MAX_TICK: Duration = Duration::from_secs(60);
/// Initial per-namespace failure backoff for proactive refreshes.
const BACKOFF_INITIAL_SECS: u64 = 60;
/// Maximum per-namespace failure backoff for proactive refreshes (1 hour).
const BACKOFF_MAX_SECS: u64 = 3600;

/// Where grants live when a vault is wired (67 §5.4): `secrets` implements
/// it on its `Vault`; the agent hands it to [`Store::with_grants`].
#[async_trait::async_trait]
pub trait Grants: Send + Sync {
    /// The grant JSON for `ns` and its version.
    fn load(&self, ns: &str) -> Option<(u32, String)>;
    /// Write `json` as the next version only if the current version is
    /// `expected` (`None` = no grant yet): `Ok(false)` when it is not.
    async fn store(&self, ns: &str, json: &str, expected: Option<u32>) -> Result<bool, String>;
    /// Remove every version; fine if absent.
    async fn remove(&self, ns: &str) -> Result<(), String>;
}

/// Whether this engine holds the hub lease (67 §4.4): the mesh sets it on
/// every `MeshEvent::Lease`; `true` until a mesh says otherwise, so a lone
/// engine refreshes as before.
static HUB: AtomicBool = AtomicBool::new(true);

/// Wakes the proactive refresher (and any non-hub wait) when [`HUB`] flips
/// `false -> true`.
static HUB_NOTIFY: Notify = Notify::const_new();

fn update_hub(flag: &AtomicBool, notify: &Notify, hub: bool) {
    let prev = flag.swap(hub, Ordering::AcqRel);
    if hub && !prev {
        notify.notify_waiters();
    }
}

/// The mesh calls this on every lease change; only the hub refreshes grants.
pub fn set_hub(hub: bool) {
    update_hub(&HUB, &HUB_NOTIFY, hub);
}

/// Whether this engine currently holds the hub lease ([`set_hub`]).
pub fn is_hub() -> bool {
    HUB.load(Ordering::Acquire)
}

/// How a [`callback`] wait ends when a newer [`callback`] takes its port: the error starts with this.
pub const CANCELLED: &str = "sign-in cancelled";

/// How long a new [`callback`] waits for the one it replaces to close its listener.
const RELEASE_WAIT: Duration = Duration::from_secs(5);

/// The loopback listeners waiting for a browser, by port: the process-wide record a new
/// [`callback`] on a taken port uses to end the old wait and see its socket closed.
static LISTENING: LazyLock<Mutex<HashMap<u16, Holder>>> = LazyLock::new(Mutex::default);
static NEXT_LISTENER: AtomicU64 = AtomicU64::new(0);

fn listening() -> MutexGuard<'static, HashMap<u16, Holder>> {
    LISTENING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One [`LISTENING`] entry: how to end its wait, and when its socket is closed.
struct Holder {
    id: u64,
    cancel: Arc<Notify>,
    closed: oneshot::Receiver<()>,
}

/// Dual-stack loopback listeners for one [`callback`]: always IPv4, plus IPv6 when available.
struct BoundListeners {
    v4: TcpListener,
    v6: Option<TcpListener>,
}

/// The listener(s) of one [`callback`]: closing them on drop (success, error, timeout, cancel, or
/// the future dropped unpolled) then signals [`Holder::closed`] and clears its [`LISTENING`] entry.
struct Listening {
    listeners: Option<BoundListeners>,
    port: u16,
    id: u64,
    /// Dropped after `listeners` (in `drop`), so its receiver resolves once the port is free.
    _closed: oneshot::Sender<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        drop(self.listeners.take());
        let mut map = listening();
        if map.get(&self.port).is_some_and(|h| h.id == self.id) {
            map.remove(&self.port);
        }
    }
}

fn listen_addr(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    socket.listen(16)
}

/// Bind `127.0.0.1:port` (0 = ephemeral) and, when IPv6 loopback is available, `[::1]:<bound_port>`,
/// both with `SO_REUSEADDR` (not on Windows, where it lets another socket share a bound port), so
/// closed connections from the last login in `TIME_WAIT` never block a rebind. IPv6 bind failures
/// are ignored gracefully so IPv4-only hosts keep working. Errors name the IPv4 address; a port
/// held by another program says so.
fn bind(port: u16) -> std::io::Result<(u16, BoundListeners)> {
    let addr4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let v4 = listen_addr(addr4).map_err(|e| {
        let why = match e.kind() {
            std::io::ErrorKind::AddrInUse => format!(
                "{addr4} is in use by another program; quit it (or finish its sign-in), then try again"
            ),
            _ => format!("cannot listen on {addr4}: {e}"),
        };
        std::io::Error::new(e.kind(), why)
    })?;
    let bound_port = v4.local_addr()?.port();
    let addr6 = SocketAddr::from((Ipv6Addr::LOCALHOST, bound_port));
    let v6 = listen_addr(addr6)
        .inspect_err(|e| tracing::debug!("oauth: ignoring IPv6 loopback bind on {addr6}: {e}"))
        .ok();
    Ok((bound_port, BoundListeners { v4, v6 }))
}

/// Bind `127.0.0.1:port` and `[::1]:port` (0 = ephemeral; IPv6 best-effort),
/// serve exactly one redirect, and reply with a "you can close this tab" page.
/// Returns the bound port and a future resolving to the full redirect URL
/// (`http://127.0.0.1:<port>/path?code=…`). Requests without a query string
/// (favicon probes) are answered 404 and ignored. The caller owns the deadline.
///
/// One wait per port in this process: a callback still waiting on `port` is ended first (its
/// future resolves `Err` starting with [`CANCELLED`]) and its listener closed before binding.
/// The listener closes whenever the future completes or is dropped.
pub async fn callback(
    port: u16,
) -> std::io::Result<(
    u16,
    impl Future<Output = Result<String, String>> + Send + 'static,
)> {
    let previous = (port != 0).then(|| listening().remove(&port)).flatten();
    if let Some(old) = previous {
        old.cancel.notify_one();
        // `Err` = closed: the sender is dropped right after the listener.
        let _ = tokio::time::timeout(RELEASE_WAIT, old.closed).await;
    }
    let (port, listeners) = bind(port)?;
    let id = NEXT_LISTENER.fetch_add(1, Ordering::Relaxed);
    let cancel = Arc::new(Notify::new());
    let (closed_tx, closed) = oneshot::channel();
    listening().insert(
        port,
        Holder {
            id,
            cancel: cancel.clone(),
            closed,
        },
    );
    let held = Listening {
        listeners: Some(listeners),
        port,
        id,
        _closed: closed_tx,
    };
    Ok((port, async move {
        let Some(listeners) = held.listeners.as_ref() else {
            unreachable!("the listeners are only taken on drop")
        };
        tokio::select! {
            () = cancel.notified() => Err(format!("{CANCELLED}: another sign-in took 127.0.0.1:{port}")),
            back = serve(listeners, port) => back,
        }
    }))
}

/// The accept loop of [`callback`]: the first request with a query is the redirect.
async fn serve(listeners: &BoundListeners, port: u16) -> Result<String, String> {
    loop {
        let accepted = match &listeners.v6 {
            Some(v6) => tokio::select! {
                r = listeners.v4.accept() => r,
                r = v6.accept() => r,
            },
            None => listeners.v4.accept().await,
        };
        let (mut sock, _) = accepted.map_err(|e| e.to_string())?;
        let mut head = Vec::new();
        let mut buf = [0u8; 1024];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 16 * 1024 {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        }
        let head = String::from_utf8_lossy(&head);
        let target = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
        let (status, page) = if !target.contains('?') {
            ("404 Not Found", Cow::Borrowed(""))
        } else if target.contains("error=") {
            ("400 Bad Request", Cow::Owned(callback_page(false)))
        } else {
            ("200 OK", Cow::Owned(callback_page(true)))
        };
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
        if target.contains('?') {
            return Ok(format!("http://127.0.0.1:{port}{target}"));
        }
    }
}

/// Login tasks waiting on a browser, at most one per key (a provider or an MCP server name).
/// A cancelled or replaced login is aborted (its listener closes as its future drops) and never
/// reports; dropping the last clone aborts them all.
#[derive(Clone, Default)]
pub struct Logins(Arc<LoginTasks>);

#[derive(Default)]
struct LoginTasks {
    next: AtomicU64,
    tasks: Mutex<HashMap<String, (u64, JoinHandle<()>)>>,
}

impl LoginTasks {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, (u64, JoinHandle<()>)>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for LoginTasks {
    fn drop(&mut self) {
        let tasks = self.tasks.get_mut().unwrap_or_else(PoisonError::into_inner);
        for (_, (_, task)) in tasks.drain() {
            task.abort();
        }
    }
}

impl Logins {
    /// End `key`'s login if one waits, and wait until its task is gone (its listener closed).
    /// `true` when one was waiting.
    pub async fn cancel(&self, key: &str) -> bool {
        let Some((_, task)) = self.0.lock().remove(key) else {
            return false;
        };
        task.abort();
        let _ = task.await;
        true
    }

    /// Run `login` as `key`'s login, aborting any other one of `key`; `done` gets its outcome
    /// unless it was cancelled or replaced first. [`Logins::cancel`] `key` before binding a
    /// new login's port, so the old listener is closed by then.
    pub fn spawn<T, D>(
        &self,
        key: String,
        login: impl Future<Output = T> + Send + 'static,
        done: impl FnOnce(T) -> D + Send + 'static,
    ) where
        T: Send + 'static,
        D: Future<Output = ()> + Send + 'static,
    {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        let tasks: Weak<LoginTasks> = Arc::downgrade(&self.0);
        let mut map = self.0.lock();
        let owner = key.clone();
        // The entry is inserted before the lock is released: the task's own check waits for it.
        let task = tokio::spawn(async move {
            let out = login.await;
            let current = tasks.upgrade().is_some_and(|t| {
                let mut map = t.lock();
                let mine = map.get(&owner).is_some_and(|(i, _)| *i == id);
                if mine {
                    map.remove(&owner);
                }
                mine
            });
            if current {
                done(out).await;
            }
        });
        if let Some((_, old)) = map.insert(key, (id, task)) {
            old.abort();
        }
    }
}

/// Completion page served on the loopback redirect; `{state}` is `ok` or `err`.
const PAGE: &str = include_str!("callback.html");

/// The page a browser login's loopback redirect answers: "Logged in", or "Login failed" with
/// the redirect's `error` / `error_description` (read by the page's script). It also removes the
/// query (the code) from the address bar.
pub fn callback_page(ok: bool) -> String {
    PAGE.replace("{state}", if ok { "ok" } else { "err" })
}

/// Open `url` in the user's browser; best effort, never fails the login.
pub fn open_browser(url: &str) {
    let _ = platform::open::open_url(url);
}

/// PKCE S256 pair and CSRF state, 32 random bytes each, base64url no pad.
pub struct Pkce {
    /// `code_verifier`.
    pub verifier: String,
    /// `code_challenge`.
    pub challenge: String,
    /// `state`.
    pub state: String,
}

/// Fresh [`Pkce`].
pub fn pkce() -> Pkce {
    let verifier = random();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Pkce {
        verifier,
        challenge,
        state: random(),
    }
}

/// 32 random bytes (two v4 UUIDs) as base64url.
fn random() -> String {
    let mut b = [0u8; 32];
    b[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    b[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(b)
}

/// How the token endpoint wants its body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    /// `application/x-www-form-urlencoded` (RFC 6749 default).
    Form,
    /// JSON object with the same fields (Anthropic).
    Json,
}

/// How a provider hands out tokens.
#[derive(Clone, Debug)]
pub enum Flow {
    /// Authorization code + PKCE through a loopback redirect; refresh with
    /// `grant_type=refresh_token` at `token_url`.
    Code {
        /// Exchange and refresh body encoding.
        token_body: Body,
        /// Extra headers on the refresh request only (Anthropic wants the
        /// Claude Code ones there but not on the exchange).
        refresh_headers: &'static [(&'static str, &'static str)],
    },
    /// Cursor: `auth_url` is a deep link carrying the PKCE challenge and a
    /// uuid; `token_url` is polled with `uuid` + `verifier` until the browser
    /// finishes (404 = pending). Refresh: `POST refresh_url` with the refresh
    /// token as bearer and `{}` as body.
    Poll {
        /// Token exchange endpoint for the refresh token.
        refresh_url: &'static str,
    },
    /// RFC 8628 device authorization: `POST auth_url` (device endpoint) gives a
    /// user code and a verification URL; `token_url` is polled with the device
    /// code until the browser approves. Refresh: `grant_type=refresh_token`
    /// form at `token_url`.
    Device,
}

/// One login provider. Data, not code; `Cow` so the table is `const` and
/// tests can point at a loopback endpoint.
#[derive(Clone, Debug)]
pub struct Provider {
    /// genai namespace; also the token file stem.
    pub ns: Cow<'static, str>,
    /// Authorization endpoint (deep link for [`Flow::Poll`], device endpoint for [`Flow::Device`]).
    pub auth_url: Cow<'static, str>,
    /// Token endpoint (code exchange + refresh), or the poll endpoint.
    pub token_url: Cow<'static, str>,
    /// Public client id (empty for [`Flow::Poll`]).
    pub client_id: Cow<'static, str>,
    /// Space-separated scopes.
    pub scopes: Cow<'static, str>,
    /// Loopback port the client id registered; 0 for any.
    pub port: u16,
    /// Host in the registered redirect URI (`localhost` or `127.0.0.1`).
    pub redirect_host: Cow<'static, str>,
    /// Path in the registered redirect URI.
    pub redirect_path: Cow<'static, str>,
    /// Provider-specific authorize query parameters.
    pub extra_query: &'static [(&'static str, &'static str)],
    /// Grant shape.
    pub flow: Flow,
}

/// ChatGPT subscription via the Codex CLI public client. Responses are served
/// by `https://chatgpt.com/backend-api/codex/responses` (see design doc 05 §2.3).
pub const OPENAI: Provider = Provider {
    ns: Cow::Borrowed("openai"),
    auth_url: Cow::Borrowed("https://auth.openai.com/oauth/authorize"),
    token_url: Cow::Borrowed("https://auth.openai.com/oauth/token"),
    client_id: Cow::Borrowed("app_EMoamEEZ73f0CkXaXp7hrann"),
    scopes: Cow::Borrowed("openid profile email offline_access"),
    port: 1455,
    redirect_host: Cow::Borrowed("localhost"),
    redirect_path: Cow::Borrowed("/auth/callback"),
    extra_query: &[
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "codex_cli_rs"),
    ],
    flow: Flow::Code {
        token_body: Body::Form,
        refresh_headers: &[],
    },
};

/// Claude Pro/Max subscription via the Claude Code public client. Tokens are
/// `sk-ant-oat…` bearers for the plain Messages API with the Claude Code
/// betas (design doc 05 §2.3). The grant family dies ~30 days after the
/// interactive login regardless of refreshes (`invalid_grant`): re-login.
pub const ANTHROPIC: Provider = Provider {
    ns: Cow::Borrowed("anthropic"),
    // platform.claude.com issues console tokens without `user:inference`;
    // only the claude.ai endpoint grants a subscription token.
    auth_url: Cow::Borrowed("https://claude.ai/oauth/authorize"),
    token_url: Cow::Borrowed("https://api.anthropic.com/v1/oauth/token"),
    client_id: Cow::Borrowed("9d1c250a-e61b-44d9-88ed-5944d1962f5e"),
    scopes: Cow::Borrowed(
        "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload",
    ),
    port: 54545,
    redirect_host: Cow::Borrowed("localhost"),
    redirect_path: Cow::Borrowed("/callback"),
    extra_query: &[("code", "true")],
    flow: Flow::Code {
        token_body: Body::Json,
        refresh_headers: &[
            ("anthropic-beta", "oauth-2025-04-20"),
            (
                "User-Agent",
                "anthropic-sdk-typescript/0.112.1 userOAuthProvider",
            ),
        ],
    },
};

/// Cursor subscription. Not OAuth proper: the browser deep link completes
/// against Cursor's own backend and we poll for the JWT pair. Inference goes
/// to `api2.cursor.sh` through the `cursor` crate.
pub const CURSOR: Provider = Provider {
    ns: Cow::Borrowed("cursor"),
    auth_url: Cow::Borrowed("https://cursor.com/loginDeepControl"),
    token_url: Cow::Borrowed("https://api2.cursor.sh/auth/poll"),
    client_id: Cow::Borrowed(""),
    scopes: Cow::Borrowed(""),
    port: 0,
    redirect_host: Cow::Borrowed(""),
    redirect_path: Cow::Borrowed(""),
    extra_query: &[("mode", "login"), ("redirectTarget", "cli")],
    flow: Flow::Poll {
        refresh_url: "https://api2.cursor.sh/auth/exchange_user_api_key",
    },
};

/// SuperGrok / X Premium+ via the Grok CLI public client (device grant; xAI
/// publishes no loopback client). The access token is a plain bearer on
/// `https://api.x.ai/v1`, so genai's `xai` adapter is used unchanged.
pub const XAI: Provider = Provider {
    ns: Cow::Borrowed("xai"),
    auth_url: Cow::Borrowed("https://auth.x.ai/oauth2/device/code"),
    token_url: Cow::Borrowed("https://auth.x.ai/oauth2/token"),
    client_id: Cow::Borrowed("b1a00492-073a-47ea-816f-4c329264a828"),
    scopes: Cow::Borrowed("openid profile email offline_access grok-cli:access api:access"),
    port: 0,
    redirect_host: Cow::Borrowed(""),
    redirect_path: Cow::Borrowed(""),
    extra_query: &[],
    flow: Flow::Device,
};

/// Every provider a user can `/login`.
pub const PROVIDERS: &[Provider] = &[OPENAI, ANTHROPIC, CURSOR, XAI];

/// Provider by genai namespace.
pub fn provider(ns: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.ns == ns)
}

/// Account instance `ns` (`anthropic-work`) of login kind `kind`: the same client and
/// flow, its grant stored under `oauth/<ns>` so it logs in and refreshes on its own.
pub fn instance(kind: &Provider, ns: &str) -> Provider {
    Provider {
        ns: Cow::Owned(ns.to_owned()),
        ..kind.clone()
    }
}

/// What a login leaves on disk.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tokens {
    /// Bearer token.
    pub access_token: String,
    /// For [`Store::access`]; `None` means re-login on expiry.
    pub refresh_token: Option<String>,
    /// Unix seconds; JWT `exp` when the access token is one, else `now + expires_in`.
    pub expires_at: u64,
    /// Account the token belongs to (OpenAI: `chatgpt_account_id` claim;
    /// Anthropic: `account.uuid`; Cursor: JWT `sub` after `auth0|`).
    pub account_id: Option<String>,
    /// Subscription plan tier when the token carries one (OpenAI: `chatgpt_plan_type`
    /// under `https://api.openai.com/auth` or top level, e.g. `"free"`, `"plus"`, `"pro"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens")
            .field("expires_at", &self.expires_at)
            .field("account_id", &self.account_id)
            .field("plan_type", &self.plan_type)
            .finish_non_exhaustive()
    }
}

/// RFC 8628 §3.2 device authorization response.
#[derive(Deserialize)]
struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
    #[serde(default = "five")]
    interval: u64,
}

fn five() -> u64 {
    5
}

/// Token endpoint response: RFC 6749 §5.1 + `id_token`, Anthropic's
/// `account`, Cursor's camelCase pair.
#[derive(Deserialize)]
struct TokenResponse {
    #[serde(alias = "accessToken")]
    access_token: String,
    #[serde(alias = "refreshToken")]
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<u64>,
    account: Option<Account>,
}

#[derive(Deserialize)]
struct Account {
    uuid: Option<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// JWT payload as JSON; no signature check (we only read our own token).
fn claims(jwt: &str) -> Option<serde_json::Value> {
    let payload = jwt.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

/// OpenAI `chatgpt_account_id` (top level or under `https://api.openai.com/auth`),
/// else Cursor's `auth0|<user>` subject.
fn account_id(jwt: &str) -> Option<String> {
    let c = claims(jwt)?;
    c.get("https://api.openai.com/auth")
        .and_then(|a| a.get("chatgpt_account_id"))
        .or_else(|| c.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .or_else(|| {
            let sub = c.get("sub")?.as_str()?;
            Some(sub.rsplit_once('|').map_or(sub, |(_, u)| u).to_owned())
        })
}

/// Normalize a raw subscription plan string (lowercase, trimmed, ignoring empty / `"unknown"`).
fn normalize_plan(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    (!s.is_empty() && s != "unknown").then_some(s)
}

/// OpenAI `chatgpt_plan_type` (under `https://api.openai.com/auth` or top level).
fn plan_type_claim(jwt: &str) -> Option<String> {
    let c = claims(jwt)?;
    c.get("https://api.openai.com/auth")
        .and_then(|a| a.get("chatgpt_plan_type"))
        .or_else(|| c.get("chatgpt_plan_type"))
        .and_then(|v| v.as_str())
        .and_then(normalize_plan)
}

impl Tokens {
    /// Subscription plan tier: stored `plan_type`, else decoded from `access_token`
    /// (covers grants persisted before `plan_type` was recorded).
    pub fn plan_type(&self) -> Option<String> {
        self.plan_type
            .as_deref()
            .and_then(normalize_plan)
            .or_else(|| plan_type_claim(&self.access_token))
    }

    /// From a token response; `prev` supplies what a refresh may omit.
    fn from_response(r: TokenResponse, prev: Option<&Tokens>) -> Tokens {
        let exp = claims(&r.access_token)
            .and_then(|c| c.get("exp")?.as_u64())
            .unwrap_or_else(|| now() + r.expires_in.unwrap_or(3600));
        Tokens {
            account_id: r
                .account
                .and_then(|a| a.uuid)
                .or_else(|| r.id_token.as_deref().and_then(account_id))
                .or_else(|| account_id(&r.access_token))
                .or_else(|| prev.and_then(|p| p.account_id.clone())),
            plan_type: r
                .id_token
                .as_deref()
                .and_then(plan_type_claim)
                .or_else(|| plan_type_claim(&r.access_token))
                .or_else(|| prev.and_then(|p| p.plan_type.clone())),
            refresh_token: r
                .refresh_token
                .or_else(|| prev.and_then(|p| p.refresh_token.clone())),
            access_token: r.access_token,
            expires_at: exp,
        }
    }
}

/// Grants per provider namespace: vault rows through [`Grants`], else
/// `<data_dir>/oauth/<ns>.json` files.
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    http: reqwest::Client,
    /// One refresh at a time; concurrent model calls wait for it.
    refresh: Arc<tokio::sync::Mutex<()>>,
    grants: Arc<RwLock<Option<Arc<dyn Grants>>>>,
    /// `None` = the process-wide [`HUB`]; tests pin their own.
    hub: Option<Arc<AtomicBool>>,
    /// `None` = the process-wide [`HUB_NOTIFY`]; tests pin their own.
    hub_notify: Option<Arc<Notify>>,
}

impl Store {
    /// File store under `<data_dir>/oauth`.
    pub fn new(data_dir: &Path) -> Store {
        Store {
            dir: data_dir.join("oauth"),
            http: reqwest::Client::new(),
            refresh: Arc::default(),
            grants: Arc::new(RwLock::new(None)),
            hub: None,
            hub_notify: None,
        }
    }

    /// Read and write grants through `grants` (the vault) instead of files.
    pub fn with_grants(self, grants: Option<Arc<dyn Grants>>) -> Store {
        self.set_grants(grants);
        self
    }

    /// Swap the grants store live across every clone of this [`Store`] (e.g. when a sealed vault
    /// unseals after engine start).
    pub fn set_grants(&self, grants: Option<Arc<dyn Grants>>) {
        *self.grants.write().unwrap_or_else(PoisonError::into_inner) = grants;
    }

    fn grants(&self) -> Option<Arc<dyn Grants>> {
        self.grants
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// First start after 67: every `<data_dir>/oauth/<ns>.json` becomes a
    /// vault row (when none exists for `ns` yet) and is renamed `.migrated`.
    /// No-op without grants.
    pub async fn migrate_files(&self) {
        let Some(g) = self.grants() else { return };
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            let Some(ns) = path
                .file_name()
                .and_then(|f| f.to_str())
                .and_then(|f| f.strip_suffix(".json"))
            else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if serde_json::from_str::<Tokens>(&text).is_err() {
                continue;
            }
            let stored = match g.load(ns) {
                Some(_) => Ok(true),
                None => g.store(ns, &text, None).await,
            };
            match stored {
                Ok(_) => {
                    let mut moved = path.as_os_str().to_owned();
                    moved.push(".migrated");
                    if let Err(e) = std::fs::rename(&path, &moved) {
                        tracing::warn!("{}: rename after migration: {e}", path.display());
                    } else {
                        tracing::info!("oauth: {ns} grant moved into the vault");
                    }
                }
                Err(e) => tracing::warn!("oauth: migrating {ns}: {e}"),
            }
        }
    }

    /// Directory of MCP credential files (`<data_dir>/oauth/mcp`).
    pub fn mcp_dir(&self) -> PathBuf {
        self.dir.join("mcp")
    }

    fn path(&self, ns: &str) -> PathBuf {
        self.dir.join(format!("{ns}.json"))
    }

    fn is_hub(&self) -> bool {
        self.hub
            .as_ref()
            .map_or_else(is_hub, |h| h.load(Ordering::Acquire))
    }

    fn hub_notify(&self) -> &Notify {
        self.hub_notify.as_deref().unwrap_or(&HUB_NOTIFY)
    }

    /// Tokens for `ns` with their version (files: version 0); unreadable or
    /// invalid → warn + `None`.
    fn load_versioned(&self, ns: &str) -> Option<(u32, Tokens)> {
        let (version, text, what) = match self.grants() {
            Some(g) => {
                let (v, text) = g.load(ns)?;
                (v, text, format!("oauth/{ns}"))
            }
            None => {
                let path = self.path(ns);
                (
                    0,
                    std::fs::read_to_string(&path).ok()?,
                    path.display().to_string(),
                )
            }
        };
        match serde_json::from_str(&text) {
            Ok(t) => Some((version, t)),
            Err(e) => {
                tracing::warn!("{what}: {e}; ignoring");
                None
            }
        }
    }

    /// Tokens for `ns`; unreadable or invalid → warn + `None`.
    pub fn load(&self, ns: &str) -> Option<Tokens> {
        self.load_versioned(ns).map(|(_, t)| t)
    }

    /// Write `t` as the next version of `ns`, conditional on `expected`
    /// (`None` = whatever is current now). `Ok(false)` = the version moved
    /// underneath (67 §4.4): the caller re-reads. Files always succeed.
    async fn save_if(
        &self,
        ns: &str,
        t: &Tokens,
        expected: Option<Option<u32>>,
    ) -> Result<bool, String> {
        let json = serde_json::to_string_pretty(t).map_err(|e| e.to_string())?;
        match self.grants() {
            Some(g) => {
                let expected = expected.unwrap_or_else(|| g.load(ns).map(|(v, _)| v));
                g.store(ns, &json, expected).await
            }
            None => {
                std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
                platform::files::write_private(&self.path(ns), json.as_bytes())
                    .map_err(|e| e.to_string())?;
                Ok(true)
            }
        }
    }

    /// Store a login's tokens (any engine may log in, 67 §5.4).
    pub async fn save(&self, ns: &str, t: &Tokens) -> Result<(), String> {
        // A login racing another login on the same name: the second try sees the new version.
        for _ in 0..2 {
            if self.save_if(ns, t, None).await? {
                return Ok(());
            }
        }
        Err(format!("{ns}: the grant changed twice while saving; retry"))
    }

    /// Remove the grant; fine if absent.
    pub async fn remove(&self, ns: &str) -> Result<(), String> {
        match self.grants() {
            Some(g) => g.remove(ns).await,
            None => match std::fs::remove_file(self.path(ns)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            },
        }
    }

    /// Start a login: the URL to open and a future that waits for the browser
    /// ([`LOGIN_TIMEOUT`]), obtains the tokens, saves and returns them.
    /// [`Flow::Code`] binds the callback port first (fails fast when taken).
    pub async fn login(
        &self,
        p: &Provider,
    ) -> Result<
        (
            String,
            Pin<Box<dyn Future<Output = Result<Tokens, String>> + Send + 'static>>,
        ),
        String,
    > {
        let k = pkce();
        let mut url = Url::parse(&p.auth_url).map_err(|e| e.to_string())?;
        let store = self.clone();
        let p = p.clone();
        match p.flow {
            Flow::Code { .. } => {
                let (port, back) = callback(p.port)
                    .await
                    .map_err(|e| format!("{}: {e}", p.ns))?;
                let redirect = format!("http://{}:{port}{}", p.redirect_host, p.redirect_path);
                url.query_pairs_mut()
                    .append_pair("response_type", "code")
                    .append_pair("client_id", &p.client_id)
                    .append_pair("redirect_uri", &redirect)
                    .append_pair("scope", &p.scopes)
                    .append_pair("code_challenge", &k.challenge)
                    .append_pair("code_challenge_method", "S256")
                    .append_pair("state", &k.state)
                    .extend_pairs(p.extra_query.iter().copied());
                let finish = async move {
                    let back = tokio::time::timeout(LOGIN_TIMEOUT, back)
                        .await
                        .map_err(|_| format!("{}: no browser callback within 5 minutes", p.ns))??;
                    let back = Url::parse(&back).map_err(|e| e.to_string())?;
                    let q: HashMap<String, String> = back.query_pairs().into_owned().collect();
                    if let Some(e) = q.get("error") {
                        let why = q.get("error_description").map(String::as_str).unwrap_or("");
                        return Err(format!("{}: {e} {why}", p.ns).trim_end().to_owned());
                    }
                    if q.get("state") != Some(&k.state) {
                        return Err(format!("{}: callback state mismatch", p.ns));
                    }
                    let code = q
                        .get("code")
                        .ok_or_else(|| format!("{}: callback without code", p.ns))?;
                    let form = [
                        ("grant_type", "authorization_code"),
                        ("code", code),
                        ("redirect_uri", &redirect),
                        ("client_id", &p.client_id),
                        ("code_verifier", &k.verifier),
                        // Anthropic requires it in the body; others ignore it.
                        ("state", &k.state),
                    ];
                    let t = store.token_request(&p, &form, &[], None).await?;
                    store.save(&p.ns, &t).await?;
                    Ok(t)
                };
                Ok((url.into(), Box::pin(finish)))
            }
            Flow::Poll { .. } => {
                let uuid = uuid::Uuid::new_v4().to_string();
                url.query_pairs_mut()
                    .append_pair("challenge", &k.challenge)
                    .append_pair("uuid", &uuid)
                    .extend_pairs(p.extra_query.iter().copied());
                let finish = async move {
                    let t = tokio::time::timeout(LOGIN_TIMEOUT, store.poll(&p, &uuid, &k.verifier))
                        .await
                        .map_err(|_| {
                            format!("{}: browser login not completed within 5 minutes", p.ns)
                        })??;
                    store.save(&p.ns, &t).await?;
                    Ok(t)
                };
                Ok((url.into(), Box::pin(finish)))
            }
            Flow::Device => {
                let d: DeviceCode = self
                    .http
                    .post(&*p.auth_url)
                    .header(reqwest::header::ACCEPT, "application/json")
                    .form(&[("client_id", &*p.client_id), ("scope", &*p.scopes)])
                    .send()
                    .await
                    .and_then(reqwest::Response::error_for_status)
                    .map_err(|e| format!("{}: device code: {e}", p.ns))?
                    .json()
                    .await
                    .map_err(|e| format!("{}: device code response: {e}", p.ns))?;
                // ponytail: without `verification_uri_complete` the user would
                // have to type `user_code`; `?user_code=` is what most servers
                // build `_complete` from. Surface the code separately if one
                // ever rejects it.
                let url = d
                    .verification_uri_complete
                    .unwrap_or_else(|| format!("{}?user_code={}", d.verification_uri, d.user_code));
                let interval = Duration::from_secs(d.interval.max(1));
                let finish = async move {
                    let t = tokio::time::timeout(
                        LOGIN_TIMEOUT,
                        store.poll_device(&p, &d.device_code, interval),
                    )
                    .await
                    .map_err(|_| {
                        format!("{}: browser login not completed within 5 minutes", p.ns)
                    })??;
                    store.save(&p.ns, &t).await?;
                    Ok(t)
                };
                Ok((url, Box::pin(finish)))
            }
        }
    }

    /// [`Flow::Poll`]: ask `token_url` until the browser has finished. 404 is
    /// "not yet"; backoff 1 s × 1.2 up to 10 s.
    async fn poll(&self, p: &Provider, uuid: &str, verifier: &str) -> Result<Tokens, String> {
        let mut wait = Duration::from_secs(1);
        let mut failures = 0;
        loop {
            tokio::time::sleep(wait).await;
            wait = (wait.mul_f32(1.2)).min(Duration::from_secs(10));
            let mut url = Url::parse(&p.token_url).map_err(|e| e.to_string())?;
            url.query_pairs_mut()
                .append_pair("uuid", uuid)
                .append_pair("verifier", verifier);
            let res = match self.http.get(url).send().await {
                Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => continue,
                Ok(r) if r.status().is_success() => r,
                Ok(r) if failures < 3 => {
                    failures += 1;
                    tracing::debug!("{}: poll returned {}", p.ns, r.status());
                    continue;
                }
                Ok(r) => return Err(format!("{}: login poll returned {}", p.ns, r.status())),
                Err(e) => return Err(format!("{}: login poll: {e}", p.ns)),
            };
            let body = res
                .text()
                .await
                .map_err(|e| format!("{}: login poll: {e}", p.ns))?;
            let r: TokenResponse = serde_json::from_str(&body)
                .map_err(|e| format!("{}: login poll response: {e}", p.ns))?;
            return Ok(Tokens::from_response(r, None));
        }
    }

    /// [`Flow::Device`]: ask `token_url` for the device grant every `interval`.
    /// `authorization_pending` / `slow_down` (+5 s) mean not yet; any other
    /// error ends the login.
    async fn poll_device(
        &self,
        p: &Provider,
        device_code: &str,
        mut interval: Duration,
    ) -> Result<Tokens, String> {
        let form = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", device_code),
            ("client_id", &p.client_id),
        ];
        loop {
            tokio::time::sleep(interval).await;
            let res = self
                .http
                .post(&*p.token_url)
                .header(reqwest::header::ACCEPT, "application/json")
                .form(&form)
                .send()
                .await
                .map_err(|e| format!("{}: login poll: {e}", p.ns))?;
            let status = res.status();
            let body = res
                .text()
                .await
                .map_err(|e| format!("{}: login poll: {e}", p.ns))?;
            if status.is_success() {
                let r: TokenResponse = serde_json::from_str(&body)
                    .map_err(|e| format!("{}: login poll response: {e}", p.ns))?;
                return Ok(Tokens::from_response(r, None));
            }
            let err: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            match err["error"].as_str().unwrap_or("") {
                "authorization_pending" => {}
                "slow_down" => interval += Duration::from_secs(5),
                e => {
                    let why = err["error_description"].as_str().unwrap_or("");
                    return Err(format!("{}: login {status} {e} {why}", p.ns)
                        .trim_end()
                        .to_owned());
                }
            }
        }
    }

    /// Tokens for `p`, refreshed and re-saved when within a minute of expiry.
    /// Only the hub refreshes (67 §4.4): elsewhere an expiring grant polls the
    /// vault briefly for the hub's refresh before returning an error. The new
    /// grant is written with the old version as a precondition; if that fails
    /// the grant was refreshed elsewhere and is re-read. Errors name `/login`
    /// so a UI can show them verbatim.
    pub async fn access(&self, p: &Provider) -> Result<Tokens, String> {
        self.access_with_margin(p, REFRESH_MARGIN_SECS).await
    }

    /// Like [`Store::access`], refreshing when `expires_at <= now + margin_secs`.
    pub async fn access_with_margin(
        &self,
        p: &Provider,
        margin_secs: u64,
    ) -> Result<Tokens, String> {
        let mut waited = false;
        loop {
            let guard = self.refresh.lock().await;
            let (version, t) = self
                .load_versioned(&p.ns)
                .ok_or_else(|| format!("{}: not logged in; run /login {}", p.ns, p.ns))?;
            if t.expires_at > now() + margin_secs {
                return Ok(t);
            }
            let Some(refresh) = t.refresh_token.as_deref() else {
                return Err(format!("{}: login expired; run /login {}", p.ns, p.ns));
            };
            if !self.is_hub() {
                drop(guard);
                if waited {
                    return Err(format!(
                        "{}: token expiring; the hub engine refreshes it — retry shortly",
                        p.ns
                    ));
                }
                waited = true;
                if let Some(res) = self.wait_for_hub_refresh(p, margin_secs).await {
                    return res;
                }
                // Hub lease flipped on while waiting: re-enter as hub.
                continue;
            }
            return self
                .refresh_locked(p, version, &t, refresh, margin_secs)
                .await;
        }
    }

    /// Poll the vault briefly on a non-hub engine for the hub's fresh grant.
    /// Returns `None` if this engine becomes hub while waiting so the caller
    /// can re-enter the hub refresh path; otherwise `Some(result)`.
    async fn wait_for_hub_refresh(
        &self,
        p: &Provider,
        margin_secs: u64,
    ) -> Option<Result<Tokens, String>> {
        let deadline = tokio::time::Instant::now() + NON_HUB_WAIT;
        loop {
            let notified = self.hub_notify().notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_hub() {
                return None;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Some(Err(format!(
                    "{}: token expiring; the hub engine refreshes it — retry shortly",
                    p.ns
                )));
            }
            let step = remaining.min(NON_HUB_POLL);
            tokio::select! {
                () = notified => {
                    if self.is_hub() {
                        return None;
                    }
                }
                () = tokio::time::sleep(step) => {}
            }
            match self.load_versioned(&p.ns) {
                Some((_, fresh)) if fresh.expires_at > now() + margin_secs => {
                    return Some(Ok(fresh));
                }
                Some((_, cur)) if cur.refresh_token.is_none() => {
                    return Some(Err(format!("{}: login expired; run /login {}", p.ns, p.ns)));
                }
                None => {
                    return Some(Err(format!("{}: not logged in; run /login {}", p.ns, p.ns)));
                }
                Some(_) => {}
            }
        }
    }

    /// Refresh `p` while holding [`Store::refresh`], write via CAS on
    /// `version`, and re-read on CAS loss.
    async fn refresh_locked(
        &self,
        p: &Provider,
        version: u32,
        t: &Tokens,
        refresh: &str,
        margin_secs: u64,
    ) -> Result<Tokens, String> {
        let fresh = match &p.flow {
            Flow::Code { .. } | Flow::Device => {
                let headers: &[(&str, &str)] = match &p.flow {
                    Flow::Code {
                        refresh_headers, ..
                    } => refresh_headers,
                    _ => &[],
                };
                let form = [
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                    ("client_id", &p.client_id),
                ];
                self.token_request(p, &form, headers, Some(t)).await
            }
            Flow::Poll { refresh_url } => {
                let res = self
                    .http
                    .post(*refresh_url)
                    .bearer_auth(refresh)
                    .json(&serde_json::json!({}))
                    .send()
                    .await
                    .map_err(|e| format!("{}: refresh: {e}", p.ns));
                match res {
                    Ok(r) if r.status().is_success() => r
                        .text()
                        .await
                        .map_err(|e| format!("{}: refresh: {e}", p.ns))
                        .and_then(|b| {
                            serde_json::from_str::<TokenResponse>(&b)
                                .map_err(|e| format!("{}: refresh response: {e}", p.ns))
                        })
                        .map(|r| Tokens::from_response(r, Some(t))),
                    Ok(r) => Err(format!("{}: refresh returned {}", p.ns, r.status())),
                    Err(e) => Err(e),
                }
            }
        }
        .map_err(|e| format!("{e}; run /login {}", p.ns))?;
        if self.save_if(&p.ns, &fresh, Some(Some(version))).await? {
            return Ok(fresh);
        }
        // Someone else refreshed first: theirs is the grant now.
        match self.load_versioned(&p.ns) {
            Some((v, other)) if v != version && other.expires_at > now() + margin_secs => Ok(other),
            _ => Err(format!("{}: grant refreshed elsewhere; retry", p.ns)),
        }
    }

    /// Proactively refresh `p` if this engine holds the hub lease and the
    /// stored grant has a refresh token expiring within `margin_secs`.
    ///
    /// Lock-free when not hub, absent, missing a refresh token, or still fresh.
    /// Otherwise serializes on [`Store::refresh`] and writes with the same CAS
    /// precondition as [`Store::access`]. Returns `Ok(true)` when refreshed.
    pub async fn refresh_if_due(&self, p: &Provider, margin_secs: u64) -> Result<bool, String> {
        if !self.is_hub() {
            return Ok(false);
        }
        let Some((_, t)) = self.load_versioned(&p.ns) else {
            return Ok(false);
        };
        if t.refresh_token.is_none() || t.expires_at > now() + margin_secs {
            return Ok(false);
        }
        let _one_at_a_time = self.refresh.lock().await;
        if !self.is_hub() {
            return Ok(false);
        }
        let Some((version, t)) = self.load_versioned(&p.ns) else {
            return Ok(false);
        };
        if t.expires_at > now() + margin_secs {
            return Ok(false);
        }
        let Some(refresh) = t.refresh_token.as_deref() else {
            return Ok(false);
        };
        self.refresh_locked(p, version, &t, refresh, margin_secs)
            .await?;
        Ok(true)
    }

    /// Deterministic single-pass proactive refresh over `providers`, returning
    /// how many grants were refreshed. No-op (`0`) when not hub.
    pub async fn refresh_due_once(&self, providers: &[Provider], margin_secs: u64) -> usize {
        let mut state = RefresherState::default();
        self.refresh_pass(
            providers,
            margin_secs,
            &mut state,
            tokio::time::Instant::now(),
        )
        .await
    }

    /// Execute one proactive refresh pass with per-namespace backoff tracking.
    async fn refresh_pass(
        &self,
        providers: &[Provider],
        margin_secs: u64,
        state: &mut RefresherState,
        now_inst: tokio::time::Instant,
    ) -> usize {
        if !self.is_hub() {
            return 0;
        }
        let mut refreshed = 0usize;
        for p in providers {
            if !self.is_hub() {
                break;
            }
            let Some((version, t)) = self.load_versioned(&p.ns) else {
                state.backoff.remove(&*p.ns);
                continue;
            };
            if let Some(entry) = state.backoff.get(&*p.ns) {
                if entry.version != version {
                    // Grant version changed (e.g. fresh /login): reset backoff immediately.
                    state.backoff.remove(&*p.ns);
                } else if now_inst < entry.next_try {
                    continue;
                }
            }
            if t.expires_at > now() + margin_secs {
                state.backoff.remove(&*p.ns);
                continue;
            }
            if t.refresh_token.is_none() {
                continue;
            }
            match self.refresh_if_due(p, margin_secs).await {
                Ok(true) => {
                    state.backoff.remove(&*p.ns);
                    refreshed += 1;
                    tracing::debug!("oauth: proactively refreshed {}", p.ns);
                }
                Ok(false) => {
                    if self
                        .load_versioned(&p.ns)
                        .is_some_and(|(_, cur)| cur.expires_at > now() + margin_secs)
                    {
                        state.backoff.remove(&*p.ns);
                    }
                }
                Err(e) => {
                    let cur_version = self.load_versioned(&p.ns).map_or(version, |(v, _)| v);
                    let failures = match state.backoff.get(&*p.ns) {
                        Some(prev) if prev.version == cur_version => {
                            prev.failures.saturating_add(1)
                        }
                        _ => 1,
                    };
                    let delay = backoff_delay(failures);
                    if failures == 1 {
                        tracing::warn!(
                            "oauth: proactive refresh for {} failed (retry in {}s): {e}",
                            p.ns,
                            delay.as_secs()
                        );
                    } else {
                        tracing::debug!(
                            "oauth: proactive refresh for {} failed (#{failures}, retry in {}s): {e}",
                            p.ns,
                            delay.as_secs()
                        );
                    }
                    state.backoff.insert(
                        p.ns.to_string(),
                        BackoffEntry {
                            version: cur_version,
                            failures,
                            next_try: now_inst + delay,
                        },
                    );
                }
            }
        }
        refreshed
    }

    /// Compute the next refresher sleep duration, clamped to `[10s, 60s]`.
    fn next_refresh_delay(
        &self,
        providers: &[Provider],
        margin_secs: u64,
        state: &RefresherState,
    ) -> Duration {
        if !self.is_hub() {
            return REFRESHER_MAX_TICK;
        }
        let mut wait = REFRESHER_MAX_TICK;
        let now_secs = now();
        let now_inst = tokio::time::Instant::now();
        for p in providers {
            let Some((version, t)) = self.load_versioned(&p.ns) else {
                continue;
            };
            if t.refresh_token.is_none() {
                continue;
            }
            if let Some(entry) = state.backoff.get(&*p.ns)
                && entry.version == version
                && entry.next_try > now_inst
            {
                wait = wait.min(entry.next_try.saturating_duration_since(now_inst));
                continue;
            }
            let due_at = t.expires_at.saturating_sub(margin_secs);
            let rem = Duration::from_secs(due_at.saturating_sub(now_secs));
            wait = wait.min(rem);
        }
        wait.clamp(REFRESHER_MIN_TICK, REFRESHER_MAX_TICK)
    }

    /// Spawn a background task that proactively refreshes due grants while this
    /// engine holds the hub lease.
    ///
    /// `providers` is called each cycle so newly added `/login` grants and
    /// account instances are picked up live. Wakes immediately when [`set_hub`]
    /// transitions `false -> true`, backs off per namespace on failure
    /// (`60s -> 1h`, reset on grant version change or hub lease takeover), and
    /// exits cleanly when `shutdown` resolves.
    pub fn spawn_refresher<F, S>(&self, providers: F, shutdown: S) -> JoinHandle<()>
    where
        F: Fn() -> Vec<Provider> + Send + Sync + 'static,
        S: Future<Output = ()> + Send + 'static,
    {
        let store = self.clone();
        tokio::spawn(async move {
            tokio::pin!(shutdown);
            let mut state = RefresherState::default();
            let mut was_hub = store.is_hub();
            loop {
                let is_hub = store.is_hub();
                if is_hub && !was_hub {
                    state.backoff.clear();
                }
                was_hub = is_hub;

                let list = if is_hub { providers() } else { Vec::new() };
                if is_hub {
                    store
                        .refresh_pass(
                            &list,
                            PROACTIVE_REFRESH_MARGIN_SECS,
                            &mut state,
                            tokio::time::Instant::now(),
                        )
                        .await;
                }

                // Register before re-checking `is_hub` so a `false -> true`
                // transition between the pass and `select!` cannot be missed.
                let notified = store.hub_notify().notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !was_hub && store.is_hub() {
                    continue;
                }

                let sleep = store.next_refresh_delay(&list, PROACTIVE_REFRESH_MARGIN_SECS, &state);
                tokio::select! {
                    biased;
                    () = &mut shutdown => break,
                    () = notified => {
                        state.backoff.clear();
                    }
                    () = tokio::time::sleep(sleep) => {}
                }
            }
        })
    }

    /// POST the token endpoint, form or JSON per the flow. The body is never
    /// logged or returned in errors: it carries tokens.
    async fn token_request(
        &self,
        p: &Provider,
        fields: &[(&str, &str)],
        headers: &[(&str, &str)],
        prev: Option<&Tokens>,
    ) -> Result<Tokens, String> {
        let mut req = self
            .http
            .post(&*p.token_url)
            .header(reqwest::header::ACCEPT, "application/json");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req = match p.flow {
            Flow::Code {
                token_body: Body::Json,
                ..
            } => req.json(&fields.iter().copied().collect::<HashMap<_, _>>()),
            _ => req.form(fields),
        };
        let res = req
            .send()
            .await
            .map_err(|e| format!("{}: token endpoint: {e}", p.ns))?;
        let status = res.status();
        let body = res
            .text()
            .await
            .map_err(|e| format!("{}: token endpoint: {e}", p.ns))?;
        if !status.is_success() {
            return Err(format!("{}: token endpoint returned {status}", p.ns));
        }
        let r: TokenResponse =
            serde_json::from_str(&body).map_err(|e| format!("{}: token response: {e}", p.ns))?;
        Ok(Tokens::from_response(r, prev))
    }
}

#[derive(Clone, Debug)]
struct BackoffEntry {
    /// Stored grant version when the failure occurred; a version change resets
    /// backoff immediately (e.g. fresh `/login`).
    version: u32,
    /// Consecutive failures on `version` (1 = logged at `warn`, >1 = `debug`).
    failures: u32,
    /// Earliest instant to retry this namespace.
    next_try: tokio::time::Instant,
}

#[derive(Default)]
struct RefresherState {
    backoff: HashMap<String, BackoffEntry>,
}

/// Exponential backoff `60s -> 120s -> ... -> 1h` for consecutive proactive
/// refresh failures.
fn backoff_delay(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(16);
    let secs = BACKOFF_INITIAL_SECS
        .saturating_mul(1u64 << shift)
        .min(BACKOFF_MAX_SECS);
    Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(claims: serde_json::Value) -> String {
        format!(
            "h.{}.s",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap())
        )
    }

    /// Answer every request on a loopback listener with `body` (JSON, 200).
    async fn fake_token_endpoint(body: String) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        url
    }

    #[tokio::test]
    async fn callback_serves_one_redirect_and_ignores_favicon() {
        let (port, got) = callback(0).await.unwrap();
        let got = tokio::spawn(got);
        let client = reqwest::Client::new();
        let r = client
            .get(format!("http://127.0.0.1:{port}/favicon.ico"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        let r = client
            .get(format!("http://127.0.0.1:{port}/cb?code=abc&state=xyz"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.text().await.unwrap().contains("Logged in"));
        assert_eq!(
            got.await.unwrap().unwrap(),
            format!("http://127.0.0.1:{port}/cb?code=abc&state=xyz")
        );
    }

    #[tokio::test]
    async fn callback_accepts_ipv6_loopback_when_available() {
        if std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
            return;
        }
        let (port, got) = callback(0).await.unwrap();
        let got = tokio::spawn(got);
        let client = reqwest::Client::new();
        let r = client
            .get(format!("http://[::1]:{port}/cb?code=v6&state=xyz"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.text().await.unwrap().contains("Logged in"));
        assert_eq!(
            got.await.unwrap().unwrap(),
            format!("http://127.0.0.1:{port}/cb?code=v6&state=xyz")
        );
    }

    /// `port` is free for another program: a plain bind succeeds.
    fn free(port: u16) -> bool {
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
    }

    #[tokio::test]
    async fn cancel_frees_the_port_and_a_new_login_binds_it() {
        let logins = Logins::default();
        let (port, back) = callback(0).await.unwrap();
        let reported = Arc::new(AtomicBool::new(false));
        let r = reported.clone();
        logins.spawn("anthropic".into(), back, move |_| async move {
            r.store(true, Ordering::SeqCst);
        });
        assert!(!free(port), "the login listens");
        assert!(logins.cancel("anthropic").await);
        assert!(free(port), "cancel closed the listener");
        assert!(!logins.cancel("anthropic").await, "nothing left to cancel");
        let (again, back) = callback(port).await.unwrap();
        assert_eq!(again, port);
        let back = tokio::spawn(back);
        reqwest::get(format!("http://127.0.0.1:{port}/cb?code=c"))
            .await
            .unwrap();
        assert_eq!(
            back.await.unwrap().unwrap(),
            format!("http://127.0.0.1:{port}/cb?code=c")
        );
        assert!(
            !reported.load(Ordering::SeqCst),
            "a cancelled login never reports"
        );
    }

    #[tokio::test]
    async fn a_second_callback_on_the_port_cancels_the_first() {
        let (port, first) = callback(0).await.unwrap();
        let first = tokio::spawn(first);
        let (again, second) = callback(port).await.unwrap();
        assert_eq!(again, port);
        let err = first.await.unwrap().unwrap_err();
        assert!(err.starts_with(CANCELLED), "{err}");
        let second = tokio::spawn(second);
        reqwest::get(format!("http://127.0.0.1:{port}/cb?code=2"))
            .await
            .unwrap();
        assert_eq!(
            second.await.unwrap().unwrap(),
            format!("http://127.0.0.1:{port}/cb?code=2")
        );
        assert!(free(port), "the served callback closed its listener");
    }

    #[tokio::test]
    async fn a_replaced_login_is_aborted_and_never_reports() {
        let logins = Logins::default();
        let (port, first) = callback(0).await.unwrap();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let r = reports.clone();
        logins.spawn("openai".into(), first, move |out| async move {
            r.lock().unwrap().push(("first", out));
        });
        // A second Connect without Cancel: the caller cancels the key, then binds again.
        logins.cancel("openai").await;
        let (_, second) = callback(port).await.unwrap();
        let r = reports.clone();
        let (tx, rx) = oneshot::channel();
        logins.spawn("openai".into(), second, move |out| async move {
            r.lock().unwrap().push(("second", out));
            let _ = tx.send(());
        });
        reqwest::get(format!("http://127.0.0.1:{port}/cb?code=3"))
            .await
            .unwrap();
        rx.await.unwrap();
        let reports = reports.lock().unwrap();
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(reports[0].0, "second");
    }

    #[tokio::test]
    async fn the_port_is_free_after_the_deadline() {
        let (port, back) = callback(0).await.unwrap();
        let timed_out = tokio::time::timeout(Duration::from_millis(50), back).await;
        assert!(timed_out.is_err());
        assert!(free(port));
        assert!(callback(port).await.is_ok());
    }

    #[tokio::test]
    async fn a_port_held_elsewhere_is_named_plainly() {
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = other.local_addr().unwrap().port();
        let Err(err) = callback(port).await else {
            panic!("bound a port another socket holds");
        };
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
        assert!(
            err.to_string().contains("in use by another program"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn login_exchanges_code_saves_and_refresh_keeps_old_refresh_token() {
        let dir = std::env::temp_dir().join(format!("oauth-test-{}", uuid::Uuid::new_v4()));
        let access = jwt(serde_json::json!({
            "exp": now() + 30,  // inside the refresh margin: `access` must refresh
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct_1" }
        }));
        let token_url = fake_token_endpoint(
            serde_json::json!({ "access_token": access, "refresh_token": "r1", "expires_in": 3600 })
                .to_string(),
        )
        .await;
        let p = Provider {
            ns: Cow::Borrowed("test"),
            auth_url: Cow::Borrowed("https://example.com/authorize"),
            token_url: Cow::Owned(token_url),
            client_id: Cow::Borrowed("cid"),
            scopes: Cow::Borrowed("openid"),
            port: 0,
            redirect_host: Cow::Borrowed("127.0.0.1"),
            redirect_path: Cow::Borrowed("/cb"),
            extra_query: &[("x", "1")],
            flow: Flow::Code {
                token_body: Body::Form,
                refresh_headers: &[],
            },
        };
        let store = Store::new(&dir);
        let (url, finish) = store.login(&p).await.unwrap();
        // Callers spawn `finish` before the browser lands; the test does the same.
        let finish = tokio::spawn(finish);
        let url = Url::parse(&url).unwrap();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["x"], "1");
        let redirect = &q["redirect_uri"];
        // The browser lands on the redirect with the code and our state.
        reqwest::get(format!("{redirect}?code=c0de&state={}", q["state"]))
            .await
            .unwrap();
        let t = finish.await.unwrap().unwrap();
        assert_eq!(t.account_id.as_deref(), Some("acct_1"));
        assert_eq!(t.refresh_token.as_deref(), Some("r1"));
        assert_eq!(store.load("test").unwrap(), t);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("oauth/test.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Refresh path: the endpoint omits refresh_token → the old one survives.
        let fresh_access = jwt(serde_json::json!({ "exp": now() + 7200 }));
        let refresh_url = fake_token_endpoint(
            serde_json::json!({ "access_token": fresh_access, "expires_in": 7200 }).to_string(),
        )
        .await;
        let p2 = Provider {
            token_url: Cow::Owned(refresh_url),
            ..p
        };
        let t2 = store.access(&p2).await.unwrap();
        assert_eq!(t2.access_token, fresh_access);
        assert_eq!(t2.refresh_token.as_deref(), Some("r1"));
        assert_eq!(t2.account_id.as_deref(), Some("acct_1"));
        assert!(t2.expires_at > now() + 7000);
        // Fresh tokens are returned as-is.
        assert_eq!(store.access(&p2).await.unwrap(), t2);
        store.remove("test").await.unwrap();
        assert!(store.load("test").is_none());
        store.remove("test").await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Cursor-style: deep link, then poll until the browser is done; refresh
    /// with the refresh token as bearer.
    #[tokio::test]
    async fn poll_login_waits_for_404s_then_takes_the_jwt_pair() {
        let dir = std::env::temp_dir().join(format!("oauth-test-{}", uuid::Uuid::new_v4()));
        let access = jwt(serde_json::json!({ "exp": now() + 7200, "sub": "auth0|user_42" }));
        // Two 404s (pending), then the pair.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let poll_url = format!("http://{}/auth/poll", l.local_addr().unwrap());
        let body = serde_json::json!({ "accessToken": access, "refreshToken": "rt" }).to_string();
        tokio::spawn(async move {
            let mut n = 0;
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                n += 1;
                let resp = if n <= 2 {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let p = Provider {
            token_url: Cow::Owned(poll_url),
            ..CURSOR
        };
        let store = Store::new(&dir);
        let (url, finish) = store.login(&p).await.unwrap();
        let url = Url::parse(&url).unwrap();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(q["mode"], "login");
        assert!(q.contains_key("challenge") && q.contains_key("uuid"));
        let t = finish.await.unwrap();
        assert_eq!(t.access_token, access);
        assert_eq!(t.refresh_token.as_deref(), Some("rt"));
        assert_eq!(t.account_id.as_deref(), Some("user_42"));
        assert_eq!(store.load("cursor").unwrap(), t);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// In-memory [`Grants`]: one version per `ns`, `store` conditional like
    /// the vault. `race` is applied just before the next `store`'s check:
    /// another writer winning between the caller's read and its write.
    #[derive(Default)]
    struct MemGrants {
        rows: parking_lot::Mutex<HashMap<String, (u32, String)>>,
        race: parking_lot::Mutex<Option<(String, u32, Tokens)>>,
        stores: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Grants for MemGrants {
        fn load(&self, ns: &str) -> Option<(u32, String)> {
            self.rows.lock().get(ns).cloned()
        }
        async fn store(&self, ns: &str, json: &str, expected: Option<u32>) -> Result<bool, String> {
            self.stores.fetch_add(1, Ordering::Relaxed);
            let mut rows = self.rows.lock();
            if let Some((ns, v, t)) = self.race.lock().take() {
                rows.insert(ns, (v, serde_json::to_string(&t).unwrap()));
            }
            let cur = rows.get(ns).map(|(v, _)| *v);
            if cur != expected {
                return Ok(false);
            }
            rows.insert(ns.to_owned(), (cur.map_or(1, |v| v + 1), json.to_owned()));
            Ok(true)
        }
        async fn remove(&self, ns: &str) -> Result<(), String> {
            self.rows.lock().remove(ns);
            Ok(())
        }
    }

    fn code_provider(token_url: String) -> Provider {
        Provider {
            ns: Cow::Borrowed("test"),
            auth_url: Cow::Borrowed("https://example.com/authorize"),
            token_url: Cow::Owned(token_url),
            client_id: Cow::Borrowed("cid"),
            scopes: Cow::Borrowed("openid"),
            port: 0,
            redirect_host: Cow::Borrowed("127.0.0.1"),
            redirect_path: Cow::Borrowed("/cb"),
            extra_query: &[],
            flow: Flow::Code {
                token_body: Body::Form,
                refresh_headers: &[],
            },
        }
    }

    fn expiring(refresh: &str) -> Tokens {
        Tokens {
            access_token: "old".into(),
            refresh_token: Some(refresh.into()),
            expires_at: now() + 10,
            account_id: None,
            plan_type: None,
        }
    }

    #[tokio::test]
    async fn non_hub_never_refreshes() {
        let grants = Arc::new(MemGrants::default());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(Arc::new(AtomicBool::new(false)));
        store.save("test", &expiring("r1")).await.unwrap();
        // A token endpoint that would fail loudly if it were ever asked.
        let p = code_provider("http://127.0.0.1:9/token".into());
        let err = store.access(&p).await.unwrap_err();
        assert!(err.contains("hub"), "{err}");
        assert!(!err.contains("token endpoint"), "{err}");
        assert_eq!(grants.stores.load(Ordering::Relaxed), 1, "only the save");
        assert_eq!(store.load("test").unwrap().access_token, "old");
        // A fresh grant is served without the hub.
        let mut fresh = expiring("r1");
        fresh.expires_at = now() + 7200;
        store.save("test", &fresh).await.unwrap();
        assert_eq!(store.access(&p).await.unwrap(), fresh);
    }

    #[tokio::test]
    async fn hub_refresh_with_stale_precondition_re_reads() {
        let grants = Arc::new(MemGrants::default());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(Arc::new(AtomicBool::new(true)));
        store.save("test", &expiring("r1")).await.unwrap();
        let mine = jwt(serde_json::json!({ "exp": now() + 7200 }));
        let p = code_provider(
            fake_token_endpoint(
                serde_json::json!({ "access_token": mine, "expires_in": 7200 }).to_string(),
            )
            .await,
        );
        // Another hub wins version 2 between this engine's read and its write.
        let theirs = Tokens {
            access_token: "theirs".into(),
            refresh_token: Some("r2".into()),
            expires_at: now() + 7000,
            account_id: None,
            plan_type: None,
        };
        *grants.race.lock() = Some(("test".into(), 2, theirs.clone()));
        let got = store.access(&p).await.unwrap();
        assert_eq!(got, theirs, "the loser re-reads the winner's grant");
        assert_eq!(
            grants.load("test").unwrap().0,
            2,
            "no version 3 was written"
        );
        assert_eq!(
            grants.stores.load(Ordering::Relaxed),
            2,
            "save + one refused write"
        );

        // Still fresh: served as is.
        assert_eq!(store.access(&p).await.unwrap(), theirs);

        // Hub, no race: the refresh lands as the next version.
        grants.rows.lock().insert(
            "test".into(),
            (2, serde_json::to_string(&expiring("r2")).unwrap()),
        );
        let got = store.access(&p).await.unwrap();
        assert_eq!(got.access_token, mine);
        assert_eq!(
            got.refresh_token.as_deref(),
            Some("r2"),
            "refresh token survives an omitting endpoint"
        );
        assert_eq!(grants.load("test").unwrap().0, 3);
    }

    /// Configurable loopback token endpoint that counts requests and serves the
    /// current `(status_line, body)` from `response`.
    async fn dynamic_token_endpoint(
        response: Arc<parking_lot::Mutex<(&'static str, String)>>,
    ) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", l.local_addr().unwrap());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_bg = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let (status, body) = response.lock().clone();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        (url, hits)
    }

    fn expiring_in(secs: u64, refresh: Option<&str>) -> Tokens {
        Tokens {
            access_token: "old".into(),
            refresh_token: refresh.map(str::to_owned),
            expires_at: now() + secs,
            account_id: None,
            plan_type: None,
        }
    }

    #[tokio::test]
    async fn proactive_refresh_refreshes_within_margin_on_hub_only() {
        let grants = Arc::new(MemGrants::default());
        let hub = Arc::new(AtomicBool::new(false));
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(hub.clone());
        // Expires in 180s: outside on-demand 60s margin, inside proactive 300s margin.
        store
            .save("test", &expiring_in(180, Some("r1")))
            .await
            .unwrap();
        let fresh_access = jwt(serde_json::json!({ "exp": now() + 7200 }));
        let resp = Arc::new(parking_lot::Mutex::new((
            "200 OK",
            serde_json::json!({ "access_token": fresh_access, "expires_in": 7200 }).to_string(),
        )));
        let (url, hits) = dynamic_token_endpoint(resp).await;
        let p = code_provider(url);

        // Non-hub: neither refresh_if_due nor refresh_due_once touches the endpoint.
        assert!(
            !store
                .refresh_if_due(&p, PROACTIVE_REFRESH_MARGIN_SECS)
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .refresh_due_once(std::slice::from_ref(&p), PROACTIVE_REFRESH_MARGIN_SECS)
                .await,
            0
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(grants.load("test").unwrap().0, 1);

        // Hub: refreshes proactively without any access() call.
        hub.store(true, Ordering::Release);
        assert_eq!(
            store
                .refresh_due_once(std::slice::from_ref(&p), PROACTIVE_REFRESH_MARGIN_SECS)
                .await,
            1
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(grants.load("test").unwrap().0, 2);
        let stored = store.load("test").unwrap();
        assert_eq!(stored.access_token, fresh_access);
        assert_eq!(stored.refresh_token.as_deref(), Some("r1"));

        // Second pass: already fresh, no-op.
        assert_eq!(
            store
                .refresh_due_once(std::slice::from_ref(&p), PROACTIVE_REFRESH_MARGIN_SECS)
                .await,
            0
        );
        assert!(
            !store
                .refresh_if_due(&p, PROACTIVE_REFRESH_MARGIN_SECS)
                .await
                .unwrap()
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn proactive_refresh_skips_grant_without_refresh_token() {
        let grants = Arc::new(MemGrants::default());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(Arc::new(AtomicBool::new(true)));
        store.save("test", &expiring_in(180, None)).await.unwrap();
        let resp = Arc::new(parking_lot::Mutex::new(("200 OK", "{}".to_owned())));
        let (url, hits) = dynamic_token_endpoint(resp).await;
        let p = code_provider(url);

        assert!(
            !store
                .refresh_if_due(&p, PROACTIVE_REFRESH_MARGIN_SECS)
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .refresh_due_once(&[p], PROACTIVE_REFRESH_MARGIN_SECS)
                .await,
            0
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn proactive_refresher_backs_off_on_failure_and_resets_on_new_login() {
        assert_eq!(backoff_delay(1), Duration::from_secs(60));
        assert_eq!(backoff_delay(2), Duration::from_secs(120));
        assert_eq!(backoff_delay(3), Duration::from_secs(240));
        assert_eq!(backoff_delay(7), Duration::from_secs(3600));
        assert_eq!(backoff_delay(20), Duration::from_secs(3600));

        let grants = Arc::new(MemGrants::default());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(Arc::new(AtomicBool::new(true)));
        store
            .save("test", &expiring_in(180, Some("r1")))
            .await
            .unwrap();

        let resp = Arc::new(parking_lot::Mutex::new((
            "400 Bad Request",
            r#"{"error":"invalid_grant"}"#.to_owned(),
        )));
        let (url, hits) = dynamic_token_endpoint(resp.clone()).await;
        let p = code_provider(url);
        let providers = [p];
        let mut state = RefresherState::default();
        let t0 = tokio::time::Instant::now();

        // Failure #1 -> 60s backoff.
        assert_eq!(
            store
                .refresh_pass(&providers, PROACTIVE_REFRESH_MARGIN_SECS, &mut state, t0)
                .await,
            0
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(state.backoff["test"].failures, 1);

        // Still inside 60s window -> skipped.
        assert_eq!(
            store
                .refresh_pass(
                    &providers,
                    PROACTIVE_REFRESH_MARGIN_SECS,
                    &mut state,
                    t0 + Duration::from_secs(59),
                )
                .await,
            0
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // At +60s -> retries, fails again -> 120s backoff (next_try = t0 + 180s).
        assert_eq!(
            store
                .refresh_pass(
                    &providers,
                    PROACTIVE_REFRESH_MARGIN_SECS,
                    &mut state,
                    t0 + Duration::from_secs(60),
                )
                .await,
            0
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(state.backoff["test"].failures, 2);

        // Inside 120s window -> skipped.
        assert_eq!(
            store
                .refresh_pass(
                    &providers,
                    PROACTIVE_REFRESH_MARGIN_SECS,
                    &mut state,
                    t0 + Duration::from_secs(179),
                )
                .await,
            0
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // User runs /login (new version 1 -> 2) and endpoint now succeeds.
        let fresh_access = jwt(serde_json::json!({ "exp": now() + 7200 }));
        *resp.lock() = (
            "200 OK",
            serde_json::json!({ "access_token": fresh_access, "expires_in": 7200 }).to_string(),
        );
        store
            .save("test", &expiring_in(180, Some("r2")))
            .await
            .unwrap();
        assert_eq!(grants.load("test").unwrap().0, 2);

        // Even while still well inside the 120s backoff window (t0 + 65s), the
        // version change resets backoff and refreshes immediately.
        assert_eq!(
            store
                .refresh_pass(
                    &providers,
                    PROACTIVE_REFRESH_MARGIN_SECS,
                    &mut state,
                    t0 + Duration::from_secs(65),
                )
                .await,
            1
        );
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(state.backoff.is_empty());
        assert_eq!(grants.load("test").unwrap().0, 3);
        assert_eq!(store.load("test").unwrap().access_token, fresh_access);
    }

    #[tokio::test]
    async fn proactive_refresh_cas_loser_re_reads() {
        let grants = Arc::new(MemGrants::default());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(Arc::new(AtomicBool::new(true)));
        store
            .save("test", &expiring_in(180, Some("r1")))
            .await
            .unwrap();
        let mine = jwt(serde_json::json!({ "exp": now() + 7200 }));
        let p = code_provider(
            fake_token_endpoint(
                serde_json::json!({ "access_token": mine, "expires_in": 7200 }).to_string(),
            )
            .await,
        );
        let theirs = Tokens {
            access_token: "theirs".into(),
            refresh_token: Some("r2".into()),
            expires_at: now() + 7000,
            account_id: None,
            plan_type: None,
        };
        *grants.race.lock() = Some(("test".into(), 2, theirs.clone()));

        assert_eq!(
            store
                .refresh_due_once(&[p], PROACTIVE_REFRESH_MARGIN_SECS)
                .await,
            1
        );
        assert_eq!(grants.load("test").unwrap().0, 2, "no version 3 written");
        assert_eq!(store.load("test").unwrap(), theirs);
        assert_eq!(grants.stores.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn proactive_refresher_wakes_on_hub_lease_gain_and_exits_on_shutdown() {
        let grants = Arc::new(MemGrants::default());
        let hub = Arc::new(AtomicBool::new(false));
        let hub_notify = Arc::new(Notify::new());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(hub.clone());
        store.hub_notify = Some(hub_notify.clone());
        store
            .save("test", &expiring_in(180, Some("r1")))
            .await
            .unwrap();

        let fresh_access = jwt(serde_json::json!({ "exp": now() + 7200 }));
        let resp = Arc::new(parking_lot::Mutex::new((
            "200 OK",
            serde_json::json!({ "access_token": fresh_access, "expires_in": 7200 }).to_string(),
        )));
        let (url, hits) = dynamic_token_endpoint(resp).await;
        let p = code_provider(url);

        let (tx, rx) = oneshot::channel::<()>();
        let handle = store.spawn_refresher(move || vec![p.clone()], async move {
            let _ = rx.await;
        });

        // While non-hub, nothing refreshes.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(grants.load("test").unwrap().0, 1);

        // Gain hub lease: refresher wakes immediately without waiting for the 60s tick.
        update_hub(&hub, &hub_notify, true);
        let refreshed = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if grants.load("test").is_some_and(|(v, _)| v >= 2) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(refreshed.is_ok(), "refresher did not wake on hub gain");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(store.load("test").unwrap().access_token, fresh_access);

        // Shutdown exits cleanly.
        let _ = tx.send(());
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("refresher did not exit on shutdown")
            .unwrap();
    }

    #[tokio::test]
    async fn proactive_refresher_resets_backoff_on_hub_flip() {
        let grants = Arc::new(MemGrants::default());
        let hub = Arc::new(AtomicBool::new(true));
        let hub_notify = Arc::new(Notify::new());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(hub.clone());
        store.hub_notify = Some(hub_notify.clone());
        store
            .save("test", &expiring_in(180, Some("r1")))
            .await
            .unwrap();

        let resp = Arc::new(parking_lot::Mutex::new((
            "500 Internal Server Error",
            r#"{"error":"temporary"}"#.to_owned(),
        )));
        let (url, hits) = dynamic_token_endpoint(resp.clone()).await;
        let p = code_provider(url);

        let (tx, rx) = oneshot::channel::<()>();
        let handle = store.spawn_refresher(move || vec![p.clone()], async move {
            let _ = rx.await;
        });

        // Wait for the initial failing pass to enter 60s backoff.
        tokio::time::timeout(Duration::from_secs(2), async {
            while hits.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("initial pass did not run");
        // Let the refresher reach its sleep select.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(grants.load("test").unwrap().0, 1);

        // Endpoint recovers; flip hub false -> true to reset backoff immediately.
        let fresh_access = jwt(serde_json::json!({ "exp": now() + 7200 }));
        *resp.lock() = (
            "200 OK",
            serde_json::json!({ "access_token": fresh_access, "expires_in": 7200 }).to_string(),
        );
        update_hub(&hub, &hub_notify, false);
        update_hub(&hub, &hub_notify, true);

        let refreshed = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if grants.load("test").is_some_and(|(v, _)| v >= 2) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(refreshed.is_ok(), "hub flip did not reset backoff");
        assert_eq!(store.load("test").unwrap().access_token, fresh_access);

        let _ = tx.send(());
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("refresher did not exit on shutdown")
            .unwrap();
    }

    #[tokio::test]
    async fn non_hub_access_waits_for_replicated_refresh() {
        let grants = Arc::new(MemGrants::default());
        let mut store = Store::new(Path::new("/unused")).with_grants(Some(grants.clone()));
        store.hub = Some(Arc::new(AtomicBool::new(false)));
        store.hub_notify = Some(Arc::new(Notify::new()));
        store.save("test", &expiring("r1")).await.unwrap();

        // Unreachable endpoint proves non-hub never contacts it.
        let p = code_provider("http://127.0.0.1:9/token".into());
        let fresh = Tokens {
            access_token: "replicated-fresh".into(),
            refresh_token: Some("r2".into()),
            expires_at: now() + 7200,
            account_id: None,
            plan_type: None,
        };
        let grants_bg = grants.clone();
        let fresh_bg = fresh.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            grants_bg.rows.lock().insert(
                "test".into(),
                (2, serde_json::to_string(&fresh_bg).unwrap()),
            );
        });

        let got = tokio::time::timeout(Duration::from_secs(2), store.access(&p))
            .await
            .expect("non-hub access timed out waiting for replicated grant")
            .unwrap();
        assert_eq!(got, fresh);
    }

    #[tokio::test]
    async fn update_hub_notifies_only_on_false_to_true() {
        let flag = AtomicBool::new(true);
        let notify = Notify::new();

        // true -> true: no wake.
        let fut = notify.notified();
        tokio::pin!(fut);
        fut.as_mut().enable();
        update_hub(&flag, &notify, true);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut fut)
                .await
                .is_err()
        );

        // true -> false: no wake.
        update_hub(&flag, &notify, false);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut fut)
                .await
                .is_err()
        );

        // false -> false: no wake.
        update_hub(&flag, &notify, false);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut fut)
                .await
                .is_err()
        );

        // false -> true: wakes!
        update_hub(&flag, &notify, true);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut fut)
                .await
                .is_ok()
        );
    }

    #[test]
    fn tokens_extract_chatgpt_plan_type_from_id_or_access_token() {
        let id_tok = jwt(serde_json::json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_plus",
                "chatgpt_plan_type": "Plus"
            }
        }));
        let parsed = Tokens::from_response(
            TokenResponse {
                access_token: "opaque".into(),
                refresh_token: Some("r1".into()),
                id_token: Some(id_tok),
                expires_in: Some(3600),
                account: None,
            },
            None,
        );
        assert_eq!(parsed.account_id.as_deref(), Some("acct_plus"));
        assert_eq!(parsed.plan_type.as_deref(), Some("plus"));
        assert_eq!(parsed.plan_type().as_deref(), Some("plus"));

        // Refresh omitting id_token preserves the previous plan_type.
        let refreshed = Tokens::from_response(
            TokenResponse {
                access_token: "opaque2".into(),
                refresh_token: None,
                id_token: None,
                expires_in: Some(3600),
                account: None,
            },
            Some(&parsed),
        );
        assert_eq!(refreshed.plan_type().as_deref(), Some("plus"));

        // Legacy grant JSON without `plan_type` deserializes and falls back to access_token claims.
        let legacy_access = jwt(serde_json::json!({
            "exp": now() + 3600,
            "https://api.openai.com/auth": { "chatgpt_plan_type": "free" }
        }));
        let legacy_json = serde_json::json!({
            "access_token": legacy_access,
            "refresh_token": null,
            "expires_at": now() + 3600,
            "account_id": "acct_free"
        });
        let legacy: Tokens = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy.plan_type, None);
        assert_eq!(legacy.plan_type().as_deref(), Some("free"));

        // "unknown" is treated as absent.
        let unknown = Tokens::from_response(
            TokenResponse {
                access_token: jwt(serde_json::json!({
                    "https://api.openai.com/auth": { "chatgpt_plan_type": "unknown" }
                })),
                refresh_token: None,
                id_token: None,
                expires_in: Some(3600),
                account: None,
            },
            None,
        );
        assert_eq!(unknown.plan_type(), None);
    }
}
