//! [`GraphClient`]: authenticated GET/POST against Microsoft Graph, Outlook REST and Teams
//! presence with the token rules of CONTRACT.md §2: a 401 invalidates the token and retries once
//! with a fresh one (flagging a CAE claims challenge); 429 (any method) and 503/504 (GET and
//! read-only POSTs) honour `Retry-After` (at most 2 retries; over 30 s is returned as
//! [`GraphError::Throttled`]); at most 4 requests per resource run at once;
//! `ConsistencyLevel: eventual` rides along whenever the URL uses `$search`/`$count`; absolute
//! URLs (an `@odata.nextLink`, a caller's full URL) must stay on the resource's own origin, so a
//! response can never point our bearer token somewhere else. Logs carry the resource, method,
//! path (addresses and long ids redacted), status, Graph error code and request id; never a token,
//! never a query string.

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use url::Url;

use crate::backend::{AuthedRequest, BackendKind, Family, M365Backend, Route, TokenBackend};
use crate::token::{Resource, TokenError, TokenSource};

/// Default Microsoft Graph API root.
pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
/// Default Outlook REST API root (the API Outlook on the web itself uses).
pub const OUTLOOK_BASE: &str = "https://outlook.office.com/api/v2.0";
/// Default Teams presence root.
pub const PRESENCE_BASE: &str = "https://presence.teams.microsoft.com";
/// Default Teams Substrate root ([`Resource::Teams`]).
pub const TEAMS_BASE: &str = "https://substrate.office.com";

/// Most 429/503 retries per request.
pub const MAX_THROTTLE_RETRIES: u32 = 2;
/// Longest single `Retry-After` wait honoured.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
/// Most requests in flight per resource.
pub const MAX_CONCURRENT: usize = 4;
/// Overall timeout of one HTTP request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);

/// Hosts (and their subdomains) that are each resource's own, besides the configured base.
fn known_hosts(res: Resource) -> &'static [&'static str] {
    match res {
        Resource::Graph => &["graph.microsoft.com"],
        Resource::Outlook => &[
            "outlook.office.com",
            "outlook.office365.com",
            "outlook.cloud.microsoft",
        ],
        Resource::Presence => &["presence.teams.microsoft.com"],
        Resource::Teams => &["substrate.office.com"],
    }
}

/// A failed request.
#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    /// No token.
    #[error(transparent)]
    Token(TokenError),
    /// The sign-in failed or is missing and only the user can fix it (fix plan F6): tools pass
    /// this on verbatim and must not call Microsoft 365 again until the user signed in.
    #[error("{}", crate::latch::signin_failed_message(.reason))]
    SignInRequired {
        /// Why, in words the user can act on.
        reason: String,
        /// The agent must not retry on its own (always `true` today).
        do_not_retry: bool,
    },
    /// Microsoft answered with an error status.
    #[error("Microsoft 365 answered {status}{}: {message}", code.as_deref().map(|c| format!(" ({c})")).unwrap_or_default())]
    Http {
        /// HTTP status.
        status: u16,
        /// Graph / Outlook `error.code`.
        code: Option<String>,
        /// `error.message`, or the status text.
        message: String,
        /// `request-id` header (or `error.innerError.request-id`), for support.
        request_id: Option<String>,
    },
    /// The installed sign-in does not reach `resource` (the direct sign-in covers Microsoft Graph
    /// only); nothing was sent.
    #[error(
        "the {resource} service is not reachable with theuth's direct Microsoft 365 sign-in (it covers Microsoft Graph only)"
    )]
    Unserved {
        /// The resource the call needed.
        resource: Resource,
    },
    /// Network failure, refused URL, unreadable body.
    #[error("{0}")]
    Other(String),
    /// Microsoft asked to wait longer than the client retries for (`Retry-After` > 30 s).
    #[error("Microsoft 365 is throttling requests; try again in {retry_after_s} s")]
    Throttled {
        /// The `Retry-After` Microsoft sent, in seconds.
        retry_after_s: u64,
    },
}

