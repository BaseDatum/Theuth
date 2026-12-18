//! The chat-share engine: the owner's operations (§2), the guest HTTP answers (§3 `/c/api/*`),
//! the live-share map every socket watches, and the seams to the share edge mount and the agent.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::Context as _;
use parking_lot::{Mutex, RwLock};
use runtime::{Runtime, SessionId};
use serde_json::json;
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::auth::{self, Grants, Limits, Refusal};
use crate::files::Files;
use crate::model::{
    ChatShare, ChatShareChanged, ChatShareCreated, ChatShareCreatedBy, ChatShareEndedBy,
    ChatShareMode, ChatSharePresence, ChatShareState,
};
use crate::presence::Presence;
use crate::project::{self, Effect, FileRef, GuestEvent, Projector, Scrubber};
use crate::store::{Row, Store};

/// Largest owner label.
pub const LABEL_MAX: usize = 60;
/// Sockets per share.
pub const SOCKETS_PER_SHARE: u32 = 20;
/// Sockets per (share, IP bucket).
pub const SOCKETS_PER_BUCKET: u32 = 4;
/// Chat sockets per engine.
pub const SOCKETS_PER_ENGINE: usize = 200;
/// Guest messages of one share waiting for the agent.
pub const SHARE_QUEUE: usize = 10;

/// Why a guest socket closes (the `closed` frame's reason and WS close code).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// The owner revoked the share or rotated the key.
    Revoked,
    /// The share expired.
    Expired,
    /// The global wrong-key cap locked the share.
    Locked,
    /// Public sharing was switched off.
    SwitchOff,
    /// The chat mount stopped (Stop all, edge).
    Stopped,
    /// The session was deleted.
    SessionDeleted,
    /// The same grant opened another socket.
    Replaced,
    /// The key was rotated: grants are gone, the page re-joins (4401, no `closed` frame).
    Rejoin,
}

impl CloseReason {
    /// The `closed.reason` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Revoked => "revoked",
            Self::Expired => "expired",
            Self::Locked => "locked",
            Self::SwitchOff => "switch_off",
            Self::Stopped => "stopped",
            Self::SessionDeleted => "session_deleted",
            Self::Replaced => "replaced",
            Self::Rejoin => "rejoin",
        }
    }

    /// The WebSocket close code.
    pub const fn code(self) -> u16 {
        match self {
            Self::Revoked | Self::Replaced => 4001,
            Self::Rejoin => 4401,
            Self::Expired => 4002,
            Self::Locked => 4003,
            Self::SwitchOff | Self::Stopped => 4004,
            Self::SessionDeleted => 4005,
        }
    }

    fn of_end(by: ChatShareEndedBy) -> Self {
        match by {
            ChatShareEndedBy::User => Self::Revoked,
            ChatShareEndedBy::Expiry => Self::Expired,
            ChatShareEndedBy::SwitchOff => Self::SwitchOff,
            ChatShareEndedBy::StopAll | ChatShareEndedBy::Edge => Self::Stopped,
            ChatShareEndedBy::SessionDeleted => Self::SessionDeleted,
        }
    }
}

/// What a share's sockets hear besides their own frames.
#[derive(Clone, Debug)]
pub enum Signal {
    /// One projected event of the share, numbered once for every socket (§3 resume).
    Event(u64, Arc<GuestEvent>),
    /// A guest's input was queued / started / withdrawn: that guest's sockets ack it.
    Sent {
        /// `g_…`.
        guest: String,
        /// The id of the guest's `send`.
        client: uuid::Uuid,
        /// `queued` | `started` | `rejected`.
        state: &'static str,
    },
    /// Presence changed.
    Presence,
    /// Grants of the share were dropped (key rotated): sockets re-check theirs.
    GrantsDropped,
}

/// Events a resuming socket can replay (`hello.after`).
pub const REPLAY: usize = 1024;

/// A share's projected event stream: one [`Projector`] for every socket of the share, each
/// event numbered once (`seq`), the newest [`REPLAY`] kept for resumes.
struct Feed {
    proj: Projector,
    /// The last event's seq. Starts at the share's install time in Unix ms, so it keeps
    /// growing across an engine restart (a page's `after` never runs ahead of it).
    seq: u64,
    ring: VecDeque<(u64, Arc<GuestEvent>)>,
    /// Approval ids raised in the shared session (only their answers are shown).
    approvals: HashSet<String>,
}

