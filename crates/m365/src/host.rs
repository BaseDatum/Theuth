//! [`EngineTokenSource`]: the engine's [`TokenSource`], fed by the desktop app over the event
//! feed + RPC round trip of [`crate::wire`]. One request per resource at a time (concurrent tool
//! calls share it), and one interactive request at a time across resources (they share one
//! Outlook sign-in); tokens are cached in memory until [`REFRESH_BEFORE`] before they expire. A
//! failed sign-in latches ([`crate::latch`], fix plan F5): nothing is published until the cooldown
//! passes or the user signs in ([`signin_reset`]). A dropped call cancels its request (F8).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use runtime::Runtime;

use crate::alert::{SigninAlert, Waiter};
use crate::latch::Latch;
pub use crate::latch::LatchInfo;
use crate::token::{
    AudienceMatch, Resource, TokenError, TokenSource, audience_match, jwt_account, jwt_aud, jwt_exp,
};
use crate::wire::{
    M365SignedIn, M365TokenAnswer, M365TokenCancel, M365TokenFailure, M365TokenInvalidate,
    M365TokenRequest, M365TokenRequestId,
};

/// No `Claimed` (or terminal answer) within this → [`TokenError::NoHost`].
pub const CLAIM_WAIT: Duration = Duration::from_secs(3);
/// How long a claimed request may take by default (the user may have to sign in); config
/// `m365.signin_wait_secs`.
pub const CLAIMED_WAIT: Duration = Duration::from_secs(600);
/// A cached token is refreshed this long before it expires (MSAL's own renewal offset).
pub const REFRESH_BEFORE: Duration = Duration::from_secs(300);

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
/// later ones are refused; `SigninRequired` keeps the claim (binding an unclaimed request to
/// `by`); `Token`/`Failed` resolve it from the claimer, or from anyone while unclaimed.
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
        (M365TokenAnswer::SigninRequired { machine }, _) => {
            tracing::info!(target: "m365", ?id, by, machine, "desktop is showing the Microsoft 365 sign-in window");
            p.claimer = Some(by.to_owned());
            return p.tx.send(answer).is_ok();
        }
        _ => {}
    }
    let delivered = p.tx.send(answer).is_ok();
    map.remove(&id);
    delivered
}

/// The user signed in explicitly (Settings › Sign in, Switch account, the Inbox action; RPC
/// `m365_signin_reset`): lift the engine's sign-in latch at once, drop the timed-out Attention
/// item, and publish `m365.signed-in`.
pub async fn signin_reset(rt: &Runtime) {
    crate::latch::shared(rt).clear("explicit sign-in");
    crate::alert::shared(rt).clear_failed();
    rt.publish(M365SignedIn {}).await;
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
    /// The call waiting on request `id` was dropped before an answer: tell the desktop to stop
    /// working on it. Sync (called from a drop guard). Default: nothing.
    fn cancelled(&self, id: M365TokenRequestId, resource: Resource) {
        let _ = (id, resource);
    }
}

/// Publish `event` from sync code (no await): a full bus mailbox drops it, logged.
fn publish_now<T: Clone + Send + 'static>(rt: &Runtime, event: T, what: &str) {
    use runtime::kameo_actors::message_bus::Publish;
    if rt.bus.tell(Publish(event)).try_send().is_err() {
        tracing::debug!(target: "m365", what, "event not published");
    }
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
        publish_now(
            &self.rt,
            M365TokenInvalidate { resource },
            "token invalidation",
        );
    }

    fn cancelled(&self, id: M365TokenRequestId, resource: Resource) {
        publish_now(&self.rt, M365TokenCancel { id, resource }, "token cancel");
    }
}

/// Cleans up one request however `fetch` ends: the request stops waiting on the sign-in item and
/// leaves the host's map; dropped before an answer (the tool call was cancelled), it also tells
/// the desktop (fix plan F8).
struct InFlight<'a> {
    host: &'a dyn TokenHost,
    alert: &'a SigninAlert,
    id: M365TokenRequestId,
    resource: Resource,
    finished: bool,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        // Token, failure (the window was closed) or no host: the request no longer waits on the
        // sign-in window. After a timeout `fail` already turned the item into the failed one.
        self.alert.resolve(self.id);
        self.host.done(self.id);
        if !self.finished {
            tracing::info!(target: "m365", id = ?self.id, resource = %self.resource, "tool call dropped; token request cancelled");
            self.host.cancelled(self.id, self.resource);
        }
    }
}

