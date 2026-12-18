//! Link/connect supervisor, inbound messages → agent asks, agent events →
//! outbound text / reactions / typing for WhatsApp.
//!
//! Mirrors `crates/signal/src/channel.rs` over the backend-neutral
//! [`WhatsAppTransport`] trait (never calling `whatsapp-rust` directly).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use agent::{AgentEvent, Ancestors, ChannelChat, ChannelOrigin, ChannelVia, PeerScope};
use artifact::{ArtifactShown, snapshot};
use async_trait::async_trait;
use chat_common::{backoff_delay, extension_for, sniff};
use futures::StreamExt;
use kameo::Actor;
use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use runtime::{InputId, Runtime, SessionId};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;
use tools::{
    Answer, ApprovalId, ApprovalRequested, ApprovalResolved, AskId, AskRequested, AskResolved,
    Decision,
};

use crate::commands::{self, Cx, Reply};
use crate::transport::{
    ChatKind, InboundMessage, InboundReaction, InboundReceipt, Jid, LinkState, MediaAttachment,
    MediaRef, MessageId, MessageTarget, TransportEvent, TypingState, WhatsAppTransport,
};
use crate::{
    WHATSAPP_ACTOR, WhatsAppConfig, WhatsAppEvent, WhatsAppStatus, approvals, asks, sharing,
    store_path, text,
};

/// Pause between an expired QR session and a fresh reconnect.
pub const LINK_CHAIN_PAUSE: Duration = Duration::from_secs(3);
/// Default watcher lease TTL keeping a pairing session alive and auto-renewing.
pub const LINK_WATCH_TTL: Duration = Duration::from_secs(45);
/// After this many unscanned QR cycles in a row, rotate at [`LINK_SLOW_PAUSE`].
pub const MAX_FAST_LINK_ATTEMPTS: u32 = 10;
/// Slow rotation cadence once nobody is scanning.
pub const LINK_SLOW_PAUSE: Duration = Duration::from_secs(300);
/// A connection that lived this long resets the reconnect backoff.
pub const STABLE_CONNECTION: Duration = Duration::from_secs(30);
/// Extra send attempts per chunk after the first failure.
pub const SEND_RETRIES: u32 = 2;
/// Pause between send attempts.
pub const RETRY_DELAY: Duration = Duration::from_millis(200);
/// Typing indicator refresh interval while a turn runs.
pub const TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
/// A failed phone → LID lookup is not retried before this.
pub const LID_RESOLVE_COOLDOWN: Duration = Duration::from_secs(300);
/// Number of recently sent message IDs retained to ignore self-echoes.
const SENT_ID_WINDOW: usize = 512;

/// Controls whether inbound `from_me` self-chat ("Message Yourself") messages
/// are accepted.
///
/// The channel defaults to dedicated-number mode ([`SelfChat::Ignore`]): theuth
/// runs on its own WhatsApp account and ignores every `from_me` message,
/// including self-chat. [`SelfChat::Accept`] preserves the self-chat code path
/// for a future "personal" mode where the owner links their own account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(dead_code)] // `Accept` is kept for a future personal-account mode.
pub(crate) enum SelfChat {
    /// Ignore every `from_me` message, including self-chat (default).
    #[default]
    Ignore,
    /// Accept `from_me` messages only when addressed to our own linked account.
    Accept,
}

/// Plain-text notice for a vault `secret_request`. Never answerable here.
#[must_use]
pub fn secret_notice(name: &str, note: &str) -> String {
    format!(
        "theuth asks for secret {name} — {note}. Enter it in the desktop app, the TUI (/secrets add {name}) or `t --secret-set {name}`; it will not be read from this chat."
    )
}

/// Plain-text notice for an external-store `secret_request`.
#[must_use]
pub fn external_secret_notice(name: &str, note: &str, to: &str) -> String {
    format!(
        "theuth asks for secret {name} — {note}, to store in {to}. Answer it in the desktop app or the TUI (/secrets); it will not be read from this chat."
    )
}

/// Plain-text notice for an external-store unlock card.
#[must_use]
pub fn unlock_notice(target: &str, account: &str) -> String {
    format!(
        "theuth needs {target} ({account}) unlocked. Unlock it in the desktop app or the TUI; the master password will not be read from this chat."
    )
}

/// Plain-text notice for a `secret_show` card. Never carries a value or length.
#[must_use]
pub fn secret_shown_notice(title: &str, source: &str) -> String {
    if source.trim().is_empty() {
        format!(
            "theuth is showing secret {title}. Open the desktop or mobile app to view or copy it — secret values are never sent to this chat."
        )
    } else {
        format!(
            "theuth is showing secret {title} ({source}). Open the desktop or mobile app to view or copy it — secret values are never sent to this chat."
        )
    }
}

/// Strips ` -.()` and prefixes `+` when what remains is all digits, so
/// `"+1 (409) 519-3333"` and `"14095193333"` both match `"+14095193333"`.
#[must_use]
pub fn normalize_number(s: &str) -> String {
    chat_common::normalize_number(s)
}

/// Resolved WhatsApp contact: canonical E.164 phone number plus optional LID
/// JID learned from inbound traffic or transport lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    /// Canonical E.164 phone number (empty if unresolved).
    pub number: String,
    /// Known anonymous LID JID (`<digits>@lid`), if seen.
    pub lid: Option<Jid>,
}

impl Recipient {
    /// Creates a recipient from a phone number (normalized to E.164).
    #[must_use]
    pub fn new(number: impl AsRef<str>) -> Self {
        Self {
            number: normalize_number(number.as_ref()),
            lid: None,
        }
    }

    /// Outbound destination JID: phone-number JID (`@s.whatsapp.net`) when the
    /// E.164 is valid, falling back to `lid` if available.
    #[must_use]
    pub fn target_jid(&self) -> Option<Jid> {
        if !self.number.is_empty()
            && let Ok(pn) = Jid::from_phone(&self.number)
        {
            return Some(pn);
        }
        self.lid.as_ref().map(Jid::to_bare)
    }
}

/// One bound thread persisted in `<data_dir>/whatsapp/threads.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Thread {
    /// The live session; `None` when bound to an agent that has no desk yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// The contact's bare LID JID (`<digits>@lid`), when seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lid: Option<String>,
    /// The roster agent this contact addressed; `None` = theuth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `agent`'s title, the outbound prefix (`"<Title> — "`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_title: Option<String>,
    /// The task the thread's messages are appended to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// Contact → live session (+ LID), persisted at `<data_dir>/whatsapp/threads.json`
/// on every change.
#[derive(Debug)]
pub struct Threads {
    path: PathBuf,
    map: BTreeMap<String, Thread>,
}

impl Threads {
    /// Reads the file; missing or corrupt → empty.
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("whatsapp").join("threads.json");
        let map = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, Thread>>(&bytes).ok())
            .unwrap_or_default();
        Self { path, map }
    }

    fn save(&self) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let result = serde_json::to_vec_pretty(&self.map)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&self.path, bytes));
        if let Err(e) = result {
            tracing::warn!(path = %self.path.display(), error = %e, "failed to save whatsapp threads");
        }
    }

    /// The session bound to `number`.
    #[must_use]
    pub fn get(&self, number: &str) -> Option<SessionId> {
        self.map
            .get(&normalize_number(number))
            .and_then(|t| t.session)
    }

    /// Whether some number's thread is `session`.
    #[must_use]
    pub fn is_bound(&self, session: SessionId) -> bool {
        self.map.values().any(|t| t.session == Some(session))
    }

    /// Finds the canonical phone number persisted for a bare LID JID, if any.
    #[must_use]
    pub fn number_for_lid(&self, lid: &Jid) -> Option<String> {
        let bare = lid.to_bare();
        self.map
            .iter()
            .find(|(_, t)| t.lid.as_deref() == Some(bare.as_str()))
            .map(|(n, _)| n.clone())
    }

    /// Whom to send to for `session`: its number plus any learned LID.
    #[must_use]
    pub fn recipient_for(&self, session: SessionId) -> Option<Recipient> {
        self.map
            .iter()
            .find(|(_, t)| t.session == Some(session))
            .map(|(n, t)| Recipient {
                number: n.clone(),
                lid: t.lid.as_deref().map(Jid::from_raw),
            })
    }

    /// `number` as a recipient, with the LID its thread learned, if any.
    #[must_use]
    pub fn recipient(&self, number: &str) -> Recipient {
        let norm = normalize_number(number);
        Recipient {
            lid: self
                .map
                .get(&norm)
                .and_then(|t| t.lid.as_deref())
                .map(Jid::from_raw),
            number: norm,
        }
    }

    /// Binds `who` to `session` for theuth (any agent binding is dropped),
    /// keeps a previously learned LID when `who` has none, and saves if
    /// anything changed.
    pub fn bind(&mut self, who: &Recipient, session: SessionId) {
        let key = normalize_number(&who.number);
        let lid = who
            .lid
            .as_ref()
            .map(|l| l.to_bare().as_str().to_owned())
            .or_else(|| self.map.get(&key).and_then(|t| t.lid.clone()));
        let thread = Thread {
            session: Some(session),
            lid,
            ..Thread::default()
        };
        if self.map.get(&key) != Some(&thread) {
            self.map.insert(key, thread);
            self.save();
        }
    }

    /// Binds `who` to `agent`: `session` = the agent's desk when given, else
    /// the thread keeps the one it had; `task` replaces the old.
    pub fn bind_agent(
        &mut self,
        who: &Recipient,
        session: Option<SessionId>,
        agent: String,
        title: String,
        task: Option<String>,
    ) {
        let key = normalize_number(&who.number);
        let old = self.map.get(&key);
        let thread = Thread {
            session: session.or_else(|| old.and_then(|t| t.session)),
            lid: who
                .lid
                .as_ref()
                .map(|l| l.to_bare().as_str().to_owned())
                .or_else(|| old.and_then(|t| t.lid.clone())),
            agent: Some(agent),
            agent_title: Some(title),
            task,
        };
        if old != Some(&thread) {
            self.map.insert(key, thread);
            self.save();
        }
    }

    /// Back to theuth: drops `number`'s agent, title and task; session stays.
    pub fn clear_agent(&mut self, number: &str) {
        if let Some(t) = self.map.get_mut(&normalize_number(number))
            && t.agent.is_some()
        {
            t.agent = None;
            t.agent_title = None;
            t.task = None;
            self.save();
        }
    }

    /// `number`'s agent binding: `(agent, title, task)`; title = agent when unset.
    #[must_use]
    pub fn agent_of(&self, number: &str) -> Option<(&str, &str, Option<&str>)> {
        let t = self.map.get(&normalize_number(number))?;
        let agent = t.agent.as_deref()?;
        Some((
            agent,
            t.agent_title.as_deref().unwrap_or(agent),
            t.task.as_deref(),
        ))
    }

    /// Records a learned LID on an existing thread if not yet set.
    pub fn note_lid(&mut self, number: &str, lid: &Jid) {
        let key = normalize_number(number);
        let bare = lid.to_bare().as_str().to_owned();
        if let Some(t) = self.map.get_mut(&key)
            && t.lid.as_deref() != Some(bare.as_str())
        {
            t.lid = Some(bare);
            self.save();
        }
    }

    /// Drops `number`'s binding and saves.
    pub fn unbind(&mut self, number: &str) {
        if self.map.remove(&normalize_number(number)).is_some() {
            self.save();
        }
    }

    /// Every session binding.
    #[must_use]
    pub fn all(&self) -> Vec<(String, SessionId)> {
        self.map
            .iter()
            .filter_map(|(n, t)| Some((n.clone(), t.session?)))
            .collect()
    }
}

/// The asks the channel makes of other plugins, behind a trait so the
/// inbound/outbound paths are testable without live actors.
#[async_trait]
trait Port: Send + Sync {
    async fn new_root(&self, scope: PeerScope) -> Result<SessionId, String>;
    async fn send_input(
        &self,
        session: Option<SessionId>,
        text: String,
        files: Vec<PathBuf>,
        channel: ChannelOrigin,
    ) -> Result<SessionId, String>;
    async fn steer(
        &self,
        session: SessionId,
        id: InputId,
        text: String,
        files: Vec<PathBuf>,
        channel: ChannelOrigin,
    ) -> Result<(), String>;
    async fn resolve(&self, id: ApprovalId, decision: Decision) -> Result<bool, String>;
    async fn answer_ask(&self, id: AskId, answers: Option<Vec<Answer>>) -> Result<bool, String>;
    async fn ancestors(&self, session: SessionId) -> Result<Vec<SessionId>, String>;
}

/// [`Port`] over the registered `agent` and `approval` actors.
struct Actors;

#[async_trait]
impl Port for Actors {
    async fn new_root(&self, scope: PeerScope) -> Result<SessionId, String> {
        chat_common::port::new_root(scope).await
    }

    async fn send_input(
        &self,
        session: Option<SessionId>,
        text: String,
        files: Vec<PathBuf>,
        channel: ChannelOrigin,
    ) -> Result<SessionId, String> {
        chat_common::port::send_input(session, text, files, channel).await
    }

    async fn steer(
        &self,
        session: SessionId,
        id: InputId,
        text: String,
        files: Vec<PathBuf>,
        channel: ChannelOrigin,
    ) -> Result<(), String> {
        chat_common::port::steer(session, id, text, files, channel).await
    }

    async fn resolve(&self, id: ApprovalId, decision: Decision) -> Result<bool, String> {
        chat_common::port::resolve(id, decision).await
    }

    async fn answer_ask(&self, id: AskId, answers: Option<Vec<Answer>>) -> Result<bool, String> {
        chat_common::port::answer_ask(id, answers).await
    }

    async fn ancestors(&self, session: SessionId) -> Result<Vec<SessionId>, String> {
        chat_common::agents()?
            .ask(Ancestors { session })
            .await
            .map(|chain| chain.into_iter().map(|a| a.id).collect())
            .map_err(|e| e.to_string())
    }
}

/// Inbound protocol items handled sequentially by the inbound worker task.
enum InboundItem {
    Message(Box<InboundMessage>),
    Reaction(InboundReaction),
    Receipt(InboundReceipt),
}

/// Bus events the channel renders, in bus order.
enum Event {
    Agent(Box<AgentEvent>),
    Requested(Box<ApprovalRequested>),
    Resolved(ApprovalResolved),
    AskRequested(AskRequested),
    AskResolved(AskResolved),
    Artifact(Box<ArtifactShown>),
    Secret(secrets::SecretsEvent),
    Lease(mesh::LeaseState),
    Predicted(Box<double::DoublePredicted>),
    DoubleAnswered(Box<double::DoubleAnswered>),
    Share(Box<share::Share>),
    ShareSeed(Vec<share::Share>),
}

/// Bus subscriber: forwards into the ordered event worker.
#[derive(Actor)]
struct Bus {
    tx: mpsc::UnboundedSender<Event>,
}

impl Message<mesh::MeshEvent> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: mesh::MeshEvent, _: &mut Context<Self, ()>) {
        if let mesh::MeshEvent::Lease(lease) = m {
            let _ = self.tx.send(Event::Lease(lease));
        }
    }
}

impl Message<AgentEvent> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: AgentEvent, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Agent(Box::new(m)));
    }
}

impl Message<ApprovalRequested> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: ApprovalRequested, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Requested(Box::new(m)));
    }
}

impl Message<ApprovalResolved> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: ApprovalResolved, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Resolved(m));
    }
}

impl Message<AskRequested> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: AskRequested, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::AskRequested(m));
    }
}

impl Message<AskResolved> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: AskResolved, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::AskResolved(m));
    }
}

impl Message<ArtifactShown> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: ArtifactShown, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Artifact(Box::new(m)));
    }
}

impl Message<share::ShareChanged> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: share::ShareChanged, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Share(Box::new(m.share)));
    }
}

impl Message<double::DoublePredicted> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: double::DoublePredicted, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Predicted(Box::new(m)));
    }
}

impl Message<double::DoubleAnswered> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: double::DoubleAnswered, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::DoubleAnswered(Box::new(m)));
    }
}

impl Message<secrets::SecretsEvent> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: secrets::SecretsEvent, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Secret(m));
    }
}

/// Requests from [`Handle`] to the supervisor.
enum Control {
    Link(oneshot::Sender<Result<String, String>>),
    LinkWatch {
        watching: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Unlink(oneshot::Sender<Result<(), String>>),
}

/// Active pairing QR payload and its expiry instants.
#[derive(Clone, Debug)]
struct ActiveQr {
    url: String,
    expires_at: Instant,
    expires_at_ms: u64,
}

impl ActiveQr {
    fn is_live(&self) -> bool {
        Instant::now() < self.expires_at && now_ms() < self.expires_at_ms
    }
}

enum PauseOutcome {
    Ready,
    LeaseEnded,
    Shutdown,
}

enum LinkedPause {
    Ready,
    Unlinked,
    Shutdown,
}

/// Bidirectional LID ⇄ canonical E.164 directory (WhatsApp counterpart of
/// Signal's `AciDirectory`).
#[derive(Default)]
struct IdentityDirectory {
    by_lid: HashMap<Jid, String>,
    by_number: HashMap<String, Jid>,
    failed_at: HashMap<String, Instant>,
}

impl IdentityDirectory {
    fn record(&mut self, lid: &Jid, number: &str) {
        let bare = lid.to_bare();
        let norm = normalize_number(number);
        if bare.is_lid() && !norm.is_empty() {
            self.by_lid.insert(bare.clone(), norm.clone());
            self.by_number.insert(norm.clone(), bare);
            self.failed_at.remove(&norm);
        }
    }
}

/// Bounded FIFO set of message IDs sent by this channel (for echo suppression).
#[derive(Default)]
struct SentIds {
    order: VecDeque<MessageId>,
    set: HashSet<MessageId>,
}

impl SentIds {
    fn insert(&mut self, id: MessageId) {
        if self.set.insert(id.clone()) {
            self.order.push_back(id);
            while self.order.len() > SENT_ID_WINDOW {
                if let Some(old) = self.order.pop_front() {
                    self.set.remove(&old);
                }
            }
        }
    }