/// One live share as its sockets see it.
pub struct Live {
    /// Share id.
    pub id: String,
    /// The shared session.
    pub session: SessionId,
    /// Observe or interact.
    pub mode: ChatShareMode,
    /// Guest-turn ceiling.
    pub ceiling: Option<tools::Risk>,
    /// Unix ms.
    pub expires_ms: u64,
    /// The raw link token (stripped from guest frames, re-revealed by `chat_share_link`).
    token: Mutex<Option<String>>,
    cancel: Mutex<CancellationToken>,
    reason: Mutex<Option<CloseReason>>,
    /// Signals to every socket of the share.
    pub tx: broadcast::Sender<Signal>,
    feed: Mutex<Feed>,
    /// A streamed-text flush is scheduled.
    flush_armed: AtomicBool,
}

/// [`Live::attach`]: the seq the socket's `welcome` carries, the kept events to replay first,
/// and the share's signals from then on.
pub type Attached = (
    u64,
    Vec<(u64, Arc<GuestEvent>)>,
    broadcast::Receiver<Signal>,
);

impl Live {
    /// The token sockets of this share select on now.
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.lock().clone()
    }

    /// Why the last cancellation happened.
    pub fn reason(&self) -> CloseReason {
        self.reason.lock().unwrap_or(CloseReason::Revoked)
    }

    /// Close every socket now; `reopen` installs a fresh token for later sockets (lock, rotate).
    fn close_all(&self, why: CloseReason, reopen: bool) {
        *self.reason.lock() = Some(why);
        let mut c = self.cancel.lock();
        c.cancel();
        if reopen {
            *c = CancellationToken::new();
        }
    }

    /// The raw token, for stripping.
    pub fn token(&self) -> Option<String> {
        self.token.lock().clone()
    }

    /// Number and publish `evs` (the feed's lock held, so numbering and sending are one step).
    fn emit(&self, f: &mut Feed, evs: Vec<GuestEvent>) {
        for ev in evs {
            f.seq += 1;
            let ev = Arc::new(ev);
            if f.ring.len() == REPLAY {
                f.ring.pop_front();
            }
            f.ring.push_back((f.seq, ev.clone()));
            let _ = self.tx.send(Signal::Event(f.seq, ev));
        }
    }

    /// Subscribe a socket. `after` is the last seq its page saw (`hello.after`): answers the
    /// seq its `welcome` carries, the kept events after `after` to replay first (all of them
    /// when `after` is older than the ring keeps), and the signals from then on — taken under
    /// the feed's lock, so nothing is lost or doubled between the three. A fresh socket
    /// (`None`, or an `after` ahead of this share's stream) replays nothing.
    pub fn attach(&self, after: Option<u64>) -> Attached {
        let f = self.feed.lock();
        let rx = self.tx.subscribe();
        match after.filter(|a| *a <= f.seq) {
            Some(a) => {
                let replay = f.ring.iter().filter(|(s, _)| *s > a).cloned().collect();
                (a, replay, rx)
            }
            None => (f.seq, Vec::new(), rx),
        }
    }

    /// Strip one more literal from everything the share streams (a new grant).
    pub fn strip(&self, literal: String) {
        self.feed.lock().proj.strip(literal);
    }

    /// Send the streamed text that is due, every [`project::TEXT_EVERY`] while some waits.
    fn arm_flush(self: &Arc<Self>) {
        if self.flush_armed.swap(true, Ordering::SeqCst) {
            return;
        }
        let live = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(project::TEXT_EVERY).await;
                let mut f = live.feed.lock();
                let evs = f.proj.tick(Instant::now());
                live.emit(&mut f, evs);
                if !f.proj.pending() || live.cancel_token().is_cancelled() {
                    live.flush_armed.store(false, Ordering::SeqCst);
                    return;
                }
            }
        });
    }
}

/// The share edge's chat mount (lane 2's `share::chat`), behind a seam so tests run without an
/// edge.
#[async_trait::async_trait]
pub trait Mount: Send + Sync + 'static {
    /// `share::chat::precheck`: sharing switched on, edge configured, terms accepted.
    async fn precheck(&self) -> anyhow::Result<()>;
    /// Publish the mount (or return the live one) under the owner's consent; answers the host.
    async fn ensure(
        &self,
        consent: Option<share::engine::Consent>,
        via: &str,
    ) -> anyhow::Result<String>;
    /// Stop the mount (last live share ended).
    async fn release(&self) -> anyhow::Result<()>;
    /// The live mount's host, if any.
    async fn host(&self) -> Option<String>;
}