/// The engine's [`TokenSource`]: in-memory cache in front of a [`TokenHost`].
pub struct EngineTokenSource {
    host: Arc<dyn TokenHost>,
    cache: Mutex<HashMap<Resource, Cached>>,
    /// Resources whose last token was rejected, and whether with a claims challenge: the next
    /// request says so.
    rejected: Mutex<HashMap<Resource, bool>>,
    /// The account (`tid:oid`) the cached tokens belong to.
    account: Mutex<Option<String>>,
    /// One in-flight request per resource.
    flights: HashMap<Resource, tokio::sync::Mutex<()>>,
    /// One request to the desktop at a time across resources: Graph, Outlook and presence come
    /// from the same Outlook sign-in, Teams shares its data store.
    signin_flight: tokio::sync::Mutex<()>,
    claim_wait: Duration,
    claimed_wait: Duration,
    alert: Arc<SigninAlert>,
    latch: Arc<Latch>,
}

impl EngineTokenSource {
    /// Tokens from the desktop app connected to `rt`; the wait after a claim is
    /// `m365.signin_wait_secs` (default [`CLAIMED_WAIT`]).
    #[must_use]
    pub fn new(rt: Runtime) -> Self {
        let cfg: crate::M365Config = rt.section("m365").unwrap_or_default();
        let (latch, alert) = (crate::latch::shared(&rt), crate::alert::shared(&rt));
        Self {
            latch,
            alert,
            ..Self::with_host(Arc::new(BusHost::new(rt)), CLAIM_WAIT, cfg.signin_wait())
        }
    }

    /// The sign-in Attention item's state (the plugin registers it as an inbox source).
    #[must_use]
    pub fn alert(&self) -> Arc<SigninAlert> {
        self.alert.clone()
    }

    /// The sign-in latch this source books its outcomes on (the engine's shared one under
    /// [`Self::new`]).
    #[must_use]
    pub fn latch(&self) -> Arc<Latch> {
        self.latch.clone()
    }

    /// The latched sign-in failure, if any ([`Latch::info`]).
    #[must_use]
    pub fn latch_info(&self) -> Option<LatchInfo> {
        self.latch.info()
    }

    /// Lift the latch (an explicit sign-in or a backend switch).
    pub fn clear_latch(&self) {
        self.latch.clear("cleared by the owner");
    }

    /// How long a claimed request waits for its token.
    #[must_use]
    pub fn signin_wait(&self) -> Duration {
        self.claimed_wait
    }

    /// Tokens from `host`, with explicit waits (tests).
    #[must_use]
    pub fn with_host(
        host: Arc<dyn TokenHost>,
        claim_wait: Duration,
        claimed_wait: Duration,
    ) -> Self {
        Self {
            host,
            cache: Mutex::new(HashMap::new()),
            rejected: Mutex::new(HashMap::new()),
            account: Mutex::new(None),
            flights: Resource::ALL
                .into_iter()
                .map(|r| (r, tokio::sync::Mutex::new(())))
                .collect(),
            signin_flight: tokio::sync::Mutex::new(()),
            claim_wait,
            claimed_wait,
            alert: SigninAlert::new(),
            latch: Arc::new(Latch::default()),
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
        let rejection = self.rejected.lock().remove(&resource);
        let after_rejection = rejection.is_some();
        let claims_challenge = rejection.unwrap_or(false);
        let id = M365TokenRequestId(uuid::Uuid::now_v7());
        let req = M365TokenRequest {
            id,
            resource,
            timeout_ms: self.claimed_wait.as_millis() as u64,
            after_rejection,
            claims_challenge,
        };
        tracing::info!(target: "m365", ?id, %resource, after_rejection, claims_challenge, "requesting token from desktop");
        let waiter = Waiter::current();
        let mut guard = InFlight {
            host: &*self.host,
            alert: &self.alert,
            id,
            resource,
            finished: false,
        };
        let mut rx = self.host.request(req).await;
        let mut deadline = tokio::time::Instant::now() + self.claim_wait;
        let mut claimed = false;
        let out = loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(M365TokenAnswer::Claimed { .. })) => {
                    claimed = true;
                    deadline = tokio::time::Instant::now() + self.claimed_wait;
                }
                Ok(Some(M365TokenAnswer::SigninRequired { machine })) => {
                    if !claimed {
                        deadline = tokio::time::Instant::now() + self.claimed_wait;
                    }
                    claimed = true;
                    self.alert.raise(id, &machine, waiter.clone());
                }
                Ok(Some(M365TokenAnswer::Token {
                    token,
                    expires_at_ms,
                    origin,
                    account,
                })) => {
                    break self.accept(
                        resource,
                        token,
                        expires_at_ms,
                        origin.as_deref(),
                        account.as_deref(),
                    );
                }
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
                    self.alert.fail(id, self.claimed_wait);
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
        guard.finished = true;
        out
    }

