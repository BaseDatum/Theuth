//! [`EngineTokenSource`]: the engine's [`TokenSource`], fed by the desktop app over the event
//! feed + RPC round trip of [`crate::wire`]. One request per resource at a time (concurrent tool
//! calls share it); tokens are cached in memory until [`REFRESH_BEFORE`] before they expire.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use runtime::Runtime;

use crate::token::{Resource, TokenError, TokenSource, jwt_aud, jwt_exp};
use crate::wire::{
    M365TokenAnswer, M365TokenFailure, M365TokenInvalidate, M365TokenRequest, M365TokenRequestId,
};

/// No `Claimed` (or terminal answer) within this → [`TokenError::NoHost`].
pub const CLAIM_WAIT: Duration = Duration::from_secs(3);
/// How long a claimed request may take (the user may have to sign in).
pub const CLAIMED_WAIT: Duration = Duration::from_secs(180);
/// A cached token is refreshed this long before it expires.
pub const REFRESH_BEFORE: Duration = Duration::from_secs(120);
/// Lifetime assumed for a token with neither a JWT `exp` nor an `expires_at_ms`.
pub const UNKNOWN_LIFETIME: Duration = Duration::from_secs(300);

/// One waiting request: where its answers go and who claimed it.
struct Pending {
    tx: tokio::sync::mpsc::UnboundedSender<M365TokenAnswer>,
    claimer: Option<String>,
}

/// The engine's waiting requests, a [`Runtime`] extension shared by the token source and the
/// RPC handler.
#[derive(Clone, Default)]
struct Requests(Arc<Mutex<HashMap<M365TokenRequestId, Pending>>>);

fn requests(rt: &Runtime) -> Requests {
    rt.extension(Requests::default)
}

/// The desktop's answer `answer` from connection `by` (RPC `m365_token_answer`). `true` while the
/// request was pending and the answer was taken: the first `Claimed` binds the request to `by`,
/// later ones are refused; `Token`/`Failed` resolve it from the claimer, or from anyone while
/// unclaimed.
pub fn answer(rt: &Runtime, id: M365TokenRequestId, answer: M365TokenAnswer, by: &str) -> bool {
    let reqs = requests(rt);
    let mut map = reqs.0.lock();
    let Some(p) = map.get_mut(&id) else {
        tracing::debug!(target: "m365", ?id, by, "token answer for no pending request");
        return false;
    };
    match (&answer, p.claimer.as_deref()) {
        (M365TokenAnswer::Claimed { .. }, Some(_)) => return false,
        (M365TokenAnswer::Claimed { client }, None) => {
            tracing::info!(target: "m365", ?id, by, client, "token request claimed by desktop");
            p.claimer = Some(by.to_owned());
            return p.tx.send(answer).is_ok();
        }
        (_, Some(claimer)) if claimer != by => return false,
        _ => {}
    }
    let delivered = p.tx.send(answer).is_ok();
    map.remove(&id);
    delivered
}

/// A cached token and when it stops being served.
struct Cached {
    token: String,
    /// Expiry, ms since the epoch.
    expires_at_ms: u64,
}

/// How one round trip with the desktop goes; abstracted so tests can drive it without a bus.
#[async_trait::async_trait]
pub trait TokenHost: Send + Sync {
    /// Publish `req` to the desktop and return the receiver its answers arrive on.
    async fn request(
        &self,
        req: M365TokenRequest,
    ) -> tokio::sync::mpsc::UnboundedReceiver<M365TokenAnswer>;
    /// The request is over (answered, failed or timed out): forget it.
    fn done(&self, id: M365TokenRequestId);
    /// Tell the desktop the token for `resource` was rejected.
    fn invalidated(&self, resource: Resource);
}

/// [`TokenHost`] over the engine's event bus and the `m365_token_answer` RPC.
pub struct BusHost {
    rt: Runtime,
}

impl BusHost {
    /// On `rt`'s bus.
    #[must_use]
    pub fn new(rt: Runtime) -> Self {
        Self { rt }
    }
}

#[async_trait::async_trait]
impl TokenHost for BusHost {
    async fn request(
        &self,
        req: M365TokenRequest,
    ) -> tokio::sync::mpsc::UnboundedReceiver<M365TokenAnswer> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        requests(&self.rt)
            .0
            .lock()
            .insert(req.id, Pending { tx, claimer: None });
        self.rt.publish(req).await;
        rx
    }

    fn done(&self, id: M365TokenRequestId) {
        requests(&self.rt).0.lock().remove(&id);
    }

    fn invalidated(&self, resource: Resource) {
        use runtime::kameo_actors::message_bus::Publish;
        if self
            .rt
            .bus
            .tell(Publish(M365TokenInvalidate { resource }))
            .try_send()
            .is_err()
        {
            tracing::debug!(target: "m365", %resource, "token invalidation not published");
        }
    }
}

/// The engine's [`TokenSource`]: in-memory cache in front of a [`TokenHost`].
pub struct EngineTokenSource {
    host: Arc<dyn TokenHost>,
    cache: Mutex<HashMap<Resource, Cached>>,
    /// Resources whose last token was rejected: the next request says so.
    rejected: Mutex<HashMap<Resource, bool>>,
    /// One in-flight request per resource.
    flights: HashMap<Resource, tokio::sync::Mutex<()>>,
    claim_wait: Duration,
    claimed_wait: Duration,
}