/// History page from the agent.
pub struct Page {
    /// Entries, oldest first.
    pub history: Vec<agent::HistoryEntry>,
    /// Seq of the first entry, the cursor for the previous page.
    pub first_seq: Option<i64>,
    /// Older entries exist.
    pub more: bool,
    /// A turn is running.
    pub running: bool,
    /// Session title.
    pub title: Option<String>,
}

/// A guest message for the agent (`agent::GuestInput`).
#[derive(Clone, Debug)]
pub struct GuestMessage {
    /// The shared session.
    pub session: SessionId,
    /// Share id.
    pub share: String,
    /// `g_…`.
    pub guest: String,
    /// Display name.
    pub name: String,
    /// Text.
    pub text: String,
    /// Tool ceiling of the turn.
    pub ceiling: tools::Risk,
    /// The client's id for the message (its queue events ack as `sent`).
    pub client_id: uuid::Uuid,
    /// The agent input's id, minted here: a guest never names ids in the agent's queue.
    pub input: uuid::Uuid,
}

/// The agent side: history pages and guest input.
#[async_trait::async_trait]
pub trait Sessions: Send + Sync + 'static {
    /// A page of `session`'s history ending before `before` (newest when `None`).
    async fn page(
        &self,
        session: SessionId,
        before: Option<i64>,
        limit: u32,
    ) -> anyhow::Result<Page>;
    /// Hand a guest message to the session (interact only).
    async fn send(&self, msg: GuestMessage) -> anyhow::Result<()>;
}

/// `chat_share_create` input.
#[derive(Clone, Debug)]
pub struct CreateReq {
    /// The chat.
    pub session: SessionId,
    /// Observe or interact.
    pub mode: ChatShareMode,
    /// Lifetime; `None` = 24 h.
    pub expiry: Option<share::Expiry>,
    /// Key on; `None` = on.
    pub key: Option<bool>,
    /// Ceiling; `None` = read_only for interact. Must be `None` for observe.
    pub ceiling: Option<tools::Risk>,
    /// Owner's note.
    pub label: Option<String>,
    /// App or agent.
    pub created_by: ChatShareCreatedBy,
    /// The tool call, when an agent created it.
    pub call_id: Option<String>,
}

/// An `/c/api/*` answer: status and JSON body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiAnswer {
    /// HTTP status.
    pub status: u16,
    /// JSON body.
    pub body: serde_json::Value,
}

impl ApiAnswer {
    fn ok(body: serde_json::Value) -> Self {
        Self { status: 200, body }
    }

    /// `404 {"error":"gone"}`: unknown, ended and expired answer alike.
    pub fn gone() -> Self {
        Self {
            status: 404,
            body: json!({"error": "gone"}),
        }
    }

    fn refused(r: Refusal) -> Self {
        match r {
            Refusal::RateLimited(d) | Refusal::Locked(d) => {
                let error = if matches!(r, Refusal::Locked(_)) {
                    "locked"
                } else {
                    "rate_limited"
                };
                Self {
                    status: 429,
                    body: json!({"error": error, "retry_ms": d.as_millis() as u64}),
                }
            }
            Refusal::Busy => Self {
                status: 429,
                body: json!({"error": "busy", "retry_ms": 1000}),
            },
        }
    }
}

/// The engine.
pub struct Engine {
    rt: Option<Runtime>,
    /// The store.
    pub store: Store,
    mount: Arc<dyn Mount>,
    /// Agent access.
    pub sessions: Arc<dyn Sessions>,
    /// Live grants.
    pub grants: Grants,
    /// Rate and lockout state.
    pub limits: Limits,
    /// Who is viewing.
    pub presence: Presence,
    /// File handles.
    pub files: Files,
    live: RwLock<HashMap<String, Arc<Live>>>,
    host: Mutex<String>,
    /// Re-arms the sweeper.
    pub(crate) wake: Notify,
    sockets: AtomicUsize,
    bucket_sockets: Mutex<HashMap<(String, String), u32>>,
}

fn now_ms() -> u64 {
    platform::time::now_ms()
}

/// The guest URL of a token on `host`.
pub fn url(host: &str, token: &str) -> String {
    format!("https://{host}/c/#{token}")
}

fn vault_name(id: &str) -> String {
    format!("chatshare/{id}/token")
}