    fn accept(
        &self,
        resource: Resource,
        token: String,
        expires_at_ms: u64,
        origin: Option<&str>,
        account: Option<&str>,
    ) -> Result<String, TokenError> {
        let token = token.trim();
        let token = token.strip_prefix("Bearer ").unwrap_or(token).to_owned();
        if token.is_empty() {
            return Err(TokenError::Unavailable(resource));
        }
        let Some(exp_s) = jwt_exp(&token) else {
            // Work and school tokens are JWTs; an opaque one (`Ew…`) is a personal account's.
            tracing::warn!(target: "m365", %resource, origin = origin.unwrap_or("?"), desktop_expires_at_ms = expires_at_ms, "desktop sent an opaque (non-JWT) token");
            return Err(TokenError::Other(
                "this is a personal Microsoft account (outlook.com); theuth's Microsoft 365 tools \
                 support work or school accounts only"
                    .into(),
            ));
        };
        let exp = exp_s.saturating_mul(1000);
        let now = now_ms();
        let aud = jwt_aud(&token);
        let fit = aud
            .as_deref()
            .map_or(AudienceMatch::Unknown, |a| audience_match(resource, a));
        let account = account.map(str::to_owned).or_else(|| jwt_account(&token));
        let account_tag = account.as_deref().map(short_hash);
        tracing::info!(
            target: "m365",
            %resource,
            origin = origin.unwrap_or("?"),
            aud = aud.as_deref().unwrap_or("?"),
            audience = ?fit,
            account = account_tag.as_deref().unwrap_or("?"),
            expires_in_s = exp.saturating_sub(now) / 1000,
            "token received from desktop"
        );
        if fit == AudienceMatch::Contradicts {
            return Err(TokenError::Other(format!(
                "the desktop app sent a token for another service as the {resource} token; reload \
                 Outlook on the web in theuth"
            )));
        }
        if exp <= now {
            tracing::warn!(target: "m365", %resource, "desktop sent an expired token");
            return Err(TokenError::Other(format!(
                "the desktop app sent an expired {resource} token; reload Outlook on the web in theuth"
            )));
        }
        let mut cache = self.cache.lock();
        if let Some(acc) = account {
            let mut current = self.account.lock();
            if current.as_deref().is_some_and(|c| c != acc) {
                tracing::warn!(target: "m365", from = current.as_deref().map(short_hash).as_deref().unwrap_or("?"), to = %short_hash(&acc), "Microsoft 365 account changed; dropping every cached token");
                cache.clear();
            }
            *current = Some(acc);
        }
        cache.insert(
            resource,
            Cached {
                token: token.clone(),
                expires_at_ms: exp,
            },
        );
        Ok(token)
    }
}

/// A short, stable tag of `s` for logs (FNV-1a 64, first 8 hex digits): tells accounts apart
/// without naming them.
fn short_hash(s: &str) -> String {
    let h = s.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{:08x}", h >> 32)
}

#[async_trait::async_trait]
impl TokenSource for EngineTokenSource {
    async fn token(&self, resource: Resource) -> Result<String, TokenError> {
        if let Some(t) = self.cached(resource) {
            return Ok(t);
        }
        // Latched: answer at once and publish nothing (fix plan F5).
        self.latch.check()?;
        let _flight = self.flights[&resource].lock().await;
        // Another caller may have fetched it while this one waited.
        if let Some(t) = self.cached(resource) {
            return Ok(t);
        }
        let _signin = self.signin_flight.lock().await;
        if let Some(t) = self.cached(resource) {
            return Ok(t);
        }
        // The request this one queued behind may have failed and latched.
        self.latch.check()?;
        let out = self.fetch(resource).await;
        self.latch.record(out)
    }

    fn invalidate(&self, resource: Resource) {
        self.invalidate_after_rejection(resource, false);
    }

    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool) {
        tracing::info!(target: "m365", %resource, claims_challenge, "token invalidated");
        self.cache.lock().remove(&resource);
        let mut rejected = self.rejected.lock();
        let flag = rejected.entry(resource).or_insert(false);
        *flag |= claims_challenge;
        drop(rejected);
        self.host.invalidated(resource);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
