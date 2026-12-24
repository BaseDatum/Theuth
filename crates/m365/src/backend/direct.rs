//! [`DirectBackend`]: theuth signs in to Microsoft 365 itself (design 255 §5.2 option E, owner
//! ruling 2026-12-18) as the public client "Microsoft Graph Command Line Tools"
//! ([`CLIENT_ID`]), with the OAuth 2.0 authorization code flow + PKCE and a loopback redirect
//! opened in the system browser (where the tenant's desktop SSO works). Microsoft Graph only.
//!
//! - **Only the user starts a sign-in** ([`DirectBackend::direct_sign_in`], the Settings button).
//!   A tool call never opens a browser: without a stored grant it fails with
//!   [`GraphError::SignInRequired`] at once.
//! - The **refresh token** is the only thing stored: a vault row `oauth/m365.direct`
//!   ([`GRANT_NS`]) through [`oauth::Grants`]. Access tokens live in memory, per scope set, until
//!   5 minutes before they expire; one refresh at a time.
//! - A refresh Microsoft **rejects** (`invalid_grant`, `interaction_required`, ...) sets the
//!   engine-wide latch until an explicit sign-in (fix plan F5); nothing retries it. A refresh that
//!   cannot reach Microsoft is reported and not latched.
//! - Logs carry the outcome, the AADSTS code and scope names; never a token or a code.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::time::Instant;
use url::Url;

use super::{AuthedRequest, BackendKind, BackendStatus, M365Backend, RawResponse};
use crate::client::GraphError;
use crate::latch::Latch;
use crate::token::{Resource, TokenError, TokenSource};

/// "Microsoft Graph Command Line Tools", the Entra public client the owner's approval covers
/// (admin consent granted in the tenant).
pub const CLIENT_ID: &str = "14d82eec-204b-4c2f-b7e8-296a70dab67e";
/// Microsoft identity platform host; the authority is `<base>/<tenant>/oauth2/v2.0`.
pub const LOGIN_BASE: &str = "https://login.microsoftonline.com";
/// Authority tenant when `m365.direct.tenant_id` is not set: any work or school account.
pub const DEFAULT_TENANT: &str = "organizations";
/// The vault grant namespace (`oauth/m365.direct`).
pub const GRANT_NS: &str = "m365.direct";
/// Delegated Graph scopes the read tools need (design 255 §5.5, transcripts included per owner
/// ruling 5: admin consent assumed).
pub const READ_SCOPES: &[&str] = &[
    "User.Read",
    "People.Read",
    "User.ReadBasic.All",
    "Mail.Read",
    "Calendars.Read",
    "Chat.Read",
    "Files.Read.All",
    "Sites.Read.All",
    "OnlineMeetings.Read",
    "OnlineMeetingArtifact.Read.All",
    "Presence.Read.All",
    "OnlineMeetingTranscript.Read.All",
    "OnlineMeetingRecording.Read.All",
];
/// Added when `m365.writes` is on.
pub const WRITE_SCOPES: &[&str] = &[
    "Mail.ReadWrite",
    "Mail.Send",
    "Calendars.ReadWrite",
    "ChatMessage.Send",
];
/// OpenID Connect scopes every request adds: an id token (the account) and a refresh token.
const OIDC_SCOPES: &[&str] = &["openid", "profile", "offline_access"];
/// Refresh this long before an access token expires (as the browser backend's cache).
const REFRESH_BEFORE: Duration = Duration::from_secs(300);
/// How long [`DirectBackend::direct_sign_in`] waits for the browser.
pub const SIGNIN_TIMEOUT: Duration = oauth::LOGIN_TIMEOUT;

/// `m365.direct:`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DirectConfig {
    /// Entra tenant id or domain for the authority; `null` = `organizations`.
    pub tenant_id: Option<String>,
    /// Delegated Graph scopes to request; `null` = [`READ_SCOPES`] (+ [`WRITE_SCOPES`] when
    /// `m365.writes` is on).
    pub scopes: Option<Vec<String>>,
}

impl DirectConfig {
    /// The authority tenant: [`Self::tenant_id`] or [`DEFAULT_TENANT`].
    #[must_use]
    pub fn tenant(&self) -> &str {
        self.tenant_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(DEFAULT_TENANT)
    }

