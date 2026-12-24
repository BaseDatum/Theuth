//! The seam between [`GraphClient`](crate::client::GraphClient) and whatever authenticates its
//! requests (design 255 §6): the [`M365Backend`] trait, the [`BackendKind`] a client runs on, and
//! the per-family [`Route`] (Graph or Outlook REST) each backend serves.
//!
//! - [`TokenBackend`]: the adapter over any [`TokenSource`](crate::token::TokenSource): the
//!   browser backend (the desktop's captured Outlook-on-the-web tokens), unchanged on the wire.
//! - [`DirectBackend`]: theuth's own sign-in (authorization code + PKCE, loopback redirect, system
//!   browser) as the public client "Microsoft Graph Command Line Tools"; Graph only.
//!
//! `GraphClient` keeps everything policy-shaped (bases, origin pinning, `Prefer`, 401/429/503
//! rules, paging, the per-resource concurrency cap) and asks the backend for one authenticated
//! HTTP exchange at a time ([`M365Backend::send`]).

pub mod direct;
pub mod token_backend;

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

pub use crate::latch::LatchInfo;
pub use crate::token::Resource;
pub use direct::{DirectBackend, DirectConfig};
pub use token_backend::TokenBackend;

use crate::client::GraphError;

/// Which way theuth reaches Microsoft 365 (`m365.backend`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// Tokens the theuth desktop app captures from Outlook on the web (no app registration).
    #[default]
    Browser,
    /// theuth's own sign-in as "Microsoft Graph Command Line Tools"; Microsoft Graph only.
    Direct,
}

impl BackendKind {
    /// The serde name: `browser` | `direct`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Direct => "direct",
        }
    }

    /// The API a tool family uses on this backend (design 255 §6.2): the browser backend keeps
    /// Outlook REST for mail, calendar and people search (Outlook on the web's Graph token carries
    /// no `Mail.*` / `Calendars.*` scope); the direct backend has Graph tokens only.
    #[must_use]
    pub const fn route(self, family: Family) -> Route {
        match (self, family) {
            (Self::Browser, Family::Mail | Family::Calendar | Family::PeopleSearch) => {
                Route::OutlookRest
            }
            _ => Route::Graph,
        }
    }
}

impl std::fmt::Display for BackendKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which API serves a tool family on the current backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    /// Microsoft Graph v1.0 (`/me/messages`, `/me/calendarView`, ...).
    Graph,
    /// Outlook REST v2.0 (`https://outlook.office.com/api/v2.0`), browser backend only.
    OutlookRest,
}

/// The tool families whose API differs between backends (design 255 §6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    /// Mail read and write.
    Mail,
    /// Calendar read and write.
    Calendar,
    /// People search (Outlook suggestions vs Graph `/me/people`, `/users`).
    PeopleSearch,
    /// Presence (Teams presence host vs Graph `getPresencesByUserId`).
    Presence,
    /// Teams files.
    TeamsFiles,
    /// Meeting recordings and transcripts (Substrate vs Graph `onlineMeetings`).
    Transcripts,
}

/// What Settings and `m365_status` show about a backend. Never carries a token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BackendStatus {
    /// The backend this describes.
    pub kind: BackendKind,
    /// A usable sign-in is known (browser: a token was received and not rejected since; direct:
    /// a refresh token is stored and no failure is latched).
    pub signed_in: bool,
    /// The signed-in account (direct: the id token's `preferred_username`, usually the UPN;
    /// browser: `<tid>:<oid>`, no personal data), when known.
    pub account: Option<String>,
    /// Granted delegated Graph scopes, when known.
    pub scopes: Vec<String>,
    /// The engine-wide sign-in failure latch (fix plan F5), when set.
    pub latched: Option<LatchInfo>,
    /// One sentence for the user: what is missing or what to do.
    pub detail: Option<String>,
}

/// One HTTP exchange for a backend to authenticate and send: everything but `Authorization`.
pub struct AuthedRequest<'a> {
    /// The API the request is for (picks the token).
    pub resource: Resource,
    /// HTTP method.
    pub method: reqwest::Method,
    /// Absolute URL, already checked against the resource's origins by the client.
    pub url: Url,
    /// Every header but `Authorization` (`Accept`, `Prefer`, `ConsistencyLevel`, extras).
    pub headers: HeaderMap,
    /// JSON body, sent with `Content-Type: application/json`.
    pub body: Option<&'a Value>,
}

