//! The HTTP client seam under [`Fetcher`](super::Fetcher) (design doc 122
//! revision 1): one trait, two kinds. [`ClientKind::Reqwest`] is today's
//! client — redirects off, the SSRF-guarded resolver, the same timeouts, a
//! streamed body. [`ClientKind::WreqChrome`] is the same contract over
//! `wreq` with wreq-util's Chrome 148 / macOS emulation profile (TLS + HTTP/2
//! fingerprint, the profile's own UA and `sec-ch-ua*` headers).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::stream::{BoxStream, StreamExt, TryStreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Url;

use super::FetchError;
use super::ssrf::GuardedResolver;

/// Which client answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// Plain `reqwest` (rustls), theuth's own identity.
    Reqwest,
    /// `wreq` with a Chrome emulation profile (TLS + HTTP/2 fingerprint).
    WreqChrome,
}

impl Default for ClientKind {
    /// Today's client.
    fn default() -> Self {
        Self::Reqwest
    }
}

/// When page fetches use the stealth client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Impersonate {
    /// Never: `reqwest` only.
    Never,
    /// `reqwest` first; the stealth client after a diagnosed challenge.
    OnChallenge,
    /// Stealth client on every page fetch (default).
    #[default]
    Always,
}

/// What every client is built from.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `User-Agent` of the `Reqwest` kind (the `WreqChrome` kind sends its profile's).
    pub user_agent: String,
    /// `Accept-Language` value; carried for W1/W5 (the `Reqwest` kind does not send it yet).
    pub accept_language: String,
    /// TCP connect timeout.
    pub connect_timeout: Duration,
    /// Whole-request timeout (what `Fetcher::new_with_timeouts` called `timeout`).
    pub read_timeout: Duration,
    /// Body cap the caller enforces while draining `body`; carried for clients that can pre-cap.
    pub max_body: usize,
    /// The guarded resolver admits the local network (16 §5, amended 2026-11-11).
    pub private: bool,
}

/// Why a client could not be built or a request did not complete.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The kind has no implementation yet.
    #[error("stealth client not built")]
    NotBuilt,
    /// Connect, TLS, read or guard failure; a guard refusal uses [`ClientError::rejected`].
    #[error("{0}")]
    Transport(String),
    /// The client could not be constructed.
    #[error("{0}")]
    Build(String),
}

/// Prefix of a [`ClientError::Transport`] that carries an SSRF-guard refusal
/// (the `Display` of [`FetchError::Rejected`]).
const REJECTED: &str = "rejected: ";

impl ClientError {
    /// A guard refusal from inside the client (the resolver said no): a
    /// `Transport` the `Fetcher` maps back to [`FetchError::Rejected`].
    /// Every `HttpClient` MUST use this for guard refusals.
    #[must_use]
    pub fn rejected(detail: &str) -> Self {
        Self::Transport(format!("{REJECTED}{detail}"))
    }

    /// The guard refusal detail when this is one.
    #[must_use]
    pub fn as_rejected(&self) -> Option<&str> {
        match self {
            Self::Transport(s) => s.strip_prefix(REJECTED),
            Self::NotBuilt | Self::Build(_) => None,
        }
    }

    /// Map a `reqwest` error, surfacing a guard refusal from the resolver.
    pub(super) fn from_reqwest(e: &reqwest::Error) -> Self {
        let mut source = std::error::Error::source(e);
        while let Some(s) = source {
            if let Some(FetchError::Rejected(m)) = s.downcast_ref::<FetchError>() {
                return Self::rejected(m);
            }
            source = s.source();
        }
        Self::Transport(format!("HTTP request failed: {e}"))
    }
}

/// One hop's reply; `body` streams until the caller stops draining it.
pub struct ClientResponse {
    /// HTTP status.
    pub status: u16,
    /// Response headers.
    pub headers: HeaderMap,
    /// The URL that answered (no redirects were followed, so the request URL).
    pub final_url: Url,
    /// Body chunks.
    pub body: BoxStream<'static, Result<Bytes, ClientError>>,
}

/// One GET, no redirects, under the SSRF guard.
#[async_trait::async_trait]
pub trait HttpClient: Send + Sync {
    /// Which kind this is.
    fn kind(&self) -> ClientKind;
    /// One request, redirects NOT followed (the Fetcher's loop re-checks SSRF per hop), extra headers appended after the client's defaults.
    async fn get(
        &self,
        url: &Url,
        headers: &[(HeaderName, HeaderValue)],
    ) -> Result<ClientResponse, ClientError>;
}

/// Build a client of `kind`.
///
/// # Errors
/// [`ClientError::Build`] when `reqwest` / `wreq` refuses the configuration.
pub fn build(kind: ClientKind, cfg: &ClientConfig) -> Result<Arc<dyn HttpClient>, ClientError> {
    match kind {
        ClientKind::Reqwest => Ok(Arc::new(ReqwestClient::new(cfg)?)),
        #[cfg(not(target_os = "ios"))]
        ClientKind::WreqChrome => Ok(Arc::new(WreqChromeClient::new(cfg)?)),
        #[cfg(target_os = "ios")]
        ClientKind::WreqChrome => Err(ClientError::NotBuilt),
    }
}