impl Engine {
    /// A new engine over `store`.
    pub fn new(
        rt: Option<Runtime>,
        store: Store,
        mount: Arc<dyn Mount>,
        sessions: Arc<dyn Sessions>,
    ) -> Arc<Self> {
        Arc::new(Self {
            rt,
            store,
            mount,
            sessions,
            grants: Grants::default(),
            limits: Limits::default(),
            presence: Presence::default(),
            files: Files::default(),
            live: RwLock::new(HashMap::new()),
            host: Mutex::new(String::new()),
            wake: Notify::new(),
            sockets: AtomicUsize::new(0),
            bucket_sockets: Mutex::new(HashMap::new()),
        })
    }

    /// Load live shares (tokens from the vault) and the mount's host.
    pub async fn start(self: &Arc<Self>) -> anyhow::Result<()> {
        if let Some(h) = self.mount.host().await {
            *self.host.lock() = h;
        }
        let rows = self.store.list(None, false).await?;
        for r in rows {
            let token = self.vault_token(&r.id).await;
            if let Some(t) = &token {
                self.remember_redaction(&r.id, t).await;
            }
            self.install(&r, token);
        }
        Ok(())
    }

    fn install(&self, r: &Row, token: Option<String>) -> Arc<Live> {
        let (tx, _) = broadcast::channel(crate::socket::OUT_QUEUE);
        let session = SessionId(r.session.parse().unwrap_or_default());
        let proj = Projector::new(Scrubber {
            session,
            strip: token.iter().cloned().collect(),
        });
        let live = Arc::new(Live {
            id: r.id.clone(),
            session,
            mode: r.mode,
            ceiling: r.ceiling,
            expires_ms: r.expires_ms,
            token: Mutex::new(token),
            cancel: Mutex::new(CancellationToken::new()),
            reason: Mutex::new(None),
            tx,
            feed: Mutex::new(Feed {
                proj,
                seq: now_ms(),
                ring: VecDeque::new(),
                approvals: HashSet::new(),
            }),
            flush_armed: AtomicBool::new(false),
        });
        self.live.write().insert(r.id.clone(), live.clone());
        live
    }

    /// The live share `id`.
    pub fn live(&self, id: &str) -> Option<Arc<Live>> {
        self.live.read().get(id).cloned()
    }

    /// At least one share is live (the mount's resume rule).
    pub fn has_live(&self) -> bool {
        !self.live.read().is_empty()
    }

    /// Live shares of `session`.
    pub fn live_of(&self, session: SessionId) -> Vec<Arc<Live>> {
        self.live
            .read()
            .values()
            .filter(|l| l.session == session)
            .cloned()
            .collect()
    }

    /// `share::chat::precheck`: refuses while sharing cannot publish.
    pub async fn precheck(&self) -> anyhow::Result<()> {
        self.mount.precheck().await
    }

    /// The chat host (`chat.<name>.<domain>`); empty before the first share.
    pub fn host(&self) -> String {
        self.host.lock().clone()
    }

    /// The `/c/f` file behind `handle`, while its share is live.
    pub fn file(&self, handle: &str) -> Option<crate::files::Served> {
        self.files.serve(handle, |s| self.live(s).is_some())
    }

    /// Expose `path` on `share` for a projection.
    pub fn expose(&self, share: &str, path: &Path, images_only: bool) -> Option<FileRef> {
        self.files.expose(share, path, images_only)
    }

    async fn vault_token(&self, id: &str) -> Option<String> {
        let rt = self.rt.as_ref()?;
        let vault = secrets::handle(rt).await?;
        let b = vault.local_secret(&vault_name(id)).await.ok()??;
        String::from_utf8(b.to_vec()).ok()
    }

    async fn remember_redaction(&self, id: &str, token: &str) {
        if let Some(rt) = &self.rt
            && let Some(vault) = secrets::handle(rt).await
        {
            vault.remember_external(&format!("CHAT_SHARE_{}", id.replace('-', "_")), token);
        }
    }

    fn model(&self, r: &Row) -> ChatShare {
        ChatShare {
            id: r.id.clone(),
            session: r.session.clone(),
            mode: r.mode,
            ceiling: r.ceiling,
            key_required: r.key_phc.is_some(),
            label: r.label.clone(),
            host: self.host.lock().clone(),
            created_ms: r.created_ms,
            expires_ms: r.expires_ms,
            ended_ms: r.ended_ms,
            ended_by: r.ended_by,
            created_by: r.created_by,
            state: if r.ended_ms.is_some() {
                ChatShareState::Ended
            } else if r.locked_ms.is_some() {
                ChatShareState::Locked
            } else {
                ChatShareState::Live
            },
            viewers: self.presence.viewers(&r.id),
        }
    }