impl From<TokenError> for GraphError {
    fn from(e: TokenError) -> Self {
        match e {
            TokenError::SigninFailed { reason, .. } => Self::SignInRequired {
                reason,
                do_not_retry: true,
            },
            e => Self::Token(e),
        }
    }
}

impl GraphError {
    /// The HTTP status, if Microsoft answered with one.
    #[must_use]
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// What the model should tell the user: the failure and exactly what to do about it.
    #[must_use]
    pub fn user_message(&self) -> String {
        match self {
            Self::Token(TokenError::NoHost) => "Microsoft 365 is not connected: no theuth desktop app is running on \
                 this computer to sign in with. Open the theuth desktop app and sign in to Microsoft 365 \
                 when prompted, then retry."
                .into(),
            Self::Token(TokenError::NotSignedIn(why)) => format!(
                "Not signed in to Microsoft 365 ({why}). Open the theuth desktop app and sign in to \
                 Microsoft 365 in the window it shows (Outlook on the web), then retry."
            ),
            Self::Token(TokenError::Unavailable(r)) => format!(
                "Outlook on the web is signed in but did not provide a {r} token. Open the theuth desktop \
                 app, open Microsoft 365 sign-in and reload Outlook on the web, then retry."
            ),
            Self::Token(TokenError::Other(why)) => format!(
                "Could not get a Microsoft 365 token: {why}. Open the theuth desktop app and sign in to \
                 Microsoft 365 when prompted, then retry."
            ),
            // `From<TokenError>` turns this into `SignInRequired`; kept for a hand-built value.
            Self::Token(e @ TokenError::SigninFailed { .. }) => e.to_string(),
            Self::SignInRequired { reason, .. } => crate::latch::signin_failed_message(reason),
            Self::Unserved { resource } => format!(
                "This part of Microsoft 365 needs the {resource} service, which theuth's direct \
                 Microsoft 365 sign-in does not reach (it covers Microsoft Graph only; this is not a \
                 sign-in problem, signing in again will not help). To use it, the user can switch \
                 the sign-in method to the theuth desktop app's browser sign-in in theuth Settings › \
                 Integrations › Microsoft 365; otherwise tell the user it is not available with the \
                 direct sign-in."
            ),
            Self::Http {
                status: 401, code, ..
            } => format!(
                "Microsoft 365 rejected the sign-in{} even with a fresh token. Sign out and back in to \
                 Microsoft 365 in the theuth desktop app, then retry.",
                code.as_deref().map(|c| format!(" ({c})")).unwrap_or_default()
            ),
            Self::Http {
                status: 403,
                code,
                message,
                ..
            } => format!(
                "Microsoft 365 refused this request{}: {message}. The Microsoft 365 sign-in theuth \
                 uses (named above) does not carry permission for it (this is not a \
                 sign-in problem; signing in again will not help). Tell the user this part of \
                 Microsoft 365 is not available to theuth for this account.",
                code.as_deref().map(|c| format!(" ({c})")).unwrap_or_default()
            ),
            Self::Http {
                status: 404,
                message,
                ..
            } => format!("Not found in Microsoft 365: {message}. Check the id or name and retry."),
            Self::Http {
                status: 429 | 503, ..
            } => "Microsoft 365 is throttling requests right now. Wait a minute and retry, ideally \
                 with a narrower request."
                .into(),
            Self::Http { .. } => {
                let mut s = self.to_string();
                if let Self::Http {
                    request_id: Some(id),
                    ..
                } = self
                {
                    s.push_str(&format!(" (request-id {id})"));
                }
                s
            }
            Self::Other(why) => format!("Microsoft 365 request failed: {why}"),
            Self::Throttled { retry_after_s } => format!(
                "Microsoft is throttling this mailbox; try again in {retry_after_s} s (ideally with \
                 a narrower request)."
            ),
        }
    }
}

/// One collection read through `@odata.nextLink`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paged {
    /// The items, at most the cap asked for.
    pub items: Vec<Value>,
    /// More items existed than returned (the cap was hit, or a next page was refused).
    pub truncated: bool,
}