    fn contains(&self, id: &MessageId) -> bool {
        self.set.contains(id)
    }
}

/// Per-session outbound state between `TurnStarted` and `TurnFinished`.
#[derive(Default)]
struct Turn {
    in_flight: bool,
    text: String,
    /// Inbound user message targets waiting for the terminal reaction.
    marks: Vec<MessageTarget>,
    typing: Option<AbortHandle>,
    /// The last input was a voice note: flushed blocks also go out as audio clips.
    voice: bool,
    /// The previous block's clip send; the next clip waits for it.
    clip_tail: Option<JoinHandle<()>>,
    /// The turn's first block already carries the agent's `"<Title> — "`.
    prefixed: bool,
}

pub(crate) struct State {
    allowed: Vec<String>,
    pub(crate) threads: Threads,
    ids: IdentityDirectory,
    sent_ids: SentIds,
    turns: HashMap<SessionId, Turn>,
    last_event: Option<WhatsAppEvent>,
    active_qr: Option<ActiveQr>,
    linked_jid: Option<Jid>,
    pub(crate) lease: roster::lease::Follower,
    sharing: sharing::Notices,
    /// 248 §5.4: the owner's running briefing, by number.
    pub(crate) briefs: HashMap<String, briefing::clauses::ChannelBrief>,
    /// Voice-note transcripts the briefing took but did not use, by message timestamp.
    pub(crate) heard: HashMap<u64, Result<voice::Transcript, String>>,
}

pub(crate) struct Channel {
    pub(crate) transport: Arc<dyn WhatsAppTransport>,
    port: Arc<dyn Port>,
    pub(crate) rt: Runtime,
    pub(crate) device_name: String,
    owner: RwLock<String>,
    pub(crate) pictures: bool,
    self_chat: SelfChat,
    link_watch_ttl: Duration,
    control: mpsc::UnboundedSender<Control>,
    state: Mutex<State>,
    approvals: tokio::sync::Mutex<approvals::Pending>,
    asks: tokio::sync::Mutex<asks::Pending>,
    /// 248 §5.4: the briefing engine (the `briefing` actor; a fake in tests).
    pub(crate) briefer: Arc<dyn briefing::clauses::Briefer>,
    /// Transcription and synthesis for the briefing (the `voice` plugin; a fake in tests).
    pub(crate) speech: Arc<dyn crate::brief::Speech>,
}

/// Control handle the `"whatsapp"` actor uses. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    pub(crate) chan: Arc<Channel>,
}

impl Handle {
    /// The current QR payload (starting a fresh pairing session when idle or
    /// expired), or `Err("already linked as <number>")`. Grants a watcher
    /// lease of [`LINK_WATCH_TTL`].
    pub async fn link(&self) -> Result<String, String> {
        self.chan.control_link().await
    }

    /// Renew (`watching: true`) or release (`watching: false`) the pairing QR
    /// watcher lease.
    pub async fn link_watch(&self, watching: bool) -> Result<(), String> {
        self.chan.control_link_watch(watching).await
    }

    /// The current [`WhatsAppStatus`] snapshot.
    pub async fn status(&self) -> WhatsAppStatus {
        self.chan.status().await
    }

    /// Adds `number` to the live allowlist (the config file is `lib.rs`'s job).
    pub async fn allow(&self, number: String) -> Result<(), String> {
        let number = normalize_number(&number);
        if number.is_empty() {
            return Err("not a phone number".into());
        }
        if number == self.chan.owner() {
            return Err(format!("{number} is the owner"));
        }
        if self.chan.self_chat == SelfChat::Ignore && self.chan.is_self_account(&number) {
            return Err(format!("{number} is theuth's own WhatsApp account"));
        }
        let mut s = self.chan.lock();
        if !s.allowed.contains(&number) {
            s.allowed.push(number);
        }
        Ok(())
    }

    /// Updates the live owner number (and removes it from the live allowlist if present).
    pub fn set_owner(&self, number: String) {
        self.chan.set_owner(number);
    }

    /// Removes `number` from the live allowlist.
    pub async fn remove_allowed(&self, number: String) -> Result<(), String> {
        let number = normalize_number(&number);
        let mut s = self.chan.lock();
        let before = s.allowed.len();
        s.allowed.retain(|n| *n != number);
        if s.allowed.len() == before {
            return Err(format!("{number} is not in the allowed list"));
        }
        Ok(())
    }

    /// Stops the pump, unlinks and deletes `wa.db`, publishes `Unlinked` and
    /// re-enters the linking phase. Threads are kept.
    pub async fn unlink(&self) -> Result<(), String> {
        self.chan.control_unlink().await
    }
}

/// Spawns the supervisor under `rt.shutdown`; returns immediately.
pub fn spawn(transport: Arc<dyn WhatsAppTransport>, cfg: WhatsAppConfig, rt: Runtime) -> Handle {
    spawn_with(transport, cfg, rt, Arc::new(Actors))
}

fn spawn_with(
    transport: Arc<dyn WhatsAppTransport>,
    cfg: WhatsAppConfig,
    rt: Runtime,
    port: Arc<dyn Port>,
) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    let chan = Arc::new(Channel::new(transport, cfg, rt, port, tx));
    tokio::spawn(run(Arc::clone(&chan), rx));
    Handle { chan }
}

/// An unstarted channel over `transport` (no supervisor task); for unit tests.
#[cfg(test)]
pub(crate) fn unstarted(
    transport: Arc<dyn WhatsAppTransport>,
    cfg: WhatsAppConfig,
    rt: Runtime,
) -> Handle {
    let (tx, _rx) = mpsc::unbounded_channel();
    Handle {
        chan: Arc::new(Channel::new(transport, cfg, rt, Arc::new(Actors), tx)),
    }
}

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

const STOPPED: &str = "whatsapp channel stopped";
const APP_NOTE: &str = "Interactive app — open on desktop/web";

/// Supervisor: connects `WhatsAppTransport`, handles QR pairing rotations,
/// reconnect backoff, unlink/relink, and pumps inbound/bus workers until shutdown.
async fn run(chan: Arc<Channel>, mut ctrl: mpsc::UnboundedReceiver<Control>) {
    let (in_tx, mut in_rx) = mpsc::unbounded_channel::<InboundItem>();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();

    if let Ok(engine) = share::rpc_support::engine() {
        let seed = ev_tx.clone();
        tokio::spawn(async move {
            match engine.list().await {
                Ok(list) => {
                    let _ = seed.send(Event::ShareSeed(list));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "whatsapp: share list for the live-share notice");
                }
            }
        });
    }

    let bus = Bus::spawn_with_mailbox(Bus { tx: ev_tx }, runtime::subscriber_mailbox());
    chan.rt.subscribe::<Bus, AgentEvent>(&bus).await;
    chan.rt.subscribe::<Bus, ApprovalRequested>(&bus).await;
    chan.rt.subscribe::<Bus, ApprovalResolved>(&bus).await;
    chan.rt.subscribe::<Bus, AskRequested>(&bus).await;
    chan.rt.subscribe::<Bus, AskResolved>(&bus).await;
    chan.rt.subscribe::<Bus, ArtifactShown>(&bus).await;
    chan.rt.subscribe::<Bus, secrets::SecretsEvent>(&bus).await;
    chan.rt.subscribe::<Bus, mesh::MeshEvent>(&bus).await;
    chan.rt
        .subscribe::<Bus, double::DoublePredicted>(&bus)
        .await;
    chan.rt.subscribe::<Bus, double::DoubleAnswered>(&bus).await;
    chan.rt.subscribe::<Bus, share::ShareChanged>(&bus).await;

    let identity = {
        let chan = Arc::clone(&chan);
        tokio::spawn(async move {
            if let Some(mesh) = chan.rt.lookup_when::<mesh::Mesh>(mesh::MESH_ACTOR).await
                && let Ok(lease) = mesh.ask(mesh::Lease).await
                && let Some(holding) = chan.lock().lease.set_self(lease.self_id.0)
            {
                tracing::info!(holding, "whatsapp: hub duties re-evaluated for this engine");
            }
        })
    };
    let inbound = {
        let chan = Arc::clone(&chan);
        tokio::spawn(async move {
            while let Some(item) = in_rx.recv().await {
                chan.handle_inbound(item).await;
            }
        })
    };
    let events = {
        let chan = Arc::clone(&chan);
        tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                chan.handle_event(ev).await;
            }
        })
    };

    chan.supervise(&mut ctrl, &in_tx).await;

    let _ = chan.transport.disconnect().await;
    drop(in_tx);
    inbound.abort();
    events.abort();
    identity.abort();
    bus.kill();
}

impl Channel {
    fn new(
        transport: Arc<dyn WhatsAppTransport>,
        cfg: WhatsAppConfig,
        rt: Runtime,
        port: Arc<dyn Port>,
        control: mpsc::UnboundedSender<Control>,
    ) -> Self {
        let owner = normalize_number(&cfg.owner);
        let allowed = cfg
            .allowed
            .iter()
            .map(|n| normalize_number(n))
            .filter(|n| !n.is_empty() && *n != owner)
            .collect();
        let threads = Threads::load(&rt.data_dir);
        let mut ids = IdentityDirectory::default();
        for (num, t) in &threads.map {
            if let Some(lid) = t.lid.as_deref() {
                ids.record(&Jid::from_raw(lid), num);
            }
        }
        Self {
            transport,
            port,
            device_name: crate::effective_device_name(&cfg.device_name),
            owner: RwLock::new(owner),
            pictures: cfg.pictures,
            self_chat: SelfChat::default(),
            link_watch_ttl: LINK_WATCH_TTL,
            control,
            state: Mutex::new(State {
                allowed,
                threads,
                ids,
                sent_ids: SentIds::default(),
                turns: HashMap::new(),
                last_event: None,
                active_qr: None,
                linked_jid: None,
                lease: roster::lease::Follower::default(),
                sharing: sharing::Notices::default(),
                briefs: HashMap::new(),
                heard: HashMap::new(),
            }),
            approvals: tokio::sync::Mutex::new(approvals::Pending::default()),
            asks: tokio::sync::Mutex::new(asks::Pending::default()),
            briefer: Arc::new(briefing::clauses::ActorBriefer),
            speech: Arc::new(crate::brief::ActorSpeech),
            rt,
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn owner(&self) -> String {
        self.owner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_owner(&self, number: String) {
        let number = normalize_number(&number);
        *self.owner.write().unwrap_or_else(PoisonError::into_inner) = number.clone();
        self.lock().allowed.retain(|n| *n != number);
    }

    async fn publish(&self, ev: WhatsAppEvent) {
        self.lock().last_event = Some(ev.clone());
        self.rt.publish(ev).await;
    }

    pub(crate) fn is_linked(&self) -> bool {
        matches!(self.transport.link_state(), LinkState::Linked { .. })
            || self.lock().linked_jid.is_some()
    }

    fn account_number(&self) -> Option<String> {
        if let LinkState::Linked { jid } = self.transport.link_state() {
            return jid.to_e164().or_else(|| Some(jid.to_bare().to_string()));
        }
        self.lock()
            .linked_jid
            .as_ref()
            .and_then(|j| j.to_e164().or_else(|| Some(j.to_bare().to_string())))
    }

    fn already_linked(&self) -> String {
        format!(
            "already linked as {}",
            self.account_number().unwrap_or_else(|| "unknown".into())
        )
    }

    async fn status(&self) -> WhatsAppStatus {
        let registered = self.is_linked();
        let number = self.account_number();
        let s = self.lock();
        let state = match &s.last_event {
            Some(WhatsAppEvent::LinkUrl { .. })
                if s.active_qr.as_ref().is_none_or(|q| !q.is_live()) =>
            {
                Some(WhatsAppEvent::LinkExpired)
            }
            other => other.clone(),
        };
        WhatsAppStatus {
            state,
            registered,
            number,
            device_name: self.device_name.clone(),
            owner: self.owner(),
            allowed: s.allowed.clone(),
            threads: s.threads.all(),
        }
    }

    async fn control_link(&self) -> Result<String, String> {
        let (tx, rx) = oneshot::channel();
        self.control
            .send(Control::Link(tx))
            .map_err(|_| STOPPED.to_string())?;
        rx.await.map_err(|_| STOPPED.to_string())?
    }

    async fn control_link_watch(&self, watching: bool) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.control
            .send(Control::LinkWatch {
                watching,
                reply: tx,
            })
            .map_err(|_| STOPPED.to_string())?;
        rx.await.map_err(|_| STOPPED.to_string())?
    }

    async fn control_unlink(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.control
            .send(Control::Unlink(tx))
            .map_err(|_| STOPPED.to_string())?;
        rx.await.map_err(|_| STOPPED.to_string())?
    }

    // -- supervisor ------------------------------------------------------

    async fn supervise(
        &self,
        ctrl: &mut mpsc::UnboundedReceiver<Control>,
        in_tx: &mpsc::UnboundedSender<InboundItem>,
    ) {
        enum Mode {
            Idle,
            Pairing {
                saw_qr: bool,
                expired_cycles: u32,
                next_delay: Duration,
            },
            Linked {
                next_delay: Duration,
            },
        }

        enum InnerExit {
            Shutdown,
            DisconnectToIdle {
                publish: Option<WhatsAppEvent>,
                fail_waiters: Option<String>,
            },
            DisconnectAndRepair,
            ReconnectPairing {
                saw_qr: bool,
                expired_cycles: u32,
                delay: Duration,
            },
            ReconnectLinked {
                delay: Duration,
            },
            UnlinkToIdle {
                reply: Option<oneshot::Sender<Result<(), String>>>,
            },
        }

        let db = store_path(&self.rt.data_dir);
        let has_saved = match self.transport.has_saved_session(&db).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "whatsapp saved session check failed; starting idle");
                false
            }
        };

        let mut mode = if has_saved {
            Mode::Linked {
                next_delay: Duration::ZERO,
            }
        } else {
            self.publish(WhatsAppEvent::NotLinked).await;
            Mode::Idle
        };

        let mut fault: u32 = 0;
        let mut disconnect_attempt: u32 = 0;
        let mut connected_at: Option<Instant> = None;
        let mut watch_deadline: Option<Instant> = None;
        let mut link_waiters: Vec<oneshot::Sender<Result<String, String>>> = Vec::new();