    /// The Graph scopes a sign-in asks for.
    #[must_use]
    pub fn wanted_scopes(&self, writes: bool) -> Vec<String> {
        match &self.scopes {
            Some(s) if !s.is_empty() => s.clone(),
            _ => READ_SCOPES
                .iter()
                .chain(if writes { WRITE_SCOPES } else { &[] })
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

/// The vault row: the refresh token and what the sign-in said, never an access token.
#[derive(Serialize, Deserialize)]
struct Grant {
    refresh_token: String,
    /// `tid` of the account: refreshes go to that tenant's authority.
    #[serde(default)]
    tenant_id: Option<String>,
    /// `preferred_username` (usually the UPN).
    #[serde(default)]
    account: Option<String>,
    /// `<tid>:<oid>`.
    #[serde(default)]
    account_id: Option<String>,
    /// Scopes the sign-in asked for; refreshes ask for the same.
    #[serde(default)]
    requested: Vec<String>,
    /// Scopes Microsoft granted (the token response's `scope`, Graph prefix stripped).
    #[serde(default)]
    granted: Vec<String>,
}

/// An access token in memory.
struct Cached {
    token: String,
    refresh_at: Instant,
}

/// Where the grant lives.
enum GrantStore {
    /// The engine's vault ([`tools::secrets::oauth_grants`]), looked up per use: it may unseal
    /// after the engine started.
    Vault,
    /// A fixed store (tests).
    Fixed(Arc<dyn oauth::Grants>),
}

impl GrantStore {
    fn get(&self) -> Result<Arc<dyn oauth::Grants>, GraphError> {
        match self {
            Self::Fixed(g) => Ok(g.clone()),
            Self::Vault => {
                if let Some(msg) = ::tools::secrets::sealed() {
                    return Err(GraphError::Other(format!(
                        "the secrets vault is sealed, so the Microsoft 365 sign-in cannot be read: {msg}"
                    )));
                }
                ::tools::secrets::oauth_grants().ok_or_else(|| {
                    GraphError::Other(
                        "this engine has no secrets vault to keep the Microsoft 365 sign-in in"
                            .into(),
                    )
                })
            }
        }
    }
}

/// How a token endpoint call failed.
enum TokenFailure {
    /// Microsoft refused the grant (400/401): only a new interactive sign-in helps.
    Rejected(String),
    /// Microsoft could not be reached, or answered 429/5xx: not a failed sign-in.
    Unreachable(String),
}

/// The token endpoint's answer (Microsoft identity platform v2.0).
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

/// Opens the authorize URL (the system browser; tests replace it).
type Opener = Arc<dyn Fn(&str) + Send + Sync>;

/// theuth's own Microsoft 365 sign-in (see the module docs).
pub struct DirectBackend {
    config: RwLock<DirectConfig>,
    writes: AtomicBool,
    login_base: String,
    http: reqwest::Client,
    grants: GrantStore,
    latch: Arc<Latch>,
    /// Access tokens by scope set (space-joined).
    access: Mutex<HashMap<String, Cached>>,
    /// The scope set Graph requests use (the grant's `requested`), once known.
    key: Mutex<Option<String>>,
    /// One refresh at a time.
    refresh: tokio::sync::Mutex<()>,
    /// Ends the sign-in waiting for the browser when a newer one starts.
    signin: Mutex<Option<Arc<Notify>>>,
    open: Opener,
}

impl DirectBackend {
    /// Against `login.microsoftonline.com`, the grant in the engine's vault, the system browser.
    #[must_use]
    pub fn new(config: DirectConfig, writes: bool, latch: Arc<Latch>) -> Self {
        Self {
            config: RwLock::new(config),
            writes: AtomicBool::new(writes),
            login_base: LOGIN_BASE.to_owned(),
            http: super::http_client(),
            grants: GrantStore::Vault,
            latch,
            access: Mutex::default(),
            key: Mutex::default(),
            refresh: tokio::sync::Mutex::new(()),
            signin: Mutex::default(),
            open: Arc::new(|url: &str| oauth::open_browser(url)),
        }
    }

    /// Another identity platform host (tests: a mock server).
    #[must_use]
    pub fn with_login_base(mut self, base: &str) -> Self {
        self.login_base = base.trim_end_matches('/').to_owned();
        self
    }

    /// Keep the grant in `grants` instead of the vault (tests).
    #[must_use]
    pub fn with_grants(mut self, grants: Arc<dyn oauth::Grants>) -> Self {
        self.grants = GrantStore::Fixed(grants);
        self
    }

    /// Open the authorize URL with `open` instead of the system browser (tests).
    #[must_use]
    pub fn with_opener(mut self, open: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.open = Arc::new(open);
        self
    }

    /// `m365.writes` changed: the next sign-in asks for the write scopes too (or no longer).
    pub fn set_writes(&self, on: bool) {
        self.writes.store(on, Ordering::Relaxed);
    }

    /// `m365.direct` changed: applies to the next sign-in.
    pub fn set_config(&self, config: DirectConfig) {
        *self.config.write() = config;
    }

    /// The Graph scopes the next sign-in asks for.
    #[must_use]
    pub fn wanted_scopes(&self) -> Vec<String> {
        self.config
            .read()
            .wanted_scopes(self.writes.load(Ordering::Relaxed))
    }

    fn token_url(&self, tenant: &str) -> String {
        format!("{}/{tenant}/oauth2/v2.0/token", self.login_base)
    }

    fn load_grant(&self, grants: &dyn oauth::Grants) -> Option<(u32, Grant)> {
        let (v, json) = grants.load(GRANT_NS)?;
        match serde_json::from_str(&json) {
            Ok(g) => Some((v, g)),
            Err(e) => {
                tracing::warn!(target: "m365", error = %e, "oauth/{GRANT_NS}: unreadable grant; ignoring");
                None
            }
        }
    }

    fn cached(&self, key: &str) -> Option<String> {
        self.access
            .lock()
            .get(key)
            .filter(|c| Instant::now() < c.refresh_at)
            .map(|c| c.token.clone())
    }

    fn cache(&self, key: String, r: &TokenResponse) {
        let secs = r
            .expires_in
            .or_else(|| {
                let now = chrono::Utc::now().timestamp().max(0) as u64;
                crate::token::jwt_exp(&r.access_token).map(|e| e.saturating_sub(now))
            })
            .unwrap_or(3600);
        let lifetime = Duration::from_secs(secs);
        let refresh_at = Instant::now() + lifetime.saturating_sub(REFRESH_BEFORE).max(lifetime / 2);
        self.access.lock().insert(
            key,
            Cached {
                token: r.access_token.clone(),
                refresh_at,
            },
        );
    }

    /// A Graph access token: the cached one, else one refresh with the stored grant. Never
    /// interactive.
    async fn access(&self) -> Result<String, GraphError> {
        self.latch.check()?;
        let key = self.key.lock().clone();
        if let Some(t) = key.as_deref().and_then(|k| self.cached(k)) {
            return Ok(t);
        }
        let _one = self.refresh.lock().await;
        self.latch.check()?;
        let grants = self.grants.get()?;
        let Some((version, grant)) = self.load_grant(grants.as_ref()) else {
            return Err(GraphError::SignInRequired {
                reason: "theuth is not signed in to Microsoft 365 (direct sign-in)".into(),
                do_not_retry: true,
            });
        };
        let key = scope_param(&grant.requested);
        *self.key.lock() = Some(key.clone());
        if let Some(t) = self.cached(&key) {
            return Ok(t);
        }
        let tenant = grant
            .tenant_id
            .clone()
            .unwrap_or_else(|| self.config.read().tenant().to_owned());
        let form = [
            ("client_id", CLIENT_ID),
            ("grant_type", "refresh_token"),
            ("refresh_token", grant.refresh_token.as_str()),
            ("scope", key.as_str()),
        ];
        let r = match self.token_request(&tenant, &form).await {
            Ok(r) => r,
            Err(TokenFailure::Rejected(reason)) => {
                tracing::warn!(target: "m365", reason = %reason, "direct sign-in: refresh rejected; latched until the user signs in");
                return Err(self.latch.fail_until_signin(reason).into());
            }
            Err(TokenFailure::Unreachable(why)) => {
                tracing::warn!(target: "m365", error = %why, "direct sign-in: refresh failed");
                return Err(GraphError::Other(format!(
                    "could not refresh the Microsoft 365 sign-in: {why}"
                )));
            }
        };
        self.cache(key, &r);
        if let Some(rt) = r
            .refresh_token
            .as_deref()
            .filter(|rt| *rt != grant.refresh_token)
        {
            let next = Grant {
                refresh_token: rt.to_owned(),
                granted: r
                    .scope
                    .as_deref()
                    .map(graph_scopes)
                    .unwrap_or(grant.granted),
                ..grant
            };
            match serde_json::to_string(&next) {
                Ok(json) => match grants.store(GRANT_NS, &json, Some(version)).await {
                    Ok(true) => {}
                    // Another engine stored a newer one; both stay valid until they expire.
                    Ok(false) => {
                        tracing::debug!(target: "m365", "direct sign-in: grant changed elsewhere; keeping theirs");
                    }
                    Err(e) => {
                        tracing::warn!(target: "m365", error = %e, "direct sign-in: could not store the rotated refresh token");
                    }
                },
                Err(e) => {
                    tracing::warn!(target: "m365", error = %e, "direct sign-in: grant not serializable")
                }
            }
        }
        self.latch.succeed();
        tracing::info!(target: "m365", expires_in_s = r.expires_in.unwrap_or(0), "direct sign-in: access token refreshed");
        Ok(r.access_token)
    }

    /// POST the token endpoint. The body is never logged: it carries tokens.
    async fn token_request(
        &self,
        tenant: &str,
        form: &[(&str, &str)],
    ) -> Result<TokenResponse, TokenFailure> {
        let res = self
            .http
            .post(self.token_url(tenant))
            .header(reqwest::header::ACCEPT, "application/json")
            .form(form)
            .send()
            .await
            .map_err(|e| TokenFailure::Unreachable(e.without_url().to_string()))?;
        let status = res.status().as_u16();
        let body = res
            .text()
            .await
            .map_err(|e| TokenFailure::Unreachable(e.without_url().to_string()))?;
        if (200..300).contains(&status) {
            return serde_json::from_str(&body)
                .map_err(|e| TokenFailure::Unreachable(format!("unreadable token response: {e}")));
        }
        let err: Value = serde_json::from_str(&body).unwrap_or_default();
        let code = err["error"].as_str().unwrap_or("error");
        let reason = match err["error_description"].as_str().map(first_sentence) {
            Some(d) if !d.is_empty() => format!("{code}: {d}"),
            _ => format!("{code} (HTTP {status})"),
        };
        if matches!(status, 400 | 401) {
            Err(TokenFailure::Rejected(reason))
        } else {
            Err(TokenFailure::Unreachable(reason))
        }
    }

    /// The user pressed "Sign in": open the system browser at Microsoft's authorize page, wait
    /// for the loopback redirect ([`SIGNIN_TIMEOUT`]), exchange the code (PKCE), store the
    /// refresh token, clear the latch. A newer call ends an older one still waiting.
    pub async fn direct_sign_in(&self) -> Result<BackendStatus, GraphError> {
        let grants = self.grants.get()?;
        let cancel = Arc::new(Notify::new());
        let old = self.signin.lock().replace(cancel.clone());
        if let Some(old) = old {
            old.notify_one();
        }
        let out = self.sign_in_inner(grants, &cancel).await;
        {
            let mut cur = self.signin.lock();
            if cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
                *cur = None;
            }
        }
        match &out {
            Ok(()) => tracing::info!(target: "m365", "direct sign-in: signed in"),
            Err(e) => tracing::warn!(target: "m365", error = %e, "direct sign-in failed"),
        }
        out?;
        Ok(self.status().await)
    }

    async fn sign_in_inner(
        &self,
        grants: Arc<dyn oauth::Grants>,
        cancel: &Notify,
    ) -> Result<(), GraphError> {
        let pk = oauth::pkce();
        let (port, back) = oauth::callback(0).await.map_err(|e| {
            GraphError::Other(format!("could not open a local port for the sign-in: {e}"))
        })?;
        let redirect = format!("http://localhost:{port}");
        let wanted = self.wanted_scopes();
        let scope = scope_param(&wanted);
        let tenant = self.config.read().tenant().to_owned();
        let known = self
            .load_grant(grants.as_ref())
            .and_then(|(_, g)| g.account);
        let mut url = Url::parse(&format!(
            "{}/{tenant}/oauth2/v2.0/authorize",
            self.login_base
        ))
        .map_err(|e| GraphError::Other(format!("bad sign-in URL: {e}")))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("client_id", CLIENT_ID)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", &redirect)
                .append_pair("response_mode", "query")
                .append_pair("scope", &scope)
                .append_pair("code_challenge", &pk.challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &pk.state);
            match &known {
                Some(a) => q.append_pair("login_hint", a),
                None => q.append_pair("prompt", "select_account"),
            };
        }
        tracing::info!(target: "m365", port, tenant = %tenant, scopes = %wanted.join(" "), "direct sign-in: opening the system browser");
        (self.open)(url.as_str());
        let back = tokio::select! {
            () = cancel.notified() => {
                return Err(GraphError::Other("the sign-in was replaced by a newer one".into()));
            }
            r = tokio::time::timeout(SIGNIN_TIMEOUT, back) => match r {
                Err(_) => {
                    return Err(GraphError::Other(
                        "no answer from the browser within 5 minutes; press Sign in to try again".into(),
                    ));
                }
                Ok(r) => r.map_err(GraphError::Other)?,
            },
        };
        let back =
            Url::parse(&back).map_err(|e| GraphError::Other(format!("bad redirect: {e}")))?;
        let q: HashMap<String, String> = back.query_pairs().into_owned().collect();
        if let Some(e) = q.get("error") {
            let why = q
                .get("error_description")
                .map(|d| first_sentence(d))
                .unwrap_or_default();
            return Err(GraphError::Other(
                format!("Microsoft sign-in returned {e} {why}")
                    .trim_end()
                    .to_owned(),
            ));
        }
        if q.get("state") != Some(&pk.state) {
            return Err(GraphError::Other(
                "the sign-in answer did not match this sign-in (state mismatch)".into(),
            ));
        }
        let code = q
            .get("code")
            .ok_or_else(|| GraphError::Other("the sign-in answer carried no code".into()))?;
        let form = [
            ("client_id", CLIENT_ID),
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", pk.verifier.as_str()),
            ("scope", scope.as_str()),
        ];
        let r = self
            .token_request(&tenant, &form)
            .await
            .map_err(|f| match f {
                TokenFailure::Rejected(why) | TokenFailure::Unreachable(why) => {
                    GraphError::Other(format!("Microsoft refused the sign-in: {why}"))
                }
            })?;
        let Some(rt) = r.refresh_token.clone() else {
            return Err(GraphError::Other(
                "Microsoft returned no refresh token (offline_access not granted)".into(),
            ));
        };
        let id = r.id_token.as_deref();
        let grant = Grant {
            refresh_token: rt,
            tenant_id: id
                .and_then(|t| claim(t, "tid"))
                .or_else(|| claim(&r.access_token, "tid")),
            account: id.and_then(|t| claim(t, "preferred_username")),
            account_id: id
                .and_then(crate::token::jwt_account)
                .or_else(|| crate::token::jwt_account(&r.access_token)),
            granted: r.scope.as_deref().map(graph_scopes).unwrap_or_default(),
            requested: wanted,
        };
        let json = serde_json::to_string(&grant)
            .map_err(|e| GraphError::Other(format!("grant not serializable: {e}")))?;
        let mut stored = false;
        for _ in 0..2 {
            let expected = grants.load(GRANT_NS).map(|(v, _)| v);
            if grants
                .store(GRANT_NS, &json, expected)
                .await
                .map_err(|e| GraphError::Other(format!("could not store the sign-in: {e}")))?
            {
                stored = true;
                break;
            }
        }
        if !stored {
            return Err(GraphError::Other(
                "the stored sign-in changed twice while saving; press Sign in again".into(),
            ));
        }
        self.access.lock().clear();
        let key = scope_param(&grant.requested);
        self.cache(key.clone(), &r);
        *self.key.lock() = Some(key);
        self.latch.clear("direct sign-in");
        Ok(())
    }

    /// Forget the sign-in: the vault grant and every access token. Nothing is sent to Microsoft
    /// (a public client's refresh token cannot be revoked one by one).
    pub async fn sign_out(&self) -> Result<(), GraphError> {
        self.access.lock().clear();
        *self.key.lock() = None;
        let grants = self.grants.get()?;
        grants
            .remove(GRANT_NS)
            .await
            .map_err(|e| GraphError::Other(format!("could not remove the sign-in: {e}")))?;
        self.latch.clear("direct sign-out");
        tracing::info!(target: "m365", "direct sign-in: signed out");
        Ok(())
    }
}

#[async_trait::async_trait]
impl M365Backend for DirectBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Direct
    }

    fn resources(&self) -> &'static [Resource] {
        &[Resource::Graph]
    }

    fn scopes(&self, resource: Resource) -> Option<Vec<String>> {
        if resource != Resource::Graph {
            return None;
        }
        let grants = self.grants.get().ok()?;
        self.load_grant(grants.as_ref()).map(|(_, g)| g.granted)
    }

    async fn status(&self) -> BackendStatus {
        let latched = self.latch.info();
        let mut st = BackendStatus {
            kind: BackendKind::Direct,
            signed_in: false,
            account: None,
            scopes: Vec::new(),
            latched,
            detail: None,
        };
        let grants = match self.grants.get() {
            Ok(g) => g,
            Err(e) => {
                st.detail = Some(e.to_string());
                return st;
            }
        };
        let Some((_, grant)) = self.load_grant(grants.as_ref()) else {
            st.detail =
                Some("Not signed in. Press Sign in to sign in with your browser.".to_owned());
            return st;
        };
        st.signed_in = st.latched.is_none();
        st.account = grant.account;
        let wanted = self.wanted_scopes();
        let missing: Vec<&str> = wanted
            .iter()
            .filter(|w| !grant.granted.iter().any(|g| g.eq_ignore_ascii_case(w)))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            st.detail = Some(format!(
                "This sign-in does not carry: {}. Press Sign in to ask for them.",
                missing.join(", ")
            ));
        }
        st.scopes = grant.granted;
        st
    }

    async fn send(&self, req: AuthedRequest<'_>) -> Result<RawResponse, GraphError> {
        if req.resource != Resource::Graph {
            return Err(direct_unavailable(req.resource));
        }
        let token = self.access().await?;
        super::send_with_token(&self.http, req, &token).await
    }

    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool) {
        // ponytail: a CAE claims challenge is answered with a plain refresh (the claims value is
        // not passed through); a second 401 then asks the user to sign in again.
        let _ = claims_challenge;
        self.invalidate(resource);
    }
}