/// Authenticated client for Graph, Outlook REST and presence. Cheap to share (`Arc`). The wire
/// half (attaching the credential, sending) is the [`M365Backend`]'s; everything policy-shaped
/// stays here.
pub struct GraphClient {
    /// Per-resource concurrency cap ([`MAX_CONCURRENT`]): the OWA token shares Exchange's
    /// per-mailbox budget with the user's own Outlook tab.
    limits: [tokio::sync::Semaphore; 4],
    backend: Arc<dyn M365Backend>,
    /// What [`Self::route`] answers for (the backend's kind unless [`Self::with_kind`] says).
    kind: BackendKind,
    tokens: Arc<dyn TokenSource>,
    graph_base: Url,
    outlook_base: Url,
    presence_base: Url,
    teams_base: Url,
}

impl GraphClient {
    /// Against the commercial-cloud endpoints.
    #[must_use]
    pub fn new(tokens: Arc<dyn TokenSource>) -> Self {
        Self::with_base(tokens, GRAPH_BASE, OUTLOOK_BASE)
    }

    /// Against `graph_base` (`https://graph.microsoft.com/v1.0`) and `outlook_base`
    /// (`https://outlook.office.com/api/v2.0`): other clouds, and tests (wiremock).
    ///
    /// # Panics
    /// When a base is not an absolute URL (a programming or config error caught at startup).
    #[must_use]
    pub fn with_base(tokens: Arc<dyn TokenSource>, graph_base: &str, outlook_base: &str) -> Self {
        let backend: Arc<dyn M365Backend> = Arc::new(TokenBackend::new(tokens.clone()));
        Self::with_parts(backend, tokens, graph_base, outlook_base)
    }

    /// On `backend`, which also hands out raw tokens ([`Self::tokens`]): the browser backend
    /// ([`TokenBackend`]) or [`DirectBackend`](crate::backend::DirectBackend).
    #[must_use]
    pub fn with_backend<B>(backend: Arc<B>, graph_base: &str, outlook_base: &str) -> Self
    where
        B: M365Backend + TokenSource + 'static,
    {
        let tokens: Arc<dyn TokenSource> = backend.clone();
        Self::with_parts(backend, tokens, graph_base, outlook_base)
    }

    /// On `backend` with `tokens` as the raw-token source ([`Self::tokens`]).
    ///
    /// # Panics
    /// When a base is not an absolute URL.
    #[must_use]
    pub fn with_parts(
        backend: Arc<dyn M365Backend>,
        tokens: Arc<dyn TokenSource>,
        graph_base: &str,
        outlook_base: &str,
    ) -> Self {
        Self {
            limits: std::array::from_fn(|_| tokio::sync::Semaphore::new(MAX_CONCURRENT)),
            kind: backend.kind(),
            backend,
            tokens,
            graph_base: base_url(graph_base),
            outlook_base: base_url(outlook_base),
            presence_base: base_url(PRESENCE_BASE),
            teams_base: base_url(TEAMS_BASE),
        }
    }

    /// Route as backend `kind` would, keeping the token source (tests of the Graph routes on a
    /// fixed token).
    #[must_use]
    pub fn with_kind(mut self, kind: BackendKind) -> Self {
        self.kind = kind;
        self
    }

    /// The backend kind this client routes for.
    #[must_use]
    pub fn kind(&self) -> BackendKind {
        self.kind
    }

    /// Which API serves `family` on this client (design 255 §6.2).
    #[must_use]
    pub fn route(&self, family: Family) -> Route {
        self.kind.route(family)
    }

    /// The backend (status, scopes).
    #[must_use]
    pub fn backend(&self) -> &Arc<dyn M365Backend> {
        &self.backend
    }

    /// Use `presence_base` for [`Resource::Presence`] (tests, other clouds).
    #[must_use]
    pub fn with_presence_base(mut self, presence_base: &str) -> Self {
        self.presence_base = base_url(presence_base);
        self
    }