/// What one [`M365Backend::send`] got back from the wire.
pub struct RawResponse {
    /// The response (any status), or the transport error (the client decides about resending).
    pub outcome: Result<reqwest::Response, reqwest::Error>,
    /// The `scp` claim of the token sent, filled only when Microsoft answered 403 (the client's
    /// missing-permission diagnostic).
    pub token_scopes: Option<String>,
}

/// A way to authenticate Microsoft 365 requests (design 255 §6.1).
#[async_trait::async_trait]
pub trait M365Backend: Send + Sync {
    /// Which backend this is.
    fn kind(&self) -> BackendKind;
    /// The resources this backend can authenticate; a request for another one is refused by the
    /// client before anything is sent.
    fn resources(&self) -> &'static [Resource];
    /// Granted delegated scopes for `resource`, when known. Never starts a sign-in.
    fn scopes(&self, resource: Resource) -> Option<Vec<String>>;
    /// Settings / `m365_status`. Never starts a sign-in or a network call that could prompt.
    async fn status(&self) -> BackendStatus;
    /// One authenticated HTTP exchange. `Err` only when no credential could be had; HTTP error
    /// statuses and transport failures come back in [`RawResponse`].
    async fn send(&self, req: AuthedRequest<'_>) -> Result<RawResponse, GraphError>;
    /// Microsoft rejected the credential of `resource` with a 401 (`claims_challenge`: a CAE
    /// claims challenge); the next [`Self::send`] must use a newly acquired one.
    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool);
}

/// Send `req` with `token` as the bearer: the wire half every token backend shares.
pub(crate) async fn send_with_token(
    http: &reqwest::Client,
    req: AuthedRequest<'_>,
    token: &str,
) -> Result<RawResponse, GraphError> {
    let AuthedRequest {
        method,
        url,
        mut headers,
        body,
        ..
    } = req;
    let mut auth =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            GraphError::Token(crate::token::TokenError::Other(
                "the captured token is malformed".into(),
            ))
        })?;
    auth.set_sensitive(true);
    headers.insert(reqwest::header::AUTHORIZATION, auth);
    let mut rb = http.request(method, url).headers(headers);
    if let Some(b) = body {
        rb = rb.json(b);
    }
    let outcome = rb.send().await;
    let token_scopes = match &outcome {
        Ok(r) if r.status().as_u16() == 403 => crate::token::jwt_scp(token),
        _ => None,
    };
    Ok(RawResponse {
        outcome,
        token_scopes,
    })
}

/// The HTTP client every backend sends with (timeouts and user agent of CONTRACT.md §2).
#[must_use]
pub(crate) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(crate::client::REQUEST_TIMEOUT)
        .connect_timeout(std::time::Duration::from_secs(15))
        .user_agent(format!("theuth-m365/{}", platform::version::get()))
        .build()
        .expect("reqwest client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_keeps_outlook_rest_for_mail_calendar_people_and_direct_is_all_graph() {
        use Family::*;
        for f in [Mail, Calendar, PeopleSearch] {
            assert_eq!(BackendKind::Browser.route(f), Route::OutlookRest, "{f:?}");
        }
        for f in [Presence, TeamsFiles, Transcripts] {
            assert_eq!(BackendKind::Browser.route(f), Route::Graph, "{f:?}");
        }
        for f in [
            Mail,
            Calendar,
            PeopleSearch,
            Presence,
            TeamsFiles,
            Transcripts,
        ] {
            assert_eq!(BackendKind::Direct.route(f), Route::Graph, "{f:?}");
        }
    }

    #[test]
    fn backend_kind_serde_names() {
        assert_eq!(
            serde_json::to_value(BackendKind::Direct).unwrap(),
            serde_json::json!("direct")
        );
        let k: BackendKind = serde_json::from_value(serde_json::json!("browser")).unwrap();
        assert_eq!(k, BackendKind::Browser);
    }
}