    async fn emit(&self, r: &Row) {
        if let Some(rt) = &self.rt {
            rt.publish(ChatShareChanged {
                share: self.model(r),
            })
            .await;
        }
    }

    /// Publish `chatshare.presence` for `share` and tell its sockets.
    pub async fn emit_presence(&self, share: &str) {
        if let Some(live) = self.live(share) {
            let _ = live.tx.send(Signal::Presence);
        }
    }

    /// Publish `chatshare.presence` for `share` to the owner (the 1/s publisher calls this).
    pub async fn publish_presence(&self, share: &str) {
        let session = self
            .live(share)
            .map(|l| l.session.to_string())
            .unwrap_or_default();
        if let Some(rt) = &self.rt {
            rt.publish(self.presence.snapshot(share, &session)).await;
        }
    }

    /// Create a share (§2 `chat_share_create`). `consent` is the owner's press or the
    /// approved call; `None` only in tests with a fake mount.
    pub async fn create(
        self: &Arc<Self>,
        req: CreateReq,
        consent: Option<share::engine::Consent>,
        approval_id: String,
    ) -> anyhow::Result<ChatShareCreated> {
        let ceiling = match (req.mode, req.ceiling) {
            (ChatShareMode::Observe, Some(_)) => {
                anyhow::bail!("an observe share has no tool ceiling")
            }
            (ChatShareMode::Observe, None) => None,
            (ChatShareMode::Interact, c) => Some(c.unwrap_or(tools::Risk::ReadOnly)),
        };
        let label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| l.chars().take(LABEL_MAX).collect::<String>());
        self.mount.precheck().await?;
        let host = self.mount.ensure(consent, "chat").await?;
        *self.host.lock() = host.clone();
        let (token, token_hash) = auth::new_token();
        let key = req.key.unwrap_or(true).then(auth::new_key);
        let key_phc = match &key {
            Some(k) => {
                let k = k.clone();
                Some(tokio::task::spawn_blocking(move || auth::hash_key(&k)).await??)
            }
            None => None,
        };
        let created_ms = now_ms();
        let expiry = req.expiry.unwrap_or(share::Expiry::H24);
        let row = Row {
            id: uuid::Uuid::now_v7().to_string(),
            session: req.session.to_string(),
            token_hash: token_hash.to_vec(),
            mode: req.mode,
            ceiling,
            key_phc,
            label,
            created_ms,
            expires_ms: created_ms + expiry.duration().as_millis() as u64,
            ended_ms: None,
            ended_by: None,
            created_by: req.created_by,
            call_id: req.call_id,
            approval_id,
            bad_tries: 0,
            locked_ms: None,
        };
        self.store.insert(&row).await?;
        if let Some(rt) = &self.rt
            && let Some(vault) = secrets::handle(rt).await
            && let Err(e) = vault
                .set_local_secret(&vault_name(&row.id), token.as_bytes())
                .await
        {
            tracing::warn!("chatshare: link not kept in the vault: {e:#}");
        }
        self.remember_redaction(&row.id, &token).await;
        self.install(&row, Some(token.clone()));
        self.wake.notify_one();
        self.emit(&row).await;
        Ok(ChatShareCreated {
            share: self.model(&row),
            url: url(&host, &token),
            key,
        })
    }

    /// Shares of `session` (all when `None`).
    pub async fn list(
        &self,
        session: Option<SessionId>,
        include_ended: bool,
    ) -> anyhow::Result<Vec<ChatShare>> {
        let rows = self
            .store
            .list(session.map(|s| s.to_string()).as_deref(), include_ended)
            .await?;
        Ok(rows.iter().map(|r| self.model(r)).collect())
    }

    /// End `id` (once): close its sockets now, drop grants, handles, presence and the vault
    /// token, emit `chatshare.changed`, release the mount after the last live share.
    pub async fn end(&self, id: &str, by: ChatShareEndedBy) -> anyhow::Result<Option<ChatShare>> {
        let live = self.live.write().remove(id);
        if let Some(l) = &live {
            l.close_all(CloseReason::of_end(by), false);
        }
        self.grants.drop_share(id);
        self.files.drop_share(id);
        self.presence.drop_share(id);
        self.limits.reset_share(id);
        let ended = self.store.end(id, by, now_ms()).await?;
        if let Some(rt) = &self.rt
            && let Some(vault) = secrets::handle(rt).await
        {
            let _ = vault.delete_local_prefix(&vault_name(id)).await;
        }
        let row = self.store.get(id).await?;
        if ended && let Some(r) = &row {
            self.emit(r).await;
        }
        let last = self.live.read().is_empty();
        let mount_kept = matches!(by, ChatShareEndedBy::SwitchOff | ChatShareEndedBy::StopAll);
        if ended
            && last
            && !mount_kept
            && let Err(e) = self.mount.release().await
        {
            tracing::warn!("chatshare: mount release: {e:#}");
        }
        self.wake.notify_one();
        Ok(row.filter(|_| ended).map(|r| self.model(&r)))
    }

    /// `chat_share_revoke`: a share id or `session:<SessionId>`.
    pub async fn revoke(&self, id: &str) -> anyhow::Result<Vec<ChatShare>> {
        let ids: Vec<String> = match id.strip_prefix("session:") {
            Some(s) => self
                .store
                .list(Some(s), false)
                .await?
                .into_iter()
                .map(|r| r.id)
                .collect(),
            None => vec![id.to_owned()],
        };
        let mut out = Vec::new();
        for i in ids {
            if let Some(s) = self.end(&i, ChatShareEndedBy::User).await? {
                out.push(s);
            }
        }
        Ok(out)
    }

    /// End every live share (the mount stopped, a session went away).
    pub async fn end_all(&self, by: ChatShareEndedBy, session: Option<SessionId>) {
        let ids: Vec<String> = self
            .live
            .read()
            .values()
            .filter(|l| session.is_none_or(|s| l.session == s))
            .map(|l| l.id.clone())
            .collect();
        for id in ids {
            if let Err(e) = self.end(&id, by).await {
                tracing::warn!("chatshare: end {id}: {e:#}");
            }
        }
    }

    /// `chat_share_link`.
    pub async fn link(&self, id: &str) -> anyhow::Result<String> {
        let live = self.live(id).context("that share is not live")?;
        let token = match live.token() {
            Some(t) => t,
            None => self
                .vault_token(id)
                .await
                .context("the link is no longer stored; create a new share")?,
        };
        let host = self.host.lock().clone();
        Ok(url(&host, &token))
    }

    /// `chat_share_rotate_key`: a new key (or none); every grant dropped, the lock cleared.
    pub async fn rotate_key(&self, id: &str, key: bool) -> anyhow::Result<ChatShareCreated> {
        let live = self.live(id).context("that share is not live")?;
        let new = key.then(auth::new_key);
        let phc = match &new {
            Some(k) => {
                let k = k.clone();
                Some(tokio::task::spawn_blocking(move || auth::hash_key(&k)).await??)
            }
            None => None,
        };
        self.store.set_key(id, phc.as_deref()).await?;
        self.grants.drop_share(id);
        self.limits.reset_share(id);
        live.close_all(CloseReason::Rejoin, true);
        let _ = live.tx.send(Signal::GrantsDropped);
        let row = self.store.get(id).await?.context("share vanished")?;
        self.emit(&row).await;
        let url = self.link(id).await.unwrap_or_default();
        Ok(ChatShareCreated {
            share: self.model(&row),
            url,
            key: new,
        })
    }

    /// `chat_share_presence`.
    pub fn presence_of(&self, session: Option<SessionId>) -> Vec<ChatSharePresence> {
        self.live
            .read()
            .values()
            .filter(|l| session.is_none_or(|s| l.session == s))
            .map(|l| self.presence.snapshot(&l.id, &l.session.to_string()))
            .collect()
    }

    /// The live row behind a presented token, or `None` (unknown, ended, expired, locked).
    async fn by_token(&self, token: &str) -> anyhow::Result<Option<Row>> {
        let Some(hash) = auth::token_hash(token) else {
            return Ok(None);
        };
        Ok(self
            .store
            .by_token_hash(&hash)
            .await?
            .filter(|r| r.ended_ms.is_none() && now_ms() < r.expires_ms))
    }

    /// `POST /c/api/open`.
    pub async fn api_open(&self, token: &str, visitor: IpAddr) -> ApiAnswer {
        let bucket = auth::ip_bucket(visitor);
        if let Err(r) = self.limits.call(&bucket, Instant::now()) {
            return ApiAnswer::refused(r);
        }
        let Ok(Some(row)) = self.by_token(token).await else {
            return ApiAnswer::gone();
        };
        if row.locked_ms.is_some() {
            return ApiAnswer::refused(Refusal::Locked(std::time::Duration::from_secs(3600)));
        }
        // Keyed share: nothing about the chat (title, id, expiry) before the key is accepted;
        // the title arrives in `welcome`. http.rs `pre_auth` cuts the same way as a backstop.
        if row.key_phc.is_some() {
            return ApiAnswer::ok(json!({"key": true, "mode": row.mode.as_str()}));
        }
        let title = self.title(&row).await;
        ApiAnswer::ok(json!({
            "share": row.id,
            "mode": row.mode.as_str(),
            "key": false,
            "title": title,
            "expires_ms": row.expires_ms,
        }))
    }

    /// The scrubbed session title.
    pub async fn title(&self, row: &Row) -> String {
        let session = SessionId(row.session.parse().unwrap_or_default());
        let raw = self
            .sessions
            .page(session, None, 1)
            .await
            .ok()
            .and_then(|p| p.title)
            .unwrap_or_else(|| "Shared chat".into());
        let sc = crate::project::Scrubber {
            session,
            strip: Vec::new(),
        };
        sc.scrub(&raw)
    }

    /// `POST /c/api/join`.
    pub async fn api_join(
        &self,
        token: &str,
        key: Option<&str>,
        name: &str,
        visitor: IpAddr,
    ) -> ApiAnswer {
        let bucket = auth::ip_bucket(visitor);
        let now = Instant::now();
        if let Err(r) = self.limits.call(&bucket, now) {
            return ApiAnswer::refused(r);
        }
        let Ok(Some(row)) = self.by_token(token).await else {
            return ApiAnswer::gone();
        };
        if row.locked_ms.is_some() {
            return ApiAnswer::refused(Refusal::Locked(std::time::Duration::from_secs(3600)));
        }
        let Some(name) = auth::clean_name(name) else {
            return ApiAnswer {
                status: 400,
                body: json!({"error": "bad_name"}),
            };
        };
        if let Some(phc) = &row.key_phc {
            if let Err(r) = self.limits.check_bucket(&row.id, &bucket, now) {
                return ApiAnswer::refused(r);
            }
            match self
                .limits
                .verify(key.unwrap_or_default().to_owned(), phc.clone())
                .await
            {
                Err(r) => return ApiAnswer::refused(r),
                Ok(true) => self.limits.succeed(&row.id, &bucket),
                Ok(false) => {
                    let left = self.limits.fail(&row.id, &bucket, now);
                    if let Ok((_, locked)) = self
                        .store
                        .bad_try(&row.id, auth::GLOBAL_CAP, now_ms())
                        .await
                        && locked
                    {
                        self.lock(&row.id).await;
                    }
                    if left == 0 {
                        return ApiAnswer::refused(Refusal::Locked(auth::BUCKET_LOCK));
                    }
                    return ApiAnswer {
                        status: 401,
                        body: json!({"error": "bad_key", "left": left}),
                    };
                }
            }
        }
        let guest = auth::new_guest_id();
        let grant = self.grants.issue(&row.id, &guest, &name, &bucket);
        if let Some(l) = self.live(&row.id) {
            l.strip(grant.clone());
        }
        let _ = self
            .store
            .guest_seen(&row.id, &guest, &name, &bucket, now_ms())
            .await;
        ApiAnswer::ok(json!({"grant": grant, "guest": guest, "expires_ms": row.expires_ms}))
    }

    /// The global cap was hit: close every socket, drop grants, tell the owner.
    async fn lock(&self, id: &str) {
        if let Some(l) = self.live(id) {
            l.close_all(CloseReason::Locked, true);
        }
        self.grants.drop_share(id);
        if let Ok(Some(r)) = self.store.get(id).await {
            self.emit(&r).await;
        }
    }

    /// Admit one more socket from `bucket` on `share`; `Err` is the close code.
    pub fn admit_socket(&self, share: &str, bucket: &str) -> Result<SocketSlot<'_>, u16> {
        if self.sockets.fetch_add(1, Ordering::SeqCst) >= SOCKETS_PER_ENGINE {
            self.sockets.fetch_sub(1, Ordering::SeqCst);
            return Err(4503);
        }
        let slot = SocketSlot {
            engine: self,
            key: (share.to_owned(), bucket.to_owned()),
        };
        let mut b = self.bucket_sockets.lock();
        let per_share: u32 = b
            .iter()
            .filter(|((s, _), _)| s == share)
            .map(|(_, n)| *n)
            .sum();
        let n = b.entry(slot.key.clone()).or_insert(0);
        *n += 1;
        if per_share >= SOCKETS_PER_SHARE {
            return Err(4503);
        }
        if *n > SOCKETS_PER_BUCKET {
            return Err(4429);
        }
        Ok(slot)
    }

    /// Exposes files a projected entry names (attachments, tool files).
    pub fn exposer<'a>(&'a self, share: &'a str) -> impl FnMut(&Path) -> Option<FileRef> + 'a {
        move |p: &Path| self.expose(share, p, false)
    }

    /// Images referenced from assistant markdown.
    pub fn image_exposer<'a>(
        &'a self,
        share: &'a str,
    ) -> impl FnMut(&Path) -> Option<FileRef> + 'a {
        move |p: &Path| self.expose(share, p, true)
    }

    /// Project an agent event once per live share of its session and publish the result.
    pub async fn on_agent(&self, ev: agent::AgentEvent) {
        let Some(session) = ev.session() else { return };
        if matches!(ev, agent::AgentEvent::SessionDeleted { .. }) {
            self.end_all(ChatShareEndedBy::SessionDeleted, Some(session))
                .await;
            return;
        }
        for l in self.live_of(session) {
            let pending = {
                let mut f = l.feed.lock();
                let mut expose = |p: &Path| self.expose(&l.id, p, false);
                let (evs, fx) = f.proj.agent(&ev, Instant::now(), &mut expose);
                l.emit(&mut f, evs);
                for e in fx {
                    match e {
                        Effect::Sent {
                            guest,
                            client,
                            state,
                        } => {
                            let _ = l.tx.send(Signal::Sent {
                                guest,
                                client,
                                state,
                            });
                        }
                        Effect::SessionDeleted => {}
                    }
                }
                f.proj.pending()
            };
            if pending {
                l.arm_flush();
            }
        }
    }

    /// Show an approval raised in a shared session (or its subagents) as `approval_wait`.
    pub fn on_approval_requested(&self, r: tools::approval::ApprovalRequested) {
        for l in self.live.read().values() {
            if l.session == r.session || r.root_session == Some(l.session) {
                let mut f = l.feed.lock();
                f.approvals.insert(r.id.0.to_string());
                let ev = f.proj.approval_requested(&r);
                l.emit(&mut f, vec![ev]);
            }
        }
    }

    /// Show the owner's answer to an approval a share showed as waiting.
    pub fn on_approval_resolved(&self, r: tools::approval::ApprovalResolved) {
        for l in self.live.read().values() {
            let mut f = l.feed.lock();
            if f.approvals.remove(&r.id.0.to_string()) {
                l.emit(&mut f, vec![Projector::approval_resolved(&r)]);
            }
        }
    }

    /// Hand a guest's message to the agent. The share learns the input first, so its queue
    /// events (which may come before the agent answers) ack the guest and the turn it opens is
    /// shown as the guest's. `Err` (busy) past [`SHARE_QUEUE`] waiting guest messages.
    pub async fn send_guest(&self, msg: GuestMessage) -> anyhow::Result<()> {
        let live = self.live(&msg.share).context("that share is not live")?;
        {
            let mut f = live.feed.lock();
            if f.proj.guests_waiting() >= SHARE_QUEUE {
                anyhow::bail!("too many guest messages are waiting");
            }
            f.proj.guest_input(
                msg.input,
                msg.client_id,
                msg.guest.clone(),
                msg.name.clone(),
                msg.text.clone(),
            );
        }
        let (share, guest, input) = (msg.share.clone(), msg.guest.clone(), msg.input);
        if let Err(e) = self.sessions.send(msg).await {
            live.feed.lock().proj.forget_input(input);
            return Err(e);
        }
        let _ = self.store.guest_sent(&share, &guest, now_ms()).await;
        Ok(())
    }
}

/// One admitted socket; dropping it frees the slot.
pub struct SocketSlot<'a> {
    engine: &'a Engine,
    key: (String, String),
}

impl Drop for SocketSlot<'_> {
    fn drop(&mut self) {
        self.engine.sockets.fetch_sub(1, Ordering::SeqCst);
        let mut b = self.engine.bucket_sockets.lock();
        if let Some(n) = b.get_mut(&self.key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                b.remove(&self.key);
            }
        }
    }
}
