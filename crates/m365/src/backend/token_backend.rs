//! [`TokenBackend`]: an [`M365Backend`] over any [`TokenSource`]. The browser backend is this
//! over [`EngineTokenSource`](crate::host::EngineTokenSource); requests go out exactly as before
//! the seam (one bearer token per attempt, fetched from the source each time).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use parking_lot::Mutex;

use super::{AuthedRequest, BackendKind, BackendStatus, M365Backend, RawResponse};
use crate::client::GraphError;
use crate::latch::Latch;
use crate::token::{Resource, TokenSource};

/// What the last token received for a resource said (claims only; the token is not kept).
#[derive(Clone)]
struct Seen {
    /// Hash of the token string: claims are decoded again only when the token changed.
    hash: u64,
    account: Option<String>,
    scopes: Option<String>,
}

/// [`M365Backend`] over a [`TokenSource`]: every resource the source can supply.
pub struct TokenBackend<T: TokenSource + ?Sized> {
    kind: BackendKind,
    tokens: Arc<T>,
    http: reqwest::Client,
    latch: Option<Arc<Latch>>,
    /// Per [`Resource::ALL`] index.
    seen: Mutex<[Option<Seen>; 4]>,
}

impl<T: TokenSource + ?Sized> TokenBackend<T> {
    /// The browser backend over `tokens`.
    #[must_use]
    pub fn new(tokens: Arc<T>) -> Self {
        Self::with_http(tokens, super::http_client())
    }

    /// [`Self::new`] sending with `http`.
    #[must_use]
    pub fn with_http(tokens: Arc<T>, http: reqwest::Client) -> Self {
        Self {
            kind: BackendKind::Browser,
            tokens,
            http,
            latch: None,
            seen: Mutex::new(Default::default()),
        }
    }

    /// Report `latch` (the engine-wide sign-in failure latch) in [`M365Backend::status`].
    #[must_use]
    pub fn with_latch(mut self, latch: Arc<Latch>) -> Self {
        self.latch = Some(latch);
        self
    }

    /// The token source.
    #[must_use]
    pub fn tokens(&self) -> &Arc<T> {
        &self.tokens
    }

    fn note(&self, resource: Resource, token: &str) {
        let mut h = DefaultHasher::new();
        token.hash(&mut h);
        let hash = h.finish();
        let mut seen = self.seen.lock();
        let slot = &mut seen[index(resource)];
        if slot.as_ref().is_some_and(|s| s.hash == hash) {
            return;
        }
        *slot = Some(Seen {
            hash,
            account: crate::token::jwt_account(token),
            scopes: crate::token::jwt_scp(token),
        });
    }
}

fn index(resource: Resource) -> usize {
    match resource {
        Resource::Graph => 0,
        Resource::Outlook => 1,
        Resource::Presence => 2,
        Resource::Teams => 3,
    }
}

fn split_scopes(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

#[async_trait::async_trait]
impl<T: TokenSource + ?Sized + 'static> M365Backend for TokenBackend<T> {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn resources(&self) -> &'static [Resource] {
        &Resource::ALL
    }

    fn scopes(&self, resource: Resource) -> Option<Vec<String>> {
        self.seen.lock()[index(resource)]
            .as_ref()?
            .scopes
            .as_deref()
            .map(split_scopes)
    }

    async fn status(&self) -> BackendStatus {
        let seen = self.seen.lock().clone();
        let any = seen.iter().flatten().next().is_some();
        let account = seen.iter().flatten().find_map(|s| s.account.clone());
        let scopes = seen[index(Resource::Graph)]
            .as_ref()
            .and_then(|s| s.scopes.as_deref())
            .map(split_scopes)
            .unwrap_or_default();
        let latched = self.latch.as_ref().and_then(|l| l.info());
        let detail = (!any && latched.is_none()).then(|| {
            "The theuth desktop app signs in through Outlook on the web when a Microsoft 365 tool \
             first needs it."
                .to_owned()
        });
        BackendStatus {
            kind: self.kind,
            signed_in: any && latched.is_none(),
            account,
            scopes,
            latched,
            detail,
        }
    }

    async fn send(&self, req: AuthedRequest<'_>) -> Result<RawResponse, GraphError> {
        let resource = req.resource;
        let token = self.tokens.token(resource).await?;
        self.note(resource, &token);
        super::send_with_token(&self.http, req, &token).await
    }

    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool) {
        self.seen.lock()[index(resource)] = None;
        self.tokens
            .invalidate_after_rejection(resource, claims_challenge);
    }
}