#[async_trait::async_trait]
impl TokenSource for DirectBackend {
    async fn token(&self, resource: Resource) -> Result<String, TokenError> {
        if resource != Resource::Graph {
            return Err(TokenError::Unavailable(resource));
        }
        self.access().await.map_err(|e| match e {
            GraphError::Token(t) => t,
            GraphError::SignInRequired { reason, .. } => TokenError::SigninFailed {
                reason,
                retry_after_s: None,
            },
            e => TokenError::Other(e.to_string()),
        })
    }

    fn invalidate(&self, resource: Resource) {
        if resource == Resource::Graph {
            self.access.lock().clear();
        }
    }
}

/// What a request gets for a resource its backend does not serve (the direct backend: anything
/// but Graph): [`GraphError::Unserved`], whose message names the direct sign-in (the tools skip
/// the Teams presence host and Substrate on the direct backend, so no fallback needs
/// `TokenError::Unavailable` here).
#[must_use]
pub fn direct_unavailable(res: Resource) -> GraphError {
    GraphError::Unserved { resource: res }
}

/// The `scope` parameter: the OpenID scopes, then `scopes`.
fn scope_param(scopes: &[String]) -> String {
    OIDC_SCOPES
        .iter()
        .copied()
        .chain(scopes.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A token response's `scope` as Graph scope names: `https://graph.microsoft.com/` stripped, the
/// OpenID scopes dropped.
fn graph_scopes(s: &str) -> Vec<String> {
    const PREFIX: &str = "https://graph.microsoft.com/";
    s.split_whitespace()
        .map(|x| match x.get(..PREFIX.len()) {
            Some(p) if p.eq_ignore_ascii_case(PREFIX) => &x[PREFIX.len()..],
            _ => x,
        })
        .filter(|x| {
            !x.is_empty()
                && !OIDC_SCOPES
                    .iter()
                    .chain(&["email"])
                    .any(|o| o.eq_ignore_ascii_case(x))
        })
        .map(str::to_owned)
        .collect()
}

/// An `error_description` up to Entra's trace block, at most 300 characters.
fn first_sentence(d: &str) -> String {
    let d = d.split(['\r', '\n']).next().unwrap_or("");
    let d = d.split(" Trace ID:").next().unwrap_or(d).trim();
    match d.char_indices().nth(300) {
        Some((i, _)) => d[..i].to_owned(),
        None => d.to_owned(),
    }
}

/// A string claim of a JWT, unverified (the id token comes straight from the token endpoint).
fn claim(jwt: &str, name: &str) -> Option<String> {
    use base64::Engine as _;
    let payload = jwt.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v.get(name)?.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// In-memory grants with the vault's CAS semantics.
    #[derive(Default)]
    struct MemGrants(std::sync::Mutex<HashMap<String, (u32, String)>>);

    #[async_trait::async_trait]
    impl oauth::Grants for MemGrants {
        fn load(&self, ns: &str) -> Option<(u32, String)> {
            self.0.lock().unwrap().get(ns).cloned()
        }
        async fn store(&self, ns: &str, json: &str, expected: Option<u32>) -> Result<bool, String> {
            let mut rows = self.0.lock().unwrap();
            let current = rows.get(ns).map(|(v, _)| *v);
            if current != expected {
                return Ok(false);
            }
            rows.insert(ns.to_owned(), (current.unwrap_or(0) + 1, json.to_owned()));
            Ok(true)
        }
        async fn remove(&self, ns: &str) -> Result<(), String> {
            self.0.lock().unwrap().remove(ns);
            Ok(())
        }
    }

    fn jwt(claims: Value) -> String {
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        format!(
            "{}.{}.sig",
            b.encode(br#"{"alg":"none"}"#),
            b.encode(claims.to_string())
        )
    }

    fn seeded(rt: &str) -> Arc<MemGrants> {
        let g = MemGrants::default();
        let json = serde_json::json!({
            "refresh_token": rt,
            "tenant_id": "tid-1",
            "account": "sky@contoso.test",
            "requested": ["User.Read", "Mail.Read"],
            "granted": ["User.Read", "Mail.Read"],
        });
        g.0.lock()
            .unwrap()
            .insert(GRANT_NS.to_owned(), (1, json.to_string()));
        Arc::new(g)
    }

    fn backend(server: &MockServer, grants: Arc<MemGrants>) -> DirectBackend {
        DirectBackend::new(DirectConfig::default(), false, Arc::new(Latch::default()))
            .with_login_base(&server.uri())
            .with_grants(grants)
            .with_opener(|url| panic!("no browser may open here: {url}"))
    }

    #[tokio::test]
    async fn refresh_caches_the_access_token_and_stores_the_rotated_refresh_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/tid-1/oauth2/v2.0/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("refresh_token=rt-1"))
            .and(body_string_contains("offline_access"))
            .and(body_string_contains("Mail.Read"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "token_type": "Bearer",
                "access_token": "at-1",
                "refresh_token": "rt-2",
                "expires_in": 3600,
                "scope": "https://graph.microsoft.com/User.Read https://graph.microsoft.com/Mail.Read",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let grants = seeded("rt-1");
        let d = backend(&server, grants.clone());
        assert_eq!(d.token(Resource::Graph).await.unwrap(), "at-1");
        assert_eq!(d.token(Resource::Graph).await.unwrap(), "at-1");
        let (v, json) = oauth::Grants::load(grants.as_ref(), GRANT_NS).unwrap();
        assert_eq!(v, 2);
        assert!(json.contains("rt-2"), "rotated refresh token stored");
        assert!(!json.contains("at-1"), "access tokens never stored");
    }

    #[tokio::test]
    async fn a_rejected_refresh_latches_and_the_next_call_sends_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/tid-1/oauth2/v2.0/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_grant",
                "error_description": "AADSTS700082: The refresh token has expired due to inactivity.\r\nTrace ID: x\r\nCorrelation ID: y",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let d = backend(&server, seeded("rt-1"));
        for _ in 0..2 {
            match d.access().await {
                Err(GraphError::SignInRequired { reason, .. }) => {
                    assert!(reason.contains("AADSTS700082"), "{reason}");
                    assert!(!reason.contains("Trace ID"), "{reason}");
                }
                other => panic!("expected SignInRequired, got {:?}", other.map(|_| ())),
            }
        }
        let st = d.status().await;
        assert!(!st.signed_in);
        assert!(st.latched.is_some());
    }

    #[tokio::test]
    async fn without_a_grant_a_tool_gets_sign_in_required_and_nothing_is_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let d = backend(&server, Arc::new(MemGrants::default()));
        assert!(matches!(
            d.access().await,
            Err(GraphError::SignInRequired { .. })
        ));
        assert!(!d.status().await.signed_in);
    }

    #[tokio::test]
    async fn an_unreachable_token_endpoint_is_not_latched() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .expect(2)
            .mount(&server)
            .await;
        let d = backend(&server, seeded("rt-1"));
        for _ in 0..2 {
            assert!(matches!(d.access().await, Err(GraphError::Other(_))));
        }
        assert!(d.status().await.latched.is_none());
    }

    #[tokio::test]
    async fn sign_in_exchanges_the_code_with_pkce_and_stores_only_the_refresh_token() {
        let server = MockServer::start().await;
        let id_token = jwt(serde_json::json!({
            "tid": "tid-9", "oid": "oid-9", "preferred_username": "sky@contoso.test",
        }));
        Mock::given(method("POST"))
            .and(path("/organizations/oauth2/v2.0/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code=c-1"))
            .and(body_string_contains("code_verifier="))
            .and(body_string_contains(CLIENT_ID))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "at-9",
                "refresh_token": "rt-9",
                "id_token": id_token,
                "expires_in": 3600,
                "scope": "openid profile offline_access https://graph.microsoft.com/User.Read",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let grants = Arc::new(MemGrants::default());
        let d = DirectBackend::new(
            DirectConfig {
                tenant_id: None,
                scopes: Some(vec!["User.Read".into()]),
            },
            false,
            Arc::new(Latch::default()),
        )
        .with_login_base(&server.uri())
        .with_grants(grants.clone())
        .with_opener(|url| {
            let u = Url::parse(url).unwrap();
            assert_eq!(u.path(), "/organizations/oauth2/v2.0/authorize");
            let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
            assert_eq!(q["client_id"], CLIENT_ID);
            assert_eq!(q["code_challenge_method"], "S256");
            assert_eq!(q["response_type"], "code");
            assert!(q["scope"].contains("offline_access") && q["scope"].contains("User.Read"));
            assert!(q["redirect_uri"].starts_with("http://localhost:"));
            let back = format!(
                "{}/?code=c-1&state={}",
                q["redirect_uri"].replace("localhost", "127.0.0.1"),
                q["state"]
            );
            tokio::spawn(async move {
                let _ = reqwest::get(back).await;
            });
        });
        let st = d.direct_sign_in().await.unwrap();
        assert!(st.signed_in);
        assert_eq!(st.kind, BackendKind::Direct);
        assert_eq!(st.account.as_deref(), Some("sky@contoso.test"));
        assert_eq!(st.scopes, vec!["User.Read".to_owned()]);
        assert_eq!(st.detail, None);
        let (_, json) = oauth::Grants::load(grants.as_ref(), GRANT_NS).unwrap();
        assert!(json.contains("rt-9") && json.contains("tid-9"));
        assert!(!json.contains("at-9"), "access tokens never stored");
        // The exchange's access token is served from memory: no refresh.
        assert_eq!(d.token(Resource::Graph).await.unwrap(), "at-9");
        d.sign_out().await.unwrap();
        assert!(oauth::Grants::load(grants.as_ref(), GRANT_NS).is_none());
        assert!(!d.status().await.signed_in);
    }

    #[test]
    fn graph_scopes_strip_the_prefix_and_openid_scopes() {
        assert_eq!(
            graph_scopes(
                "openid profile offline_access email https://graph.microsoft.com/Mail.Read User.Read"
            ),
            vec!["Mail.Read".to_owned(), "User.Read".to_owned()]
        );
    }

    #[test]
    fn default_scopes_add_writes_only_when_on_and_config_scopes_win() {
        let c = DirectConfig::default();
        assert!(!c.wanted_scopes(false).iter().any(|s| s == "Mail.Send"));
        assert!(c.wanted_scopes(true).iter().any(|s| s == "Mail.Send"));
        assert_eq!(c.tenant(), "organizations");
        let c = DirectConfig {
            tenant_id: Some(" contoso.com ".into()),
            scopes: Some(vec!["User.Read".into()]),
        };
        assert_eq!(c.wanted_scopes(true), vec!["User.Read".to_owned()]);
        assert_eq!(c.tenant(), "contoso.com");
    }
}