        loop {
            if self.rt.shutdown.is_cancelled() {
                return;
            }

            let (mut linked, mut saw_qr, mut expired_cycles) = match mode {
                Mode::Idle => {
                    tokio::select! {
                        () = self.rt.shutdown.cancelled() => return,
                        c = ctrl.recv() => match c {
                            Some(Control::Link(reply)) => {
                                if self.is_linked() {
                                    let _ = reply.send(Err(self.already_linked()));
                                } else {
                                    watch_deadline = Some(Instant::now() + self.link_watch_ttl);
                                    link_waiters.push(reply);
                                    mode = Mode::Pairing {
                                        saw_qr: false,
                                        expired_cycles: 0,
                                        next_delay: Duration::ZERO,
                                    };
                                }
                            }
                            Some(Control::LinkWatch { watching, reply }) => {
                                watch_deadline =
                                    watching.then(|| Instant::now() + self.link_watch_ttl);
                                let _ = reply.send(Ok(()));
                            }
                            Some(Control::Unlink(reply)) => {
                                let _ = reply.send(Err("not linked".into()));
                            }
                            None => return,
                        },
                    }
                    continue;
                }
                Mode::Pairing {
                    saw_qr,
                    expired_cycles,
                    next_delay,
                } => {
                    if !watch_deadline.is_some_and(|d| d > Instant::now()) {
                        self.go_idle_from_pairing(saw_qr, &mut watch_deadline, &mut link_waiters)
                            .await;
                        mode = Mode::Idle;
                        continue;
                    }
                    if !next_delay.is_zero() {
                        match self
                            .sleep_pairing_pause(
                                ctrl,
                                next_delay,
                                &mut watch_deadline,
                                &mut link_waiters,
                            )
                            .await
                        {
                            PauseOutcome::Ready => {}
                            PauseOutcome::LeaseEnded => {
                                self.go_idle_from_pairing(
                                    saw_qr,
                                    &mut watch_deadline,
                                    &mut link_waiters,
                                )
                                .await;
                                mode = Mode::Idle;
                                continue;
                            }
                            PauseOutcome::Shutdown => return,
                        }
                    }
                    (false, saw_qr, expired_cycles)
                }
                Mode::Linked { next_delay } => {
                    if !next_delay.is_zero() {
                        match self.sleep_linked_ctrl(ctrl, next_delay).await {
                            LinkedPause::Ready => {}
                            LinkedPause::Unlinked => {
                                watch_deadline = None;
                                connected_at = None;
                                disconnect_attempt = 0;
                                mode = Mode::Idle;
                                continue;
                            }
                            LinkedPause::Shutdown => return,
                        }
                    }
                    (true, false, 0)
                }
            };

            if !linked {
                tracing::info!("whatsapp new pairing session started");
            }
            self.lock().active_qr = None;
            let mut stream = self.transport.events();
            if let Err(e) = self.transport.connect(&db).await {
                tracing::warn!(error = %e, "whatsapp connect failed");
                for w in link_waiters.drain(..) {
                    let _ = w.send(Err(format!("connect failed: {e}")));
                }
                let delay = backoff_delay(fault);
                fault = fault.saturating_add(1);
                if linked {
                    mode = Mode::Linked { next_delay: delay };
                } else if watch_deadline.is_some_and(|d| d > Instant::now()) {
                    mode = Mode::Pairing {
                        saw_qr,
                        expired_cycles,
                        next_delay: delay,
                    };
                } else {
                    self.go_idle_from_pairing(saw_qr, &mut watch_deadline, &mut link_waiters)
                        .await;
                    mode = Mode::Idle;
                }
                continue;
            }
            fault = 0;

            let lease_sleep = tokio::time::sleep_until(
                watch_deadline.unwrap_or_else(|| Instant::now() + self.link_watch_ttl),
            );
            tokio::pin!(lease_sleep);

            let exit = loop {
                tokio::select! {
                    () = self.rt.shutdown.cancelled() => break InnerExit::Shutdown,
                    () = &mut lease_sleep, if !linked && watch_deadline.is_some() => {
                        tracing::info!("whatsapp pairing lease lapsed; disconnecting");
                        watch_deadline = None;
                        self.lock().active_qr = None;
                        break InnerExit::DisconnectToIdle {
                            publish: Some(if saw_qr {
                                WhatsAppEvent::LinkExpired
                            } else {
                                WhatsAppEvent::NotLinked
                            }),
                            fail_waiters: Some("pairing lease expired".into()),
                        };
                    }
                    ev = stream.next() => match ev {
                        Some(TransportEvent::QrCode(qr)) => {
                            if linked {
                                continue;
                            }
                            saw_qr = true;
                            let ttl = Duration::from_secs(qr.timeout_secs);
                            let expires_at = Instant::now() + ttl;
                            let expires_at_ms = now_ms() + qr.timeout_secs.saturating_mul(1000);
                            tracing::warn!(
                                timeout_secs = qr.timeout_secs,
                                "whatsapp pairing required (scan from WhatsApp → Settings → Linked devices)"
                            );
                            self.lock().active_qr = Some(ActiveQr {
                                url: qr.code.clone(),
                                expires_at,
                                expires_at_ms,
                            });
                            self.publish(WhatsAppEvent::LinkUrl {
                                url: qr.code.clone(),
                                expires_at_ms,
                            })
                            .await;
                            for w in link_waiters.drain(..) {
                                let _ = w.send(Ok(qr.code.clone()));
                            }
                        }
                        Some(TransportEvent::PairingRefused { reason }) => {
                            tracing::warn!(%reason, "whatsapp pairing refused by server");
                            self.lock().active_qr = None;
                            watch_deadline = None;
                            break InnerExit::DisconnectToIdle {
                                publish: Some(WhatsAppEvent::LinkRefused {
                                    reason: reason.clone(),
                                }),
                                fail_waiters: Some(format!("pairing refused: {reason}")),
                            };
                        }
                        Some(TransportEvent::LinkStateChanged { state }) => match state {
                            LinkState::Pairing => {
                                if linked {
                                    tracing::warn!(
                                        "whatsapp store had no usable credentials at startup; disconnecting"
                                    );
                                    self.lock().linked_jid = None;
                                    self.lock().active_qr = None;
                                    break InnerExit::DisconnectToIdle {
                                        publish: Some(WhatsAppEvent::NotLinked),
                                        fail_waiters: None,
                                    };
                                }
                                connected_at = None;
                                self.lock().linked_jid = None;
                            }
                            LinkState::Linked { jid } => {
                                let number = jid
                                    .to_e164()
                                    .unwrap_or_else(|| jid.to_bare().to_string());
                                let had_link_url = {
                                    let mut s = self.lock();
                                    s.linked_jid = Some(jid.to_bare());
                                    s.active_qr.take().is_some()
                                };
                                if !linked {
                                    if had_link_url || saw_qr {
                                        tracing::info!(%number, "whatsapp device linked");
                                        self.publish(WhatsAppEvent::Linked { number }).await;
                                    }
                                    linked = true;
                                }
                                watch_deadline = None;
                                let already = self.already_linked();
                                for w in link_waiters.drain(..) {
                                    let _ = w.send(Err(already.clone()));
                                }
                                connected_at = Some(Instant::now());
                                disconnect_attempt = 0;
                                expired_cycles = 0;
                                self.publish(WhatsAppEvent::Connected).await;
                            }
                            LinkState::Unlinked => {
                                tracing::warn!(
                                    "whatsapp device unlinked; wiping store and returning to idle"
                                );
                                watch_deadline = None;
                                connected_at = None;
                                disconnect_attempt = 0;
                                break InnerExit::UnlinkToIdle { reply: None };
                            }
                            LinkState::Disconnected { reason } => {
                                self.lock().active_qr = None;
                                if linked {
                                    if connected_at
                                        .is_some_and(|at| at.elapsed() >= STABLE_CONNECTION)
                                    {
                                        disconnect_attempt = 0;
                                    }
                                    connected_at = None;
                                    let delay = backoff_delay(disconnect_attempt);
                                    disconnect_attempt = disconnect_attempt.saturating_add(1);
                                    if disconnect_attempt == 1 {
                                        tracing::info!(
                                            ?reason,
                                            delay_s = delay.as_secs(),
                                            "whatsapp disconnected; reconnecting"
                                        );
                                    } else {
                                        tracing::warn!(
                                            ?reason,
                                            delay_s = delay.as_secs(),
                                            attempt = disconnect_attempt,
                                            "whatsapp disconnected; reconnecting"
                                        );
                                        self.publish(WhatsAppEvent::Disconnected {
                                            retry_in_secs: delay.as_secs(),
                                        })
                                        .await;
                                    }
                                    break InnerExit::ReconnectLinked { delay };
                                } else if watch_deadline.is_some_and(|d| d > Instant::now()) {
                                    expired_cycles = expired_cycles.saturating_add(1);
                                    tracing::info!(
                                        ?reason,
                                        attempts = expired_cycles,
                                        "whatsapp QR cycle ended unscanned while watched; rotating"
                                    );
                                    let delay = if expired_cycles >= MAX_FAST_LINK_ATTEMPTS {
                                        LINK_SLOW_PAUSE
                                    } else {
                                        LINK_CHAIN_PAUSE
                                    };
                                    break InnerExit::ReconnectPairing {
                                        saw_qr,
                                        expired_cycles,
                                        delay,
                                    };
                                } else {
                                    tracing::info!(
                                        ?reason,
                                        "whatsapp QR cycle ended without watcher lease"
                                    );
                                    watch_deadline = None;
                                    break InnerExit::DisconnectToIdle {
                                        publish: Some(if saw_qr {
                                            WhatsAppEvent::LinkExpired
                                        } else {
                                            WhatsAppEvent::NotLinked
                                        }),
                                        fail_waiters: Some("pairing QR expired".into()),
                                    };
                                }
                            }
                        },
                        Some(TransportEvent::Message(msg)) => {
                            if in_tx.send(InboundItem::Message(msg)).is_err() {
                                break InnerExit::Shutdown;
                            }
                        }
                        Some(TransportEvent::Reaction(rxn)) => {
                            if in_tx.send(InboundItem::Reaction(rxn)).is_err() {
                                break InnerExit::Shutdown;
                            }
                        }
                        Some(TransportEvent::Receipt(receipt)) => {
                            if in_tx.send(InboundItem::Receipt(receipt)).is_err() {
                                break InnerExit::Shutdown;
                            }
                        }
                        Some(TransportEvent::PairCode(pc)) => {
                            tracing::info!(code = %pc.code, timeout_secs = pc.timeout_secs, "whatsapp pair code received");
                        }
                        Some(TransportEvent::Typing(_)) => {}
                        None => {
                            self.lock().active_qr = None;
                            if linked {
                                let delay = backoff_delay(disconnect_attempt);
                                disconnect_attempt = disconnect_attempt.saturating_add(1);
                                tracing::info!(delay_s = delay.as_secs(), "whatsapp event stream ended; reconnecting");
                                break InnerExit::ReconnectLinked { delay };
                            } else if watch_deadline.is_some_and(|d| d > Instant::now()) {
                                expired_cycles = expired_cycles.saturating_add(1);
                                tracing::info!(
                                    attempts = expired_cycles,
                                    "whatsapp pairing stream ended while watched; rotating"
                                );
                                let delay = if expired_cycles >= MAX_FAST_LINK_ATTEMPTS {
                                    LINK_SLOW_PAUSE
                                } else {
                                    LINK_CHAIN_PAUSE
                                };
                                break InnerExit::ReconnectPairing {
                                    saw_qr,
                                    expired_cycles,
                                    delay,
                                };
                            } else {
                                watch_deadline = None;
                                break InnerExit::DisconnectToIdle {
                                    publish: Some(if saw_qr {
                                        WhatsAppEvent::LinkExpired
                                    } else {
                                        WhatsAppEvent::NotLinked
                                    }),
                                    fail_waiters: Some("pairing QR expired".into()),
                                };
                            }
                        }
                    },
                    c = ctrl.recv() => match c {
                        Some(Control::Link(reply)) => {
                            if linked || matches!(self.transport.link_state(), LinkState::Linked { .. }) {
                                let _ = reply.send(Err(self.already_linked()));
                            } else {
                                let new_dl = Instant::now() + self.link_watch_ttl;
                                watch_deadline = Some(new_dl);
                                lease_sleep.as_mut().reset(new_dl);
                                let active = self.lock().active_qr.clone();
                                match active {
                                    Some(qr) if qr.is_live() => {
                                        let _ = reply.send(Ok(qr.url));
                                    }
                                    Some(_) => {
                                        // Stored QR has expired; tear down stale client and reconnect fresh.
                                        self.lock().active_qr = None;
                                        link_waiters.push(reply);
                                        break InnerExit::DisconnectAndRepair;
                                    }
                                    None => {
                                        link_waiters.push(reply);
                                    }
                                }
                            }
                        }
                        Some(Control::LinkWatch { watching, reply }) => {
                            if linked {
                                let _ = reply.send(Ok(()));
                            } else if watching {
                                let new_dl = Instant::now() + self.link_watch_ttl;
                                watch_deadline = Some(new_dl);
                                lease_sleep.as_mut().reset(new_dl);
                                let _ = reply.send(Ok(()));
                            } else {
                                tracing::info!("whatsapp pairing watcher released; disconnecting");
                                watch_deadline = None;
                                self.lock().active_qr = None;
                                let _ = reply.send(Ok(()));
                                break InnerExit::DisconnectToIdle {
                                    publish: Some(if saw_qr {
                                        WhatsAppEvent::LinkExpired
                                    } else {
                                        WhatsAppEvent::NotLinked
                                    }),
                                    fail_waiters: Some("pairing cancelled".into()),
                                };
                            }
                        }
                        Some(Control::Unlink(reply)) => {
                            if !linked && !self.is_linked() {
                                let _ = reply.send(Err("not linked".into()));
                            } else {
                                watch_deadline = None;
                                connected_at = None;
                                disconnect_attempt = 0;
                                break InnerExit::UnlinkToIdle { reply: Some(reply) };
                            }
                        }
                        None => break InnerExit::Shutdown,
                    },
                }
            };

            drop(stream);
            match exit {
                InnerExit::Shutdown => return,
                InnerExit::DisconnectToIdle {
                    publish,
                    fail_waiters,
                } => {
                    let _ = self.transport.disconnect().await;
                    if let Some(msg) = fail_waiters {
                        for w in link_waiters.drain(..) {
                            let _ = w.send(Err(msg.clone()));
                        }
                    }
                    if let Some(ev) = publish {
                        self.publish(ev).await;
                    }
                    mode = Mode::Idle;
                }
                InnerExit::DisconnectAndRepair => {
                    let _ = self.transport.disconnect().await;
                    mode = Mode::Pairing {
                        saw_qr: false,
                        expired_cycles: 0,
                        next_delay: Duration::ZERO,
                    };
                }
                InnerExit::ReconnectPairing {
                    saw_qr,
                    expired_cycles,
                    delay,
                } => {
                    mode = Mode::Pairing {
                        saw_qr,
                        expired_cycles,
                        next_delay: delay,
                    };
                }
                InnerExit::ReconnectLinked { delay } => {
                    mode = Mode::Linked { next_delay: delay };
                }
                InnerExit::UnlinkToIdle { reply } => {
                    let res = self.perform_unlink(&db).await;
                    for w in link_waiters.drain(..) {
                        let _ = w.send(Err("device unlinked".into()));
                    }
                    if let Some(reply) = reply {
                        let _ = reply.send(res);
                    }
                    mode = Mode::Idle;
                }
            }
        }
    }

    async fn go_idle_from_pairing(
        &self,
        saw_qr: bool,
        watch_deadline: &mut Option<Instant>,
        link_waiters: &mut Vec<oneshot::Sender<Result<String, String>>>,
    ) {
        *watch_deadline = None;
        self.lock().active_qr = None;
        let _ = self.transport.disconnect().await;
        for w in link_waiters.drain(..) {
            let _ = w.send(Err("pairing lease expired".into()));
        }
        self.publish(if saw_qr {
            WhatsAppEvent::LinkExpired
        } else {
            WhatsAppEvent::NotLinked
        })
        .await;
    }

    async fn sleep_pairing_pause(
        &self,
        ctrl: &mut mpsc::UnboundedReceiver<Control>,
        delay: Duration,
        watch_deadline: &mut Option<Instant>,
        link_waiters: &mut Vec<oneshot::Sender<Result<String, String>>>,
    ) -> PauseOutcome {
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        let lease_sleep = tokio::time::sleep_until(
            watch_deadline.unwrap_or_else(|| Instant::now() + self.link_watch_ttl),
        );
        tokio::pin!(lease_sleep);
        loop {
            tokio::select! {
                () = self.rt.shutdown.cancelled() => return PauseOutcome::Shutdown,
                () = &mut lease_sleep, if watch_deadline.is_some() => return PauseOutcome::LeaseEnded,
                () = &mut sleep => return PauseOutcome::Ready,
                c = ctrl.recv() => match c {
                    Some(Control::Link(reply)) => {
                        let new_dl = Instant::now() + self.link_watch_ttl;
                        *watch_deadline = Some(new_dl);
                        lease_sleep.as_mut().reset(new_dl);
                        link_waiters.push(reply);
                        return PauseOutcome::Ready;
                    }
                    Some(Control::LinkWatch { watching, reply }) => {
                        let _ = reply.send(Ok(()));
                        if watching {
                            let new_dl = Instant::now() + self.link_watch_ttl;
                            *watch_deadline = Some(new_dl);
                            lease_sleep.as_mut().reset(new_dl);
                        } else {
                            *watch_deadline = None;
                            return PauseOutcome::LeaseEnded;
                        }
                    }
                    Some(Control::Unlink(reply)) => {
                        let _ = reply.send(Err("not linked".into()));
                    }
                    None => return PauseOutcome::Shutdown,
                },
            }
        }
    }

    async fn sleep_linked_ctrl(
        &self,
        ctrl: &mut mpsc::UnboundedReceiver<Control>,
        delay: Duration,
    ) -> LinkedPause {
        let db = store_path(&self.rt.data_dir);
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = self.rt.shutdown.cancelled() => return LinkedPause::Shutdown,
                () = &mut sleep => return LinkedPause::Ready,
                c = ctrl.recv() => match c {
                    Some(Control::Link(reply)) => {
                        let _ = reply.send(Err(self.already_linked()));
                    }
                    Some(Control::LinkWatch { reply, .. }) => {
                        let _ = reply.send(Ok(()));
                    }
                    Some(Control::Unlink(reply)) => {
                        let res = self.perform_unlink(&db).await;
                        let _ = reply.send(res);
                        return LinkedPause::Unlinked;
                    }
                    None => return LinkedPause::Shutdown,
                },
            }
        }
    }

    async fn perform_unlink(&self, db: &Path) -> Result<(), String> {
        if let Err(e) = self.transport.unlink().await {
            tracing::warn!(error = %e, "whatsapp transport unlink reported error; removing local store");
        }
        if let Some(dir) = db.parent() {
            for name in ["wa.db", "wa.db-wal", "wa.db-shm"] {
                match tokio::fs::remove_file(dir.join(name)).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        tracing::warn!(file = name, error = %e, "failed to delete whatsapp store");
                    }
                }
            }
        }
        {
            let mut s = self.lock();
            s.active_qr = None;
            s.linked_jid = None;
        }
        tracing::info!("whatsapp device unlinked; idle until Link");
        self.publish(WhatsAppEvent::Unlinked).await;
        Ok(())
    }

    // -- trust & LID ⇄ PN resolution -------------------------------------

    fn is_self_account(&self, number: &str) -> bool {
        let norm = normalize_number(number);
        if norm.is_empty() {
            return false;
        }
        self.account_number()
            .map(|n| normalize_number(&n))
            .is_some_and(|me| !me.is_empty() && me == norm)
    }

    pub(crate) fn is_owner(&self, number: &str) -> bool {
        let owner = self.owner.read().unwrap_or_else(PoisonError::into_inner);
        !owner.is_empty() && normalize_number(number) == *owner
    }

    fn note_thread(&self, session: SessionId, number: &str) {
        if !self.is_owner(number) {
            tools::mark_non_owner_thread(session, true);
        }
    }

    pub(crate) fn is_allowed(&self, number: &str) -> bool {
        let norm = normalize_number(number);
        if norm.is_empty() {
            return false;
        }
        // In dedicated-number mode, theuth's own WhatsApp account must never
        // count as an allowed sender, even if someone puts it in `allowed`
        // (or misconfigures `owner` to the bot's own number).
        if self.self_chat == SelfChat::Ignore && self.is_self_account(&norm) {
            return false;
        }
        if self.is_owner(&norm) {
            return true;
        }
        self.lock().allowed.contains(&norm)
    }

    /// Resolves a WhatsApp sender JID (either `@s.whatsapp.net` or `@lid`) and
    /// its optional `sender_alt` to a canonical [`Recipient`] (normalized E.164
    /// and learned LID). Guarantees that phone-number JIDs and anonymous LIDs
    /// for the same person always collapse into one allowlist entry and one
    /// thread.
    pub(crate) async fn resolve_sender(&self, sender: &Jid, sender_alt: Option<&Jid>) -> Recipient {
        let sender_bare = sender.to_bare();
        let alt_bare = sender_alt.map(Jid::to_bare);

        // Case 1: sender is already a phone-number JID (`<digits>@s.whatsapp.net`).
        if let Some(number) = sender_bare.to_e164() {
            let lid = alt_bare.filter(Jid::is_lid);
            if let Some(ref l) = lid {
                let mut s = self.lock();
                s.ids.record(l, &number);
                s.threads.note_lid(&number, l);
            }
            return Recipient {
                number,
                lid: lid.or_else(|| {
                    self.lock()
                        .ids
                        .by_number
                        .get(&sender_bare.to_e164().unwrap_or_default())
                        .cloned()
                }),
            };
        }

        // Case 2: sender is an anonymous LID (`<digits>@lid`).
        if sender_bare.is_lid() {
            // 2a. Explicit alternate PN carried on the event.
            if let Some(number) = alt_bare.as_ref().and_then(Jid::to_e164) {
                let mut s = self.lock();
                s.ids.record(&sender_bare, &number);
                s.threads.note_lid(&number, &sender_bare);
                return Recipient {
                    number,
                    lid: Some(sender_bare),
                };
            }

            // 2b. Cached in memory or persisted in `threads.json`.
            if let Some(number) = {
                let s = self.lock();
                s.ids
                    .by_lid
                    .get(&sender_bare)
                    .cloned()
                    .or_else(|| s.threads.number_for_lid(&sender_bare))
            } {
                self.lock().ids.record(&sender_bare, &number);
                return Recipient {
                    number,
                    lid: Some(sender_bare),
                };
            }

            // 2c. Direct LID → PN lookup through the transport.
            match self.transport.resolve_phone(&sender_bare).await {
                Ok(Some(pn_jid)) => {
                    if let Some(number) = pn_jid.to_e164() {
                        tracing::info!(lid = %sender_bare, %number, "resolved whatsapp LID to phone number");
                        let mut s = self.lock();
                        s.ids.record(&sender_bare, &number);
                        s.threads.note_lid(&number, &sender_bare);
                        return Recipient {
                            number,
                            lid: Some(sender_bare),
                        };
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!(lid = %sender_bare, error = %e, "whatsapp resolve_phone failed");
                }
            }

            // 2d. Reverse candidate scan across configured numbers (owner + allowed),
            // matching Signal's `AciDirectory` sealed-sender resolution.
            let owner = self.owner();
            let candidates: Vec<String> = {
                let s = self.lock();
                std::iter::once(&owner)
                    .chain(s.allowed.iter())
                    .filter(|n| !n.is_empty())
                    .filter(|n| !s.ids.by_number.contains_key(*n))
                    .filter(|n| {
                        s.ids
                            .failed_at
                            .get(*n)
                            .is_none_or(|at| at.elapsed() >= LID_RESOLVE_COOLDOWN)
                    })
                    .cloned()
                    .collect()
            };
            for number in candidates {
                let Ok(pn_jid) = Jid::from_phone(&number) else {
                    continue;
                };
                match self.transport.resolve_lid(&pn_jid).await {
                    Ok(Some(lid_jid)) => {
                        let lid_bare = lid_jid.to_bare();
                        tracing::info!(%number, lid = %lid_bare, "resolved allowed whatsapp number to LID");
                        let mut s = self.lock();
                        s.ids.record(&lid_bare, &number);
                        s.threads.note_lid(&number, &lid_bare);
                    }
                    Ok(None) => {
                        self.lock().ids.failed_at.insert(number, Instant::now());
                    }
                    Err(e) => {
                        tracing::debug!(%number, error = %e, "whatsapp resolve_lid failed");
                        self.lock().ids.failed_at.insert(number, Instant::now());
                    }
                }
            }

            if let Some(number) = self.lock().ids.by_lid.get(&sender_bare).cloned() {
                return Recipient {
                    number,
                    lid: Some(sender_bare),
                };
            }

            return Recipient {
                number: String::new(),
                lid: Some(sender_bare),
            };
        }

        Recipient {
            number: String::new(),
            lid: None,
        }
    }

    // -- sends -----------------------------------------------------------

    /// `send_text` with [`SEND_RETRIES`]; returns the sent [`MessageId`] on success.
    async fn send_text(&self, to: &Recipient, body: &str) -> Option<MessageId> {
        let Some(jid) = to.target_jid() else {
            tracing::warn!(to = %to.number, "whatsapp send skipped: no routable JID");
            return None;
        };
        for attempt in 0..=SEND_RETRIES {
            match self.transport.send_text(&jid, body, None).await {
                Ok(id) => {
                    self.lock().sent_ids.insert(id.clone());
                    return Some(id);
                }
                Err(e) => {
                    tracing::warn!(to = %to.number, %jid, attempt, error = %e, "whatsapp send failed");
                    if attempt < SEND_RETRIES {
                        tokio::time::sleep(RETRY_DELAY).await;
                    }
                }
            }
        }
        None
    }

    /// Sends a pre-prepared [`MediaAttachment`] with [`SEND_RETRIES`]; `true` on success.
    pub(crate) async fn send_media(&self, to: &Recipient, attachment: MediaAttachment) -> bool {
        let Some(jid) = to.target_jid() else {
            tracing::warn!(to = %to.number, "whatsapp attachment skipped: no routable JID");
            return false;
        };
        for attempt in 0..=SEND_RETRIES {
            match self.transport.send_media(&jid, attachment.clone()).await {
                Ok(id) => {
                    self.lock().sent_ids.insert(id);
                    return true;
                }
                Err(e) => {
                    tracing::warn!(to = %to.number, %jid, attempt, error = %e, "whatsapp attachment send failed");
                    if attempt < SEND_RETRIES {
                        tokio::time::sleep(RETRY_DELAY).await;
                    }
                }
            }
        }
        false
    }

    /// Converts an outbound file/image/video/audio attachment to WhatsApp-native
    /// format via [`crate::media::prepare_outbound`] (off the async executor)
    /// and sends it with [`SEND_RETRIES`]; `true` on success.
    pub(crate) async fn send_attachment(
        &self,
        to: &Recipient,
        bytes: &[u8],
        mime: &str,
        file_name: Option<&str>,
        caption: Option<&str>,
    ) -> bool {
        let raw_bytes = bytes.to_vec();
        let raw_mime = mime.to_owned();
        let raw_name = file_name.map(str::to_owned);
        let raw_caption = caption.map(str::to_owned);
        let attachment = match tokio::task::spawn_blocking(move || {
            crate::media::prepare_outbound(
                &raw_bytes,
                &raw_mime,
                raw_name.as_deref(),
                raw_caption.as_deref(),
                crate::media::OutboundIntent::File,
            )
        })
        .await
        {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(to = %to.number, error = %e, "whatsapp media preparation task panicked");
                return false;
            }
        };
        self.send_media(to, attachment).await
    }

    /// Chunks and sends text; returns the last chunk's [`MessageId`].
    pub(crate) async fn send_chunks(&self, to: &Recipient, body: &str) -> Option<MessageId> {
        let mut last = None;
        for chunk in text::chunk_text(body, text::MAX_CHUNK_CHARS) {
            last = self.send_text(to, &chunk).await;
        }
        last
    }

    async fn react(&self, target: &MessageTarget, emoji: &str) {
        if let Err(e) = self.transport.send_reaction(target, emoji).await {
            tracing::debug!(error = %e, emoji, "failed to send whatsapp reaction");
        }
    }

    async fn typing(&self, to: &Recipient, active: bool) {
        let Some(jid) = to.target_jid() else { return };
        let state = if active {
            TypingState::Composing
        } else {
            TypingState::Paused
        };
        if let Err(e) = self.transport.typing(&jid, state).await {
            tracing::debug!(error = %e, "failed to send whatsapp typing indicator");
        }
    }

    // -- inbound ---------------------------------------------------------

    async fn handle_inbound(&self, item: InboundItem) {
        match item {
            InboundItem::Message(msg) => self.handle_message(*msg).await,
            InboundItem::Reaction(rxn) => self.handle_reaction(rxn).await,
            InboundItem::Receipt(receipt) => self.handle_receipt(receipt).await,
        }
    }

    /// Learns LID ⇄ PN identity mappings from inbound receipts (e.g. a receipt
    /// arriving from `<digits>@lid` for a message sent to `<digits>@s.whatsapp.net`).
    async fn handle_receipt(&self, receipt: InboundReceipt) {
        if receipt.chat_kind == ChatKind::Group || receipt.chat.is_group() {
            return;
        }
        let sender_bare = receipt.sender.to_bare();
        let chat_bare = receipt.chat.to_bare();
        if let Some(alt) = receipt.sender_alt.as_ref() {
            let _ = self.resolve_sender(&sender_bare, Some(alt)).await;
        } else if sender_bare.is_lid() && chat_bare.is_phone() {
            // Direct chat where `chat` is PN and receipt `sender` is LID: same person!
            let _ = self.resolve_sender(&sender_bare, Some(&chat_bare)).await;
        } else if sender_bare.is_phone() && chat_bare.is_lid() {
            let _ = self.resolve_sender(&chat_bare, Some(&sender_bare)).await;
        }
    }

    async fn handle_reaction(&self, rxn: InboundReaction) {
        if rxn.chat_kind == ChatKind::Group || rxn.chat.is_group() {
            tracing::debug!(chat = %rxn.chat, "skipping whatsapp group reaction");
            return;
        }
        if rxn.emoji.is_empty() {
            return;
        }
        let sender = self
            .resolve_sender(&rxn.sender, rxn.sender_alt.as_ref())
            .await;
        if !self.is_allowed(&sender.number) {
            tracing::warn!(
                sender = %if sender.number.is_empty() { "unknown" } else { sender.number.as_str() },
                lid = ?sender.lid,
                "dropping whatsapp reaction from a number not in the allowlist"
            );
            return;
        }
        if !self.lock().lease.holding {
            return;
        }
        let hit = self
            .approvals
            .lock()
            .await
            .by_reaction(&sender.number, &rxn.target_id)
            .map(|e| (e.id, e.human_only));
        let Some(decision) = approvals::decision_for_emoji(&rxn.emoji) else {
            return;
        };
        match hit {
            Some((_, true)) if !self.is_owner(&sender.number) => {
                self.send_chunks(&sender, "only the owner can answer this")
                    .await;
            }
            Some((id, _)) => {
                if let Err(e) = self.port.resolve(id, decision).await {
                    tracing::warn!(error = %e, "whatsapp approval resolve by reaction failed");
                }
            }
            None => {}
        }
    }

    async fn handle_message(&self, msg: InboundMessage) {
        // Mirror Signal: DM-only trust model; skip group chats.
        if msg.chat_kind == ChatKind::Group || msg.chat.is_group() {
            tracing::debug!(chat = %msg.chat, "skipping whatsapp group message");
            return;
        }

        // Ignore echoes of messages we sent ourselves.
        if self.lock().sent_ids.contains(&msg.id) {
            return;
        }

        // In dedicated-number mode (`SelfChat::Ignore`, the default), ignore
        // EVERY `from_me` message — including "Message Yourself" / self-chat.
        // In `SelfChat::Accept` (retained for a future personal-account mode),
        // accept self-chat only when the chat resolves to our own linked
        // account, and still drop outgoing messages to third-party contacts.
        if msg.from_me {
            match self.self_chat {
                SelfChat::Ignore => {
                    tracing::debug!(chat = %msg.chat, "ignoring from_me message");
                    return;
                }
                SelfChat::Accept => {
                    let own = self.account_number().map(|n| normalize_number(&n));
                    let chat_recipient = self.resolve_sender(&msg.chat, None).await;
                    let is_self_chat = own
                        .as_deref()
                        .is_some_and(|me| !me.is_empty() && chat_recipient.number == me);
                    if !is_self_chat {
                        tracing::debug!(chat = %msg.chat, "ignoring from_me message to another chat");
                        return;
                    }
                }
            }
        }

        // Resolve sender identity (PN ⇄ LID).
        let sender = self
            .resolve_sender(&msg.sender, msg.sender_alt.as_ref())
            .await;

        if !self.is_allowed(&sender.number) {
            tracing::warn!(
                sender = %if sender.number.is_empty() { "unknown" } else { sender.number.as_str() },
                lid = ?sender.lid,
                "dropping whatsapp message from a number not in the allowlist"
            );
            return;
        }
        if !self.lock().lease.holding {
            tracing::debug!(sender = %sender.number, ts = msg.timestamp_ms, "not the hub; recorded, silent");
            return;
        }
        if let Some(tasks) = tasks::actor()
            && let Ok(false) = tasks
                .ask(tasks::MarkAnswered {
                    sender: sender.number.clone(),
                    timestamp: msg.timestamp_ms,
                })
                .await
        {
            tracing::debug!(sender = %sender.number, ts = msg.timestamp_ms, "already answered by another hub");
            return;
        }

        if let Err(e) = self
            .transport
            .mark_read(&msg.chat, None, std::slice::from_ref(&msg.id))
            .await
        {
            tracing::debug!(error = %e, "failed to send whatsapp read receipt");
        }

        let body = msg.text.as_deref().map(str::trim).unwrap_or_default();
        if !body.is_empty()
            && !body.starts_with('/')
            && let Some(reply) = self.ask_reply(&sender.number, body).await
        {
            self.send_chunks(&sender, &reply).await;
            return;
        }
        // 248 §5.4: "brief me" and numbered replies to the owner's running briefing.
        if self
            .brief_intercept(&sender, body, msg.media.as_ref(), msg.timestamp_ms)
            .await
        {
            return;
        }
        if !body.is_empty() {
            let reply = {
                let status = self.status().await;
                let session = self.lock().threads.get(&sender.number);
                let mut pending = self.approvals.lock().await;
                let cx = Cx {
                    session,
                    is_owner: self.is_owner(&sender.number),
                    status,
                    approvals: &mut pending,
                };
                commands::handle(cx, body).await
            };
            if let Some(reply) = reply {
                self.apply_reply(&sender, reply).await;
                return;
            }
        }

        let (addressee, body) = self.addressee(&sender.number, body).await;
        let mut lines: Vec<String> = Vec::new();
        if let Some(quoted) = msg
            .reply_to
            .as_ref()
            .and_then(|r| r.quoted_text.as_deref())
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            lines.push(format!("(replying to: \"{quoted}\")"));
        }
        if !body.is_empty() {
            lines.push(body.to_owned());
        }
        let (attachment_lines, files, voice) = match msg.media.as_ref() {
            Some(media) => self.save_attachment(msg.timestamp_ms, media).await,
            None => (Vec::new(), Vec::new(), false),
        };
        lines.extend(attachment_lines);
        if lines.is_empty() {
            return;
        }

        let input = lines.join("\n");
        let target = msg.as_target();
        self.react(&target, "👀").await;

        if let Addressee::Agent(who) = addressee {
            self.tell_agent(&sender, target, who, input).await;
            return;
        }

        let (session, in_flight) = {
            let s = self.lock();
            let session = s.threads.get(&sender.number);
            let in_flight = session.is_some_and(|id| s.turns.get(&id).is_some_and(|t| t.in_flight));
            (session, in_flight)
        };
        let origin = ChannelOrigin {
            via: ChannelVia::WhatsApp,
            chat: ChannelChat::Dm,
            from: (!self.is_owner(&sender.number)).then(|| sender.number.clone()),
            title: None,
        };
        let result = match session {
            Some(id) if in_flight => {
                let queued = self
                    .port
                    .steer(id, InputId::new(), input, files, origin)
                    .await
                    .map(|()| id);
                if queued.is_ok() {
                    self.send_chunks(&sender, "queued").await;
                }
                queued
            }
            None if self.is_owner(&sender.number) => {
                match self.port.new_root(PeerScope::Owner).await {
                    Ok(root) => self.port.send_input(Some(root), input, files, origin).await,
                    Err(e) => Err(e),
                }
            }
            _ => self.port.send_input(session, input, files, origin).await,
        };
        match result {
            Ok(id) => {
                let mut s = self.lock();
                s.threads.bind(&sender, id);
                self.note_thread(id, &sender.number);
                let turn = s.turns.entry(id).or_default();
                turn.voice = voice;
                turn.marks.push(target);
            }
            Err(e) => {
                tracing::warn!(error = %e, "whatsapp agent ask failed");
                self.send_chunks(&sender, &format!("⚠️ {e}")).await;
                self.react(&target, "❌").await;
            }
        }
    }

    async fn addressee<'a>(&self, number: &str, body: &'a str) -> (Addressee, &'a str) {
        let agents = match roster::actor() {
            Some(r) => r.ask(roster::RoutableAgents).await.unwrap_or_default(),
            None => Vec::new(),
        };
        let mut names: Vec<String> = agents.iter().map(|a| a.name.clone()).collect();
        names.push("theuth".into());
        let bound = self
            .lock()
            .threads
            .agent_of(number)
            .map(|(a, t, k)| (a.to_owned(), t.to_owned(), k.map(str::to_owned)));
        let (name, rest) = match roster::routing::route(body, &names) {
            Some(r) if r.agent == "theuth" => {
                self.lock().threads.clear_agent(number);
                return (Addressee::Theuth, r.rest);
            }
            Some(r) => (r.agent, r.rest),
            None => match &bound {
                Some((a, ..)) => (a.clone(), body),
                None => return (Addressee::Theuth, body),
            },
        };
        let task = bound
            .as_ref()
            .filter(|(a, ..)| *a == name)
            .and_then(|(_, _, k)| k.clone());
        let (title, desk) = match agents.into_iter().find(|a| a.name == name) {
            Some(a) => (a.title, a.desk.and_then(|d| d.parse().ok())),
            None => (bound.map_or_else(|| name.clone(), |(_, t, _)| t), None),
        };
        (
            Addressee::Agent(Named {
                name,
                title,
                desk,
                task,
            }),
            rest,
        )
    }

    async fn tell_agent(
        &self,
        sender: &Recipient,
        target: MessageTarget,
        who: Named,
        text: String,
    ) {
        let Named {
            name,
            title,
            desk,
            task,
        } = who;
        let result = match (tasks::actor(), task) {
            (None, _) => Err("tasks plugin is not running".to_owned()),
            (Some(tasks), Some(id)) => tasks
                .ask(tasks::Mention {
                    id: tasks::TaskId(id.clone()),
                    text,
                    actor: "user".into(),
                    session: None,
                })
                .await
                .map_err(|e| e.to_string())
                .map(|()| Some(id)),
            (Some(tasks), None) => tasks
                .ask(tasks::CreateTask {
                    input: tasks::TaskCreate {
                        state: tasks::TaskState::Todo,
                        title: first_line(&text),
                        brief: text,
                        owner: tasks::Owner::Agent(name.clone()),
                        reviewer: None,
                        parent: None,
                        project: None,
                        where_: None,
                        harness: None,
                        external: vec![],
                        done_when: None,
                        attachments: vec![],
                        priority: None,
                        blockers: vec![],
                        accent: None,
                        why: None,
                        item: None,
                        graph: None,
                        params: Default::default(),
                        assign: Default::default(),
                    },
                    created_by: "user".into(),
                    session: None,
                })
                .await
                .map_err(|e| e.to_string())
                .map(|t| Some(t.id.0)),
        };
        match result {
            Ok(task) => {
                let mut s = self.lock();
                s.threads.bind_agent(sender, desk, name, title, task);
                if let Some(desk) = desk {
                    self.note_thread(desk, &sender.number);
                    s.turns.entry(desk).or_default().marks.push(target);
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, agent = %name, "whatsapp task for the agent failed");
                self.send_chunks(sender, &format!("⚠️ {e}")).await;
                self.react(&target, "❌").await;
            }
        }
    }

    async fn ask_reply(&self, number: &str, body: &str) -> Option<String> {
        let mut asks = self.asks.lock().await;
        let entry = asks.answerable(number)?;
        let answer = match asks::parse_reply(body, entry.question()) {
            Err(hint) => return Some(hint),
            Ok(asks::Reply::Dismiss) => {
                entry.done = true;
                let res = self.port.answer_ask(entry.req.id, None).await;
                return Some(asks::outcome(res, "🚫 dismissed; turn cancelled"));
            }
            Ok(asks::Reply::Pick(index)) => Answer::Choice { index },
            Ok(asks::Reply::Text(text)) => Answer::Text { text },
            Ok(asks::Reply::Skip) => Answer::Skipped,
        };
        if !entry.record(answer) {
            return Some(asks::question_text(&entry.req, entry.current));
        }
        entry.done = true;
        let res = self
            .port
            .answer_ask(entry.req.id, Some(entry.answers.clone()))
            .await;
        Some(asks::outcome(res, "✅ answers sent"))
    }

    async fn apply_reply(&self, sender: &Recipient, reply: Reply) {
        let text = match reply {
            Reply::Text(t) => t,
            Reply::NewThread => {
                self.lock().threads.unbind(&sender.number);
                "new thread; next message starts a session".into()
            }
            Reply::Resume(id) => {
                self.lock().threads.bind(sender, id);
                self.note_thread(id, &sender.number);
                format!("resumed {id}")
            }
            Reply::Allow(n) => match ask_whatsapp(crate::Allow(n.clone())).await {
                Ok(()) => format!("{n} allowed"),
                Err(e) => e,
            },
            Reply::RemoveAllowed(n) => match ask_whatsapp(crate::RemoveAllowed(n.clone())).await {
                Ok(()) => format!("{n} removed"),
                Err(e) => e,
            },
            Reply::Unlink => match ask_whatsapp(crate::Unlink).await {
                Ok(()) => return,
                Err(e) => e,
            },
            Reply::Link => match self.control_link().await {
                Ok(url) => url,
                Err(e) => e,
            },
        };
        self.send_chunks(sender, &text).await;
    }

    /// Downloads an inbound [`MediaRef`] to `<data_dir>/whatsapp/inbox/<ts>-0.<ext>`,
    /// returning attachment description lines, model-attachable paths, and whether
    /// it was a transcribed voice note.
    async fn save_attachment(
        &self,
        ts: u64,
        media: &MediaRef,
    ) -> (Vec<String>, Vec<PathBuf>, bool) {
        let mut lines = Vec::new();
        let mut files = Vec::new();
        let mut voice = false;

        let bytes = match self.transport.download_media(media).await {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(error = %e, kind = ?media.kind, "failed to download whatsapp attachment");
                lines.push(format!("[attachment: download failed ({e})]"));
                return (lines, files, voice);
            }
        };

        let dir = self.rt.data_dir.join("whatsapp").join("inbox");
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            tracing::warn!(error = %e, "failed to create whatsapp inbox dir");
            return (lines, files, voice);
        }

        let declared = media.mime.as_deref().unwrap_or_default();
        let mime = effective_mime(declared, &bytes);
        let path = dir.join(format!("{ts}-0.{}", extension_for(&mime)));
        if let Err(e) = tokio::fs::write(&path, &bytes).await {
            tracing::warn!(error = %e, path = %path.display(), "failed to save whatsapp attachment");
            return (lines, files, voice);
        }

        let mut detail = format!("{mime}, {}", platform::fmt::bytes(bytes.len() as u64));
        if media.voice_note {
            detail.push_str(", voice note");
            if let Some(secs) = media.duration_secs {
                detail.push_str(&format!(", {secs} s"));
            }
        }
        let mut suffix = "";
        if media.voice_note || mime.starts_with("audio/") {
            // 248 §5.4: the briefing intercept may have transcribed it already.
            let kept = self.lock().heard.remove(&ts);
            let heard = match kept {
                Some(r) => r,
                None => self.speech.transcribe(&path).await,
            };
            match heard {
                Ok(t) if !t.text.trim().is_empty() => {
                    voice = true;
                    lines.push(voice::note_text(&t.text, t.duration_ms));
                    return (lines, files, voice);
                }
                Ok(t) => {
                    voice = true;
                    lines.push(format!(
                        "[voice note, {} s] (nothing recognized)",
                        t.duration_ms.div_ceil(1000).max(1)
                    ));
                    return (lines, files, voice);
                }
                Err(e) => {
                    tracing::warn!(error = %e, path = %path.display(), "whatsapp voice note not transcribed");
                    suffix = " (transcription unavailable)";
                }
            }
        }
        lines.push(format!(
            "[attachment: {} ({detail})]{suffix}",
            path.display()
        ));
        if mime.starts_with("image/")
            || (mime == "application/pdf" && bytes.len() <= 32 * 1024 * 1024)
        {
            files.push(path);
        }
        (lines, files, voice)
    }

    // -- outbound --------------------------------------------------------

    async fn handle_event(self: &Arc<Self>, ev: Event) {
        match ev {
            Event::Agent(ev) => self.handle_agent(*ev).await,
            Event::Requested(req) => {
                let to = self.lock().threads.recipient_for(req.session);
                let Some(to) = to else { return };
                let code = self.approvals.lock().await.insert(&req, &to.number);
                if let Some(id) = self
                    .send_chunks(&to, &approvals::message(&req, &code))
                    .await
                {
                    self.approvals.lock().await.mark_sent(&code, id);
                }
            }
            Event::Resolved(res) => {
                let Some(entry) = self.approvals.lock().await.resolve(&res) else {
                    return;
                };
                let to = self.lock().threads.recipient(&entry.number);
                if let (Some(sent_id), Some(emoji), Some(chat)) = (
                    entry.sent_id,
                    approvals::reaction_for(&res),
                    to.target_jid(),
                ) {
                    let target = MessageTarget {
                        chat,
                        id: sent_id,
                        sender: None,
                        from_me: true,
                    };
                    self.react(&target, emoji).await;
                }
                if res.dismissed {
                    self.send_chunks(&to, &approvals::left_text(&entry.code))
                        .await;
                } else if res.timed_out {
                    self.send_chunks(&to, &format!("⌛ {} expired", entry.code))
                        .await;
                }
            }
            Event::AskRequested(req) => {
                let to = self.lock().threads.recipient_for(req.session);
                let Some(to) = to else { return };
                let first = asks::question_text(&req, 0);
                if self.asks.lock().await.insert(req, &to.number) {
                    self.send_chunks(&to, &first).await;
                }
            }
            Event::AskResolved(res) => {
                let Some((entry, next)) = self.asks.lock().await.resolve(res.id) else {
                    return;
                };
                let to = self.lock().threads.recipient(&entry.number);
                if let Some(note) = asks::closing_note(&entry, &res) {
                    self.send_chunks(&to, note).await;
                }
                if let Some(req) = next {
                    self.send_chunks(&to, &asks::question_text(&req, 0)).await;
                }
            }
            Event::Predicted(p) => {
                let to = p.session.and_then(|s| self.lock().threads.recipient_for(s));
                let Some(to) = to else { return };
                let shown = match p.kind {
                    double::CardKind::Approval => true,
                    double::CardKind::Ask => self
                        .asks
                        .lock()
                        .await
                        .answerable(&to.number)
                        .is_some_and(|e| e.req.id.0.to_string() == p.question_id),
                    _ => false,
                };
                if shown {
                    let now = now_ms();
                    self.send_chunks(&to, &format!("🤖 {}", double::chip::would(&p, now)))
                        .await;
                }
            }
            Event::DoubleAnswered(a) => {
                let to = a.session.and_then(|s| self.lock().threads.recipient_for(s));
                let Some(to) = to else { return };
                self.send_chunks(&to, &format!("🤖 {}", double::chip::answered(&a)))
                    .await;
            }
            Event::Artifact(m) => {
                let chain = match self.port.ancestors(m.session).await {
                    Ok(chain) => chain,
                    Err(e) => {
                        tracing::debug!(error = %e, "ancestors for the artifact failed; using the session alone");
                        vec![m.session]
                    }
                };
                let to = {
                    let s = self.lock();
                    chain.iter().find_map(|id| s.threads.recipient_for(*id))
                };
                let Some(to) = to else {
                    tracing::debug!(session = %m.session, name = %m.artifact.name, "artifact for an unbound session; not sent");
                    return;
                };
                let a = m.artifact;
                if chat_common::model3d::is_3d_artifact(a.kind) {
                    match chat_common::model3d::prepare_artifact_picture(
                        &a,
                        chat_common::model3d::PictureTarget::WHATSAPP,
                    )
                    .await
                    {
                        Ok(pic) => {
                            if !self
                                .send_attachment(
                                    &to,
                                    &pic.bytes,
                                    &pic.mime,
                                    Some(&pic.name),
                                    Some(&pic.caption),
                                )
                                .await
                            {
                                tracing::warn!(
                                    name = %a.name,
                                    to = %to.number,
                                    "3d artifact picture send failed"
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                name = %a.name,
                                "3d artifact picture preparation failed"
                            );
                        }
                    }
                    return;
                }
                let bytes = match tokio::fs::read(&a.path).await {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::warn!(error = %e, path = %a.path.display(), "artifact not readable");
                        return;
                    }
                };
                let title = a.title.trim();
                let caption = match (a.kind, title.is_empty()) {
                    (artifact::Kind::App, true) => Some(APP_NOTE.to_owned()),
                    (artifact::Kind::App, false) => Some(format!("{title} · {APP_NOTE}")),
                    (_, true) => None,
                    (_, false) => Some(title.to_owned()),
                };
                if !self
                    .send_attachment(&to, &bytes, &a.mime, Some(&a.name), caption.as_deref())
                    .await
                {
                    tracing::warn!(name = %a.name, to = %to.number, "artifact send failed");
                }
            }
            Event::Secret(event) => {
                let text = match event {
                    secrets::SecretsEvent::Requested {
                        name,
                        note,
                        destination: None,
                        ..
                    } => secret_notice(&name, &note),
                    secrets::SecretsEvent::Requested {
                        name,
                        note,
                        destination: Some(d),
                        ..
                    } => external_secret_notice(
                        &name,
                        &note,
                        &format!("{}/{}", d.backend, d.destination.connection),
                    ),
                    secrets::SecretsEvent::UnlockRequested {
                        conn,
                        backend,
                        account,
                        ..
                    } => unlock_notice(&format!("{backend}/{conn}"), &account),
                    secrets::SecretsEvent::Shown {
                        title,
                        source_label,
                        ..
                    } => secret_shown_notice(&title, &source_label),
                    _ => return,
                };
                let owner = self.owner();
                if owner.is_empty() {
                    return;
                }
                let to = self.lock().threads.recipient(&owner);
                self.send_chunks(&to, &text).await;
            }
            Event::Lease(lease) => {
                let gained = self.lock().lease.observe(&lease);
                if let Some(holding) = gained {
                    tracing::info!(holding, holder = ?lease.holder, reason = %lease.reason, "whatsapp: hub duties follow the lease");
                }
                if gained == Some(true) {
                    self.share_notice().await;
                }
            }
            Event::Share(s) => {
                self.lock().sharing.apply(*s);
                self.share_notice().await;
            }
            Event::ShareSeed(list) => {
                self.lock().sharing.seed(list);
                self.share_notice().await;
            }
        }
    }

    async fn share_notice(&self) {
        let owner = self.owner();
        if owner.is_empty() {
            return;
        }
        let (to, text) = {
            let mut s = self.lock();
            if !s.lease.holding {
                return;
            }
            let Some(text) = s.sharing.step(sharing::now_ms()) else {
                return;
            };
            (s.threads.recipient(&owner), text)
        };
        if self.send_chunks(&to, &text).await.is_none() {
            tracing::warn!("whatsapp: live-share notice not sent; retried on the next change");
            self.lock().sharing.failed();
        }
    }

    async fn handle_agent(self: &Arc<Self>, ev: AgentEvent) {
        match ev {
            AgentEvent::TurnStarted { session, .. } => {
                let to = {
                    let mut s = self.lock();
                    let Some(to) = s.threads.recipient_for(session) else {
                        return;
                    };
                    self.note_thread(session, &to.number);
                    let turn = s.turns.entry(session).or_default();
                    turn.in_flight = true;
                    if let Some(h) = turn.typing.take() {
                        h.abort();
                    }
                    to
                };
                self.typing(&to, true).await;
                if let Some(jid) = to.target_jid() {
                    let transport = Arc::clone(&self.transport);
                    let typing = tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(TYPING_REFRESH_INTERVAL).await;
                            if let Err(e) = transport.typing(&jid, TypingState::Composing).await {
                                tracing::debug!(error = %e, "failed to refresh whatsapp typing indicator");
                            }
                        }
                    })
                    .abort_handle();
                    self.lock().turns.entry(session).or_default().typing = Some(typing);
                }
            }
            AgentEvent::TextDelta { session, text, .. } => {
                let mut s = self.lock();
                if s.threads.is_bound(session) {
                    let t = &mut s.turns.entry(session).or_default().text;
                    let text = surface::cell_link::run_links(t, &text, &session.to_string());
                    t.push_str(&text);
                }
            }
            AgentEvent::ToolCallPending { session, .. } => {
                let to = self.lock().threads.recipient_for(session);
                if let Some(to) = to {
                    self.flush(&to, session).await;
                }
            }
            AgentEvent::TurnFinished {
                session,
                stop_reason,
                ..
            } => {
                let (to, typing) = {
                    let mut s = self.lock();
                    let Some(turn) = s.turns.get_mut(&session) else {
                        return;
                    };
                    let typing = turn.typing.take();
                    (s.threads.recipient_for(session), typing)
                };
                if let Some(h) = typing {
                    h.abort();
                }
                let Some(to) = to else {
                    self.lock().turns.remove(&session);
                    return;
                };
                self.typing(&to, false).await;
                self.flush(&to, session).await;
                let marks = self
                    .lock()
                    .turns
                    .remove(&session)
                    .map(|t| t.marks)
                    .unwrap_or_default();
                let emoji = match stop_reason.as_str() {
                    "cancelled" => "🛑",
                    "error" => "❌",
                    _ => "✅",
                };
                for target in &marks {
                    self.react(target, emoji).await;
                }
            }
            AgentEvent::Error {
                session, message, ..
            } => {
                let (to, marks) = {
                    let s = self.lock();
                    (
                        s.threads.recipient_for(session),
                        s.turns
                            .get(&session)
                            .map(|t| t.marks.clone())
                            .unwrap_or_default(),
                    )
                };
                let Some(to) = to else { return };
                self.flush(&to, session).await;
                self.send_chunks(&to, &format!("⚠️ {message}")).await;
                for target in &marks {
                    self.react(target, "❌").await;
                }
            }
            AgentEvent::AdvisoryAdded {
                session, advisory, ..
            } => {
                let Some(line) = advisory.channel_line() else {
                    return;
                };
                let to = self.lock().threads.recipient_for(session);
                let Some(to) = to else { return };
                self.flush(&to, session).await;
                self.send_chunks(&to, &line).await;
            }
            AgentEvent::Suggestions { .. } => {}
            _ => {}
        }
    }

    async fn flush(self: &Arc<Self>, to: &Recipient, session: SessionId) {
        let (md, voice, prefix) = {
            let mut s = self.lock();
            let State { turns, threads, .. } = &mut *s;
            let Some(turn) = turns.get_mut(&session) else {
                return;
            };
            if turn.text.trim().is_empty() {
                return;
            }
            let prefix = (!turn.prefixed)
                .then(|| {
                    threads
                        .agent_of(&to.number)
                        .map(|(_, t, _)| format!("{t} — "))
                })
                .flatten();
            turn.prefixed = true;
            (std::mem::take(&mut turn.text), turn.voice, prefix)
        };

        let mut prefix = prefix;
        for piece in snapshot::paint(&self.rt, &md, snapshot::PHONE_WIDTH, self.pictures).await {
            match piece {
                snapshot::Piece::Text(t) => {
                    let formatted = text::markdown_to_whatsapp(&t);
                    if formatted.trim().is_empty() {
                        continue;
                    }
                    match prefix.take() {
                        Some(p) => self.send_chunks(to, &(p + &formatted)).await,
                        None => self.send_chunks(to, &formatted).await,
                    };
                }
                snapshot::Piece::Picture(p) => {
                    let caption = match prefix.take() {
                        Some(pre) => Some(
                            pre + p
                                .title
                                .as_deref()
                                .unwrap_or_else(|| p.name.trim_end_matches(".png")),
                        ),
                        None => p.title,
                    };
                    if !self
                        .send_attachment(to, &p.png, "image/png", Some(&p.name), caption.as_deref())
                        .await
                    {
                        tracing::warn!(to = %to.number, name = %p.name, "whatsapp picture send failed");
                    }
                }
            }
        }
        if !voice {
            return;
        }
        let Some(spoken) = clip_text(&md) else {
            return;
        };
        let Ok(Some(tts)) = ActorRef::<voice::Voice>::lookup(voice::VOICE_ACTOR) else {
            return;
        };
        let chan = Arc::clone(self);
        let to = to.clone();
        let mut s = self.lock();
        let Some(turn) = s.turns.get_mut(&session) else {
            return;
        };
        let prev = turn.clip_tail.take();
        turn.clip_tail = Some(tokio::spawn(async move {
            let clip = tts
                .ask(voice::SynthesizeAs {
                    text: spoken,
                    format: voice::ClipFormat::OggOpus,
                })
                .await
                .map_err(|e| e.to_string());
            if let Some(p) = prev {
                let _ = p.await;
            }
            match clip {
                Ok(Some(c)) => {
                    let attachment = crate::media::from_voice_clip(c);
                    if !chan.send_media(&to, attachment).await {
                        tracing::warn!(to = %to.number, "whatsapp voice clip send failed");
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "whatsapp voice clip synthesis failed"),
            }
        }));
    }
}