    /// Use `teams_base` for [`Resource::Teams`] (tests).
    #[must_use]
    pub fn with_teams_base(mut self, teams_base: &str) -> Self {
        self.teams_base = base_url(teams_base);
        self
    }

    /// The API root of `res`.
    #[must_use]
    pub fn base(&self, res: Resource) -> &Url {
        match res {
            Resource::Graph => &self.graph_base,
            Resource::Outlook => &self.outlook_base,
            Resource::Presence => &self.presence_base,
            Resource::Teams => &self.teams_base,
        }
    }

    /// The token source (for tools that need a raw token check).
    #[must_use]
    pub fn tokens(&self) -> &Arc<dyn TokenSource> {
        &self.tokens
    }

    /// GET JSON. `path_or_url` is relative to the resource's API root (`/me/calendars?$top=10`)
    /// or an absolute URL on the resource's own origin. Sends `Prefer: outlook.timezone="UTC"`.
    pub async fn get_json(&self, res: Resource, path_or_url: &str) -> Result<Value, GraphError> {
        self.get_json_with(res, path_or_url, &[]).await
    }

    /// [`Self::get_json`] with extra request headers (e.g. another `Prefer`).
    pub async fn get_json_with(
        &self,
        res: Resource,
        path_or_url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Value, GraphError> {
        let url = self.resolve(res, path_or_url)?;
        let resp = self
            .send(
                res,
                reqwest::Method::GET,
                url,
                None,
                "application/json",
                headers,
            )
            .await?;
        json_body(resp).await
    }

    /// POST JSON for a request that only reads (Graph `/search/query`, `getSchedule`,
    /// `findMeetingTimes`, a `$batch` of GETs): like [`Self::post_json`], but also resent after a
    /// 503/504 or a transport error.
    pub async fn post_json_read_only(
        &self,
        res: Resource,
        path: &str,
        body: &Value,
    ) -> Result<Value, GraphError> {
        let url = self.resolve(res, path)?;
        let resp = self
            .send_inner(
                res,
                reqwest::Method::POST,
                url,
                Some(body),
                "application/json",
                &[],
                true,
            )
            .await?;
        json_body(resp).await
    }

    /// POST JSON. Resent only after a 429 (Microsoft did not act); a 503/504 is returned, since
    /// the POST may have taken effect. Use [`Self::post_json_read_only`] for query POSTs.
    pub async fn post_json(
        &self,
        res: Resource,
        path: &str,
        body: &Value,
    ) -> Result<Value, GraphError> {
        let url = self.resolve(res, path)?;
        let resp = self
            .send(
                res,
                reqwest::Method::POST,
                url,
                Some(body),
                "application/json",
                &[],
            )
            .await?;
        json_body(resp).await
    }

    /// GET raw bytes with `Accept: accept`: `(content-type, bytes)`.
    pub async fn get_bytes(
        &self,
        res: Resource,
        path_or_url: &str,
        accept: &str,
    ) -> Result<(String, Vec<u8>), GraphError> {
        let url = self.resolve(res, path_or_url)?;
        let resp = self
            .send(res, reqwest::Method::GET, url, None, accept, &[])
            .await?;
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| GraphError::Other(format!("reading the response: {e}")))?;
        Ok((ct, bytes.to_vec()))
    }

    /// Read a collection: `value` arrays across `@odata.nextLink` pages, at most `max_items`.
    /// A next link is followed only on the origin that served the page it came with.
    pub async fn paged(
        &self,
        res: Resource,
        path: &str,
        max_items: usize,
    ) -> Result<Paged, GraphError> {
        self.paged_with(res, path, max_items, &[]).await
    }