/// Today's `reqwest` client: `redirect::Policy::none()`, [`GuardedResolver`],
/// `connect_timeout` / whole-request `read_timeout`, `user_agent`.
pub(super) fn reqwest_client(cfg: &ClientConfig) -> Result<reqwest::Client, ClientError> {
    reqwest::Client::builder()
        .user_agent(&cfg.user_agent)
        .timeout(cfg.read_timeout)
        .connect_timeout(cfg.connect_timeout)
        .redirect(reqwest::redirect::Policy::none())
        // Never auto-inflate compressed responses even when workspace feature unification enables
        // reqwest/gzip: `web::fetch` and `webarchive` enforce bounded decompression explicitly.
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .no_zstd()
        .dns_resolver(GuardedResolver {
            private: cfg.private,
            session: None,
        })
        .build()
        .map_err(|e| ClientError::Build(e.to_string()))
}

/// Build a guarded `reqwest::Client` for `session` with `redirect::Policy::none()`, routing
/// through the session's filtering guard proxy when configured or checking every resolved IP
/// against `tools::guard_gate::check_http_resolved_ips` (B4). Returns `Ok(None)` for bare,
/// unguarded, or open-fence sessions so bare sessions stay completely unchanged.
pub(super) fn guarded_reqwest_client_for_session(
    cfg: &ClientConfig,
    session: runtime::SessionId,
) -> Result<Option<reqwest::Client>, ClientError> {
    // Check via `tools::guard_gate::guarded_http_client_for_session` whether `session`
    // is guarded under a non-open fence; if `None`, keep bare behavior unchanged.
    let guarded = tools::guard_gate::guarded_http_client_for_session(session)
        .map_err(|e| ClientError::Build(format!("guarded HTTP client setup failed: {e}")))?;
    if guarded.is_none() {
        return Ok(None);
    }
    let mut builder = reqwest::Client::builder()
        .user_agent(&cfg.user_agent)
        .timeout(cfg.read_timeout)
        .connect_timeout(cfg.connect_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .no_zstd();
    if let Some(proxy_url) = tools::spawn_wrap::spawn_wrap().and_then(|w| w.proxy_url(session)) {
        let proxy = reqwest::Proxy::all(&proxy_url)
            .map_err(|e| ClientError::Build(format!("invalid guard proxy `{proxy_url}`: {e}")))?;
        builder = builder.proxy(proxy);
    } else {
        builder = builder.dns_resolver(GuardedResolver {
            private: cfg.private,
            session: Some(session),
        });
    }
    builder
        .build()
        .map(Some)
        .map_err(|e| ClientError::Build(e.to_string()))
}

/// [`ClientKind::Reqwest`].
pub struct ReqwestClient {
    client: reqwest::Client,
}

impl ReqwestClient {
    /// Build from `cfg` (see [`reqwest_client`]).
    ///
    /// # Errors
    /// [`ClientError::Build`] when `reqwest` refuses the configuration.
    pub fn new(cfg: &ClientConfig) -> Result<Self, ClientError> {
        Ok(Self {
            client: reqwest_client(cfg)?,
        })
    }

    /// Wrap a pre-built `reqwest::Client` (used for per-session guarded clients).
    pub(super) fn from_client(client: reqwest::Client) -> Self {
        Self { client }
    }
}

#[async_trait::async_trait]
impl HttpClient for ReqwestClient {
    fn kind(&self) -> ClientKind {
        ClientKind::Reqwest
    }

    async fn get(
        &self,
        url: &Url,
        headers: &[(HeaderName, HeaderValue)],
    ) -> Result<ClientResponse, ClientError> {
        let mut req = self.client.get(url.as_str());
        for (name, value) in headers {
            req = req.header(name.clone(), value.clone());
        }
        let response = req
            .send()
            .await
            .map_err(|e| ClientError::from_reqwest(&e))?;
        Ok(ClientResponse {
            status: response.status().as_u16(),
            headers: response.headers().clone(),
            final_url: url.clone(),
            body: response
                .bytes_stream()
                .map_err(|e| ClientError::from_reqwest(&e))
                .boxed(),
        })
    }
}

/// [`ClientKind::WreqChrome`]: `wreq` with wreq-util's newest desktop Chrome
/// profile (`Chrome148`, `Platform::MacOS`), redirects off, the same
/// [`GuardedResolver`] behind `wreq`'s resolver hook, `connect_timeout` /
/// whole-request `read_timeout`, no cookie store, the profile's UA and
/// `Accept-Language` from `cfg` when set.
#[cfg(not(target_os = "ios"))]
pub struct WreqChromeClient {
    client: wreq::Client,
}

#[cfg(not(target_os = "ios"))]
impl WreqChromeClient {
    /// Build from `cfg`.
    ///
    /// # Errors
    /// [`ClientError::Build`] when `wreq` refuses the configuration.
    pub fn new(cfg: &ClientConfig) -> Result<Self, ClientError> {
        let emulation = wreq_util::Emulation::builder()
            .profile(wreq_util::Profile::Chrome148)
            .platform(wreq_util::Platform::MacOS)
            .build();
        let mut builder = wreq::Client::builder()
            .emulation(emulation)
            .timeout(cfg.read_timeout)
            .connect_timeout(cfg.connect_timeout)
            .redirect(wreq::redirect::Policy::none())
            .dns_resolver(GuardedWreqResolver {
                private: cfg.private,
            });
        if !cfg.accept_language.is_empty() {
            let value = HeaderValue::from_str(&cfg.accept_language)
                .map_err(|e| ClientError::Build(format!("accept_language: {e}")))?;
            let mut headers = HeaderMap::new();
            headers.insert(reqwest::header::ACCEPT_LANGUAGE, value);
            // Applied after `emulation`, so it replaces the profile's `en-US,en;q=0.9`.
            builder = builder.default_headers(headers);
        }
        Ok(Self {
            client: builder
                .build()
                .map_err(|e| ClientError::Build(e.to_string()))?,
        })
    }
}

/// `wreq` resolver hook over the crate's [`GuardedResolver`] (route A of
/// R1-D1): every hostname resolves through the same guard as the `reqwest`
/// kind; a refusal surfaces as [`FetchError::Rejected`] in the error chain.
#[cfg(not(target_os = "ios"))]
struct GuardedWreqResolver {
    private: bool,
}

#[cfg(not(target_os = "ios"))]
impl wreq::dns::Resolve for GuardedWreqResolver {
    fn resolve(&self, name: wreq::dns::Name) -> wreq::dns::Resolving {
        let parsed = name.as_str().parse::<reqwest::dns::Name>();
        let guard = GuardedResolver {
            private: self.private,
            session: None,
        };
        Box::pin(async move {
            let name = parsed.map_err(|e| {
                Box::new(FetchError::Rejected(format!("invalid hostname: {e}")))
                    as Box<dyn std::error::Error + Send + Sync>
            })?;
            reqwest::dns::Resolve::resolve(&guard, name).await
        })
    }
}

#[cfg(not(target_os = "ios"))]
impl ClientError {
    /// Map a `wreq` error, surfacing a guard refusal from the resolver.
    fn from_wreq(e: &wreq::Error) -> Self {
        let mut source = std::error::Error::source(e);
        while let Some(s) = source {
            if let Some(FetchError::Rejected(m)) = s.downcast_ref::<FetchError>() {
                return Self::rejected(m);
            }
            source = s.source();
        }
        Self::Transport(format!("HTTP request failed: {e}"))
    }
}

#[cfg(not(target_os = "ios"))]
#[async_trait::async_trait]
impl HttpClient for WreqChromeClient {
    fn kind(&self) -> ClientKind {
        ClientKind::WreqChrome
    }

    async fn get(
        &self,
        url: &Url,
        headers: &[(HeaderName, HeaderValue)],
    ) -> Result<ClientResponse, ClientError> {
        let mut req = self.client.get(url.as_str());
        for (name, value) in headers {
            req = req.header(name.clone(), value.clone());
        }
        let response = req.send().await.map_err(|e| ClientError::from_wreq(&e))?;
        Ok(ClientResponse {
            status: response.status().as_u16(),
            headers: response.headers().clone(),
            final_url: url.clone(),
            body: response
                .bytes_stream()
                .map_err(|e| ClientError::from_wreq(&e))
                .boxed(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_round_trips_and_both_kinds_build() {
        let e = ClientError::rejected("private address 10.0.0.1");
        assert_eq!(e.as_rejected(), Some("private address 10.0.0.1"));
        assert_eq!(e.to_string(), "rejected: private address 10.0.0.1");
        assert_eq!(ClientError::Transport("reset".into()).as_rejected(), None);
        let cfg = ClientConfig {
            user_agent: "t".into(),
            accept_language: "en".into(),
            connect_timeout: Duration::from_secs(1),
            read_timeout: Duration::from_secs(1),
            max_body: 1,
            private: false,
        };
        #[cfg(not(target_os = "ios"))]
        assert_eq!(
            build(ClientKind::WreqChrome, &cfg).unwrap().kind(),
            ClientKind::WreqChrome
        );
        #[cfg(target_os = "ios")]
        assert!(matches!(
            build(ClientKind::WreqChrome, &cfg),
            Err(ClientError::NotBuilt)
        ));
        assert_eq!(
            build(ClientKind::Reqwest, &cfg).unwrap().kind(),
            ClientKind::Reqwest
        );
        assert_eq!(
            serde_json::to_value(ClientKind::WreqChrome).unwrap(),
            serde_json::json!("wreq_chrome")
        );
        assert_eq!(Impersonate::default(), Impersonate::Always);
    }
}