fn clip_text(md: &str) -> Option<String> {
    let spoken = surface::strip_pictures(md);
    let spoken = surface::cell_link::strip_run_links(&spoken);
    (!spoken.trim().is_empty()).then(|| spoken.into_owned())
}

async fn ask_whatsapp<M>(m: M) -> Result<(), String>
where
    M: Send + 'static,
    crate::WhatsApp: Message<M, Reply = Result<(), String>>,
{
    let actor = ActorRef::<crate::WhatsApp>::lookup(WHATSAPP_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| "whatsapp actor is not running".to_string())?;
    actor.ask(m).await.map_err(|e| e.to_string())
}

fn effective_mime(declared: &str, bytes: &[u8]) -> String {
    let base = declared
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let generic = matches!(
        base.as_str(),
        "" | "application/octet-stream" | "binary/octet-stream" | "application/binary"
    );
    if !generic {
        return base;
    }
    sniff(bytes)
        .unwrap_or(if base.is_empty() {
            "application/octet-stream"
        } else {
            base.as_str()
        })
        .to_owned()
}

enum Addressee {
    Theuth,
    Agent(Named),
}

struct Named {
    name: String,
    title: String,
    desk: Option<SessionId>,
    task: Option<String>,
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(80) {
        Some((i, _)) => line[..i].to_owned(),
        None => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use tools::Risk;

    use super::*;
    use crate::mock::{MockTransport, RecordedOp};
    use crate::transport::{MediaKind, ReceiptKind, ReplyTo};

    const OWNER: &str = "+15550001111";
    const OWNER_PN: &str = "15550001111@s.whatsapp.net";
    const OWNER_LID: &str = "11163324698812@lid";
    const FRIEND: &str = "+15550002222";
    const FRIEND_PN: &str = "15550002222@s.whatsapp.net";
    const BOT: &str = "+14092230336";
    const BOT_PN: &str = "14092230336@s.whatsapp.net";

    #[derive(Debug, PartialEq)]
    enum Call {
        NewRoot(PeerScope),
        SendInput(Option<SessionId>, String, Vec<PathBuf>),
        Steer(SessionId, String, Vec<PathBuf>),
        Resolve(ApprovalId, Decision),
        AnswerAsk(AskId, Option<Vec<Answer>>),
    }

    struct Stub {
        session: SessionId,
        calls: Mutex<Vec<Call>>,
        origins: Mutex<Vec<ChannelOrigin>>,
        parents: Mutex<HashMap<SessionId, SessionId>>,
    }

    impl Stub {
        fn calls(&self) -> Vec<Call> {
            std::mem::take(&mut *self.calls.lock().unwrap())
        }
        fn origins(&self) -> Vec<ChannelOrigin> {
            std::mem::take(&mut *self.origins.lock().unwrap())
        }
    }

    #[async_trait]
    impl Port for Stub {
        async fn new_root(&self, scope: PeerScope) -> Result<SessionId, String> {
            self.calls.lock().unwrap().push(Call::NewRoot(scope));
            Ok(self.session)
        }
        async fn send_input(
            &self,
            session: Option<SessionId>,
            text: String,
            files: Vec<PathBuf>,
            channel: ChannelOrigin,
        ) -> Result<SessionId, String> {
            self.origins.lock().unwrap().push(channel);
            self.calls
                .lock()
                .unwrap()
                .push(Call::SendInput(session, text, files));
            Ok(session.unwrap_or(self.session))
        }
        async fn steer(
            &self,
            session: SessionId,
            _: InputId,
            text: String,
            files: Vec<PathBuf>,
            channel: ChannelOrigin,
        ) -> Result<(), String> {
            self.origins.lock().unwrap().push(channel);
            self.calls
                .lock()
                .unwrap()
                .push(Call::Steer(session, text, files));
            Ok(())
        }
        async fn resolve(&self, id: ApprovalId, decision: Decision) -> Result<bool, String> {
            self.calls.lock().unwrap().push(Call::Resolve(id, decision));
            Ok(true)
        }
        async fn answer_ask(
            &self,
            id: AskId,
            answers: Option<Vec<Answer>>,
        ) -> Result<bool, String> {
            self.calls
                .lock()
                .unwrap()
                .push(Call::AnswerAsk(id, answers));
            Ok(true)
        }
        async fn ancestors(&self, session: SessionId) -> Result<Vec<SessionId>, String> {
            let parents = self.parents.lock().unwrap();
            let mut chain = vec![session];
            while let Some(p) = parents.get(chain.last().unwrap()) {
                chain.push(*p);
            }
            Ok(chain)
        }
    }

    #[derive(Actor)]
    struct Recorder {
        events: Arc<Mutex<Vec<WhatsAppEvent>>>,
    }

    impl Message<WhatsAppEvent> for Recorder {
        type Reply = ();
        async fn handle(&mut self, m: WhatsAppEvent, _: &mut Context<Self, ()>) {
            self.events.lock().unwrap().push(m);
        }
    }

    struct Fixture {
        transport: MockTransport,
        stub: Arc<Stub>,
        brief: Arc<briefing::clauses::fake::FakeBriefer>,
        speech: Arc<crate::brief::tests::FakeSpeech>,
        chan: Arc<Channel>,
        handle: Handle,
        events: Arc<Mutex<Vec<WhatsAppEvent>>>,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        fn events(&self) -> Vec<WhatsAppEvent> {
            self.events.lock().unwrap().clone()
        }

        fn start(self) -> Self {
            let handle = spawn_with(
                Arc::new(self.transport.clone()),
                cfg(),
                self.chan.rt.clone(),
                Arc::clone(&self.stub) as Arc<dyn Port>,
            );
            Self {
                chan: Arc::clone(&handle.chan),
                handle,
                ..self
            }
        }

        async fn until(&self, mut pred: impl FnMut(&Self) -> bool) {
            tokio::time::timeout(Duration::from_secs(30), async {
                while !pred(self) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("condition not reached");
        }
    }

    fn cfg() -> WhatsAppConfig {
        WhatsAppConfig {
            owner: OWNER.into(),
            allowed: vec![FRIEND.into()],
            ..WhatsAppConfig::default()
        }
    }

    async fn fixture_linked() -> Fixture {
        fixture_with(cfg(), BOT_PN, SelfChat::default()).await
    }

    async fn fixture_with(config: WhatsAppConfig, bot_pn: &str, self_chat: SelfChat) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let events = Arc::new(Mutex::new(Vec::new()));
        let rec = Recorder::spawn_with_mailbox(
            Recorder {
                events: Arc::clone(&events),
            },
            runtime::subscriber_mailbox(),
        );
        rt.subscribe::<Recorder, WhatsAppEvent>(&rec).await;
        let transport = MockTransport::new().with_saved_session(Jid::parse(bot_pn).unwrap());
        transport.connect(&store_path(dir.path())).await.unwrap();
        transport.clear_ops();
        let stub = Arc::new(Stub {
            session: SessionId::new(),
            calls: Mutex::new(Vec::new()),
            origins: Mutex::new(Vec::new()),
            parents: Mutex::new(HashMap::new()),
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut chan = Channel::new(
            Arc::new(transport.clone()),
            config,
            rt,
            Arc::clone(&stub) as Arc<dyn Port>,
            tx,
        );
        chan.self_chat = self_chat;
        let brief = Arc::new(briefing::clauses::fake::FakeBriefer::demo());
        let speech = Arc::new(crate::brief::tests::FakeSpeech::default());
        chan.briefer = Arc::clone(&brief) as Arc<dyn briefing::clauses::Briefer>;
        chan.speech = Arc::clone(&speech) as Arc<dyn crate::brief::Speech>;
        let handle = Handle {
            chan: Arc::new(chan),
        };
        Fixture {
            transport,
            stub,
            brief,
            speech,
            chan: Arc::clone(&handle.chan),
            handle,
            events,
            _dir: dir,
        }
    }

    fn dm(id: &str, sender: &str, sender_alt: Option<&str>, text: &str) -> InboundMessage {
        let s = Jid::parse(sender).unwrap();
        InboundMessage {
            id: MessageId::new(id),
            chat: s.clone(),
            sender: s,
            sender_alt: sender_alt.map(|a| Jid::parse(a).unwrap()),
            chat_kind: ChatKind::Direct,
            from_me: false,
            push_name: None,
            timestamp_ms: 1_700_000_000_000,
            text: Some(text.into()),
            reply_to: None,
            media: None,
        }
    }

    #[tokio::test]
    async fn lid_and_phone_number_map_to_single_allowlist_and_thread() {
        let f = fixture_linked().await;
        let pn = Jid::parse(OWNER_PN).unwrap();
        let lid = Jid::parse(OWNER_LID).unwrap();
        f.transport.seed_lid_pn(&lid, &pn);

        // First message arrives from the phone-number JID.
        f.chan
            .handle_message(dm("M1", OWNER_PN, None, "hello from pn"))
            .await;
        assert_eq!(f.chan.lock().threads.get(OWNER), Some(f.stub.session));

        // Second message arrives from the anonymous LID JID (11163324698812@lid)
        // with NO sender_alt: transport resolves it to 14092230336@s.whatsapp.net
        // so it uses the EXACT same thread & owner scope!
        f.chan
            .handle_message(dm("M2", OWNER_LID, None, "hello from lid"))
            .await;

        let calls = f.stub.calls();
        assert_eq!(
            calls,
            vec![
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(Some(f.stub.session), "hello from pn".into(), vec![]),
                Call::SendInput(Some(f.stub.session), "hello from lid".into(), vec![]),
            ]
        );
        // Only ONE thread entry exists for this person.
        assert_eq!(f.chan.lock().threads.all().len(), 1);
        assert_eq!(f.chan.lock().threads.all()[0].0, OWNER);
        // ChannelOrigin reports WhatsApp DM.
        let origins = f.stub.origins();
        assert_eq!(origins.len(), 2);
        assert_eq!(origins[0].via, ChannelVia::WhatsApp);
        assert_eq!(origins[0].chat, ChannelChat::Dm);
        assert_eq!(origins[0].from, None);
    }

    #[tokio::test]
    async fn receipt_from_lid_teaches_mapping_for_subsequent_messages() {
        let f = fixture_linked().await;
        // No seeded mapping on the transport at all!
        // Receipt comes back from 11163324698812@lid on chat 14092230336@s.whatsapp.net.
        f.chan
            .handle_receipt(InboundReceipt {
                chat: Jid::parse(OWNER_PN).unwrap(),
                sender: Jid::parse(OWNER_LID).unwrap(),
                sender_alt: None,
                chat_kind: ChatKind::Direct,
                kind: ReceiptKind::Read,
                message_ids: vec![MessageId::new("OUT-1")],
                timestamp_ms: 1_700_000_000_001,
            })
            .await;

        // Now an inbound message arrives from 11163324698812@lid with no sender_alt.
        f.chan
            .handle_message(dm("M3", OWNER_LID, None, "recognized via receipt"))
            .await;

        let calls = f.stub.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], Call::NewRoot(PeerScope::Owner));
        assert_eq!(
            calls[1],
            Call::SendInput(
                Some(f.stub.session),
                "recognized via receipt".into(),
                vec![]
            )
        );
    }

    #[tokio::test]
    async fn stranger_and_group_messages_are_dropped_silently() {
        let f = fixture_linked().await;
        f.chan
            .handle_message(dm("M-STRANGER", "15551110000@s.whatsapp.net", None, "hi"))
            .await;
        f.chan
            .handle_message(InboundMessage {
                id: MessageId::new("M-GROUP"),
                chat: Jid::parse("120363040237990503@g.us").unwrap(),
                sender: Jid::parse(OWNER_PN).unwrap(),
                sender_alt: None,
                chat_kind: ChatKind::Group,
                from_me: false,
                push_name: None,
                timestamp_ms: 1_700_000_000_000,
                text: Some("hi group".into()),
                reply_to: None,
                media: None,
            })
            .await;
        assert!(f.stub.calls().is_empty());
        assert!(f.transport.ops().is_empty());
    }

    #[tokio::test]
    async fn inbound_sends_read_receipt_eyes_and_outbound_formats_whatsapp_markup() {
        let f = fixture_linked().await;
        f.chan
            .handle_message(dm("M1", FRIEND_PN, None, "run checks"))
            .await;

        let ops = f.transport.ops();
        assert!(
            matches!(&ops[0], RecordedOp::MarkRead { message_ids, .. } if message_ids == &[MessageId::new("M1")])
        );
        assert!(matches!(&ops[1], RecordedOp::SendReaction { emoji, .. } if emoji == "👀"));
        f.transport.clear_ops();

        // Simulate agent turn lifecycle with markdown output.
        let turn = runtime::TurnId(uuid::Uuid::nil());
        f.chan
            .handle_event(Event::Agent(Box::new(AgentEvent::TurnStarted {
                session: f.stub.session,
                turn,
                text: String::new(),
                model: String::new(),
                turn_seq: 0,
                channel: None,
            })))
            .await;
        f.chan
            .handle_event(Event::Agent(Box::new(AgentEvent::TextDelta {
                session: f.stub.session,
                turn,
                text: "All **tests** _passed_ with `cargo test`.".into(),
            })))
            .await;
        f.chan
            .handle_event(Event::Agent(Box::new(AgentEvent::TurnFinished {
                session: f.stub.session,
                turn,
                stop_reason: "end_turn".into(),
                usage: agent::Usage::default(),
                context: 0,
            })))
            .await;

        let ops = f.transport.ops();
        assert!(ops.iter().any(|op| matches!(
            op,
            RecordedOp::SendText { to, text, .. }
                if to.as_str() == FRIEND_PN && text == "All *tests* _passed_ with ```cargo test```."
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            RecordedOp::SendReaction { target, emoji, .. }
                if target.id == MessageId::new("M1") && emoji == "✅"
        )));
    }

    #[tokio::test]
    async fn steer_in_flight_and_from_me_third_party_is_ignored() {
        let f = fixture_linked().await;
        f.chan
            .handle_message(dm("M1", OWNER_PN, None, "start work"))
            .await;
        let turn = runtime::TurnId(uuid::Uuid::nil());
        f.chan
            .handle_event(Event::Agent(Box::new(AgentEvent::TurnStarted {
                session: f.stub.session,
                turn,
                text: String::new(),
                model: String::new(),
                turn_seq: 0,
                channel: None,
            })))
            .await;
        f.stub.calls();

        // Mid-turn follow-up steers the running turn and replies "queued".
        f.chan
            .handle_message(dm("M2", OWNER_PN, None, "also check docs"))
            .await;
        assert_eq!(
            f.stub.calls(),
            vec![Call::Steer(
                f.stub.session,
                "also check docs".into(),
                vec![]
            )]
        );
        assert!(f.transport.ops().iter().any(|op| matches!(
            op,
            RecordedOp::SendText { text, .. } if text == "queued"
        )));

        // A `from_me: true` message addressed to a friend chat MUST be ignored.
        f.stub.calls();
        let mut outgoing_to_friend = dm("M3", OWNER_PN, None, "hey friend");
        outgoing_to_friend.chat = Jid::parse(FRIEND_PN).unwrap();
        outgoing_to_friend.from_me = true;
        f.chan.handle_message(outgoing_to_friend).await;
        assert!(f.stub.calls().is_empty());
    }

    #[tokio::test]
    async fn approval_reaction_from_owner_lid_resolves_allow() {
        let f = fixture_linked().await;
        let pn = Jid::parse(OWNER_PN).unwrap();
        let lid = Jid::parse(OWNER_LID).unwrap();
        f.transport.seed_lid_pn(&lid, &pn);
        f.chan
            .lock()
            .threads
            .bind(&Recipient::new(OWNER), f.stub.session);

        let req = ApprovalRequested {
            id: ApprovalId(uuid::Uuid::new_v4()),
            session: f.stub.session,
            tool: "shell".into(),
            args: serde_json::json!({ "command": "ls" }),
            risk: Risk::Destructive,
            human_only: true,
            always_ask: false,
            always_ask_why: None,
            secret_reads: Vec::new(),
            root_session: None,
            deadline_ms: None,
            requested_by: None,
        };
        f.chan
            .handle_event(Event::Requested(Box::new(req.clone())))
            .await;

        let sent_id = f
            .transport
            .ops()
            .into_iter()
            .find_map(|op| match op {
                RecordedOp::SendText { id, .. } => Some(id),
                _ => None,
            })
            .expect("approval message sent");

        // Owner reacts 👍 from their LID identity.
        f.chan
            .handle_reaction(InboundReaction {
                chat: lid.clone(),
                sender: lid,
                sender_alt: None,
                chat_kind: ChatKind::Direct,
                target_id: sent_id.clone(),
                target_sender: None,
                emoji: "👍".into(),
                timestamp_ms: 1_700_000_000_010,
            })
            .await;

        assert_eq!(f.stub.calls(), vec![Call::Resolve(req.id, Decision::Allow)]);

        // Resolution puts ✅ on our approval prompt.
        f.transport.clear_ops();
        f.chan
            .handle_event(Event::Resolved(ApprovalResolved {
                id: req.id,
                decision: Decision::Allow,
                timed_out: false,
                dismissed: false,
                reason: None,
            }))
            .await;
        assert!(f.transport.ops().iter().any(|op| matches!(
            op,
            RecordedOp::SendReaction { target, emoji, .. }
                if target.id == sent_id && target.from_me && emoji == "✅"
        )));
    }

    #[tokio::test]
    async fn attachment_is_downloaded_saved_and_quote_prefixed() {
        let f = fixture_linked().await;
        f.transport
            .seed_media("/v/t62/img", b"\x89PNG\r\n\x1a\nfake".to_vec());
        let mut m = dm("M-IMG", OWNER_PN, None, "look at this");
        m.reply_to = Some(ReplyTo {
            message_id: MessageId::new("PREV"),
            sender: None,
            quoted_text: Some("earlier msg".into()),
        });
        m.media = Some(MediaRef {
            kind: MediaKind::Image,
            mime: Some("image/png".into()),
            file_name: None,
            caption: Some("look at this".into()),
            file_length: Some(12),
            voice_note: false,
            duration_secs: None,
            direct_path: Some("/v/t62/img".into()),
            url: None,
            media_key_b64: None,
            file_sha256_b64: None,
            file_enc_sha256_b64: None,
        });
        f.chan.handle_message(m).await;

        let calls = f.stub.calls();
        assert_eq!(calls.len(), 2);
        match &calls[1] {
            Call::SendInput(_, text, files) => {
                assert!(text.contains("(replying to: \"earlier msg\")"), "{text}");
                assert!(text.contains("look at this"), "{text}");
                assert!(text.contains("[attachment:"), "{text}");
                assert_eq!(files.len(), 1);
                assert!(files[0].exists());
            }
            other => panic!("expected SendInput, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn supervisor_emits_qr_links_and_unlinks() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let events = Arc::new(Mutex::new(Vec::new()));
        let rec = Recorder::spawn_with_mailbox(
            Recorder {
                events: Arc::clone(&events),
            },
            runtime::subscriber_mailbox(),
        );
        rt.subscribe::<Recorder, WhatsAppEvent>(&rec).await;

        let transport = MockTransport::new();
        transport.script_qr("2@qr-payload-1", 60);
        let stub = Arc::new(Stub {
            session: SessionId::new(),
            calls: Mutex::new(Vec::new()),
            origins: Mutex::new(Vec::new()),
            parents: Mutex::new(HashMap::new()),
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = Handle {
            chan: Arc::new(Channel::new(
                Arc::new(transport.clone()),
                cfg(),
                rt.clone(),
                Arc::clone(&stub) as Arc<dyn Port>,
                tx,
            )),
        };
        let f = Fixture {
            transport: transport.clone(),
            stub,
            brief: Arc::new(briefing::clauses::fake::FakeBriefer::demo()),
            speech: Arc::default(),
            chan: Arc::clone(&handle.chan),
            handle,
            events,
            _dir: dir,
        }
        .start();

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        assert_eq!(transport.connect_count(), 0);

        assert_eq!(f.handle.link().await.unwrap(), "2@qr-payload-1");
        f.until(|f| {
            f.events()
                .iter()
                .any(|e| matches!(e, WhatsAppEvent::LinkUrl { url, .. } if url == "2@qr-payload-1"))
        })
        .await;

        transport.complete_pairing(Jid::parse(BOT_PN).unwrap());
        f.until(|f| f.events().contains(&WhatsAppEvent::Connected))
            .await;

        assert!(f.events().iter().any(|e| matches!(
            e,
            WhatsAppEvent::Linked { number } if number == BOT
        )));
        assert!(
            f.handle
                .link()
                .await
                .unwrap_err()
                .contains("already linked")
        );

        f.handle.unlink().await.unwrap();
        f.until(|f| f.events().contains(&WhatsAppEvent::Unlinked))
            .await;

        rt.shutdown.cancel();
    }

    #[tokio::test]
    async fn phone_logout_wipes_store_clears_registered_and_relinks_with_qr() {
        let dir = tempfile::tempdir().unwrap();
        let db = store_path(dir.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"stale-wa-db").unwrap();
        std::fs::write(dir.path().join("whatsapp/wa.db-wal"), b"stale-wal").unwrap();
        std::fs::write(dir.path().join("whatsapp/wa.db-shm"), b"stale-shm").unwrap();

        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let events = Arc::new(Mutex::new(Vec::new()));
        let rec = Recorder::spawn_with_mailbox(
            Recorder {
                events: Arc::clone(&events),
            },
            runtime::subscriber_mailbox(),
        );
        rt.subscribe::<Recorder, WhatsAppEvent>(&rec).await;

        let transport = MockTransport::new().with_saved_session(Jid::parse(BOT_PN).unwrap());
        let stub = Arc::new(Stub {
            session: SessionId::new(),
            calls: Mutex::new(Vec::new()),
            origins: Mutex::new(Vec::new()),
            parents: Mutex::new(HashMap::new()),
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = Handle {
            chan: Arc::new(Channel::new(
                Arc::new(transport.clone()),
                cfg(),
                rt.clone(),
                Arc::clone(&stub) as Arc<dyn Port>,
                tx,
            )),
        };
        let f = Fixture {
            transport: transport.clone(),
            stub,
            brief: Arc::new(briefing::clauses::fake::FakeBriefer::demo()),
            speech: Arc::default(),
            chan: Arc::clone(&handle.chan),
            handle,
            events,
            _dir: dir,
        }
        .start();

        f.until(|f| f.events().contains(&WhatsAppEvent::Connected))
            .await;
        assert!(f.handle.status().await.registered);
        assert!(db.exists());

        // Phone-side logout: script the fresh QR for the upcoming pairing cycle,
        // then simulate `LoggedOut` / logged-out `ConnectFailure` (`LinkState::Unlinked`).
        transport.script_qr("2@fresh-qr-after-logout", 60);
        transport.set_link_state(LinkState::Unlinked);

        f.until(|f| f.events().contains(&WhatsAppEvent::Unlinked))
            .await;

        assert!(
            !db.exists(),
            "wa.db must be wiped on phone-side logout before reconnecting"
        );
        assert!(!f._dir.path().join("whatsapp/wa.db-wal").exists());
        assert!(!f._dir.path().join("whatsapp/wa.db-shm").exists());

        let after_logout = f.handle.status().await;
        assert!(
            !after_logout.registered,
            "registered must be false after phone-side logout"
        );
        assert_eq!(after_logout.number, None);

        // `link()` wakes the reconnect pause and returns the new pairing QR.
        let qr = f.handle.link().await.expect("fresh QR after logout");
        assert_eq!(qr, "2@fresh-qr-after-logout");

        let pairing = f.handle.status().await;
        assert!(!pairing.registered);
        assert!(matches!(
            pairing.state,
            Some(WhatsAppEvent::LinkUrl { ref url, .. }) if url == "2@fresh-qr-after-logout"
        ));

        rt.shutdown.cancel();
    }

    #[tokio::test]
    async fn local_unlink_reconnecting_into_pairing_keeps_registered_false_despite_store_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = store_path(dir.path());
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let events = Arc::new(Mutex::new(Vec::new()));
        let rec = Recorder::spawn_with_mailbox(
            Recorder {
                events: Arc::clone(&events),
            },
            runtime::subscriber_mailbox(),
        );
        rt.subscribe::<Recorder, WhatsAppEvent>(&rec).await;

        // Simulate `SqliteStore::open` recreating `wa.db` on every `connect()`,
        // including unpaired pairing cycles after local unlink.
        let transport = MockTransport::new()
            .with_saved_session(Jid::parse(BOT_PN).unwrap())
            .with_touch_store_on_connect(true);
        let stub = Arc::new(Stub {
            session: SessionId::new(),
            calls: Mutex::new(Vec::new()),
            origins: Mutex::new(Vec::new()),
            parents: Mutex::new(HashMap::new()),
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = Handle {
            chan: Arc::new(Channel::new(
                Arc::new(transport.clone()),
                cfg(),
                rt.clone(),
                Arc::clone(&stub) as Arc<dyn Port>,
                tx,
            )),
        };
        let f = Fixture {
            transport: transport.clone(),
            stub,
            brief: Arc::new(briefing::clauses::fake::FakeBriefer::demo()),
            speech: Arc::default(),
            chan: Arc::clone(&handle.chan),
            handle,
            events,
            _dir: dir,
        }
        .start();

        f.until(|f| f.events().contains(&WhatsAppEvent::Connected))
            .await;
        assert!(db.exists());
        assert!(f.handle.status().await.registered);

        transport.script_qr("2@fresh-qr-after-local-unlink", 60);
        f.handle.unlink().await.unwrap();

        f.until(|f| f.events().contains(&WhatsAppEvent::Unlinked))
            .await;
        // Local unlink leaves the channel idle until Link is explicitly called.
        assert_eq!(
            f.handle.link().await.unwrap(),
            "2@fresh-qr-after-local-unlink"
        );
        f.until(|f| {
            f.events().iter().any(|e| {
                matches!(
                    e,
                    WhatsAppEvent::LinkUrl { url, .. } if url == "2@fresh-qr-after-local-unlink"
                )
            })
        })
        .await;

        assert!(
            db.exists(),
            "test precondition: pairing connect recreated wa.db on disk"
        );
        let st = f.handle.status().await;
        assert!(
            !st.registered,
            "recreating wa.db during pairing must not report registered=true"
        );
        assert_eq!(st.number, None);
        assert_eq!(
            f.handle.link().await.unwrap(),
            "2@fresh-qr-after-local-unlink"
        );
        assert!(
            f.handle.unlink().await.unwrap_err().contains("not linked"),
            "second unlink while pairing must report not linked"
        );

        rt.shutdown.cancel();
    }

    #[tokio::test]
    async fn self_chat_and_all_from_me_messages_are_ignored_by_default() {
        let f = fixture_linked().await;
        assert_eq!(f.chan.self_chat, SelfChat::Ignore);

        // Even if the linked account is somehow misconfigured as owner, self-chat
        // (`from_me: true` to our own JID) MUST be ignored by default.
        let mut self_chat_msg = dm("M-SELF", BOT_PN, None, "note to self");
        self_chat_msg.from_me = true;
        f.chan.handle_message(self_chat_msg).await;

        // A `from_me: true` message sent from theuth's phone to the owner chat MUST
        // also be ignored (never echoed back into an agent turn).
        let mut outgoing_to_owner = dm("M-OUT-OWNER", BOT_PN, None, "manual reply");
        outgoing_to_owner.chat = Jid::parse(OWNER_PN).unwrap();
        outgoing_to_owner.from_me = true;
        f.chan.handle_message(outgoing_to_owner).await;

        assert!(f.stub.calls().is_empty());
        assert!(f.transport.ops().is_empty());
    }

    #[tokio::test]
    async fn own_account_number_is_never_allowed_even_when_in_allowed_list() {
        let mut config = cfg();
        config.allowed.push(BOT.into());
        let f = fixture_with(config, BOT_PN, SelfChat::Ignore).await;

        // Theuth's own number is never an allowed sender, even though it was put in `allowed`.
        assert!(!f.chan.is_allowed(BOT));
        assert!(f.chan.is_allowed(OWNER));
        assert!(f.chan.is_allowed(FRIEND));

        // Live `allow()` refuses theuth's own account number.
        let err = f.handle.allow(BOT.into()).await.unwrap_err();
        assert!(err.contains("own WhatsApp account"), "{err}");

        // Inbound messages from theuth's own JID are dropped whether `from_me` is true or false.
        f.chan
            .handle_message(dm("M-BOT-FALSE", BOT_PN, None, "spoofed self"))
            .await;
        let mut bot_from_me = dm("M-BOT-TRUE", BOT_PN, None, "self chat");
        bot_from_me.from_me = true;
        f.chan.handle_message(bot_from_me).await;

        assert!(f.stub.calls().is_empty());
        assert!(f.transport.ops().is_empty());
    }

    #[tokio::test]
    async fn self_chat_accept_mode_retains_personal_account_path() {
        // In future personal-account mode (`SelfChat::Accept`), the linked account IS
        // the owner's own phone: self-chat works, while `from_me` to third parties is ignored.
        let f = fixture_with(cfg(), OWNER_PN, SelfChat::Accept).await;

        let mut self_chat_msg = dm("M-PERSONAL-SELF", OWNER_PN, None, "note to self");
        self_chat_msg.from_me = true;
        f.chan.handle_message(self_chat_msg).await;
        assert_eq!(
            f.stub.calls(),
            vec![
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(Some(f.stub.session), "note to self".into(), vec![]),
            ]
        );

        let mut outgoing_to_friend = dm("M-PERSONAL-OUT", OWNER_PN, None, "hey friend");
        outgoing_to_friend.chat = Jid::parse(FRIEND_PN).unwrap();
        outgoing_to_friend.from_me = true;
        f.chan.handle_message(outgoing_to_friend).await;
        assert!(f.stub.calls().is_empty());
    }

    async fn fixture_started(transport: MockTransport) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let events = Arc::new(Mutex::new(Vec::new()));
        let rec = Recorder::spawn_with_mailbox(
            Recorder {
                events: Arc::clone(&events),
            },
            runtime::subscriber_mailbox(),
        );
        rt.subscribe::<Recorder, WhatsAppEvent>(&rec).await;
        let stub = Arc::new(Stub {
            session: SessionId::new(),
            calls: Mutex::new(Vec::new()),
            origins: Mutex::new(Vec::new()),
            parents: Mutex::new(HashMap::new()),
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = Handle {
            chan: Arc::new(Channel::new(
                Arc::new(transport.clone()),
                cfg(),
                rt,
                Arc::clone(&stub) as Arc<dyn Port>,
                tx,
            )),
        };
        Fixture {
            transport,
            stub,
            brief: Arc::new(briefing::clauses::fake::FakeBriefer::demo()),
            speech: Arc::default(),
            chan: Arc::clone(&handle.chan),
            handle,
            events,
            _dir: dir,
        }
        .start()
    }

    #[tokio::test(start_paused = true)]
    async fn unlinked_channel_at_startup_makes_no_connection() {
        let transport = MockTransport::new();
        transport.script_qr("2@should-never-appear", 60);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        tokio::time::sleep(Duration::from_secs(120)).await;

        assert!(
            transport.ops().is_empty(),
            "unlinked startup must never connect: {:?}",
            transport.ops()
        );
        let st = f.handle.status().await;
        assert_eq!(st.state, Some(WhatsAppEvent::NotLinked));
        assert!(!st.registered);
        assert!(
            !f.events()
                .iter()
                .any(|e| matches!(e, WhatsAppEvent::LinkUrl { .. })),
            "no QR should be emitted at startup"
        );

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn linked_account_reconnects_at_startup() {
        let transport = MockTransport::new().with_saved_session(Jid::parse(BOT_PN).unwrap());
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::Connected))
            .await;
        assert_eq!(transport.connect_count(), 1);
        let st = f.handle.status().await;
        assert!(st.registered);
        assert_eq!(st.state, Some(WhatsAppEvent::Connected));
        assert_eq!(st.number.as_deref(), Some(BOT));

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn link_after_qr_expiry_starts_fresh_session() {
        let transport = MockTransport::new();
        transport.script_qr("2@qr-first", 60);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        let qr1 = f.handle.link().await.expect("first QR");
        assert_eq!(qr1, "2@qr-first");
        assert_eq!(transport.connect_count(), 1);

        // Lease lapses without watch heartbeats -> LinkExpired, disconnected.
        tokio::time::sleep(LINK_WATCH_TTL + Duration::from_secs(1)).await;
        f.until(|f| f.events().contains(&WhatsAppEvent::LinkExpired))
            .await;
        assert_eq!(
            f.handle.status().await.state,
            Some(WhatsAppEvent::LinkExpired)
        );

        // Explicit Link after expiry must start a fresh pairing session with a new QR.
        transport.script_qr("2@qr-second", 60);
        let qr2 = f.handle.link().await.expect("fresh QR after expiry");
        assert!(!qr2.is_empty());
        assert_ne!(qr2, qr1);
        assert_eq!(qr2, "2@qr-second");
        assert_eq!(transport.connect_count(), 2);

        // Also verify expiry when the transport stays quiet past `expires_at` while watched.
        f.handle.link_watch(true).await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        f.handle.link_watch(true).await.unwrap();
        tokio::time::sleep(Duration::from_secs(31)).await;
        // QR2's 60s timeout has elapsed even though no Disconnected arrived.
        assert_eq!(
            f.handle.status().await.state,
            Some(WhatsAppEvent::LinkExpired),
            "status must hide QR past expires_at_ms"
        );
        transport.script_qr("2@qr-third", 60);
        let qr3 = f
            .handle
            .link()
            .await
            .expect("fresh QR after silent timeout");
        assert_eq!(qr3, "2@qr-third");
        assert_eq!(transport.connect_count(), 3);

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn expired_without_lease_goes_link_expired_and_hides_stale_qr() {
        let transport = MockTransport::new();
        transport.script_qr("2@stale-qr", 60);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "2@stale-qr");
        assert_eq!(transport.connect_count(), 1);

        // Release lease explicitly (simulating page closed) and ensure no renewal runs.
        f.handle.link_watch(false).await.unwrap();
        f.until(|f| f.events().contains(&WhatsAppEvent::LinkExpired))
            .await;

        let st = f.handle.status().await;
        assert_eq!(st.state, Some(WhatsAppEvent::LinkExpired));
        assert!(!st.registered);

        // Advance well past LINK_CHAIN_PAUSE / LINK_SLOW_PAUSE: no new session starts.
        tokio::time::sleep(Duration::from_secs(400)).await;
        assert_eq!(
            transport.connect_count(),
            1,
            "expired session without lease must not reconnect"
        );

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn expiry_with_lease_renews_qr() {
        let transport = MockTransport::new();
        transport.script_qr("2@qr-cycle-1", 60);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "2@qr-cycle-1");
        assert_eq!(transport.connect_count(), 1);

        // Keep watcher lease active and simulate QR cycle exhaustion on transport.
        f.handle.link_watch(true).await.unwrap();
        transport.script_qr("2@qr-cycle-2", 60);
        transport.set_link_state(LinkState::Disconnected {
            reason: Some("QR pairing codes exhausted".into()),
        });

        f.until(|f| {
            f.events().iter().any(|e| {
                matches!(
                    e,
                    WhatsAppEvent::LinkUrl { url, .. } if url == "2@qr-cycle-2"
                )
            })
        })
        .await;

        assert_eq!(transport.connect_count(), 2);
        assert_eq!(f.handle.link().await.unwrap(), "2@qr-cycle-2");
        assert!(matches!(
            f.handle.status().await.state,
            Some(WhatsAppEvent::LinkUrl { ref url, .. }) if url == "2@qr-cycle-2"
        ));

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn lease_lapse_stops_pairing_and_disconnects() {
        let transport = MockTransport::new();
        transport.script_qr("2@qr-lease-test", 120);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "2@qr-lease-test");
        assert_eq!(transport.connect_count(), 1);
        assert_eq!(transport.disconnect_count(), 0);

        // Heartbeat at 20s extends the 45s lease to t=65s.
        tokio::time::sleep(Duration::from_secs(20)).await;
        f.handle.link_watch(true).await.unwrap();

        // At t=50s (30s since heartbeat), pairing must still be alive.
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(transport.disconnect_count(), 0);
        assert!(matches!(
            f.handle.status().await.state,
            Some(WhatsAppEvent::LinkUrl { ref url, .. }) if url == "2@qr-lease-test"
        ));

        // Advance another 16s (46s since last heartbeat > 45s TTL): lease lapses.
        tokio::time::sleep(Duration::from_secs(16)).await;
        f.until(|f| f.events().contains(&WhatsAppEvent::LinkExpired))
            .await;
        assert_eq!(transport.disconnect_count(), 1);
        assert_eq!(
            f.handle.status().await.state,
            Some(WhatsAppEvent::LinkExpired)
        );

        // No background reconnect afterwards.
        tokio::time::sleep(Duration::from_secs(400)).await;
        assert_eq!(transport.connect_count(), 1);

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn second_link_while_session_live_returns_same_qr() {
        let transport = MockTransport::new();
        transport.script_qr("2@live-qr", 60);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        let qr1 = f.handle.link().await.unwrap();
        let qr2 = f.handle.link().await.unwrap();
        assert_eq!(qr1, "2@live-qr");
        assert_eq!(qr2, "2@live-qr");
        assert_eq!(
            transport.connect_count(),
            1,
            "second Link while QR is live must not start another connect"
        );

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn pairing_refused_surfaces_link_refused_and_allows_retry() {
        let transport = MockTransport::new();
        transport.script_qr("2@qr-refused", 60);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "2@qr-refused");

        transport.refuse_pairing("TempBanned");
        f.until(|f| {
            f.events().iter().any(
                |e| matches!(e, WhatsAppEvent::LinkRefused { reason } if reason == "TempBanned"),
            )
        })
        .await;
        assert_eq!(
            f.handle.status().await.state,
            Some(WhatsAppEvent::LinkRefused {
                reason: "TempBanned".into(),
            })
        );
        assert_eq!(transport.disconnect_count(), 1);

        // Explicit Link after refusal starts a fresh pairing session.
        transport.script_qr("2@qr-after-refusal", 60);
        let qr = f.handle.link().await.unwrap();
        assert_eq!(qr, "2@qr-after-refusal");
        assert_eq!(transport.connect_count(), 2);

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn lease_lapse_racing_a_disconnect_still_tears_down_the_session() {
        let transport = MockTransport::new();
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;

        // Repeat across cycles so `tokio::select!` random tie-breaking
        // reliably hits the `stream.next()` arm on the same tick that
        // `watch_deadline` expires, for both `LinkState::Disconnected` and
        // event-stream EOF (`None`).
        for cycle in 0..32usize {
            let qr = format!("2@qr-race-{cycle}");
            transport.script_qr(&qr, 120);
            let prev_disconnects = transport.disconnect_count();
            let prev_expired = f
                .events()
                .iter()
                .filter(|e| matches!(e, WhatsAppEvent::LinkExpired))
                .count();

            // Register the race timer at `now + LINK_WATCH_TTL` *before*
            // `link()` registers `lease_sleep` at the same instant, so at
            // `watch_deadline` the transport delivers `Disconnected` / stream
            // EOF before the supervisor polls `select!`, making both arms
            // ready in the same tick.
            let t = transport.clone();
            let end_stream = cycle % 2 == 1;
            let race = tokio::spawn(async move {
                tokio::time::sleep(LINK_WATCH_TTL).await;
                if t.disconnect_count() == prev_disconnects {
                    if end_stream {
                        drop(t.events());
                    } else {
                        t.set_link_state(LinkState::Disconnected {
                            reason: Some("QR pairing codes exhausted".into()),
                        });
                    }
                }
            });
            tokio::task::yield_now().await;

            assert_eq!(f.handle.link().await.unwrap(), qr);
            race.await.unwrap();
            f.until(|f| {
                f.events()
                    .iter()
                    .filter(|e| matches!(e, WhatsAppEvent::LinkExpired))
                    .count()
                    > prev_expired
            })
            .await;

            assert_eq!(
                transport.disconnect_count(),
                prev_disconnects + 1,
                "cycle {cycle} (end_stream={end_stream}): lease lapse racing disconnect/EOF must still call transport.disconnect()"
            );
            let st = f.handle.status().await;
            assert!(!st.registered);
            assert_eq!(st.state, Some(WhatsAppEvent::LinkExpired));
            assert!(
                f.chan.lock().active_qr.is_none(),
                "active_qr must be cleared after teardown"
            );
        }

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn pairing_lease_ending_after_reconnect_pause_disconnects_the_transport() {
        let transport = MockTransport::new();
        transport.script_qr("2@qr-pause-disconnect", 120);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "2@qr-pause-disconnect");
        assert_eq!(transport.connect_count(), 1);
        assert_eq!(transport.disconnect_count(), 0);

        // Advance to 1s before the watcher lease expires (< LINK_CHAIN_PAUSE = 3s)
        // and emit Disconnected while still unlinked so the supervisor takes the
        // `InnerExit::ReconnectPairing` path and enters `sleep_pairing_pause`.
        tokio::time::sleep(LINK_WATCH_TTL - Duration::from_secs(1)).await;
        transport.set_link_state(LinkState::Disconnected {
            reason: Some("QR pairing codes exhausted".into()),
        });
        f.until(|f| f.chan.lock().active_qr.is_none()).await;
        assert_eq!(transport.connect_count(), 1);
        assert_eq!(transport.disconnect_count(), 0);

        // Let the watcher lease lapse during the reconnect pause.
        f.until(|f| f.events().contains(&WhatsAppEvent::LinkExpired))
            .await;
        assert_eq!(
            transport.connect_count(),
            1,
            "lease ending during reconnect pause must not open a second connection"
        );
        assert_eq!(
            transport.disconnect_count(),
            1,
            "lease ending during reconnect pause must call transport.disconnect()"
        );
        let st = f.handle.status().await;
        assert!(!st.registered);
        assert_eq!(st.state, Some(WhatsAppEvent::LinkExpired));
        assert!(f.chan.lock().active_qr.is_none());

        // Confirm the channel stays idle with no background reconnects.
        tokio::time::sleep(Duration::from_secs(400)).await;
        assert_eq!(transport.connect_count(), 1);

        f.chan.rt.shutdown.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn pairing_stream_eof_lease_ending_during_reconnect_pause_disconnects_the_transport() {
        let transport = MockTransport::new();
        transport.script_qr("2@qr-pause-eof", 120);
        let f = fixture_started(transport.clone()).await;

        f.until(|f| f.events().contains(&WhatsAppEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "2@qr-pause-eof");
        assert_eq!(transport.connect_count(), 1);
        assert_eq!(transport.disconnect_count(), 0);

        // End the transport event stream (EOF / None) while the lease is live so
        // the supervisor takes `InnerExit::ReconnectPairing` into `sleep_pairing_pause`.
        drop(transport.events());
        f.until(|f| f.chan.lock().active_qr.is_none()).await;
        assert_eq!(transport.connect_count(), 1);
        assert_eq!(transport.disconnect_count(), 0);

        // Release the watcher lease explicitly during the reconnect pause.
        f.handle.link_watch(false).await.unwrap();
        f.until(|f| f.events().contains(&WhatsAppEvent::LinkExpired))
            .await;
        assert_eq!(
            transport.connect_count(),
            1,
            "releasing lease during reconnect pause must not open a second connection"
        );
        assert_eq!(
            transport.disconnect_count(),
            1,
            "stream EOF + lease ending during reconnect pause must call transport.disconnect()"
        );
        let st = f.handle.status().await;
        assert!(!st.registered);
        assert_eq!(st.state, Some(WhatsAppEvent::LinkExpired));
        assert!(f.chan.lock().active_qr.is_none());

        // Confirm the channel stays idle with no background reconnects.
        tokio::time::sleep(Duration::from_secs(400)).await;
        assert_eq!(transport.connect_count(), 1);

        f.chan.rt.shutdown.cancel();
    }
    // -- 248 §5.4: "brief me" on WhatsApp -------------------------------------

    fn wa_texts(ops: &[crate::mock::RecordedOp]) -> Vec<String> {
        ops.iter()
            .filter_map(|o| match o {
                crate::mock::RecordedOp::SendText { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn wa_ptt(ops: &[crate::mock::RecordedOp]) -> usize {
        ops.iter()
            .filter(|o| {
                matches!(o, crate::mock::RecordedOp::SendMedia { voice_note: true, mime, .. }
                    if mime == crate::media::OGG_OPUS_MIME)
            })
            .count()
    }

    fn wa_voice(id: &str, path: &str) -> InboundMessage {
        InboundMessage {
            text: None,
            media: Some(MediaRef {
                kind: crate::transport::MediaKind::Audio,
                mime: Some("audio/ogg; codecs=opus".into()),
                file_name: None,
                caption: None,
                file_length: None,
                voice_note: true,
                duration_secs: Some(2),
                direct_path: Some(path.into()),
                url: None,
                media_key_b64: None,
                file_sha256_b64: None,
                file_enc_sha256_b64: None,
            }),
            timestamp_ms: 1_700_000_000_500,
            ..dm(id, OWNER_PN, None, "")
        }
    }

    #[tokio::test]
    async fn whatsapp_brief_me_then_a_voice_reply_answers_each_numbered_item() {
        let f = fixture_linked().await;
        f.speech.enable();
        f.chan
            .handle_message(dm("B1", OWNER_PN, None, "brief me"))
            .await;
        let ops = f.transport.ops();
        assert_eq!(wa_ptt(&ops), 1, "one PTT voice note: {ops:?}");
        let list = wa_texts(&ops);
        assert!(
            list[0].starts_with("1. Build fixer \u{2014} run cargo clean (allow / deny)"),
            "{list:?}"
        );
        assert!(list[0].contains("4. Channel setup \u{2014} a secret \u{2014} needs your screen"));
        f.transport.clear_ops();
        let note = b"OggS one allow two later".to_vec();
        f.transport.seed_media("/v/b2", note.clone());
        f.speech.hear(&note, "one allow two later");
        f.chan.handle_message(wa_voice("B2", "/v/b2")).await;
        assert_eq!(
            f.brief.performed(),
            vec![
                ("approval:1".to_owned(), "allow".to_owned()),
                ("ask:2".to_owned(), "later".to_owned())
            ]
        );
        let ops = f.transport.ops();
        assert!(wa_texts(&ops)[0].starts_with("1 \u{2014} Allowed.\n2 \u{2014} Later."));
        assert_eq!(wa_ptt(&ops), 1, "spoken confirmation");
        assert_eq!(f.brief.log()[0], "start surface=Whatsapp");
        assert!(f.stub.calls().is_empty());
    }

    #[tokio::test]
    async fn whatsapp_read_back_by_number_and_plain_text_reaches_the_agent() {
        let f = fixture_linked().await;
        f.speech.enable();
        f.chan
            .handle_message(dm("C1", OWNER_PN, None, "brief me"))
            .await;
        f.chan
            .handle_message(dm("C2", OWNER_PN, None, "3 allow"))
            .await;
        assert!(f.brief.performed().is_empty());
        assert!(
            wa_texts(&f.transport.ops())
                .iter()
                .any(|t| t.ends_with("Reply \u{201c}3 yes\u{201d} or \u{201c}3 no\u{201d}."))
        );
        f.chan
            .handle_message(dm("C3", OWNER_PN, None, "3 yes"))
            .await;
        assert_eq!(
            f.brief.performed(),
            vec![("approval:3".to_owned(), "allow".to_owned())]
        );
        f.chan
            .handle_message(dm("C4", OWNER_PN, None, "run the checks again"))
            .await;
        assert!(
            f.stub
                .calls()
                .iter()
                .any(|c| matches!(c, Call::SendInput(_, t, _) if t == "run the checks again"))
        );
    }
}