    /// [`Self::paged`] with extra request headers.
    pub async fn paged_with(
        &self,
        res: Resource,
        path: &str,
        max_items: usize,
        headers: &[(&str, &str)],
    ) -> Result<Paged, GraphError> {
        let mut url = self.resolve(res, path)?;
        let mut out = Paged::default();
        loop {
            let resp = self
                .send(
                    res,
                    reqwest::Method::GET,
                    url.clone(),
                    None,
                    "application/json",
                    headers,
                )
                .await?;
            let page = json_body(resp).await?;
            let values = match page.get("value") {
                Some(Value::Array(a)) => a.clone(),
                Some(_) | None => {
                    return Err(GraphError::Other(format!(
                        "{} answered without a `value` list",
                        url.path()
                    )));
                }
            };
            let room = max_items.saturating_sub(out.items.len());
            if values.len() > room {
                out.truncated = true;
            }
            out.items.extend(values.into_iter().take(room));
            let next = page
                .get("@odata.nextLink")
                .or_else(|| page.get("odata.nextLink"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let Some(next) = next else { break };
            if out.items.len() >= max_items {
                out.truncated = true;
                break;
            }
            match url.join(next) {
                Ok(n) if same_origin(&n, &url) => url = n,
                _ => {
                    tracing::warn!(target: "m365", %res, path = url.path(), "refusing @odata.nextLink to another origin; stopping");
                    out.truncated = true;
                    break;
                }
            }
        }
        Ok(out)
    }

    /// `path_or_url` as an absolute URL on `res`'s own origin.
    fn resolve(&self, res: Resource, path_or_url: &str) -> Result<Url, GraphError> {
        let base = self.base(res);
        if path_or_url.starts_with("https://") || path_or_url.starts_with("http://") {
            let url =
                Url::parse(path_or_url).map_err(|e| GraphError::Other(format!("bad URL: {e}")))?;
            if self.allowed(res, &url) {
                return Ok(url);
            }
            tracing::warn!(target: "m365", %res, host = url.host_str().unwrap_or("?"), "refusing to send a token to a foreign origin");
            return Err(GraphError::Other(format!(
                "refusing to send a {res} token to {}",
                url.host_str().unwrap_or("an unknown host")
            )));
        }
        let mut s = base.as_str().trim_end_matches('/').to_owned();
        if !path_or_url.starts_with('/') {
            s.push('/');
        }
        s.push_str(path_or_url);
        Url::parse(&s).map_err(|e| GraphError::Other(format!("bad path {path_or_url}: {e}")))
    }

    /// Whether `url` is on `res`'s configured base origin, or https on one of its known hosts.
    fn allowed(&self, res: Resource, url: &Url) -> bool {
        if same_origin(url, self.base(res)) {
            return true;
        }
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.host_str().is_some_and(|h| {
                let h = h.to_ascii_lowercase();
                known_hosts(res)
                    .iter()
                    .any(|k| h == *k || h.ends_with(&format!(".{k}")))
            })
    }

    #[allow(clippy::too_many_arguments)]
    async fn send(
        &self,
        res: Resource,
        method: reqwest::Method,
        url: Url,
        body: Option<&Value>,
        accept: &str,
        extra: &[(&str, &str)],
    ) -> Result<reqwest::Response, GraphError> {
        // Only GET (and `post_json_read_only`) may be resent after a 503/504 or a transport error:
        // Microsoft may already have acted on anything else. 429 means it did not.
        let idempotent = method == reqwest::Method::GET;
        self.send_inner(res, method, url, body, accept, extra, idempotent)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_inner(
        &self,
        res: Resource,
        method: reqwest::Method,
        url: Url,
        body: Option<&Value>,
        accept: &str,
        extra: &[(&str, &str)],
        idempotent: bool,
    ) -> Result<reqwest::Response, GraphError> {
        let mut retried_401 = false;
        let mut retried_transport = false;
        let mut throttled = 0;
        let eventual = needs_eventual(&url);
        let log_path = redact_path(url.path());
        if !self.backend.resources().contains(&res) {
            return Err(crate::backend::direct::direct_unavailable(res));
        }
        let _permit = self.limits[res_index(res)]
            .acquire()
            .await
            .map_err(|_| GraphError::Other("the Microsoft 365 client is shutting down".into()))?;
        loop {
            let mut headers = HeaderMap::new();
            headers.insert(
                reqwest::header::ACCEPT,
                HeaderValue::from_str(accept).unwrap_or_else(|_| HeaderValue::from_static("*/*")),
            );
            // One `Prefer` header, preferences joined with `, ` (Graph convention): UTC times;
            // on Graph, ids that survive folder moves between tool calls; then the caller's.
            let mut prefer = vec!["outlook.timezone=\"UTC\""];
            if res == Resource::Graph {
                prefer.push("IdType=\"ImmutableId\"");
            }
            prefer.extend(
                extra
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("prefer"))
                    .map(|(_, v)| *v),
            );
            if let Ok(v) = HeaderValue::from_str(&prefer.join(", ")) {
                headers.insert(HeaderName::from_static("prefer"), v);
            }
            if eventual {
                headers.insert(
                    HeaderName::from_static("consistencylevel"),
                    HeaderValue::from_static("eventual"),
                );
            }
            for (k, v) in extra
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("prefer"))
            {
                if let (Ok(k), Ok(v)) = (HeaderName::try_from(*k), HeaderValue::from_str(v)) {
                    headers.append(k, v);
                }
            }
            let started = Instant::now();
            let sent = self
                .backend
                .send(AuthedRequest {
                    resource: res,
                    method: method.clone(),
                    url: url.clone(),
                    headers,
                    body,
                })
                .await?;
            let token_scopes = sent.token_scopes;
            let resp = match sent.outcome {
                Ok(r) => r,
                Err(e) => {
                    let e = e.without_url();
                    if idempotent && !retried_transport && !e.is_timeout() {
                        retried_transport = true;
                        tracing::info!(target: "m365", %res, %method, path = %log_path, error = %e, "transport error; retrying once");
                        continue;
                    }
                    tracing::warn!(target: "m365", %res, %method, path = %log_path, error = %e, "request failed");
                    return Err(GraphError::Other(format!(
                        "could not reach Microsoft 365: {e}"
                    )));
                }
            };
            let status = resp.status().as_u16();
            if resp.status().is_success() {
                tracing::debug!(target: "m365", %res, %method, path = %log_path, status, ms = started.elapsed().as_millis() as u64, "ok");
                return Ok(resp);
            }
            if status == 401 && !retried_401 {
                let challenge = auth_challenge(resp.headers());
                let claims = challenge.as_ref().is_some_and(|c| c.claims);
                tracing::info!(
                    target: "m365",
                    %res,
                    %method,
                    path = %log_path,
                    www_authenticate_error = challenge.as_ref().and_then(|c| c.error.as_deref()).unwrap_or("-"),
                    claims_challenge = claims,
                    "401: invalidating token and retrying once with a new one"
                );
                retried_401 = true;
                self.backend.invalidate_after_rejection(res, claims);
                continue;
            }
            if status == 401 && self.backend.kind() == BackendKind::Direct {
                // A fresh token from the stored sign-in was rejected too: only the user can help.
                let err = http_error(resp).await;
                tracing::warn!(target: "m365", %res, %method, path = %log_path, error = %err, "401 with a fresh direct sign-in token");
                return Err(GraphError::SignInRequired {
                    reason: format!(
                        "Microsoft 365 rejected the direct sign-in even with a fresh token ({err})"
                    ),
                    do_not_retry: true,
                });
            }
            let retryable = status == 429 || (matches!(status, 503 | 504) && idempotent);
            if retryable {
                let hinted = retry_after(resp.headers());
                if let Some(wait) = hinted.filter(|w| *w > MAX_RETRY_AFTER) {
                    tracing::warn!(target: "m365", %res, %method, path = %log_path, status, retry_after_s = wait.as_secs(), "throttled beyond the retry cap; not retrying");
                    return Err(GraphError::Throttled {
                        retry_after_s: wait.as_secs(),
                    });
                }
                if throttled < MAX_THROTTLE_RETRIES {
                    throttled += 1;
                    let wait = hinted.unwrap_or(Duration::from_secs(2 * u64::from(throttled)));
                    tracing::info!(target: "m365", %res, %method, path = %log_path, status, wait_ms = wait.as_millis() as u64, attempt = throttled, "throttled; retrying");
                    tokio::time::sleep(wait).await;
                    continue;
                }
            }
            let mut err = http_error(resp).await;
            if let GraphError::Http {
                status,
                code,
                message,
                request_id,
            } = &mut err
            {
                let scopes = if *status == 403 {
                    token_scopes.clone().unwrap_or_default()
                } else {
                    String::new()
                };
                tracing::warn!(
                    target: "m365",
                    %res,
                    %method,
                    path = %log_path,
                    status = *status,
                    code = code.as_deref().unwrap_or("-"),
                    request_id = request_id.as_deref().unwrap_or("-"),
                    token_scopes = %scopes,
                    message = %truncate(message, 300),
                    "request failed"
                );
                if *status == 403 {
                    let (signin, holder) = match self.backend.kind() {
                        BackendKind::Browser => (
                            "the theuth desktop app's browser sign-in (Outlook on the web)",
                            "the token Outlook on the web holds",
                        ),
                        BackendKind::Direct => (
                            "theuth's direct Microsoft 365 sign-in",
                            "the direct sign-in's token",
                        ),
                    };
                    if scopes.is_empty() {
                        message.push_str(&format!(" (sign-in in use: {signin})"));
                    } else {
                        message.push_str(&format!(
                            " (sign-in in use: {signin}; {holder} for {res} carries: {scopes})"
                        ));
                    }
                }
            }
            return Err(err);
        }
    }
}

fn res_index(res: Resource) -> usize {
    match res {
        Resource::Graph => 0,
        Resource::Outlook => 1,
        Resource::Presence => 2,
        Resource::Teams => 3,
    }
}

/// A URL path for the log: segments holding an address (`@`) or longer than 40 characters (ids,
/// names) become `…`, so a log line never names a colleague or a subject.
#[must_use]
pub fn redact_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            if seg.contains('@') || seg.to_ascii_lowercase().contains("%40") || seg.len() > 40 {
                "…"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// What a 401's `WWW-Authenticate` said.
struct Challenge {
    /// The `error="…"` value.
    error: Option<String>,
    /// A CAE claims challenge (`error="insufficient_claims"` or a `claims=` parameter).
    claims: bool,
}

fn auth_challenge(h: &HeaderMap) -> Option<Challenge> {
    let v = h
        .get_all(reqwest::header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(", ");
    if v.is_empty() {
        return None;
    }
    let error = v.split(',').find_map(|part| {
        let part = part.trim();
        let part = part.strip_prefix("Bearer ").unwrap_or(part).trim();
        part.strip_prefix("error=")
            .map(|e| e.trim_matches('"').to_owned())
    });
    let claims = error.as_deref() == Some("insufficient_claims")
        || v.split(',').any(|p| p.trim().starts_with("claims="));
    Some(Challenge { error, claims })
}

fn base_url(s: &str) -> Url {
    Url::parse(s.trim_end_matches('/')).unwrap_or_else(|e| panic!("m365 base URL {s:?}: {e}"))
}

/// Same scheme, host and port.
fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
        && a.username().is_empty()
        && a.password().is_none()
}

/// `$search` / `$count` in the query (raw or percent-encoded).
fn needs_eventual(url: &Url) -> bool {
    url.query_pairs()
        .any(|(k, _)| k == "$search" || k == "$count")
        || url.path().ends_with("/$count")
}

fn retry_after(h: &HeaderMap) -> Option<Duration> {
    let v = h.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = chrono::DateTime::parse_from_rfc2822(v).ok()?;
    let delta = when.timestamp_millis() - chrono::Utc::now().timestamp_millis();
    Some(Duration::from_millis(delta.max(0) as u64))
}

async fn json_body(resp: reqwest::Response) -> Result<Value, GraphError> {
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| GraphError::Other(format!("reading the response: {e}")))?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| GraphError::Other(format!("Microsoft 365 sent unreadable JSON: {e}")))
}

