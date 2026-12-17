//! Shared chats over the public edge (design 251 §3): the `Source::Chat` mount on the reserved
//! sub-label `chat.<name>.<domain>` and the seam the `chatshare` crate implements.
//!
//! One mount per engine serves every chat share (the guest app, its JSON API and its WebSocket).
//! It is `Access::Public` with no interstitial and no expiry of its own: each chat share carries
//! its own token, key and expiry inside the [`ChatHandler`]. The mount is published on the first
//! chat-share creation under that creation's consent ([`ensure`]), released when the last chat
//! share ends ([`release`]), and stopped like any temporary share by Stop all, the switch, an
//! edge kill or the user; every such stop reaches [`ChatHandler::on_stopped`]. Across a restart it
//! resumes only while [`ChatHandler::has_live`] answers `true`.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub use http::{Request, Response};
use tokio_util::sync::CancellationToken;

use crate::engine::{Consent, Engine};
use crate::model::{Share, ShareState, Source, StoppedBy};

/// Reserved sub-label for the chat-share host (`chat.<name>.<domain>`).
pub const CHAT_LABEL: &str = "chat";

/// How long a resumed chat mount waits at engine start for the handler to be installed before
/// asking it [`ChatHandler::has_live`]; with no handler by then the mount stops.
pub const RESUME_WAIT: Duration = Duration::from_secs(60);

/// Request body handed to [`ChatHandler::handle`].
pub type ReqBody = crate::proxy::Body;

/// Response body returned by [`ChatHandler::handle`], matching [`crate::proxy::Body`].
pub type RespBody = crate::proxy::Body;

/// In-process HTTP handler for the `Source::Chat` mount.
#[async_trait::async_trait]
pub trait ChatHandler: Send + Sync + 'static {
    /// One visitor request on `chat.<name>.<domain>`; `rest` is the path plus `?query` when
    /// present. The request keeps hyper's `OnUpgrade` extension, so the handler may upgrade it
    /// to a WebSocket. `stop` is the mount's stop token: it fires when the mount leaves the route
    /// table, and an upgraded socket must close when it does. The share layer never logs the
    /// path or query of this host.
    async fn handle(
        &self,
        req: Request<ReqBody>,
        rest: &str,
        visitor: SocketAddr,
        stop: CancellationToken,
    ) -> Response<RespBody>;

    /// The `Source::Chat` mount stopped (switch off, Stop all, edge kill, expiry, user): every
    /// chat share ends and its sockets close.
    fn on_stopped(&self, by: StoppedBy) {
        let _ = by;
    }

    /// Whether at least one chat share is live. Asked once at engine start: the chat mount
    /// resumes across a restart only while this answers `true` (251 §1 "The edge mount").
    async fn has_live(&self) -> bool;
}

static HANDLER: OnceLock<Arc<dyn ChatHandler>> = OnceLock::new();

/// Install the process-wide chat handler. The first call wins; later calls return `false`.
pub fn install_handler(h: Arc<dyn ChatHandler>) -> bool {
    HANDLER.set(h).is_ok()
}

/// The installed process-wide chat handler, if any.
pub(crate) fn handler() -> Option<Arc<dyn ChatHandler>> {
    HANDLER.get().cloned()
}

/// This engine's chat mount as the `chatshare` crate sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMount {
    /// `chat.<name>.<domain>`.
    pub host: String,
    /// The underlying `share::Share` id.
    pub share_id: String,
    /// `pending` until the certificate is in place, then `live` (`offline` while detached).
    pub state: ShareState,
}

impl ChatMount {
    fn of(s: &Share) -> Self {
        Self {
            host: s.host.clone(),
            share_id: s.id.clone(),
            state: s.state,
        }
    }
}

fn engine() -> anyhow::Result<Arc<Engine>> {
    crate::ENGINE
        .get()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("sharing is not running"))
}

/// What creating a chat share can be refused for before the owner is asked or anything is
/// minted: sharing off ([`crate::engine::SWITCH_OFF`]), no edge
/// ([`crate::config::NO_SHARING_EDGE`]), the edge unreachable, or its terms not accepted.
pub async fn precheck() -> anyhow::Result<()> {
    engine()?.publish_precheck(None).await
}

/// Publish the chat mount under `consent`, or return the one this engine already has (remounted
/// when it is live but unrouted). `via` names the surface for `created_by` (`"chat_share"`).
pub async fn ensure(consent: Consent, via: String) -> anyhow::Result<ChatMount> {
    ensure_on(&*engine()?, consent, via).await
}

/// Stop the chat mount (`StoppedBy::User`); idempotent and never gated. Called when the last
/// chat share ends.
pub async fn release() -> anyhow::Result<()> {
    release_on(&*engine()?).await
}

/// This engine's chat mount, if one is not stopped.
pub async fn status() -> Option<ChatMount> {
    status_on(&*engine().ok()?).await
}

/// [`ensure`] against an explicit [`Engine`].
pub(crate) async fn ensure_on(
    engine: &Engine,
    consent: Consent,
    via: String,
) -> anyhow::Result<ChatMount> {
    let _guard = engine.chat_lock.lock().await;
    engine.publish_precheck(None).await?;
    engine.still_approved(&consent).await?;
    let mine = engine.mine().await?;
    if let Some(existing) = mine.iter().find(|s| s.source == Source::Chat) {
        if existing.state == ShareState::Live
            && !engine.table.routes(&existing.id)
            && engine.may_mount(existing).await
            && let Some(m) = engine.mount(existing).await
        {
            engine.table.insert(m);
            engine.push_routes().await;
            engine.refresh_need().await;
        }
        return Ok(ChatMount::of(existing));
    }
    let published = engine.publish_chat(via, consent).await?;
    Ok(ChatMount::of(&published.share))
}

/// [`release`] against an explicit [`Engine`].
pub(crate) async fn release_on(engine: &Engine) -> anyhow::Result<()> {
    let _guard = engine.chat_lock.lock().await;
    let mut first = None;
    for s in engine
        .mine()
        .await?
        .into_iter()
        .filter(|s| s.source == Source::Chat)
    {
        if let Err(e) = engine.stop(&s.id, StoppedBy::User).await {
            tracing::warn!("share: release chat mount {}: {e:#}", s.id);
            first.get_or_insert(e);
        }
    }
    first.map_or(Ok(()), Err)
}

/// [`status`] against an explicit [`Engine`].
pub(crate) async fn status_on(engine: &Engine) -> Option<ChatMount> {
    engine
        .mine()
        .await
        .ok()?
        .iter()
        .find(|s| s.source == Source::Chat)
        .map(ChatMount::of)
}

/// Engine start, for a chat mount the last run left up: wait up to `wait` for a handler, then
/// keep the mount only while it reports a live chat share; stop it otherwise.
pub(crate) async fn resume_check(
    engine: &Engine,
    id: &str,
    wait: Duration,
    installed: impl Fn() -> Option<Arc<dyn ChatHandler>>,
) {
    let deadline = tokio::time::Instant::now() + wait;
    let h = loop {
        if let Some(h) = installed() {
            break Some(h);
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let keep = match h {
        Some(h) => h.has_live().await,
        None => false,
    };
    if !keep {
        tracing::info!("share: chat mount {id} stopped at start: no live chat share");
        let _guard = engine.chat_lock.lock().await;
        let _ = engine.stop(id, StoppedBy::User).await;
    }
}