impl EngineTokenSource {
    /// Tokens from the desktop app connected to `rt`.
    #[must_use]
    pub fn new(rt: Runtime) -> Self {
        Self::with_host(Arc::new(BusHost::new(rt)), CLAIM_WAIT, CLAIMED_WAIT)
    }

    /// Tokens from `host`, with explicit waits (tests).
    #[must_use]
    pub fn with_host(host: Arc<dyn TokenHost>, claim_wait: Duration, claimed_wait: Duration) -> Self {
        Self {
            host,
            cache: Mutex::new(HashMap::new()),
            rejected: Mutex::new(HashMap::new()),
            flights: Resource::ALL
                .into_iter()
                .map(|r| (r, tokio::sync::Mutex::new(())))
                .collect(),
            claim_wait,
            claimed_wait,
        }
    }

    fn cached(&self, resource: Resource) -> Option<String> {
        let cache = self.cache.lock();
        let c = cache.get(&resource)?;
        let fresh_until = c
            .expires_at_ms
            .saturating_sub(REFRESH_BEFORE.as_millis() as u64);
        (now_ms() < fresh_until).then(|| c.token.clone())
    }

    async fn fetch(&self, resource: Resource) -> Result<String, TokenError> {
        let after_rejection = self
            .rejected
            .lock()
            .remove(&resource)
            .unwrap_or(false);
        let id = M365TokenRequestId(uuid::Uuid::now_v7());
        let req = M365TokenRequest {
            id,
            resource,
            timeout_ms: self.claimed_wait.as_millis() as u64,
            after_rejection,
        };
        tracing::info!(target: "m365", ?id, %resource, after_rejection, "requesting token from desktop");
        let mut rx = self.host.request(req).await;
        let mut deadline = tokio::time::Instant::now() + self.claim_wait;
        let mut claimed = false;
        let out = loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(M365TokenAnswer::Claimed { .. })) => {
                    claimed = true;
                    deadline = tokio::time::Instant::now() + self.claimed_wait;
                }
                Ok(Some(M365TokenAnswer::Token {
                    token,
                    expires_at_ms,
                    origin,
                })) => break self.accept(resource, token, expires_at_ms, origin.as_deref()),
                Ok(Some(M365TokenAnswer::Failed { error, message })) => {
                    tracing::warn!(target: "m365", ?id, %resource, ?error, message, "desktop could not capture token");
                    break Err(match error {
                        M365TokenFailure::NotSignedIn => TokenError::NotSignedIn(message),
                        M365TokenFailure::Unavailable => TokenError::Unavailable(resource),
                        M365TokenFailure::Other => TokenError::Other(message),
                    });
                }
                Ok(None) => {
                    break Err(TokenError::Other(
                        "the token request ended without an answer".into(),
                    ));
                }
                Err(_) if claimed => {
                    tracing::warn!(target: "m365", ?id, %resource, wait_s = self.claimed_wait.as_secs(), "desktop claimed token request but never answered");
                    break Err(TokenError::NotSignedIn(format!(
                        "the desktop app did not get a {resource} token within {} s",
                        self.claimed_wait.as_secs()
                    )));
                }
                Err(_) => {
                    tracing::warn!(target: "m365", ?id, %resource, "no desktop app claimed the token request");
                    break Err(TokenError::NoHost);
                }
            }
        };
        self.host.done(id);
        out
    }

    fn accept(
        &self,
        resource: Resource,
        token: String,
        expires_at_ms: u64,
        origin: Option<&str>,
    ) -> Result<String, TokenError> {
        if token.trim().is_empty() {
            return Err(TokenError::Unavailable(resource));
        }
        let token = token
            .strip_prefix("Bearer ")
            .map_or_else(|| token.clone(), str::to_owned);
        let exp = jwt_exp(&token)
            .map(|s| s.saturating_mul(1000))
            .filter(|ms| *ms > 0)
            .or((expires_at_ms > 0).then_some(expires_at_ms))
            .unwrap_or_else(|| now_ms() + UNKNOWN_LIFETIME.as_millis() as u64);
        let now = now_ms();
        let aud = jwt_aud(&token);
        tracing::info!(
            target: "m365",
            %resource,
            origin = origin.unwrap_or("?"),
            aud = aud.as_deref().unwrap_or("?"),
            expires_in_s = exp.saturating_sub(now) / 1000,
            "token received from desktop"
        );
        if exp <= now {
            tracing::warn!(target: "m365", %resource, "desktop sent an expired token");
            return Err(TokenError::Other(format!(
                "the desktop app sent an expired {resource} token; reload Outlook on the web in theuth"
            )));
        }
        self.cache.lock().insert(
            resource,
            Cached {
                token: token.clone(),
                expires_at_ms: exp,
            },
        );
        Ok(token)
    }
}

#[async_trait::async_trait]
impl TokenSource for EngineTokenSource {
    async fn token(&self, resource: Resource) -> Result<String, TokenError> {
        if let Some(t) = self.cached(resource) {
            return Ok(t);
        }
        let _flight = self.flights[&resource].lock().await;
        // Another caller may have fetched it while this one waited.
        if let Some(t) = self.cached(resource) {
            return Ok(t);
        }
        self.fetch(resource).await
    }

    fn invalidate(&self, resource: Resource) {
        tracing::info!(target: "m365", %resource, "token invalidated");
        self.cache.lock().remove(&resource);
        self.rejected.lock().insert(resource, true);
        self.host.invalidated(resource);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