async fn http_error(resp: reqwest::Response) -> GraphError {
    let status = resp.status();
    let header_id = ["request-id", "client-request-id", "x-ms-request-id"]
        .iter()
        .find_map(|h| resp.headers().get(*h)?.to_str().ok().map(str::to_owned));
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    let err = body.get("error");
    let code = err
        .and_then(|e| e.get("code"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let message = err
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| status.canonical_reason().unwrap_or("error").to_owned());
    let inner_id = err
        .and_then(|e| e.get("innerError").or_else(|| e.get("innererror")))
        .and_then(|i| i.get("request-id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    GraphError::Http {
        status: status.as_u16(),
        code,
        message,
        request_id: header_id.or(inner_id),
    }
}

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::backend::{BackendStatus, RawResponse};

    /// A Graph-only backend of `kind` on a fixed token, counting sends.
    struct GraphOnly {
        kind: BackendKind,
        http: reqwest::Client,
        sends: AtomicUsize,
    }

    impl GraphOnly {
        fn new(kind: BackendKind) -> Arc<Self> {
            Arc::new(Self {
                kind,
                http: crate::backend::http_client(),
                sends: AtomicUsize::new(0),
            })
        }
    }

    #[async_trait::async_trait]
    impl M365Backend for GraphOnly {
        fn kind(&self) -> BackendKind {
            self.kind
        }
        fn resources(&self) -> &'static [Resource] {
            &[Resource::Graph]
        }
        fn scopes(&self, _: Resource) -> Option<Vec<String>> {
            None
        }
        async fn status(&self) -> BackendStatus {
            BackendStatus {
                kind: self.kind,
                signed_in: true,
                account: None,
                scopes: Vec::new(),
                latched: None,
                detail: None,
            }
        }
        async fn send(&self, req: AuthedRequest<'_>) -> Result<RawResponse, GraphError> {
            self.sends.fetch_add(1, Ordering::SeqCst);
            crate::backend::send_with_token(&self.http, req, "tok").await
        }
        fn invalidate_after_rejection(&self, _: Resource, _: bool) {}
    }

    #[async_trait::async_trait]
    impl TokenSource for GraphOnly {
        async fn token(&self, _: Resource) -> Result<String, TokenError> {
            Ok("tok".into())
        }
        fn invalidate(&self, _: Resource) {}
    }

    #[tokio::test]
    async fn a_resource_the_backend_does_not_serve_is_unserved_and_nothing_is_sent() {
        let b = GraphOnly::new(BackendKind::Direct);
        let c = GraphClient::with_backend(b.clone(), GRAPH_BASE, OUTLOOK_BASE);
        let err = c
            .get_json(Resource::Outlook, "/me/messages")
            .await
            .expect_err("outlook on a graph-only backend");
        assert!(matches!(
            err,
            GraphError::Unserved {
                resource: Resource::Outlook
            }
        ));
        let msg = err.user_message();
        assert!(!msg.contains("Outlook on the web"), "{msg}");
        assert!(
            msg.contains("Settings › Integrations › Microsoft 365"),
            "{msg}"
        );
        assert_eq!(b.sends.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_second_401_on_the_direct_backend_asks_the_user_to_sign_in() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401))
            .expect(2)
            .mount(&server)
            .await;
        let b = GraphOnly::new(BackendKind::Direct);
        let c = GraphClient::with_backend(b.clone(), &server.uri(), &server.uri());
        let err = c.get_json(Resource::Graph, "/me").await.expect_err("401");
        assert!(
            matches!(
                err,
                GraphError::SignInRequired {
                    do_not_retry: true,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(b.sends.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn with_kind_changes_the_routes_and_keeps_the_backend() {
        let c = GraphClient::with_backend(
            GraphOnly::new(BackendKind::Browser),
            GRAPH_BASE,
            OUTLOOK_BASE,
        );
        assert_eq!(c.route(Family::Mail), Route::OutlookRest);
        let c = c.with_kind(BackendKind::Direct);
        assert_eq!(c.kind(), BackendKind::Direct);
        assert_eq!(c.route(Family::Mail), Route::Graph);
        assert_eq!(c.backend().kind(), BackendKind::Browser);
    }
}
