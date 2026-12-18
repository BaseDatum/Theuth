//! Link/connect supervisor, inbound envelopes → agent asks, agent events →
//! outbound text / reactions / typing (design doc 09 §3.1, §5–8, §10).
//!
//! Shape: [`spawn`] runs one supervisor task (linking phase, then a
//! connected phase over `transport.incoming()`), two ordered worker tasks
//! (envelopes, bus events) and a small bus-subscriber actor feeding the
//! event worker. [`Handle`] is what the `"signal"` actor in `lib.rs` talks to.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;
use tools::{
    Answer, ApprovalId, ApprovalRequested, ApprovalResolved, AskId, AskRequested, AskResolved,
    Decision,
};
use uuid::Uuid;

use crate::commands::{self, Cx, Reply};
use crate::transport::{IncomingAttachment, Recipient, SignalEnvelope, SignalTransport};
use crate::{
    SIGNAL_ACTOR, SignalConfig, SignalEvent, SignalStatus, approvals, asks, sharing, text,
};

/// How long the Signal server keeps a provisioning URL scannable.
pub const LINK_URL_TTL: Duration = Duration::from_secs(90);
/// Default watcher lease TTL keeping a provisioning session alive and auto-renewing.
pub const LINK_WATCH_TTL: Duration = Duration::from_secs(45);
/// Pause between an expired provisioning URL and the next one.
pub const LINK_CHAIN_PAUSE: Duration = Duration::from_secs(3);
/// After this many unscanned URLs in a row, rotate at [`LINK_SLOW_PAUSE`].
pub const MAX_FAST_LINK_ATTEMPTS: u32 = 10;
/// Slow rotation cadence once nobody is scanning.
pub const LINK_SLOW_PAUSE: Duration = Duration::from_secs(300);
/// A connection that lived this long resets the reconnect backoff.
pub const STABLE_CONNECTION: Duration = Duration::from_secs(30);
/// Extra `send_text` attempts per chunk after the first failure.
pub const SEND_RETRIES: u32 = 2;
/// Pause between send attempts.
pub const RETRY_DELAY: Duration = Duration::from_millis(200);
/// Typing "started" is re-sent this often while a turn runs (clients clear
/// it after ~15 s).
pub const TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
/// A failed number → ACI lookup is not retried before this.
pub const ACI_RESOLVE_COOLDOWN: Duration = Duration::from_secs(300);

/// The 37 §7 line, plain text: where to enter a requested secret. Never answerable here.
#[must_use]
pub fn secret_notice(name: &str, note: &str) -> String {
    format!(
        "theuth asks for secret {name} — {note}. Enter it in the desktop app, the TUI (/secrets add {name}) or `t --secret-set {name}`; it will not be read from this chat."
    )
}

/// The 221 §9.4 line, plain text: a `secret_request` that stores into an external manager
/// (`to` = `bw/personal`). Answerable only on the app's masked card.
#[must_use]
pub fn external_secret_notice(name: &str, note: &str, to: &str) -> String {
    format!(
        "theuth asks for secret {name} — {note}, to store in {to}. Answer it in the desktop app or the TUI (/secrets); it will not be read from this chat."
    )
}

/// The 221 §9.4 line, plain text: an unlock card (`target` = `bw/personal`). Never answerable here.
#[must_use]
pub fn unlock_notice(target: &str, account: &str) -> String {
    format!(
        "theuth needs {target} ({account}) unlocked. Unlock it in the desktop app or the TUI; the master password will not be read from this chat."
    )
}

/// Plain-text notice for a `secret_show` card. Never carries a value or its length;
/// sent to the owner only.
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

/// One bound thread: the session plus the contact's ACI once a message from
/// it has been seen, so replies never depend on the presage contact store.
/// 67 §10: `agent` is who the contact is talking to; a Signal thread is per
/// contact (not per message), so the binding holds — every message goes to
/// that agent's task — until an explicit `theuth …` message.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Thread {
    /// The live session; `None` when bound to an agent that has no desk yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// The contact's Signal account UUID, from the last inbound envelope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aci: Option<Uuid>,
    /// The roster agent this contact addressed (67 §10); `None` = theuth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `agent`'s title, the outbound prefix (`"<Title> — "`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_title: Option<String>,
    /// The task the thread's messages are appended to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// On-disk value; files written before ACIs were kept hold the bare session id.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum StoredThread {
    Session(SessionId),
    Thread(Thread),
}

/// Contact → live session (+ ACI), persisted at `<data_dir>/signal/threads.json`
/// on every change (09 §6).
#[derive(Debug)]
pub struct Threads {
    path: PathBuf,
    map: BTreeMap<String, Thread>,
}

impl Threads {
    /// Reads the file; missing or corrupt → empty.
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("signal").join("threads.json");
        let map = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, StoredThread>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|(n, t)| {
                let t = match t {
                    StoredThread::Session(session) => Thread {
                        session: Some(session),
                        ..Thread::default()
                    },
                    StoredThread::Thread(t) => t,
                };
                (n, t)
            })
            .collect();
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
            tracing::warn!(path = %self.path.display(), error = %e, "failed to save signal threads");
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

    /// Whom to send to for `session`: its number plus the ACI when known.
    #[must_use]
    pub fn recipient_for(&self, session: SessionId) -> Option<Recipient> {
        self.map
            .iter()
            .find(|(_, t)| t.session == Some(session))
            .map(|(n, t)| Recipient {
                number: n.clone(),
                uuid: t.aci,
            })
    }

    /// `number` as a recipient, with the ACI its thread learned, if any.
    #[must_use]
    pub fn recipient(&self, number: &str) -> Recipient {
        Recipient {
            uuid: self.map.get(&normalize_number(number)).and_then(|t| t.aci),
            number: number.to_owned(),
        }
    }

    /// Binds `who` to `session` for theuth (any agent binding is dropped),
    /// keeps a previously learned ACI when `who` has none, and saves if
    /// anything changed.
    pub fn bind(&mut self, who: &Recipient, session: SessionId) {
        let key = normalize_number(&who.number);
        let aci = who.uuid.or_else(|| self.map.get(&key).and_then(|t| t.aci));
        let thread = Thread {
            session: Some(session),
            aci,
            ..Thread::default()
        };
        if self.map.get(&key) != Some(&thread) {
            self.map.insert(key, thread);
            self.save();
        }
    }

    /// Binds `who` to `agent` (67 §10): `session` = the agent's desk when
    /// given, else the thread keeps the one it had; `task` replaces the old.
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
            aci: who.uuid.or_else(|| old.and_then(|t| t.aci)),
            agent: Some(agent),
            agent_title: Some(title),
            task,
        };
        if old != Some(&thread) {
            self.map.insert(key, thread);
            self.save();
        }
    }

    /// Back to theuth: drops `number`'s agent, title and task; the session
    /// stays (today's path rebinds it on the next reply).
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
    /// An empty root with an explicit scope (50 §2.3); only for an
    /// authenticated owner, whose thread roots are `owner` from birth.
    async fn new_root(&self, scope: PeerScope) -> Result<SessionId, String>;
    /// `channel` (172) rides beside the text: the row's typed origin.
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
    /// `session`, then its parent, …, the root (24 §2); `[session]` when unknown.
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

/// Bus events the channel renders, in bus order.
enum Event {
    Agent(AgentEvent),
    Requested(ApprovalRequested),
    Resolved(ApprovalResolved),
    AskRequested(AskRequested),
    AskResolved(AskResolved),
    Artifact(Box<ArtifactShown>),
    Secret(secrets::SecretsEvent),
    /// 67 §4.7: the hub lease moved; answering follows it.
    Lease(mesh::LeaseState),
    /// 126 §10: the double's prediction for a pending card.
    Predicted(double::DoublePredicted),
    /// 126 §10: the double answered a card at L2.
    DoubleAnswered(double::DoubleAnswered),
    /// 210 §7.4: a share record changed (replicated rows of other machines too).
    Share(share::Share),
    /// 210 §7.4: the engine's list at boot.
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
        let _ = self.tx.send(Event::Agent(m));
    }
}

impl Message<ApprovalRequested> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: ApprovalRequested, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Requested(m));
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
        let _ = self.tx.send(Event::Share(m.share));
    }
}

impl Message<double::DoublePredicted> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: double::DoublePredicted, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::Predicted(m));
    }
}

impl Message<double::DoubleAnswered> for Bus {
    type Reply = ();
    async fn handle(&mut self, m: double::DoubleAnswered, _: &mut Context<Self, ()>) {
        let _ = self.tx.send(Event::DoubleAnswered(m));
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

/// Active provisioning URL and its expiry instants.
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

/// Sealed-sender attribution (09 §5.2): ACI → configured number.
#[derive(Default)]
struct AciDirectory {
    by_aci: HashMap<Uuid, String>,
    failed_at: HashMap<String, Instant>,
}

/// Per-session outbound state between `TurnStarted` and `TurnFinished`.
/// `text` is the *unflushed* markdown (45 §4.5.3).
#[derive(Default)]
struct Turn {
    in_flight: bool,
    text: String,
    /// User messages (author, ts) waiting for the terminal reaction (§8.2).
    marks: Vec<(Recipient, u64)>,
    typing: Option<AbortHandle>,
    /// The last input was a voice note: flushed blocks also go out as clips (45 §4.5.2).
    voice: bool,
    /// The previous block's clip send; the next clip waits for it (45 §4.5.4).
    clip_tail: Option<JoinHandle<()>>,
    /// The turn's first block already carries the agent's `"<Title> — "` (67 §10).
    prefixed: bool,
}

pub(crate) struct State {
    allowed: Vec<String>,
    pub(crate) threads: Threads,
    aci: AciDirectory,
    turns: HashMap<SessionId, Turn>,
    last_event: Option<SignalEvent>,
    active_qr: Option<ActiveQr>,
    /// 67 decision 22: only the hub answers; the lease says who that is.
    pub(crate) lease: roster::lease::Follower,
    /// 210 §7.4 item 9: the owner's live-share notices.
    sharing: sharing::Notices,
    /// 248 §5.4: the owner's running briefing, by number.
    pub(crate) briefs: HashMap<String, briefing::clauses::ChannelBrief>,
    /// Voice-note transcripts the briefing took but did not use, by envelope timestamp.
    pub(crate) heard: HashMap<u64, Result<voice::Transcript, String>>,
}

pub(crate) struct Channel {
    pub(crate) transport: Arc<dyn SignalTransport>,
    port: Arc<dyn Port>,
    pub(crate) rt: Runtime,
    owner: RwLock<String>,
    device_name: String,
    /// 164 D10: draw picture fences as PNGs; `false` = text fallback only.
    pub(crate) pictures: bool,
    link_watch_ttl: Duration,
    control: mpsc::UnboundedSender<Control>,
    // ponytail: one std mutex for all state, never held across an await; split if it ever contends.
    state: Mutex<State>,
    /// Async lock: `commands::handle` needs `&mut Pending` across its asks.
    approvals: tokio::sync::Mutex<approvals::Pending>,
    /// Open `ask_user` questions per number.
    asks: tokio::sync::Mutex<asks::Pending>,
    /// 248 §5.4: the briefing engine (the `briefing` actor; a fake in tests).
    pub(crate) briefer: Arc<dyn briefing::clauses::Briefer>,
    /// Transcription and synthesis for the briefing (the `voice` plugin; a fake in tests).
    pub(crate) speech: Arc<dyn crate::brief::Speech>,
}

/// Control handle the `"signal"` actor uses. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    pub(crate) chan: Arc<Channel>,
}

impl Handle {
    /// The current provisioning URL (starting a fresh provisioning session
    /// when idle or expired), or `Err("already linked as <number>")`. Grants a
    /// watcher lease of [`LINK_WATCH_TTL`].
    pub async fn link(&self) -> Result<String, String> {
        self.chan.control_link().await
    }

    /// Renew (`watching: true`) or release (`watching: false`) the provisioning
    /// QR watcher lease.
    pub async fn link_watch(&self, watching: bool) -> Result<(), String> {
        self.chan.control_link_watch(watching).await
    }

    /// The 09 §4 snapshot.
    pub async fn status(&self) -> SignalStatus {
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

    /// Stops the pump, deletes `presage.db`, publishes `Unlinked` and
    /// re-enters the linking phase. Threads are kept.
    pub async fn unlink(&self) -> Result<(), String> {
        self.chan.control_unlink().await
    }
}

/// Spawns the supervisor under `rt.shutdown`; returns immediately.
pub fn spawn(transport: Arc<dyn SignalTransport>, cfg: SignalConfig, rt: Runtime) -> Handle {
    spawn_with(transport, cfg, rt, Arc::new(Actors))
}

fn spawn_with(
    transport: Arc<dyn SignalTransport>,
    cfg: SignalConfig,
    rt: Runtime,
    port: Arc<dyn Port>,
) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    let chan = Arc::new(Channel::new(transport, cfg, rt, port, tx));
    tokio::spawn(run(Arc::clone(&chan), rx));
    Handle { chan }
}

/// An unstarted channel over `transport` (no supervisor task); for the
/// outbound tests in `user.rs`.
#[cfg(test)]
pub(crate) fn unstarted(
    transport: Arc<dyn SignalTransport>,
    cfg: SignalConfig,
    rt: Runtime,
) -> Handle {
    let (tx, _rx) = mpsc::unbounded_channel();
    Handle {
        chan: Arc::new(Channel::new(transport, cfg, rt, Arc::new(Actors), tx)),
    }
}

/// Epoch milliseconds (URL expiry stamps).
fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

const STOPPED: &str = "signal channel stopped";
/// Caption on an app's source attachment (46 §8.2): the file, not controls.
const APP_NOTE: &str = "Interactive app — open on desktop/web";

/// Supervisor: linking phase ↔ connected phase until shutdown (09 §3.1).
async fn run(chan: Arc<Channel>, mut ctrl: mpsc::UnboundedReceiver<Control>) {
    let (env_tx, mut env_rx) = mpsc::unbounded_channel::<SignalEnvelope>();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
    // 210 §7.4 item 9: the records so far, when the share engine is up.
    if let Ok(engine) = share::rpc_support::engine() {
        let seed = ev_tx.clone();
        tokio::spawn(async move {
            match engine.list().await {
                Ok(list) => {
                    let _ = seed.send(Event::ShareSeed(list));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "signal: share list for the live-share notice")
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
    // 67 §4.7: who "we" are, once the mesh is up; the follower re-reads the
    // last lease it saw against that id.
    let identity = {
        let chan = Arc::clone(&chan);
        tokio::spawn(async move {
            if let Some(mesh) = chan.rt.lookup_when::<mesh::Mesh>(mesh::MESH_ACTOR).await
                && let Ok(lease) = mesh.ask(mesh::Lease).await
                && let Some(holding) = chan.lock().lease.set_self(lease.self_id.0)
            {
                tracing::info!(holding, "signal: hub duties re-evaluated for this engine");
            }
        })
    };
    let inbound = {
        let chan = Arc::clone(&chan);
        tokio::spawn(async move {
            while let Some(env) = env_rx.recv().await {
                chan.handle_envelope(env).await;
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
    let mut skip_check = false;
    loop {
        if chan.linking(&mut ctrl, skip_check).await.is_none() {
            break;
        }
        match chan.connected(&mut ctrl, &env_tx).await {
            Some(force) => skip_check = force,
            None => break,
        }
    }
    drop(env_tx);
    inbound.abort();
    events.abort();
    identity.abort();
    bus.kill();
}

impl Channel {
    fn new(
        transport: Arc<dyn SignalTransport>,
        cfg: SignalConfig,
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
        Self {
            transport,
            port,
            owner: RwLock::new(owner),
            device_name: cfg.device_name,
            pictures: cfg.pictures,
            link_watch_ttl: LINK_WATCH_TTL,
            control,
            state: Mutex::new(State {
                allowed,
                threads: Threads::load(&rt.data_dir),
                aci: AciDirectory::default(),
                turns: HashMap::new(),
                last_event: None,
                active_qr: None,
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

    async fn publish(&self, ev: SignalEvent) {
        self.lock().last_event = Some(ev.clone());
        self.rt.publish(ev).await;
    }

    async fn account_number(&self) -> Option<String> {
        self.transport
            .account()
            .await
            .ok()
            .flatten()
            .map(|r| r.number)
            .filter(|n| !n.is_empty())
    }

    async fn already_linked(&self) -> String {
        format!(
            "already linked as {}",
            self.account_number()
                .await
                .unwrap_or_else(|| "unknown".into())
        )
    }

    async fn status(&self) -> SignalStatus {
        let transport_registered = self.transport.is_registered().await.unwrap_or(false);
        let state = {
            let s = self.lock();
            match &s.last_event {
                Some(SignalEvent::LinkUrl { .. })
                    if s.active_qr.as_ref().is_none_or(|q| !q.is_live()) =>
                {
                    Some(SignalEvent::LinkExpired)
                }
                other => other.clone(),
            }
        };
        let registered = match &state {
            Some(
                SignalEvent::LinkUrl { .. }
                | SignalEvent::Unlinked
                | SignalEvent::NotLinked
                | SignalEvent::LinkExpired
                | SignalEvent::DaemonOnly,
            ) => false,
            Some(
                SignalEvent::Linked { .. }
                | SignalEvent::Connected
                | SignalEvent::Disconnected { .. },
            )
            | None => transport_registered,
        };
        let number = if registered {
            self.account_number().await
        } else {
            None
        };
        let s = self.lock();
        SignalStatus {
            state,
            registered,
            number,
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

    /// Linking phase: returns `Some` once registered, `None` on shutdown.
    /// When unlinked at startup, publishes `NotLinked` and idles without
    /// opening a provisioning connection until an explicit `Control::Link`
    /// arrives. While provisioning, renewal is gated by the watcher lease.
    async fn linking(
        &self,
        ctrl: &mut mpsc::UnboundedReceiver<Control>,
        mut skip_check: bool,
    ) -> Option<()> {
        enum AttemptExit {
            Shutdown,
            LeaseEnded,
            RestartFresh,
            Done(crate::error::Result<()>),
        }

        let mut fault: u32 = 0;
        let mut expired: u32 = 0;
        let mut watch_deadline: Option<Instant> = None;
        let mut pairing_requested = false;
        let mut saw_qr = false;
        let mut waiters: Vec<oneshot::Sender<Result<String, String>>> = Vec::new();

        // Startup registration check (skipped right after an explicit unlink).
        if !std::mem::take(&mut skip_check) {
            loop {
                if self.rt.shutdown.is_cancelled() {
                    return None;
                }
                match self.transport.is_registered().await {
                    Ok(true) => return Some(()),
                    Ok(false) => {
                        self.publish(SignalEvent::NotLinked).await;
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "signal registration check failed");
                        self.sleep_startup_check(ctrl, backoff_delay(fault)).await?;
                        fault = fault.saturating_add(1);
                    }
                }
            }
            fault = 0;
        }

        loop {
            if self.rt.shutdown.is_cancelled() {
                return None;
            }

            if !pairing_requested {
                tokio::select! {
                    () = self.rt.shutdown.cancelled() => return None,
                    c = ctrl.recv() => match c {
                        Some(Control::Link(reply)) => {
                            if matches!(self.transport.is_registered().await, Ok(true)) {
                                let msg = self.already_linked().await;
                                let _ = reply.send(Err(msg));
                                return Some(());
                            }
                            watch_deadline = Some(Instant::now() + self.link_watch_ttl);
                            waiters.push(reply);
                            pairing_requested = true;
                            saw_qr = false;
                            expired = 0;
                            fault = 0;
                        }
                        Some(Control::LinkWatch { watching, reply }) => {
                            watch_deadline =
                                watching.then(|| Instant::now() + self.link_watch_ttl);
                            let _ = reply.send(Ok(()));
                        }
                        Some(Control::Unlink(reply)) => {
                            let _ = reply.send(Err("not linked".into()));
                        }
                        None => return None,
                    },
                }
                continue;
            }

            if !watch_deadline.is_some_and(|d| d > Instant::now()) {
                watch_deadline = None;
                self.lock().active_qr = None;
                for w in waiters.drain(..) {
                    let _ = w.send(Err("pairing lease expired".into()));
                }
                self.publish(if saw_qr {
                    SignalEvent::LinkExpired
                } else {
                    SignalEvent::NotLinked
                })
                .await;
                pairing_requested = false;
                continue;
            }

            tracing::info!("signal new pairing session started");
            let attempt = match self.transport.link_device(&self.device_name).await {
                Ok(attempt) => attempt,
                Err(e) => {
                    tracing::warn!(error = %e, "signal provisioning could not start");
                    for w in waiters.drain(..) {
                        let _ = w.send(Err(format!("provisioning failed to start: {e}")));
                    }
                    if !watch_deadline.is_some_and(|d| d > Instant::now()) {
                        watch_deadline = None;
                        self.publish(if saw_qr {
                            SignalEvent::LinkExpired
                        } else {
                            SignalEvent::NotLinked
                        })
                        .await;
                        pairing_requested = false;
                        continue;
                    }
                    let delay = backoff_delay(fault);
                    fault = fault.saturating_add(1);
                    match self
                        .sleep_linking(ctrl, delay, &mut watch_deadline, &mut waiters)
                        .await
                    {
                        PauseOutcome::Ready => continue,
                        PauseOutcome::LeaseEnded => {
                            watch_deadline = None;
                            self.lock().active_qr = None;
                            for w in waiters.drain(..) {
                                let _ = w.send(Err("pairing lease expired".into()));
                            }
                            self.publish(if saw_qr {
                                SignalEvent::LinkExpired
                            } else {
                                SignalEvent::NotLinked
                            })
                            .await;
                            pairing_requested = false;
                            continue;
                        }
                        PauseOutcome::Shutdown => return None,
                    }
                }
            };
            fault = 0;
            saw_qr = true;
            let url = attempt.url.0;
            let expires_at = Instant::now() + LINK_URL_TTL;
            let expires_at_ms = now_ms() + u64::try_from(LINK_URL_TTL.as_millis()).unwrap_or(0);
            tracing::warn!(%url, "signal provisioning required (scan from Signal → Settings → Linked devices)");
            self.lock().active_qr = Some(ActiveQr {
                url: url.clone(),
                expires_at,
                expires_at_ms,
            });
            self.publish(SignalEvent::LinkUrl {
                url: url.clone(),
                expires_at_ms,
            })
            .await;
            for w in waiters.drain(..) {
                let _ = w.send(Ok(url.clone()));
            }

            let mut done = attempt.done;
            let lease_sleep = tokio::time::sleep_until(
                watch_deadline.unwrap_or_else(|| Instant::now() + self.link_watch_ttl),
            );
            tokio::pin!(lease_sleep);

            let exit = loop {
                tokio::select! {
                    () = self.rt.shutdown.cancelled() => break AttemptExit::Shutdown,
                    () = &mut lease_sleep, if watch_deadline.is_some() => {
                        tracing::info!("signal provisioning lease lapsed; cancelling");
                        watch_deadline = None;
                        break AttemptExit::LeaseEnded;
                    }
                    result = &mut done => break AttemptExit::Done(result),
                    c = ctrl.recv() => match c {
                        Some(Control::Link(reply)) => {
                            let new_dl = Instant::now() + self.link_watch_ttl;
                            watch_deadline = Some(new_dl);
                            lease_sleep.as_mut().reset(new_dl);
                            let active = self.lock().active_qr.clone();
                            match active {
                                Some(qr) if qr.is_live() => {
                                    let _ = reply.send(Ok(qr.url));
                                }
                                _ => {
                                    self.lock().active_qr = None;
                                    waiters.push(reply);
                                    break AttemptExit::RestartFresh;
                                }
                            }
                        }
                        Some(Control::LinkWatch { watching, reply }) => {
                            if watching {
                                let new_dl = Instant::now() + self.link_watch_ttl;
                                watch_deadline = Some(new_dl);
                                lease_sleep.as_mut().reset(new_dl);
                                let _ = reply.send(Ok(()));
                            } else {
                                tracing::info!("signal provisioning watcher released; cancelling");
                                watch_deadline = None;
                                let _ = reply.send(Ok(()));
                                break AttemptExit::LeaseEnded;
                            }
                        }
                        Some(Control::Unlink(reply)) => {
                            let _ = reply.send(Err("not linked".into()));
                        }
                        None => break AttemptExit::Shutdown,
                    },
                }
            };

            drop(done);
            self.lock().active_qr = None;
            match exit {
                AttemptExit::Shutdown => {
                    let _ = self.transport.cancel_link().await;
                    return None;
                }
                AttemptExit::LeaseEnded => {
                    let _ = self.transport.cancel_link().await;
                    for w in waiters.drain(..) {
                        let _ = w.send(Err("pairing lease expired".into()));
                    }
                    self.publish(SignalEvent::LinkExpired).await;
                    pairing_requested = false;
                }
                AttemptExit::RestartFresh => {
                    let _ = self.transport.cancel_link().await;
                    expired = 0;
                    fault = 0;
                }
                AttemptExit::Done(Ok(())) => {
                    let number = self.account_number().await.unwrap_or_default();
                    tracing::info!(%number, "signal device linked");
                    self.publish(SignalEvent::Linked { number }).await;
                    return Some(());
                }
                AttemptExit::Done(Err(e)) => {
                    if watch_deadline.is_some_and(|d| d > Instant::now()) {
                        expired = expired.saturating_add(1);
                        tracing::info!(
                            error = %e,
                            attempts = expired,
                            "signal provisioning URL expired unscanned while watched; rotating"
                        );
                        let pause = if expired >= MAX_FAST_LINK_ATTEMPTS {
                            LINK_SLOW_PAUSE
                        } else {
                            LINK_CHAIN_PAUSE
                        };
                        match self
                            .sleep_linking(ctrl, pause, &mut watch_deadline, &mut waiters)
                            .await
                        {
                            PauseOutcome::Ready => {}
                            PauseOutcome::LeaseEnded => {
                                watch_deadline = None;
                                for w in waiters.drain(..) {
                                    let _ = w.send(Err("pairing lease expired".into()));
                                }
                                self.publish(SignalEvent::LinkExpired).await;
                                pairing_requested = false;
                            }
                            PauseOutcome::Shutdown => return None,
                        }
                    } else {
                        tracing::info!(
                            error = %e,
                            "signal provisioning URL expired without watcher lease"
                        );
                        watch_deadline = None;
                        self.publish(SignalEvent::LinkExpired).await;
                        pairing_requested = false;
                    }
                }
            }
        }
    }

    async fn sleep_startup_check(
        &self,
        ctrl: &mut mpsc::UnboundedReceiver<Control>,
        delay: Duration,
    ) -> Option<()> {
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = self.rt.shutdown.cancelled() => return None,
                () = &mut sleep => return Some(()),
                c = ctrl.recv() => match c {
                    Some(Control::Link(reply)) => {
                        let _ = reply.send(Err("signal store check in progress; retry shortly".into()));
                    }
                    Some(Control::LinkWatch { reply, .. }) => {
                        let _ = reply.send(Ok(()));
                    }
                    Some(Control::Unlink(reply)) => {
                        let _ = reply.send(Err("not linked".into()));
                    }
                    None => return None,
                },
            }
        }
    }

    /// Sleeps between expired provisioning cycles while a watcher lease is
    /// active. A `Link` request cuts the pause short; lease release/lapse ends
    /// pairing.
    async fn sleep_linking(
        &self,
        ctrl: &mut mpsc::UnboundedReceiver<Control>,
        delay: Duration,
        watch_deadline: &mut Option<Instant>,
        waiters: &mut Vec<oneshot::Sender<Result<String, String>>>,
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
                        waiters.push(reply);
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

    /// Connected phase: pumps `incoming()` into the envelope worker,
    /// reconnecting with backoff. Returns `Some(force_relink)` when the
    /// registration is gone (`true` after an explicit unlink), `None` on
    /// shutdown.
    async fn connected(
        &self,
        ctrl: &mut mpsc::UnboundedReceiver<Control>,
        env_tx: &mpsc::UnboundedSender<SignalEnvelope>,
    ) -> Option<bool> {
        let mut attempt: u32 = 0;
        loop {
            let mut stream = self.transport.incoming();
            self.publish(SignalEvent::Connected).await;
            let connected_at = Instant::now();
            let unlink = loop {
                tokio::select! {
                    () = self.rt.shutdown.cancelled() => return None,
                    env = stream.next() => match env {
                        Some(env) => {
                            attempt = 0;
                            if env_tx.send(env).is_err() {
                                return None;
                            }
                        }
                        None => break None,
                    },
                    c = ctrl.recv() => match c {
                        Some(Control::Link(reply)) => { let _ = reply.send(Err(self.already_linked().await)); }
                        Some(Control::LinkWatch { reply, .. }) => { let _ = reply.send(Ok(())); }
                        Some(Control::Unlink(reply)) => break Some(reply),
                        None => return None,
                    },
                }
            };
            drop(stream);
            if let Some(reply) = unlink {
                self.unlink().await;
                let _ = reply.send(Ok(()));
                return Some(true);
            }
            if matches!(self.transport.is_registered().await, Ok(false)) {
                tracing::warn!(
                    "signal account no longer registered; wiping store and returning to idle"
                );
                self.unlink().await;
                return Some(true);
            }
            if connected_at.elapsed() >= STABLE_CONNECTION {
                attempt = 0;
            }
            let delay = backoff_delay(attempt);
            attempt = attempt.saturating_add(1);
            if attempt == 1 {
                tracing::info!(
                    delay_s = delay.as_secs(),
                    "signal stream ended; reconnecting"
                );
            } else {
                tracing::warn!(
                    delay_s = delay.as_secs(),
                    attempt,
                    "signal stream disconnected; reconnecting"
                );
                self.publish(SignalEvent::Disconnected {
                    retry_in_secs: delay.as_secs(),
                })
                .await;
            }
            let sleep = tokio::time::sleep(delay);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    () = self.rt.shutdown.cancelled() => return None,
                    () = &mut sleep => break,
                    c = ctrl.recv() => match c {
                        Some(Control::Link(reply)) => { let _ = reply.send(Err(self.already_linked().await)); }
                        Some(Control::LinkWatch { reply, .. }) => { let _ = reply.send(Ok(())); }
                        Some(Control::Unlink(reply)) => {
                            self.unlink().await;
                            let _ = reply.send(Ok(()));
                            return Some(true);
                        }
                        None => return None,
                    },
                }
            }
        }
    }

    /// Drops the transport registration, deletes the presage store files,
    /// and publishes `Unlinked` (09 §11.4).
    async fn unlink(&self) {
        if let Err(e) = self.transport.unlink().await {
            tracing::warn!(error = %e, "signal transport unlink failed");
        }
        if let Err(e) = crate::delete_store(&self.rt.data_dir) {
            tracing::warn!(error = %e, "failed to delete presage store");
        }
        self.lock().active_qr = None;
        tracing::info!("signal device unlinked; idle until Link");
        self.publish(SignalEvent::Unlinked).await;
    }

    // -- trust -----------------------------------------------------------

    pub(crate) fn is_owner(&self, number: &str) -> bool {
        let owner = self.owner.read().unwrap_or_else(PoisonError::into_inner);
        !owner.is_empty() && normalize_number(number) == *owner
    }

    /// 210 §7.2: a session bound to a thread whose number is not the owner's (or
    /// while no owner is set) may not run a human-only tool; tells the tool
    /// registry (never lifted while the engine runs), as Slack and Telegram do.
    fn note_thread(&self, session: SessionId, number: &str) {
        if !self.is_owner(number) {
            tools::mark_non_owner_thread(session, true);
        }
    }

    pub(crate) fn is_allowed(&self, number: &str) -> bool {
        if self.is_owner(number) {
            return true;
        }
        let number = normalize_number(number);
        !number.is_empty() && self.lock().allowed.contains(&number)
    }

    /// Rewrites a sealed-sender (ACI only) sender to its configured number
    /// via the [`AciDirectory`] (09 §5.2). Allowed senders come back
    /// normalised.
    pub(crate) async fn resolve_sender(&self, mut sender: Recipient) -> Recipient {
        if self.is_allowed(&sender.number) {
            sender.number = normalize_number(&sender.number);
            if let Some(aci) = sender.uuid {
                self.lock().aci.by_aci.insert(aci, sender.number.clone());
            }
            return sender;
        }
        let Some(aci) = sender.uuid else {
            return sender;
        };
        if let Some(n) = self.lock().aci.by_aci.get(&aci).cloned() {
            sender.number = n;
            return sender;
        }
        let owner = self.owner();
        let candidates: Vec<String> = {
            let s = self.lock();
            std::iter::once(&owner)
                .chain(s.allowed.iter())
                .filter(|n| !n.is_empty())
                .filter(|n| !s.aci.by_aci.values().any(|v| v == *n))
                .filter(|n| {
                    s.aci
                        .failed_at
                        .get(*n)
                        .is_none_or(|at| at.elapsed() >= ACI_RESOLVE_COOLDOWN)
                })
                .cloned()
                .collect()
        };
        for number in candidates {
            match self.transport.resolve_uuid(&number).await {
                Ok(Some(uuid)) => {
                    tracing::info!(%number, %uuid, "resolved allowed signal number to ACI");
                    let mut s = self.lock();
                    s.aci.failed_at.remove(&number);
                    s.aci.by_aci.insert(uuid, number);
                }
                Ok(None) => {
                    tracing::info!(%number, "signal number has no known ACI; save it as a contact on the primary phone");
                    self.lock().aci.failed_at.insert(number, Instant::now());
                }
                Err(e) => {
                    tracing::debug!(%number, error = %e, "signal ACI resolution failed");
                    self.lock().aci.failed_at.insert(number, Instant::now());
                }
            }
        }
        if let Some(n) = self.lock().aci.by_aci.get(&aci).cloned() {
            sender.number = n;
        }
        sender
    }

    // -- sends -----------------------------------------------------------

    /// `send_text` with [`SEND_RETRIES`]; the sent timestamp on success.
    async fn send_text(&self, to: &Recipient, text: &str) -> Option<u64> {
        for attempt in 0..=SEND_RETRIES {
            match self.transport.send_text(to, text).await {
                Ok(ts) => return Some(ts),
                Err(e) => {
                    tracing::warn!(to = %to.number, attempt, error = %e, "signal send failed");
                    if attempt < SEND_RETRIES {
                        tokio::time::sleep(RETRY_DELAY).await;
                    }
                }
            }
        }
        None
    }

    /// `send_attachment` with [`SEND_RETRIES`]; `true` on success (24 §6).
    pub(crate) async fn send_attachment(
        &self,
        to: &Recipient,
        bytes: &[u8],
        mime: &str,
        file_name: Option<&str>,
        caption: Option<&str>,
    ) -> bool {
        for attempt in 0..=SEND_RETRIES {
            match self
                .transport
                .send_attachment(to, bytes, mime, file_name, caption)
                .await
            {
                Ok(()) => return true,
                Err(e) => {
                    tracing::warn!(to = %to.number, attempt, error = %e, "signal attachment send failed");
                    if attempt < SEND_RETRIES {
                        tokio::time::sleep(RETRY_DELAY).await;
                    }
                }
            }
        }
        false
    }

    /// Chunks and sends plain text; the last chunk's timestamp.
    pub(crate) async fn send_chunks(&self, to: &Recipient, plain: &str) -> Option<u64> {
        let mut last = None;
        for chunk in text::chunk_text(plain, text::MAX_CHUNK_CHARS) {
            last = self.send_text(to, &chunk).await;
        }
        last
    }

    async fn react(&self, to: &Recipient, emoji: &str, author: &Recipient, ts: u64) {
        if let Err(e) = self.transport.send_reaction(to, emoji, author, ts).await {
            tracing::debug!(error = %e, emoji, "failed to send reaction");
        }
    }

    async fn typing(&self, to: &Recipient, active: bool) {
        if let Err(e) = self.transport.send_typing(to, active).await {
            tracing::debug!(error = %e, "failed to send typing indicator");
        }
    }

    // -- inbound (09 §7) -------------------------------------------------

    async fn handle_envelope(&self, env: SignalEnvelope) {
        let sender = self.resolve_sender(env.sender).await;
        if !self.is_allowed(&sender.number) {
            tracing::warn!(
                sender = %if sender.number.is_empty() { "unknown" } else { sender.number.as_str() },
                aci = ?sender.uuid,
                "dropping signal message from a number not in the allowlist"
            );
            return;
        }
        // 67 decision 22: every engine stays linked and listening; only the
        // lease holder answers. Outbound (`UserSink::deliver`) is not gated: a
        // session running here that calls `message_user` still reaches the user.
        if !self.lock().lease.holding {
            tracing::debug!(sender = %sender.number, ts = env.timestamp, "not the hub; recorded, silent");
            return;
        }
        // 67 §4.7 answered markers: the first hub to mark it answers. Tasks
        // down (`None` / `Err`) must not mute Signal, so only `Ok(false)` stops.
        if let Some(tasks) = tasks::actor()
            && let Ok(false) = tasks
                .ask(tasks::MarkAnswered {
                    sender: sender.number.clone(),
                    timestamp: env.timestamp,
                })
                .await
        {
            tracing::debug!(sender = %sender.number, ts = env.timestamp, "already answered by another hub");
            return;
        }
        if let Err(e) = self.transport.send_receipt(&sender, env.timestamp).await {
            tracing::debug!(error = %e, "failed to send read receipt");
        }
        if let Some(reaction) = env.reaction {
            if reaction.remove {
                return;
            }
            // 210 §7.2: a human-only card takes only the owner's answer.
            let hit = self
                .approvals
                .lock()
                .await
                .by_reaction(&sender.number, reaction.target_timestamp)
                .map(|e| (e.id, e.human_only));
            let Some(decision) = approvals::decision_for_emoji(&reaction.emoji) else {
                return;
            };
            match hit {
                Some((_, true)) if !self.is_owner(&sender.number) => {
                    self.send_chunks(&sender, "only the owner can answer this")
                        .await;
                }
                Some((id, _)) => {
                    if let Err(e) = self.port.resolve(id, decision).await {
                        tracing::warn!(error = %e, "approval resolve by reaction failed");
                    }
                }
                None => {}
            }
            return;
        }
        let body = env.text.as_deref().map(str::trim).unwrap_or_default();
        if !body.is_empty()
            && !body.starts_with('/')
            && let Some(reply) = self.ask_reply(&sender.number, body).await
        {
            self.send_chunks(&sender, &reply).await;
            return;
        }
        // 248 §5.4: "brief me" and numbered replies to the owner's running briefing.
        if self
            .brief_intercept(&sender, body, &env.attachments, env.timestamp)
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
        // 67 §10: `<agent>: …` (or a thread already bound to one) goes to that
        // agent's task; `theuth …` (or nothing) is today's path.
        let (addressee, body) = self.addressee(&sender.number, body).await;
        let mut lines: Vec<String> = Vec::new();
        if let Some(quoted) = env
            .quote_text
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            lines.push(format!("(replying to: \"{quoted}\")"));
        }
        if !body.is_empty() {
            lines.push(body.to_owned());
        }
        let (attachment_lines, files, voice) =
            self.save_attachments(env.timestamp, &env.attachments).await;
        lines.extend(attachment_lines);
        if lines.is_empty() {
            return;
        }
        let input = lines.join("\n");
        self.react(&sender, "👀", &sender, env.timestamp).await;
        if let Addressee::Agent(who) = addressee {
            // The desk answers through the outbound path (its session is the
            // thread's); image paths ride in the attachment lines.
            self.tell_agent(&sender, env.timestamp, who, input).await;
            return;
        }
        let (session, in_flight) = {
            let s = self.lock();
            let session = s.threads.get(&sender.number);
            let in_flight = session.is_some_and(|id| s.turns.get(&id).is_some_and(|t| t.in_flight));
            (session, in_flight)
        };
        // Mid-turn text queues behind the running tool batch; the phone hears
        // `queued` now and the ✅ when the turn that took it finishes.
        // A new thread root is `owner` only when the owner opened it; every
        // other allowed contact gets the isolated default (50 §2.3).
        // 172: the row's typed origin (Signal is DM-only); the text is unchanged.
        let origin = ChannelOrigin {
            via: ChannelVia::Signal,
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
                // The entry outlives this call: `TurnStarted` picks it up, and a
                // steer updates the running turn in place (last input wins).
                let turn = s.turns.entry(id).or_default();
                turn.voice = voice;
                turn.marks.push((sender.clone(), env.timestamp));
            }
            Err(e) => {
                tracing::warn!(error = %e, "agent ask failed");
                self.send_chunks(&sender, &format!("⚠️ {e}")).await;
                self.react(&sender, "❌", &sender, env.timestamp).await;
            }
        }
    }

    /// Who `body` is for (67 §10): the named agent, the agent the thread is
    /// already bound to, or theuth. `theuth: …` rebinds the thread to theuth.
    /// Returns the text minus the address. Roster down → everything is theuth's.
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
        // A bound agent no longer routable (paused, gone) keeps its title and
        // task; its desk is whatever the thread still has.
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

    /// `text` to `name`'s task: the first message files it (the `assigned`
    /// wake carries the brief), later ones are mentions. Then the thread is
    /// bound to the agent and its desk; the desk's next turn closes the 👀.
    async fn tell_agent(&self, sender: &Recipient, ts: u64, who: Named, text: String) {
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
                    s.turns
                        .entry(desk)
                        .or_default()
                        .marks
                        .push((sender.clone(), ts));
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, agent = %name, "task for the agent failed");
                self.send_chunks(sender, &format!("⚠️ {e}")).await;
                self.react(sender, "❌", sender, ts).await;
            }
        }
    }

    /// `body` as the answer to `number`'s open question, if one is waiting:
    /// the next question, the outcome of sending the answers, or a hint.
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

    /// Acts on a slash-command outcome (09 §9).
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
            Reply::Allow(n) => match ask_signal(crate::Allow(n.clone())).await {
                Ok(()) => format!("{n} allowed"),
                Err(e) => e,
            },
            Reply::RemoveAllowed(n) => match ask_signal(crate::RemoveAllowed(n.clone())).await {
                Ok(()) => format!("{n} removed"),
                Err(e) => e,
            },
            Reply::Unlink => match ask_signal(crate::Unlink).await {
                // Not registered any more: nothing to send.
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

    /// Writes attachments to `<data_dir>/signal/inbox/<ts>-<n>.<ext>` and
    /// returns one `[attachment: …]` line each (09 §7.4) plus the paths of
    /// the `image/*` ones and PDFs up to 32 MB, which ride along as model
    /// input (17 §5, 20 §2.5), plus whether the message was a voice note:
    /// audio is transcribed into a `[voice note, N s] …` line (45 §4.5.1).
    async fn save_attachments(
        &self,
        ts: u64,
        attachments: &[IncomingAttachment],
    ) -> (Vec<String>, Vec<PathBuf>, bool) {
        let mut lines = Vec::with_capacity(attachments.len());
        let mut images = Vec::new();
        let mut voice = false;
        if attachments.is_empty() {
            return (lines, images, voice);
        }
        let dir = self.rt.data_dir.join("signal").join("inbox");
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            tracing::warn!(error = %e, "failed to create signal inbox dir");
            return (lines, images, voice);
        }
        for (n, a) in attachments.iter().enumerate() {
            let mime = effective_mime(&a.mime, &a.bytes);
            let path = dir.join(format!("{ts}-{n}.{}", extension_for(&mime)));
            if let Err(e) = tokio::fs::write(&path, &a.bytes).await {
                tracing::warn!(error = %e, path = %path.display(), "failed to save attachment");
                continue;
            }
            let mut detail = format!("{mime}, {}", platform::fmt::bytes(a.bytes.len() as u64));
            if a.voice_note {
                detail.push_str(", voice note");
                if let Some(ms) = a.duration_ms {
                    detail.push_str(&format!(", {} s", ms.div_ceil(1000)));
                }
            }
            let mut suffix = "";
            if a.voice_note || mime.starts_with("audio/") {
                // 248 §5.4: the briefing intercept may have transcribed it already.
                let kept = if n == 0 {
                    self.lock().heard.remove(&ts)
                } else {
                    None
                };
                let heard = match kept {
                    Some(r) => r,
                    None => self.speech.transcribe(&path).await,
                };
                match heard {
                    Ok(t) if !t.text.trim().is_empty() => {
                        voice = true;
                        lines.push(voice::note_text(&t.text, t.duration_ms));
                        continue;
                    }
                    Ok(t) => {
                        voice = true;
                        lines.push(format!(
                            "[voice note, {} s] (nothing recognized)",
                            t.duration_ms.div_ceil(1000).max(1)
                        ));
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, path = %path.display(), "voice note not transcribed");
                        suffix = " (transcription unavailable)";
                    }
                }
            }
            lines.push(format!(
                "[attachment: {} ({detail})]{suffix}",
                path.display()
            ));
            if mime.starts_with("image/")
                || (mime == "application/pdf" && a.bytes.len() <= 32 * 1024 * 1024)
            {
                images.push(path);
            }
        }
        (lines, images, voice)
    }

    // -- outbound (09 §8, §10) -------------------------------------------

    async fn handle_event(self: &Arc<Self>, ev: Event) {
        match ev {
            Event::Agent(ev) => self.handle_agent(ev).await,
            Event::Requested(req) => {
                let to = self.lock().threads.recipient_for(req.session);
                let Some(to) = to else { return };
                let code = self.approvals.lock().await.insert(&req, &to.number);
                if let Some(ts) = self
                    .send_chunks(&to, &approvals::message(&req, &code))
                    .await
                {
                    self.approvals.lock().await.mark_sent(&code, ts);
                }
            }
            Event::Resolved(res) => {
                let Some(entry) = self.approvals.lock().await.resolve(&res) else {
                    return;
                };
                let to = self.lock().threads.recipient(&entry.number);
                if let (Some(ts), Some(emoji)) = (entry.sent_ts, approvals::reaction_for(&res)) {
                    match self.transport.account().await {
                        Ok(Some(me)) => self.react(&to, emoji, &me, ts).await,
                        _ => tracing::debug!("own account unknown; skipping approval reaction"),
                    }
                }
                if res.dismissed {
                    // 207: left to the agent, said in words, not as a deny.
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
            // 126 §10: the double's line follows the card it is about, as its own text
            // (Signal messages are not edited); only for the card on the phone now.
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
                    let now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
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
            // 35 §8: the session's number, else the nearest bound ancestor's. An
            // app (46 §8.2) is its `.openui` source, captioned with where it runs.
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
                        chat_common::model3d::PictureTarget::SIGNAL,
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
                if a.kind == artifact::Kind::WebArchive {
                    if let Some((thumb_bytes, caption)) =
                        artifact::snapshot::webarchive_channel_picture(&a).await
                    {
                        if let Some(bytes) = thumb_bytes {
                            let name = format!("{}.jpg", a.id);
                            let _ = self
                                .send_attachment(
                                    &to,
                                    &bytes,
                                    "image/jpeg",
                                    Some(&name),
                                    Some(&caption),
                                )
                                .await;
                        } else {
                            let _ = self.send_text(&to, &caption).await;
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
                let caption = caption.as_deref();
                if !self
                    .send_attachment(&to, &bytes, &a.mime, Some(&a.name), caption)
                    .await
                {
                    tracing::warn!(name = %a.name, to = %to.number, "artifact send failed");
                }
            }
            // 37 §7: the model asked the user for a secret; tell the owner where
            // to enter it (never here — the value would sit in Signal's history).
            // 221 §9.4: likewise an external store's request, an unlock card,
            // and a `secret_show` notice.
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
                    tracing::info!(holding, holder = ?lease.holder, reason = %lease.reason, "signal: hub duties follow the lease");
                }
                if gained == Some(true) {
                    self.share_notice().await;
                }
            }
            Event::Share(s) => {
                self.lock().sharing.apply(s);
                self.share_notice().await;
            }
            Event::ShareSeed(list) => {
                self.lock().sharing.seed(list);
                self.share_notice().await;
            }
        }
    }

    /// 210 §7.4 item 9: the owner hears the transitions: the list when the first share goes
    /// live, [`sharing::STOPPED_TEXT`] when none is left. The hub sends them (every engine
    /// sees every record). Signal cannot pin, and its edits are unreliable on linked devices,
    /// so there is no message kept in place; `/share` lists on demand.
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
            tracing::warn!("signal: live-share notice not sent; retried on the next change");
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
                    // Re-said each turn: the registry keeps the mark in memory only.
                    self.note_thread(session, &to.number);
                    let turn = s.turns.entry(session).or_default();
                    turn.in_flight = true;
                    if let Some(h) = turn.typing.take() {
                        h.abort();
                    }
                    to
                };
                self.typing(&to, true).await;
                let transport = Arc::clone(&self.transport);
                let typing = tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(TYPING_REFRESH_INTERVAL).await;
                        if let Err(e) = transport.send_typing(&to, true).await {
                            tracing::debug!(error = %e, "failed to refresh typing indicator");
                        }
                    }
                })
                .abort_handle();
                self.lock().turns.entry(session).or_default().typing = Some(typing);
            }
            AgentEvent::TextDelta { session, text, .. } => {
                let mut s = self.lock();
                if s.threads.is_bound(session) {
                    let t = &mut s.turns.entry(session).or_default().text;
                    let text = surface::cell_link::run_links(t, &text, &session.to_string()); // 171:A1
                    t.push_str(&text);
                }
            }
            // 45 §0.3: the prose before a tool batch is a block of its own, for
            // every turn, spoken or typed. The typing indicator keeps running.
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
                for (author, ts) in &marks {
                    self.react(&to, emoji, author, *ts).await;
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
                for (author, ts) in &marks {
                    self.react(&to, "❌", author, *ts).await;
                }
            }
            // 125 §9: a concern or blocker is one plain line after what is
            // buffered so far; nits post nothing.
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
            // "What's next?" chips are the desktop's; channel turns get none.
            AgentEvent::Suggestions { .. } => {}
            _ => {}
        }
    }

    /// One prose block out (45 §4.5.3–4): the buffered markdown as text now
    /// and, on a voice turn, as a voice message once synthesized — after the
    /// previous block's clip, never before it.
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
            // 67 §10: an agent's thread hears `"<Title> — "` once per turn.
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
        // 164 D9: pictures drawn by a connected client go out as PNGs in
        // place; the rest is the D7 text. `markdown_to_plain` keeps the ```
        // lines, so a fallback box arrives monospace-readable.
        let mut prefix = prefix;
        for piece in snapshot::paint(&self.rt, &md, snapshot::PHONE_WIDTH, self.pictures).await {
            match piece {
                snapshot::Piece::Text(t) => {
                    let plain = text::markdown_to_plain(&t);
                    if plain.trim().is_empty() {
                        continue;
                    }
                    match prefix.take() {
                        Some(p) => self.send_chunks(to, &(p + &plain)).await,
                        None => self.send_chunks(to, &plain).await,
                    };
                }
                snapshot::Piece::Picture(p) => {
                    // A picture-first turn carries the 67 §10 prefix in its caption.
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
                        tracing::warn!(to = %to.number, name = %p.name, "picture send failed");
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
        // ponytail: the chain ends with the turn; a clip still uploading when the
        // next turn's first block is ready may land after it. Park the tail on
        // the session if that is ever heard.
        turn.clip_tail = Some(tokio::spawn(async move {
            // Synthesis starts at once; only the send waits for the previous clip.
            let clip = tts
                .ask(voice::Synthesize { text: spoken })
                .await
                .map_err(|e| e.to_string());
            if let Some(p) = prev {
                let _ = p.await;
            }
            match clip {
                Ok(Some(c)) => {
                    if !chan
                        .send_attachment(&to, &c.bytes, c.mime, None, None)
                        .await
                    {
                        tracing::warn!(to = %to.number, "voice clip send failed");
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "voice clip synthesis failed"),
            }
        }));
    }
}

/// What a voice turn's clip reads (164 D9): the block without its picture
/// fences and without 171's "Run in theuth" links; `None` when nothing is left to say.
fn clip_text(md: &str) -> Option<String> {
    let spoken = surface::strip_pictures(md);
    let spoken = surface::cell_link::strip_run_links(&spoken); // 171:A1
    (!spoken.trim().is_empty()).then(|| spoken.into_owned())
}

/// Asks the `"signal"` actor so `lib.rs` keeps config persistence in one place.
async fn ask_signal<M>(m: M) -> Result<(), String>
where
    M: Send + 'static,
    crate::Signal: Message<M, Reply = Result<(), String>>,
{
    let actor = ActorRef::<crate::Signal>::lookup(SIGNAL_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| "signal actor is not running".to_string())?;
    actor.ask(m).await.map_err(|e| e.to_string())
}

/// The declared MIME unless it is generic, then the magic-byte guess.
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

/// Where an inbound message goes (67 §10).
enum Addressee {
    Theuth,
    Agent(Named),
}

/// The roster agent addressed: `desk` and `title` from the roster, `task`
/// from the thread when it is already bound to this agent.
struct Named {
    name: String,
    title: String,
    desk: Option<SessionId>,
    task: Option<String>,
}

/// A task title from a brief: its first line, at most 80 chars (char-safe).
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
    use crate::mock::{MockTransport, SentItem};
    use crate::transport::IncomingReaction;

    const OWNER: &str = "+15550001111";
    const FRIEND: &str = "+15550002222";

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
        /// 172: the origin of every `SendInput`/`Steer`, in call order.
        origins: Mutex<Vec<ChannelOrigin>>,
        /// child → parent, for `ancestors`.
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

    /// 172: the origin Signal sets; `from` names an allowed contact.
    fn signal(from: Option<&str>) -> ChannelOrigin {
        ChannelOrigin {
            via: ChannelVia::Signal,
            chat: ChannelChat::Dm,
            from: from.map(str::to_owned),
            title: None,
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
        events: Arc<Mutex<Vec<SignalEvent>>>,
    }

    impl Message<SignalEvent> for Recorder {
        type Reply = ();
        async fn handle(&mut self, m: SignalEvent, _: &mut Context<Self, ()>) {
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
        events: Arc<Mutex<Vec<SignalEvent>>>,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        fn events(&self) -> Vec<SignalEvent> {
            self.events.lock().unwrap().clone()
        }

        fn disconnects(&self) -> Vec<u64> {
            self.events()
                .into_iter()
                .filter_map(|e| match e {
                    SignalEvent::Disconnected { retry_in_secs } => Some(retry_in_secs),
                    _ => None,
                })
                .collect()
        }

        /// Spawns the supervisor on this fixture's runtime.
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

        fn link_urls(&self) -> usize {
            self.events()
                .iter()
                .filter(|e| matches!(e, SignalEvent::LinkUrl { .. }))
                .count()
        }

        /// Polls (advancing paused time) until `pred` holds.
        async fn until(&self, mut pred: impl FnMut(&Self) -> bool) {
            tokio::time::timeout(Duration::from_secs(3600), async {
                while !pred(self) {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            })
            .await
            .expect("condition not reached");
        }
    }

    fn cfg() -> SignalConfig {
        SignalConfig {
            owner: OWNER.into(),
            allowed: vec![FRIEND.into()],
            ..SignalConfig::default()
        }
    }

    /// An unstarted channel (call `start` for the supervisor tests).
    async fn fixture() -> Fixture {
        fixture_with(cfg()).await
    }

    async fn fixture_with(cfg: SignalConfig) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let events = Arc::new(Mutex::new(Vec::new()));
        let rec = Recorder::spawn_with_mailbox(
            Recorder {
                events: Arc::clone(&events),
            },
            runtime::subscriber_mailbox(),
        );
        rt.subscribe::<Recorder, SignalEvent>(&rec).await;
        let transport = MockTransport::new();
        transport.set_account(Some(Recipient::new("+15559990000")));
        let stub = Arc::new(Stub {
            session: SessionId::new(),
            calls: Mutex::new(Vec::new()),
            origins: Mutex::new(Vec::new()),
            parents: Mutex::new(HashMap::new()),
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let brief = Arc::new(briefing::clauses::fake::FakeBriefer::demo());
        let speech = Arc::new(crate::brief::tests::FakeSpeech::default());
        let mut chan = Channel::new(
            Arc::new(transport.clone()),
            cfg,
            rt,
            Arc::clone(&stub) as Arc<dyn Port>,
            tx,
        );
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

    /// A client that draws every requested fence as `png` (164 D3), counting requests.
    #[derive(Actor)]
    struct FakeRenderer {
        png: Vec<u8>,
        hits: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Message<snapshot::FenceSnapshotRequested> for FakeRenderer {
        type Reply = ();
        async fn handle(&mut self, m: snapshot::FenceSnapshotRequested, _: &mut Context<Self, ()>) {
            self.hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            snapshot::answer(
                m.id,
                snapshot::FenceSnapshotAnswer::done(
                    &self.png,
                    1120,
                    600,
                    artifact::preview::Client::Desktop,
                ),
            );
        }
    }

    /// Installs the live feed and a renderer on `f`'s bus; returns its request counter.
    async fn fake_renderer(f: &Fixture, png: &[u8]) -> Arc<std::sync::atomic::AtomicUsize> {
        artifact::preview::watch_feed(Arc::new(|| 1));
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let actor = FakeRenderer::spawn_with_mailbox(
            FakeRenderer {
                png: png.to_vec(),
                hits: Arc::clone(&hits),
            },
            runtime::subscriber_mailbox(),
        );
        f.chan
            .rt
            .subscribe::<FakeRenderer, snapshot::FenceSnapshotRequested>(&actor)
            .await;
        hits
    }

    /// A PNG the snapshot engine accepts: signature + IHDR.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        b.extend(b"IHDR");
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    /// A titled Graph fence between two lines of prose.
    const GRAPH_REPLY: &str = "Here is the flow:\n\n```json-render\n{\"root\":\"g\",\"elements\":{\"g\":{\"type\":\"Graph\",\
        \"props\":{\"title\":\"Data flow\",\"nodes\":[{\"id\":\"api\",\"label\":\"API\"},{\"id\":\"db\",\"label\":\"Postgres\"}],\
        \"edges\":[{\"from\":\"api\",\"to\":\"db\",\"label\":\"reads\"}]}}}}\n```\n\nThat is all.\n";

    /// Drives one turn whose reply is `reply`; the items sent.
    async fn reply_turn(f: &Fixture, reply: &str) -> Vec<SentItem> {
        let session = f.stub.session;
        f.chan.handle_envelope(env(OWNER, 10, "status?")).await;
        f.chan.handle_event(Event::Agent(started(session))).await;
        f.chan
            .handle_event(Event::Agent(AgentEvent::TextDelta {
                session,
                turn: runtime::TurnId(Uuid::nil()),
                text: reply.into(),
            }))
            .await;
        f.chan
            .handle_event(Event::Agent(finished(session, "end_turn")))
            .await;
        f.transport
            .sent()
            .into_iter()
            .filter(|s| matches!(s, SentItem::Text { .. } | SentItem::Attachment { .. }))
            .collect()
    }

    fn env(from: &str, ts: u64, text: &str) -> SignalEnvelope {
        SignalEnvelope {
            sender: Recipient::new(from),
            timestamp: ts,
            text: Some(text.into()),
            quote_text: None,
            attachments: Vec::new(),
            reaction: None,
        }
    }

    fn finished(session: SessionId, stop: &str) -> AgentEvent {
        AgentEvent::TurnFinished {
            session,
            turn: runtime::TurnId(Uuid::nil()),
            stop_reason: stop.into(),
            usage: agent::Usage::default(),
            context: 0,
        }
    }

    fn started(session: SessionId) -> AgentEvent {
        AgentEvent::TurnStarted {
            session,
            turn: runtime::TurnId(Uuid::nil()),
            text: String::new(),
            model: String::new(),
            turn_seq: 0,
            channel: None,
        }
    }

    #[test]
    fn normalizes_numbers() {
        assert_eq!(normalize_number(" +1 (409) 519-3333 "), "+14095193333");
        assert_eq!(normalize_number("14095193333"), "+14095193333");
        assert_eq!(normalize_number("bob"), "bob");
        assert_eq!(normalize_number(""), "");
    }

    #[test]
    fn threads_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let id = SessionId::new();
        let aci = Uuid::new_v4();
        // Pre-ACI file shape still loads.
        std::fs::create_dir_all(dir.path().join("signal")).unwrap();
        std::fs::write(
            dir.path().join("signal/threads.json"),
            format!("{{\"{OWNER}\": \"{id}\"}}"),
        )
        .unwrap();
        let mut t = Threads::load(dir.path());
        assert_eq!(t.get(OWNER), Some(id));
        assert_eq!(t.recipient_for(id), Some(Recipient::new(OWNER)));
        // Learning the ACI persists; rebinding without one keeps it.
        t.bind(
            &Recipient {
                number: "+1 555 000 1111".into(),
                uuid: Some(aci),
            },
            id,
        );
        let id2 = SessionId::new();
        t.bind(&Recipient::new(OWNER), id2);
        let t2 = Threads::load(dir.path());
        assert_eq!(t2.get(OWNER), Some(id2));
        assert_eq!(
            t2.recipient_for(id2),
            Some(Recipient {
                number: OWNER.into(),
                uuid: Some(aci)
            })
        );
        assert_eq!(t2.recipient(OWNER).uuid, Some(aci));
        t.unbind(OWNER);
        assert!(Threads::load(dir.path()).all().is_empty());
        std::fs::write(dir.path().join("signal/threads.json"), b"{nope").unwrap();
        assert!(Threads::load(dir.path()).all().is_empty());
    }

    #[test]
    fn threads_agent_binding_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = Threads::load(dir.path());
        let first = SessionId::new();
        t.bind(&Recipient::new(OWNER), first);
        // No desk: the session it had stays; the agent, title and task land.
        t.bind_agent(
            &Recipient::new(OWNER),
            None,
            "ops".into(),
            "Ops".into(),
            None,
        );
        assert_eq!(t.get(OWNER), Some(first));
        assert_eq!(t.agent_of(OWNER), Some(("ops", "Ops", None)));
        let desk = SessionId::new();
        t.bind_agent(
            &Recipient::new(OWNER),
            Some(desk),
            "ops".into(),
            "Ops".into(),
            Some("t1".into()),
        );
        let t2 = Threads::load(dir.path());
        assert_eq!(t2.get(OWNER), Some(desk));
        assert_eq!(t2.agent_of(OWNER), Some(("ops", "Ops", Some("t1"))));
        assert_eq!(t2.recipient_for(desk), Some(Recipient::new(OWNER)));
        t.clear_agent(OWNER);
        let t3 = Threads::load(dir.path());
        assert_eq!(t3.agent_of(OWNER), None);
        assert_eq!(t3.get(OWNER), Some(desk));
        // A theuth bind drops any agent binding.
        t.bind_agent(
            &Recipient::new(OWNER),
            None,
            "ops".into(),
            "Ops".into(),
            None,
        );
        t.bind(&Recipient::new(OWNER), first);
        assert_eq!(Threads::load(dir.path()).agent_of(OWNER), None);
        // Agent-only thread with no session yet is not a session binding.
        t.bind_agent(
            &Recipient::new(FRIEND),
            None,
            "dev".into(),
            "Dev".into(),
            None,
        );
        assert_eq!(t.get(FRIEND), None);
        assert_eq!(t.all().len(), 1);
        assert_eq!(first_line("  fix prod\nmore"), "fix prod");
        assert_eq!(first_line(&"é".repeat(100)).chars().count(), 80);
    }

    // -- supervisor (09 §15.2) ------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn reconnect_backoff_and_stable_reset() {
        let f = fixture().await;
        for _ in 0..8 {
            f.transport.script_connection(Vec::new(), false);
        }
        let live = f.transport.script_live();
        f.transport.script_connection(Vec::new(), true);
        let start = Instant::now();
        let f = f.start();

        f.until(|f| f.transport.incoming_calls() == 9).await;
        // 1 (silent), 2, 4, 8, 16, 32, 60, 60
        assert_eq!(f.disconnects(), [2, 4, 8, 16, 32, 60, 60]);
        assert!(start.elapsed() >= Duration::from_secs(183));
        // Stable for 30 s, then dropped: backoff resets to a silent 1 s.
        let before = Instant::now();
        tokio::time::sleep(STABLE_CONNECTION + Duration::from_secs(1)).await;
        drop(live);
        f.until(|f| f.transport.incoming_calls() == 10).await;
        assert_eq!(f.disconnects().len(), 7);
        assert!(before.elapsed() < Duration::from_secs(34));
        assert_eq!(
            f.handle.link().await,
            Err("already linked as +15559990000".into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn link_url_rotation_slows_after_ten() {
        let f = fixture().await;
        f.transport.set_registered(false);
        for i in 0..11 {
            drop(f.transport.script_link_attempt(format!("sgnl://u{i}")));
        }
        let f = f.start();
        f.until(|f| f.events().contains(&SignalEvent::NotLinked))
            .await;
        // Start pairing explicitly and keep the watcher lease alive like the Settings page.
        let start = Instant::now();
        let _ = f.handle.link().await.unwrap();
        let watcher_handle = f.handle.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(20)).await;
                if watcher_handle.link_watch(true).await.is_err() {
                    break;
                }
            }
        });
        f.until(|f| f.link_urls() == 10).await;
        let at_ten = start.elapsed();
        assert!(
            at_ten >= Duration::from_secs(27) && at_ten < Duration::from_secs(60),
            "{at_ten:?}"
        );
        f.until(|f| f.link_urls() == 11).await;
        assert!(start.elapsed() >= Duration::from_secs(327));
        // The 12th (unscripted) attempt hangs: `link` returns its URL.
        f.until(|f| f.link_urls() == 12).await;
        assert_eq!(
            f.handle.link().await.unwrap(),
            "sgnl://linkdevice?uuid=mock&device=theuth"
        );
        assert!(
            f.transport
                .linked_device_names()
                .iter()
                .all(|n| n == "theuth")
        );
        heartbeat.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn unregistered_after_drop_returns_to_linking() {
        let f = fixture().await;
        let live = f.transport.script_live();
        let f = f.start();
        f.until(|f| f.transport.incoming_calls() == 1).await;
        f.transport.set_registered(false);
        drop(live);
        f.until(|f| f.events().contains(&SignalEvent::Unlinked))
            .await;
        assert!(
            f.transport.linked_device_names().is_empty(),
            "deregistration must stay idle until Link is requested"
        );
        assert_eq!(f.handle.status().await.state, Some(SignalEvent::Unlinked));
        let _ = f.handle.link().await.unwrap();
        assert_eq!(f.transport.linked_device_names().len(), 1);
        assert_eq!(
            f.handle
                .status()
                .await
                .state
                .map(|e| matches!(e, SignalEvent::LinkUrl { .. })),
            Some(true)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn phone_unlink_wipes_store_clears_registered_and_relinks_with_qr() {
        let f = fixture().await;
        let signal_dir = f._dir.path().join("signal");
        std::fs::create_dir_all(&signal_dir).unwrap();
        let db = signal_dir.join("presage.db");
        let wal = signal_dir.join("presage.db-wal");
        let shm = signal_dir.join("presage.db-shm");
        std::fs::write(&db, b"stale-presage-db").unwrap();
        std::fs::write(&wal, b"stale-wal").unwrap();
        std::fs::write(&shm, b"stale-shm").unwrap();

        let live = f.transport.script_live();
        let _attempt = f
            .transport
            .script_link_attempt("sgnl://linkdevice?uuid=fresh-after-unlink");
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::Connected))
            .await;
        let connected = f.handle.status().await;
        assert!(connected.registered);
        assert_eq!(connected.number.as_deref(), Some("+15559990000"));
        assert!(db.exists());

        // Phone-side removal: transport flips unregistered and ends the stream.
        f.transport.set_registered(false);
        drop(live);

        f.until(|f| f.events().contains(&SignalEvent::Unlinked))
            .await;

        assert_eq!(
            f.transport.unlink_calls(),
            1,
            "transport unlink hook must run on phone-side removal"
        );
        assert!(
            !db.exists(),
            "presage.db must be wiped on phone-side removal"
        );
        assert!(!wal.exists());
        assert!(!shm.exists());

        let unlinked = f.handle.status().await;
        assert!(
            !unlinked.registered,
            "registered must be false after phone-side removal"
        );
        assert_eq!(unlinked.number, None);

        // Explicit Link starts a fresh provisioning session and returns the new URL.
        assert_eq!(
            f.handle.link().await.unwrap(),
            "sgnl://linkdevice?uuid=fresh-after-unlink"
        );
        let pairing = f.handle.status().await;
        assert!(!pairing.registered);
        assert!(matches!(
            pairing.state,
            Some(SignalEvent::LinkUrl { ref url, .. })
                if url == "sgnl://linkdevice?uuid=fresh-after-unlink"
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn unlinked_channel_at_startup_makes_no_connection() {
        let f = fixture().await;
        f.transport.set_registered(false);
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::NotLinked))
            .await;
        tokio::time::sleep(Duration::from_secs(120)).await;

        assert!(
            f.transport.linked_device_names().is_empty(),
            "unlinked startup must never start provisioning"
        );
        assert_eq!(f.transport.incoming_calls(), 0);
        let st = f.handle.status().await;
        assert_eq!(st.state, Some(SignalEvent::NotLinked));
        assert!(!st.registered);
        assert_eq!(f.link_urls(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn linked_account_reconnects_at_startup() {
        let f = fixture().await;
        let _live = f.transport.script_live();
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::Connected))
            .await;
        assert_eq!(f.transport.incoming_calls(), 1);
        assert!(f.transport.linked_device_names().is_empty());
        let st = f.handle.status().await;
        assert!(st.registered);
        assert_eq!(st.state, Some(SignalEvent::Connected));
    }

    #[tokio::test(start_paused = true)]
    async fn link_after_qr_expiry_starts_fresh_session() {
        let f = fixture().await;
        f.transport.set_registered(false);
        let _attempt1 = f.transport.script_link_attempt("sgnl://qr-1");
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::NotLinked))
            .await;
        let qr1 = f.handle.link().await.expect("first URL");
        assert_eq!(qr1, "sgnl://qr-1");
        assert_eq!(f.transport.linked_device_names().len(), 1);

        // Lease lapses -> LinkExpired.
        tokio::time::sleep(LINK_WATCH_TTL + Duration::from_secs(1)).await;
        f.until(|f| f.events().contains(&SignalEvent::LinkExpired))
            .await;
        assert_eq!(
            f.handle.status().await.state,
            Some(SignalEvent::LinkExpired)
        );

        // Explicit Link starts a fresh provisioning session with a new URL.
        let _attempt2 = f.transport.script_link_attempt("sgnl://qr-2");
        let qr2 = f.handle.link().await.expect("fresh URL after expiry");
        assert!(!qr2.is_empty());
        assert_ne!(qr2, qr1);
        assert_eq!(qr2, "sgnl://qr-2");
        assert_eq!(f.transport.linked_device_names().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn expired_without_lease_goes_link_expired_and_hides_stale_qr() {
        let f = fixture().await;
        f.transport.set_registered(false);
        let _attempt1 = f.transport.script_link_attempt("sgnl://stale-qr");
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "sgnl://stale-qr");
        assert_eq!(f.transport.linked_device_names().len(), 1);

        // Release watcher lease -> stops provisioning, hides stale QR, no renewal.
        f.handle.link_watch(false).await.unwrap();
        f.until(|f| f.events().contains(&SignalEvent::LinkExpired))
            .await;
        let st = f.handle.status().await;
        assert_eq!(st.state, Some(SignalEvent::LinkExpired));
        assert!(!st.registered);

        tokio::time::sleep(Duration::from_secs(400)).await;
        assert_eq!(
            f.transport.linked_device_names().len(),
            1,
            "expired session without lease must not start a new provisioning attempt"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn expiry_with_lease_renews_qr() {
        let f = fixture().await;
        f.transport.set_registered(false);
        let attempt1 = f.transport.script_link_attempt("sgnl://cycle-1");
        let _attempt2 = f.transport.script_link_attempt("sgnl://cycle-2");
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "sgnl://cycle-1");
        assert_eq!(f.transport.linked_device_names().len(), 1);

        // Keep lease active and expire the first attempt.
        f.handle.link_watch(true).await.unwrap();
        let _ = attempt1.send(Err(crate::error::SignalError::Transport(
            "provisioning timed out".into(),
        )));

        f.until(|f| {
            f.events().iter().any(|e| {
                matches!(
                    e,
                    SignalEvent::LinkUrl { url, .. } if url == "sgnl://cycle-2"
                )
            })
        })
        .await;
        assert_eq!(f.transport.linked_device_names().len(), 2);
        assert_eq!(f.handle.link().await.unwrap(), "sgnl://cycle-2");
    }

    #[tokio::test(start_paused = true)]
    async fn lease_lapse_stops_pairing_and_disconnects() {
        let f = fixture().await;
        f.transport.set_registered(false);
        let _attempt1 = f.transport.script_link_attempt("sgnl://lease-qr");
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::NotLinked))
            .await;
        assert_eq!(f.handle.link().await.unwrap(), "sgnl://lease-qr");
        assert_eq!(f.transport.cancel_link_calls(), 0);

        // Heartbeat at 20s extends the 45s lease to t=65s.
        tokio::time::sleep(Duration::from_secs(20)).await;
        f.handle.link_watch(true).await.unwrap();

        // Still alive at t=50s (30s after heartbeat).
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(f.transport.cancel_link_calls(), 0);
        assert!(matches!(
            f.handle.status().await.state,
            Some(SignalEvent::LinkUrl { ref url, .. }) if url == "sgnl://lease-qr"
        ));

        // Past 45s after last heartbeat -> lease lapses, cancel_link called, LinkExpired.
        tokio::time::sleep(Duration::from_secs(16)).await;
        f.until(|f| f.events().contains(&SignalEvent::LinkExpired))
            .await;
        assert_eq!(f.transport.cancel_link_calls(), 1);
        assert_eq!(
            f.handle.status().await.state,
            Some(SignalEvent::LinkExpired)
        );

        // No background renewal afterwards.
        tokio::time::sleep(Duration::from_secs(400)).await;
        assert_eq!(f.transport.linked_device_names().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn second_link_while_session_live_returns_same_qr() {
        let f = fixture().await;
        f.transport.set_registered(false);
        let _attempt1 = f.transport.script_link_attempt("sgnl://live-qr");
        let f = f.start();

        f.until(|f| f.events().contains(&SignalEvent::NotLinked))
            .await;
        let qr1 = f.handle.link().await.unwrap();
        let qr2 = f.handle.link().await.unwrap();
        assert_eq!(qr1, "sgnl://live-qr");
        assert_eq!(qr2, "sgnl://live-qr");
        assert_eq!(
            f.transport.linked_device_names().len(),
            1,
            "second Link while provisioning URL is live must not start another attempt"
        );
    }

    // -- trust + inbound (09 §15.3–15.4) --------------------------------

    #[tokio::test]
    async fn stranger_dropped_silently() {
        let f = fixture().await;
        f.chan.handle_envelope(env("+19998887777", 1, "hi")).await;
        assert!(f.transport.sent().is_empty());
        assert!(f.stub.calls().is_empty());
    }

    // -- hub duties (67 decision 22) -------------------------------------

    #[tokio::test]
    async fn non_hub_is_silent() {
        let f = fixture().await;
        {
            let mut s = f.chan.lock();
            s.lease.set_self("me".into());
            s.lease.observe(&mesh::LeaseState {
                holder: Some(mesh::EngineId("other".into())),
                since_ms: 0,
                reason: String::new(),
            });
            assert!(!s.lease.holding);
        }
        f.chan.handle_envelope(env(OWNER, 1, "hi")).await;
        assert!(f.transport.sent().is_empty());
        assert!(f.stub.calls().is_empty());
    }

    #[tokio::test]
    async fn hub_answers_by_default() {
        let f = fixture().await;
        assert!(f.chan.lock().lease.holding);
        f.chan.handle_envelope(env(OWNER, 1, "hi")).await;
        assert_eq!(
            f.stub.calls(),
            [
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(Some(f.stub.session), "hi".into(), vec![])
            ]
        );
        assert_eq!(f.stub.origins(), [signal(None)]);
    }

    #[tokio::test]
    async fn name_route_without_roster_falls_back_to_theuth() {
        let f = fixture().await;
        f.chan.handle_envelope(env(OWNER, 1, "ops: hi")).await;
        assert_eq!(
            f.stub.calls(),
            [
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(Some(f.stub.session), "ops: hi".into(), vec![])
            ]
        );
        assert_eq!(f.chan.lock().threads.agent_of(OWNER), None);
        // `theuth:` is always a name: the address is stripped.
        f.chan.handle_envelope(env(OWNER, 2, "theuth: hello")).await;
        assert_eq!(
            f.stub.calls(),
            [Call::SendInput(
                Some(f.stub.session),
                "hello".into(),
                vec![]
            )]
        );
    }

    #[tokio::test]
    async fn sealed_sender_resolved_and_cached() {
        let f = fixture().await;
        let aci = Uuid::new_v4();
        f.transport.script_uuid(OWNER, aci);
        let mut e = env("", 1, "hi");
        e.sender.uuid = Some(aci);
        f.chan.handle_envelope(e.clone()).await;
        assert_eq!(
            f.transport.sent()[0],
            SentItem::Receipt {
                to: OWNER.into(),
                ts: 1
            }
        );
        assert_eq!(
            f.chan.lock().aci.by_aci.get(&aci).map(String::as_str),
            Some(OWNER)
        );
        // Resolved to the owner: opens an owner-scoped root, dispatched once.
        assert_eq!(
            f.stub.calls(),
            [
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(Some(f.stub.session), "hi".into(), vec![])
            ]
        );
        // Unknown ACI: every configured number is tried, failures cached,
        // nothing reaches the agent.
        let mut other = env("", 2, "hi");
        other.sender.uuid = Some(Uuid::new_v4());
        f.chan.handle_envelope(other).await;
        assert!(f.chan.lock().aci.failed_at.contains_key(FRIEND));
        assert!(f.stub.calls().is_empty());
    }

    #[tokio::test]
    async fn receipt_first_then_eyes_then_send_input_and_bind() {
        let f = fixture().await;
        f.chan.handle_envelope(env(OWNER, 42, "hi")).await;
        let sent = f.transport.sent();
        assert_eq!(
            sent[0],
            SentItem::Receipt {
                to: OWNER.into(),
                ts: 42
            }
        );
        assert_eq!(
            sent[1],
            SentItem::Reaction {
                to: OWNER.into(),
                emoji: "👀".into(),
                target_author: OWNER.into(),
                target_ts: 42
            }
        );
        let session = f.stub.session;
        assert_eq!(
            f.stub.calls(),
            [
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(Some(session), "hi".into(), vec![])
            ]
        );
        assert_eq!(f.chan.lock().threads.get(OWNER), Some(f.stub.session));
    }

    #[tokio::test]
    async fn slash_never_reaches_the_agent() {
        let f = fixture().await;
        f.chan.handle_envelope(env(OWNER, 1, "/help")).await;
        assert!(f.stub.calls().is_empty());
        // Receipt, then only text replies to the sender: no 👀, nothing
        // forwarded. Help may span several chunks; its wording is incidental.
        let sent = f.transport.sent();
        assert!(matches!(&sent[0], SentItem::Receipt { to, ts: 1 } if to == OWNER));
        assert!(sent.len() > 1);
        assert!(sent[1..].iter().all(
            |s| matches!(s, SentItem::Text { to, text, .. } if to == OWNER && !text.is_empty())
        ));
    }

    #[tokio::test]
    async fn attachment_saved_and_quote_prefixed() {
        let f = fixture().await;
        let mut e = env(OWNER, 7, "look");
        e.quote_text = Some("earlier".into());
        e.attachments.push(IncomingAttachment {
            bytes: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
            mime: "application/octet-stream".into(),
            file_name: None,
            voice_note: false,
            duration_ms: None,
        });
        f.chan.handle_envelope(e).await;
        let path = f.chan.rt.data_dir.join("signal/inbox/7-0.png");
        assert!(path.exists());
        assert_eq!(
            f.stub.calls(),
            [
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(
                    Some(f.stub.session),
                    format!(
                        "(replying to: \"earlier\")\nlook\n[attachment: {} (image/png, 8 B)]",
                        path.display()
                    ),
                    vec![path]
                )
            ]
        );
    }

    /// 172: a voice note (here untranscribed: no voice plugin in tests) rides
    /// the same input as text, so it carries the same typed origin.
    #[tokio::test]
    async fn voice_note_carries_the_signal_origin() {
        let f = fixture().await;
        let mut e = env(FRIEND, 8, "");
        e.attachments.push(IncomingAttachment {
            bytes: b"OggS".to_vec(),
            mime: "audio/ogg".into(),
            file_name: None,
            voice_note: true,
            duration_ms: Some(2000),
        });
        f.chan.handle_envelope(e).await;
        let calls = f.stub.calls();
        let [Call::SendInput(None, text, _)] = &calls[..] else {
            panic!("{calls:?}");
        };
        assert!(text.contains("voice note"), "{text}");
        assert_eq!(f.stub.origins(), [signal(Some(FRIEND))]);
    }

    // -- reactions + typing (09 §15.5) -----------------------------------

    #[tokio::test]
    async fn eyes_then_check_on_same_message_and_steer_in_flight() {
        let f = fixture().await;
        let session = f.stub.session;
        f.chan.handle_envelope(env(OWNER, 10, "hi")).await;
        f.chan.handle_event(Event::Agent(started(session))).await;
        f.chan.handle_envelope(env(OWNER, 11, "also")).await;
        assert_eq!(
            f.stub.calls(),
            [
                Call::NewRoot(PeerScope::Owner),
                Call::SendInput(Some(session), "hi".into(), vec![]),
                Call::Steer(session, "also".into(), vec![])
            ]
        );
        // 172: the steer keeps the channel origin.
        assert_eq!(f.stub.origins(), [signal(None), signal(None)]);
        for piece in ["**hel", "lo**"] {
            f.chan
                .handle_event(Event::Agent(AgentEvent::TextDelta {
                    session,
                    turn: runtime::TurnId(Uuid::nil()),
                    text: piece.into(),
                }))
                .await;
        }
        f.chan
            .handle_event(Event::Agent(finished(session, "end_turn")))
            .await;
        let sent = f.transport.sent();
        assert!(sent.contains(&SentItem::Typing {
            to: OWNER.into(),
            active: true
        }));
        let tail = &sent[sent.len() - 4..];
        assert_eq!(
            tail[0],
            SentItem::Typing {
                to: OWNER.into(),
                active: false
            }
        );
        assert!(matches!(&tail[1], SentItem::Text { text, .. } if text == "hello"));
        let check = |ts| SentItem::Reaction {
            to: OWNER.into(),
            emoji: "✅".into(),
            target_author: OWNER.into(),
            target_ts: ts,
        };
        assert_eq!(tail[2], check(10));
        assert_eq!(tail[3], check(11));
        assert!(
            sent.iter()
                .any(|s| matches!(s, SentItem::Text { text, .. } if text == "queued"))
        );
        assert!(!f.chan.lock().turns.contains_key(&session));

        f.chan.handle_envelope(env(OWNER, 12, "more")).await;
        f.chan
            .handle_event(Event::Agent(finished(session, "cancelled")))
            .await;
        assert!(
            matches!(f.transport.sent().last(), Some(SentItem::Reaction { emoji, target_ts: 12, .. }) if emoji == "🛑")
        );
    }

    /// 45 §0.3: the prose before a tool batch is its own message; the
    /// typing indicator survives the mid-turn flush; the tail goes at the end.
    #[tokio::test]
    async fn prose_before_tool_batch_is_flushed_as_its_own_message() {
        let f = fixture().await;
        let session = f.stub.session;
        let delta = |text: &str| {
            Event::Agent(AgentEvent::TextDelta {
                session,
                turn: runtime::TurnId(Uuid::nil()),
                text: text.into(),
            })
        };
        let pending = || {
            Event::Agent(AgentEvent::ToolCallPending {
                session,
                turn: runtime::TurnId(Uuid::nil()),
                call_id: "c1".into(),
                name: "shell".into(),
            })
        };
        f.chan.handle_envelope(env(OWNER, 10, "hi")).await;
        f.chan.handle_event(Event::Agent(started(session))).await;
        f.chan.handle_event(pending()).await; // nothing buffered: no message
        f.chan.handle_event(delta("Let me check.")).await;
        f.chan.handle_event(pending()).await;
        f.chan.handle_event(pending()).await; // second call of the batch: nothing new
        let texts = |sent: &[SentItem]| {
            sent.iter()
                .filter_map(|s| match s {
                    SentItem::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(&f.transport.sent()), ["Let me check."]);
        assert!(
            f.chan
                .lock()
                .turns
                .get(&session)
                .is_some_and(|t| t.typing.is_some())
        );
        assert!(!f.transport.sent().contains(&SentItem::Typing {
            to: OWNER.into(),
            active: false
        }));
        f.chan.handle_event(delta("Done.")).await;
        f.chan
            .handle_event(Event::Agent(finished(session, "end_turn")))
            .await;
        assert_eq!(texts(&f.transport.sent()), ["Let me check.", "Done."]);
        assert!(!f.chan.lock().turns.contains_key(&session));
    }

    /// 125 §9: a blocker lands as one plain line after the buffered prose;
    /// a nit sends nothing.
    #[tokio::test]
    async fn advisory_blocker_is_one_plain_line_after_the_prose() {
        use agent::{AdvisorSeverity, Advisory, AdvisoryNote};
        let f = fixture().await;
        let session = f.stub.session;
        let card = |severity: AdvisorSeverity, note: &str| {
            Event::Agent(AgentEvent::AdvisoryAdded {
                session,
                seq: 9,
                advisory: Advisory {
                    advisor: SessionId::new(),
                    step: 1,
                    turn: None,
                    at_ms: 0,
                    notes: vec![AdvisoryNote {
                        severity,
                        note: note.into(),
                    }],
                    kind: Default::default(),
                },
            })
        };
        let texts = |sent: &[SentItem]| {
            sent.iter()
                .filter_map(|s| match s {
                    SentItem::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        f.chan.handle_envelope(env(OWNER, 10, "hi")).await;
        f.chan.handle_event(Event::Agent(started(session))).await;
        f.chan
            .handle_event(Event::Agent(AgentEvent::TextDelta {
                session,
                turn: runtime::TurnId(Uuid::nil()),
                text: "On it.".into(),
            }))
            .await;
        f.chan.handle_event(card(AdvisorSeverity::Nit, "nit")).await;
        assert!(texts(&f.transport.sent()).is_empty());
        f.chan
            .handle_event(card(AdvisorSeverity::Blocker, "tests deleted\nmore"))
            .await;
        assert_eq!(
            texts(&f.transport.sent()),
            ["On it.", "advisor · blocker — tests deleted"]
        );
    }

    /// 30 §9 / 164 D7: with no client to draw it, a `json-render` fence
    /// arrives as a monospace block of its rendering, not its JSON.
    #[tokio::test(start_paused = true)]
    async fn json_render_fence_without_renderer_arrives_flattened() {
        let f = fixture().await;
        let reply = "Status:\n\n```json-render\n{\"root\":\"c\",\"elements\":{\
            \"c\":{\"type\":\"Card\",\"props\":{\"title\":\"Rollout\"},\"children\":[\"l\"]},\
            \"l\":{\"type\":\"Checklist\",\"props\":{\"items\":[{\"text\":\"schema migration\",\"done\":true}]}}}}\n```\n";
        let sent = reply_turn(&f, reply).await;
        assert!(
            !sent
                .iter()
                .any(|s| matches!(s, SentItem::Attachment { .. })),
            "{sent:?}"
        );
        let text = sent
            .iter()
            .find_map(|s| match s {
                SentItem::Text { text, .. } if text.starts_with("Status:") => Some(text),
                _ => None,
            })
            .expect("reply sent");
        assert!(text.contains("```\n╭"), "{text}");
        assert!(text.contains("[x] schema migration"), "{text}");
        assert!(!text.contains("\"type\""), "{text}");
        // A Graph nobody drew is its adjacency box, never the JSON.
        let sent = reply_turn(&f, GRAPH_REPLY).await;
        let texts: Vec<&str> = sent
            .iter()
            .filter_map(|s| match s {
                SentItem::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let graph = texts
            .iter()
            .find(|t| t.starts_with("Here is the flow:"))
            .expect("graph reply sent");
        assert!(
            graph.contains("API") && graph.contains("That is all."),
            "{graph}"
        );
        assert!(
            !texts
                .iter()
                .any(|t| t.contains("\"root\"") || t.contains("\"type\"")),
            "{texts:?}"
        );
    }

    /// 164 D6/D9: a fence a client draws goes out as a PNG in its place —
    /// text before, picture (title as caption, slug as name), text after.
    #[tokio::test]
    async fn drawn_fence_is_a_picture_between_its_prose() {
        let f = fixture().await;
        let image = png(1120, 600);
        let hits = fake_renderer(&f, &image).await;
        let sent = reply_turn(&f, GRAPH_REPLY).await;
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert!(
            matches!(&sent[0], SentItem::Text { to, text, .. } if to == OWNER && text == "Here is the flow:"),
            "{:?}",
            sent[0]
        );
        assert_eq!(
            sent[1],
            SentItem::Attachment {
                to: OWNER.into(),
                mime: "image/png".into(),
                bytes: image,
                file_name: Some("data-flow.png".into()),
                caption: Some("Data flow".into()),
            }
        );
        assert!(
            matches!(&sent[2], SentItem::Text { text, .. } if text == "That is all."),
            "{:?}",
            sent[2]
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        for s in &sent {
            if let SentItem::Text { text, .. } = s {
                assert!(
                    !text.contains("\"root\"") && !text.contains("\"type\""),
                    "{text}"
                );
            }
        }
    }

    /// 164 D10: `signal.pictures: false` sends the D7 text and asks no client.
    #[tokio::test]
    async fn pictures_off_sends_fallback_text_and_requests_nothing() {
        let f = fixture_with(SignalConfig {
            pictures: false,
            ..cfg()
        })
        .await;
        let hits = fake_renderer(&f, &png(1120, 600)).await;
        let sent = reply_turn(&f, GRAPH_REPLY).await;
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let SentItem::Text { text, .. } = &sent[0] else {
            panic!("{:?}", sent[0]);
        };
        assert!(text.starts_with("Here is the flow:"), "{text}");
        assert!(
            text.contains("API") && text.ends_with("That is all."),
            "{text}"
        );
        assert!(
            !text.contains("\"root\"") && !text.contains("\"type\""),
            "{text}"
        );
    }

    /// 164 D9: the voice clip never reads a fence body; a picture-only block has no clip.
    #[test]
    fn clip_text_skips_pictures() {
        assert_eq!(
            clip_text(GRAPH_REPLY).as_deref(),
            Some("Here is the flow:\n\n\n\nThat is all.\n")
        );
        assert_eq!(clip_text("```mermaid\ngraph LR\n  A --> B\n```\n"), None);
        assert_eq!(clip_text("plain").as_deref(), Some("plain"));
    }

    /// 171 R1b: a voice clip never reads the "Run in theuth" line the text carries.
    #[test]
    fn clip_text_skips_run_links() {
        let md = "Run it:\n```bash\n#| cwd: /tmp\nls\n```\nDone.";
        let shown = surface::cell_link::run_links("", md, "s1");
        assert!(
            shown.contains("Run in theuth: theuth://c/s1?cell=1"),
            "{shown}"
        );
        assert_eq!(clip_text(&shown).as_deref(), Some(md));
    }

    /// Every send driven by a bus event carries the ACI the inbound envelope
    /// had, so presage takes the UUID path instead of a contact-store lookup
    /// that fails on a freshly linked device.
    #[tokio::test]
    async fn bus_sends_keep_inbound_aci() {
        let f = fixture().await;
        let session = f.stub.session;
        let aci = Uuid::new_v4();
        let friend = Recipient {
            number: FRIEND.into(),
            uuid: Some(aci),
        };
        let mut e = env(FRIEND, 10, "hi");
        e.sender.uuid = Some(aci);
        f.chan.handle_envelope(e).await;
        // An allowed contact is not the owner: its root keeps the isolated default.
        assert_eq!(f.stub.calls(), [Call::SendInput(None, "hi".into(), vec![])]);
        assert_eq!(f.stub.origins(), [signal(Some(FRIEND))]);
        // Restart: the ACI must come back from disk, not process memory.
        f.chan.lock().threads = Threads::load(&f.chan.rt.data_dir);
        f.chan.handle_event(Event::Agent(started(session))).await;
        f.chan
            .handle_event(Event::Agent(AgentEvent::TextDelta {
                session,
                turn: runtime::TurnId(Uuid::nil()),
                text: "hello".into(),
            }))
            .await;
        f.chan
            .handle_event(Event::Agent(finished(session, "end_turn")))
            .await;
        f.chan
            .handle_event(Event::Agent(AgentEvent::Error {
                session,
                turn: None,
                message: "boom".into(),
            }))
            .await;
        let recipients = f.transport.sent_recipients();
        // receipt, 👀, typing on, typing off, text, ✅, ⚠️ text
        assert_eq!(recipients.len(), 7);
        assert!(recipients.iter().all(|r| *r == friend), "{recipients:#?}");

        // Sealed sender (no number) mapped through the ACI directory: same.
        let mut e = env("", 11, "again");
        e.sender.uuid = Some(aci);
        f.chan.handle_envelope(e).await;
        f.chan
            .handle_event(Event::Agent(finished(session, "end_turn")))
            .await;
        assert!(
            f.transport.sent_recipients()[7..]
                .iter()
                .all(|r| *r == friend),
            "{:#?}",
            f.transport.sent_recipients()
        );
    }

    #[tokio::test]
    async fn approval_reaction_resolves_allow() {
        let f = fixture().await;
        let session = f.stub.session;
        f.chan.lock().threads.bind(&Recipient::new(OWNER), session);
        let id = ApprovalId(Uuid::new_v4());
        f.chan
            .handle_event(Event::Requested(ApprovalRequested {
                id,
                session,
                tool: "shell".into(),
                args: serde_json::json!({ "command": "rm -rf target/" }),
                risk: Risk::Destructive,
                human_only: false,
                always_ask: false,
                always_ask_why: None,
                secret_reads: Vec::new(),
                root_session: None,
                deadline_ms: None,
                requested_by: None,
            }))
            .await;
        let Some(SentItem::Text { timestamp, .. }) = f.transport.sent().last().cloned() else {
            panic!("approval message not sent");
        };
        let react = |from: &str, emoji: &str| SignalEnvelope {
            reaction: Some(IncomingReaction {
                emoji: emoji.into(),
                target_timestamp: timestamp,
                remove: false,
            }),
            text: None,
            ..env(from, 99, "")
        };
        f.chan.handle_envelope(react(FRIEND, "👍")).await;
        f.chan.handle_envelope(react(OWNER, "🎉")).await;
        assert!(f.stub.calls().is_empty());
        f.chan.handle_envelope(react(OWNER, "👍")).await;
        assert_eq!(f.stub.calls(), [Call::Resolve(id, Decision::Allow)]);

        f.chan
            .handle_event(Event::Resolved(ApprovalResolved {
                id,
                decision: Decision::Allow,
                timed_out: false,
                dismissed: false,
                reason: None,
            }))
            .await;
        assert_eq!(
            f.transport.sent().last(),
            Some(&SentItem::Reaction {
                to: OWNER.into(),
                emoji: "✅".into(),
                target_author: "+15559990000".into(),
                target_ts: timestamp,
            })
        );
    }

    /// 210 §7.2: a human-only card in a friend's thread says only the owner can
    /// answer, and the friend's 👍 is refused, not resolved.
    #[tokio::test]
    async fn human_only_card_refuses_a_non_owner_reaction() {
        let f = fixture().await;
        let session = f.stub.session;
        f.chan.lock().threads.bind(&Recipient::new(FRIEND), session);
        let id = ApprovalId(Uuid::new_v4());
        f.chan
            .handle_event(Event::Requested(ApprovalRequested {
                id,
                session,
                tool: "share_publish".into(),
                args: serde_json::json!({}),
                risk: Risk::Destructive,
                human_only: true,
                always_ask: false,
                always_ask_why: None,
                secret_reads: Vec::new(),
                root_session: None,
                deadline_ms: None,
                requested_by: None,
            }))
            .await;
        let Some(SentItem::Text {
            timestamp, text, ..
        }) = f.transport.sent().last().cloned()
        else {
            panic!("approval message not sent");
        };
        assert!(text.contains("Only the owner can answer this."), "{text}");
        f.chan
            .handle_envelope(SignalEnvelope {
                reaction: Some(IncomingReaction {
                    emoji: "👍".into(),
                    target_timestamp: timestamp,
                    remove: false,
                }),
                text: None,
                ..env(FRIEND, 99, "")
            })
            .await;
        assert!(f.stub.calls().is_empty());
        assert!(matches!(
            f.transport.sent().last(),
            Some(SentItem::Text { text, .. }) if text == "only the owner can answer this"
        ));
    }

    #[tokio::test]
    async fn asks_answered_by_text_replies() {
        let f = fixture().await;
        let session = f.stub.session;
        f.chan.lock().threads.bind(&Recipient::new(OWNER), session);
        let choice = |label: &str| tools::Choice {
            label: label.into(),
            description: None,
        };
        let ask = |questions: Vec<tools::Question>| AskRequested {
            id: AskId(Uuid::new_v4()),
            session,
            questions,
        };
        let question = |q: &str, options: Vec<tools::Choice>| tools::Question {
            id: q.into(),
            question: q.into(),
            options,
            recommended: None,
            if_yes: None,
            if_no: None,
        };
        let last_text = || {
            f.transport
                .sent()
                .into_iter()
                .rev()
                .find_map(|s| match s {
                    SentItem::Text { text, .. } => Some(text),
                    _ => None,
                })
                .expect("no text sent")
        };

        let req = ask(vec![
            question("lang?", vec![choice("Rust"), choice("Go")]),
            question("name?", Vec::new()),
        ]);
        let id = req.id;
        f.chan.handle_event(Event::AskRequested(req)).await;
        assert!(last_text().starts_with("❓ Question 1/2: lang?\n1. Rust\n2. Go\n"));

        f.chan.handle_envelope(env(OWNER, 1, "/status")).await;
        assert!(f.stub.calls().is_empty());
        assert!(!last_text().starts_with('❓'), "{}", last_text());

        f.chan.handle_envelope(env(OWNER, 2, "3")).await;
        assert_eq!(last_text(), "pick 1–2, your own answer, skip or dismiss");
        f.chan.handle_envelope(env(OWNER, 3, "2")).await;
        assert!(last_text().starts_with("❓ Question 2/2: name?\n"));
        assert!(f.stub.calls().is_empty());
        f.chan.handle_envelope(env(OWNER, 4, "my own")).await;
        assert_eq!(last_text(), "✅ answers sent");
        assert_eq!(
            f.stub.calls(),
            [Call::AnswerAsk(
                id,
                Some(vec![
                    Answer::Choice { index: 1 },
                    Answer::Text {
                        text: "my own".into()
                    },
                ]),
            )]
        );
        // Sent: later text is input again, not an answer.
        f.chan.handle_envelope(env(OWNER, 5, "hello")).await;
        assert!(matches!(f.stub.calls()[..], [Call::SendInput(..)]));

        // A second ask queues behind the first until it resolves.
        let next = ask(vec![question("more?", Vec::new())]);
        let next_id = next.id;
        f.chan.handle_event(Event::AskRequested(next)).await;
        assert!(!last_text().starts_with("❓ Question 1/1: more?"));
        f.chan
            .handle_event(Event::AskResolved(AskResolved {
                id,
                dismissed: false,
                timed_out: false,
                left_to_agent: false,
            }))
            .await;
        assert!(last_text().starts_with("❓ Question 1/1: more?\n"));
        f.chan.handle_envelope(env(OWNER, 6, "dismiss")).await;
        assert_eq!(last_text(), "🚫 dismissed; turn cancelled");
        assert_eq!(f.stub.calls(), [Call::AnswerAsk(next_id, None)]);
        f.chan
            .handle_event(Event::AskResolved(AskResolved {
                id: next_id,
                dismissed: true,
                timed_out: false,
                left_to_agent: false,
            }))
            .await;
        assert_eq!(last_text(), "🚫 dismissed; turn cancelled");
    }

    fn artifact(session: SessionId, dir: &Path) -> ArtifactShown {
        let path = dir.join("report.pdf");
        std::fs::write(&path, b"%PDF").unwrap();
        ArtifactShown {
            session,
            call_id: "call_1".into(),
            artifact: artifact::Artifact {
                id: "a1".into(),
                session,
                call_id: "call_1".into(),
                name: "report.pdf".into(),
                title: "Weekly report".into(),
                kind: artifact::Kind::Pdf,
                mime: "application/pdf".into(),
                bytes: 4,
                version: 1,
                path,
                source: None,
                preview: None,
                pages: None,
                origin: None,
                media: None,
                created_at: 0,
                rowid: None,
                project: None,
            },
        }
    }

    #[tokio::test]
    async fn artifact_for_a_bound_session_is_one_attachment_with_its_title() {
        let f = fixture().await;
        f.chan
            .lock()
            .threads
            .bind(&Recipient::new(FRIEND), f.stub.session);
        f.chan
            .handle_event(Event::Artifact(Box::new(artifact(
                f.stub.session,
                f._dir.path(),
            ))))
            .await;
        let sent = f.transport.sent();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            &sent[0],
            SentItem::Attachment { to, mime, bytes, file_name, caption }
                if to == FRIEND
                    && mime == "application/pdf"
                    && bytes == b"%PDF"
                    && file_name.as_deref() == Some("report.pdf")
                    && caption.as_deref() == Some("Weekly report")
        ));
    }

    #[tokio::test]
    async fn app_for_a_bound_session_is_its_source_captioned_where_it_runs() {
        let f = fixture().await;
        f.chan
            .lock()
            .threads
            .bind(&Recipient::new(FRIEND), f.stub.session);
        let mut ev = artifact(f.stub.session, f._dir.path());
        let path = f._dir.path().join("panel.openui");
        std::fs::write(&path, b"root = Card(TextContent(\"hi\"))").unwrap();
        ev.artifact.kind = artifact::Kind::App;
        ev.artifact.name = "panel.openui".into();
        ev.artifact.title = "Panel".into();
        ev.artifact.mime = "text/plain".into();
        ev.artifact.path = path;
        f.chan.handle_event(Event::Artifact(Box::new(ev))).await;
        let sent = f.transport.sent();
        // One attachment, no text, no pretend controls.
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            &sent[0],
            SentItem::Attachment { to, bytes, file_name, caption, .. }
                if to == FRIEND
                    && bytes == b"root = Card(TextContent(\"hi\"))"
                    && file_name.as_deref() == Some("panel.openui")
                    && caption.as_deref() == Some("Panel · Interactive app — open on desktop/web")
        ));
    }

    #[tokio::test]
    async fn artifact_of_an_unbound_child_goes_to_the_bound_parents_number() {
        let f = fixture().await;
        f.chan
            .lock()
            .threads
            .bind(&Recipient::new(FRIEND), f.stub.session);
        let child = SessionId::new();
        f.stub.parents.lock().unwrap().insert(child, f.stub.session);
        f.chan
            .handle_event(Event::Artifact(Box::new(artifact(child, f._dir.path()))))
            .await;
        let sent = f.transport.sent();
        assert!(matches!(
            &sent[..],
            [SentItem::Attachment { to, file_name, .. }]
                if to == FRIEND && file_name.as_deref() == Some("report.pdf")
        ));
    }

    #[tokio::test]
    async fn artifact_for_an_unbound_session_sends_nothing() {
        let f = fixture().await;
        f.chan
            .handle_event(Event::Artifact(Box::new(artifact(
                SessionId::new(),
                f._dir.path(),
            ))))
            .await;
        assert!(f.transport.sent().is_empty());
    }

    fn sample_glb(mesh_count: usize) -> Vec<u8> {
        let nodes: Vec<serde_json::Value> = (0..mesh_count)
            .map(|i| serde_json::json!({ "name": format!("p{i}"), "mesh": i }))
            .collect();
        let meshes: Vec<serde_json::Value> = (0..mesh_count)
            .map(|i| serde_json::json!({ "name": format!("m{i}") }))
            .collect();
        let mut body = serde_json::to_vec(&serde_json::json!({
            "asset": { "version": "2.0" },
            "nodes": nodes,
            "meshes": meshes,
        }))
        .unwrap();
        while !body.len().is_multiple_of(4) {
            body.push(b' ');
        }
        let total = (12 + 8 + body.len()) as u32;
        let mut glb = Vec::with_capacity(total as usize);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&total.to_le_bytes());
        glb.extend_from_slice(&(body.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&body);
        glb
    }

    fn sample_scene_bytes(layers: usize) -> Vec<u8> {
        let items: Vec<serde_json::Value> = (0..layers)
            .map(|i| {
                serde_json::json!({
                    "kind": "points",
                    "points": [[i as f64, 0.2, 0.0], [i as f64 + 1.0, 0.8, 0.4]],
                    "color": "#7fb2ff",
                    "size": 4
                })
            })
            .collect();
        serde_json::to_vec(&serde_json::json!({
            "v": 1,
            "title": "Residuals",
            "camera": {
                "mode": "perspective",
                "target": [0.0, 0.0, 0.0],
                "distance": 4.0,
                "yaw": 35.0,
                "pitch": 20.0,
                "fov": 45.0
            },
            "layers": items
        }))
        .unwrap()
    }

    /// 236 §7.3, §13 P5: `Kind::Model` and `Kind::Scene` artifacts send phone-scaled
    /// (560 px × scale 2 → ≤ 1120 px, ≤ 4 MB) preview PNGs with one-line captions.
    #[tokio::test]
    async fn model_and_scene_artifacts_send_phone_scaled_png_with_caption() {
        let f = fixture().await;
        f.chan
            .lock()
            .threads
            .bind(&Recipient::new(FRIEND), f.stub.session);
        let dir = f._dir.path();

        // 1. Model with oversized 2048x1024 preview sidecar → downscaled to 1120x560.
        let glb_path = dir.join("flange.glb");
        let preview_path = dir.join("flange.preview.png");
        std::fs::write(&glb_path, sample_glb(4)).unwrap();
        std::fs::write(&preview_path, chat_common::model3d::solid_png(2048, 1024)).unwrap();

        let mut model_ev = artifact(f.stub.session, dir);
        model_ev.artifact.kind = artifact::Kind::Model;
        model_ev.artifact.name = "flange.glb".into();
        model_ev.artifact.title = "Flange".into();
        model_ev.artifact.mime = "model/gltf-binary".into();
        model_ev.artifact.bytes = 36_700;
        model_ev.artifact.path = glb_path;
        model_ev.artifact.preview = Some(preview_path);
        f.chan
            .handle_event(Event::Artifact(Box::new(model_ev)))
            .await;

        // 2. Scene without preview sidecar → rendered on demand via theuth-3d.
        let scene_path = dir.join("plot.scene3d");
        let scene_bytes = sample_scene_bytes(2);
        std::fs::write(&scene_path, &scene_bytes).unwrap();

        let mut scene_ev = artifact(f.stub.session, dir);
        scene_ev.artifact.kind = artifact::Kind::Scene;
        scene_ev.artifact.name = "plot.scene3d".into();
        scene_ev.artifact.title = "Residuals".into();
        scene_ev.artifact.mime = "application/x-theuth-scene3d".into();
        scene_ev.artifact.bytes = scene_bytes.len() as u64;
        scene_ev.artifact.path = scene_path;
        scene_ev.artifact.preview = None;
        f.chan
            .handle_event(Event::Artifact(Box::new(scene_ev)))
            .await;

        let sent = f.transport.sent();
        assert_eq!(sent.len(), 2);

        match &sent[0] {
            SentItem::Attachment {
                to,
                mime,
                bytes,
                file_name,
                caption,
            } => {
                assert_eq!(to, FRIEND);
                assert_eq!(mime, "image/png");
                assert_eq!(file_name.as_deref(), Some("flange.preview.png"));
                assert!(bytes.len() <= chat_common::model3d::MAX_PNG_BYTES);
                assert_eq!(
                    chat_common::model3d::png_dimensions(bytes),
                    Some((1120, 560))
                );
                assert_eq!(caption.as_deref(), Some("Flange · 4 parts · 36.7 kB"));
            }
            other => panic!("expected model attachment, got {other:?}"),
        }

        match &sent[1] {
            SentItem::Attachment {
                to,
                mime,
                bytes,
                file_name,
                caption,
            } => {
                assert_eq!(to, FRIEND);
                assert_eq!(mime, "image/png");
                assert_eq!(file_name.as_deref(), Some("plot.preview.png"));
                assert!(bytes.len() <= chat_common::model3d::MAX_PNG_BYTES);
                let (w, h) = chat_common::model3d::png_dimensions(bytes).expect("valid PNG");
                assert!(w <= chat_common::model3d::PictureTarget::SIGNAL.pixel_width());
                assert!(h > 0);
                assert!(
                    caption.as_deref().is_some_and(|c| {
                        c.starts_with("Residuals · 2 layers · ") && !c.contains('\n')
                    }),
                    "{caption:?}"
                );
            }
            other => panic!("expected scene attachment, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn secret_shown_is_a_notice_to_the_owner_only_with_no_value_or_length() {
        let f = fixture().await;
        f.chan
            .lock()
            .threads
            .bind(&Recipient::new(FRIEND), f.stub.session);
        let shown: secrets::SecretsEvent = serde_json::from_value(serde_json::json!({
            "type": "SecretShown",
            "id": uuid::Uuid::new_v4(),
            "session": f.stub.session,
            "title": "prod-db.admin.password",
            "source_label": "Vault · v3",
            "reason": "Step 3 of 5: paste at psql prompt",
            "expires_ms": 1_796_226_600_000_u64,
        }))
        .unwrap();
        f.chan.handle_event(Event::Secret(shown)).await;
        let expected_notice = secret_shown_notice("prod-db.admin.password", "Vault · v3");
        assert!(!expected_notice.contains('`'));
        assert!(!expected_notice.contains('•'));
        assert!(!expected_notice.contains("Step 3 of 5"));
        assert!(!expected_notice.contains("length"));
        let sent = f.transport.sent();
        assert!(matches!(
            &sent[..],
            [SentItem::Text { to, text, .. }]
                if to == OWNER && text == &expected_notice
        ));

        // Without an owner configured, never falls back to a bound thread.
        let no_owner = fixture_with(SignalConfig {
            owner: String::new(),
            allowed: vec![FRIEND.into()],
            ..SignalConfig::default()
        })
        .await;
        no_owner
            .chan
            .lock()
            .threads
            .bind(&Recipient::new(FRIEND), no_owner.stub.session);
        let shown_again: secrets::SecretsEvent = serde_json::from_value(serde_json::json!({
            "type": "SecretShown",
            "id": uuid::Uuid::new_v4(),
            "session": no_owner.stub.session,
            "title": "prod-db.admin.password",
            "source_label": "Vault · v3",
            "reason": "Step 3 of 5: paste at psql prompt",
            "expires_ms": 1_796_226_600_000_u64,
        }))
        .unwrap();
        no_owner.chan.handle_event(Event::Secret(shown_again)).await;
        assert!(no_owner.transport.sent().is_empty());
    }

    #[test]
    fn mime_helpers() {
        assert_eq!(effective_mime("image/PNG; charset=x", b""), "image/png");
        assert_eq!(effective_mime("", b"%PDF-1.4"), "application/pdf");
        assert_eq!(
            effective_mime("application/octet-stream", b"zzz"),
            "application/octet-stream"
        );
    }
    // -- 248 §5.4: "brief me" on Signal ---------------------------------------

    fn voice_env(ts: u64, bytes: &[u8]) -> SignalEnvelope {
        SignalEnvelope {
            text: None,
            attachments: vec![IncomingAttachment {
                bytes: bytes.to_vec(),
                mime: "audio/aac".into(),
                file_name: None,
                voice_note: true,
                duration_ms: Some(2_000),
            }],
            ..env(OWNER, ts, "")
        }
    }

    fn texts(sent: &[SentItem]) -> Vec<String> {
        sent.iter()
            .filter_map(|s| match s {
                SentItem::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn clips(sent: &[SentItem]) -> Vec<String> {
        sent.iter()
            .filter_map(|s| match s {
                SentItem::Attachment { mime, bytes, .. } if mime == "audio/mpeg" => {
                    Some(String::from_utf8_lossy(&bytes[4..]).into_owned())
                }
                _ => None,
            })
            .collect()
    }

    async fn briefed(f: &Fixture) -> usize {
        f.speech.enable();
        f.chan.handle_envelope(env(OWNER, 1, "brief me")).await;
        f.transport.sent().len()
    }

    #[tokio::test]
    async fn signal_brief_me_sends_one_clip_then_the_numbered_list() {
        let f = fixture().await;
        briefed(&f).await;
        let sent = f.transport.sent();
        let first = sent
            .iter()
            .position(|s| matches!(s, SentItem::Text { .. } | SentItem::Attachment { .. }))
            .unwrap();
        assert!(matches!(&sent[first], SentItem::Attachment { mime, .. } if mime == "audio/mpeg"));
        assert!(clips(&sent)[0].starts_with("4 things need you."));
        let list = texts(&sent);
        assert!(
            list[0].starts_with(
                "1. Build fixer \u{2014} run cargo clean (allow / deny)\n2. Migration writer"
            ),
            "{list:?}"
        );
        assert!(list[0].contains("4. Channel setup \u{2014} a secret \u{2014} needs your screen"));
        assert_eq!(f.brief.log(), vec!["start surface=Signal"]);
        assert!(f.stub.calls().is_empty());
    }

    #[tokio::test]
    async fn signal_voice_reply_answers_each_numbered_item_and_speaks_the_confirmation() {
        let f = fixture().await;
        let before = briefed(&f).await;
        let note = b"AAC one allow two later";
        f.speech.hear(note, "one allow two later");
        f.chan.handle_envelope(voice_env(2, note)).await;
        assert_eq!(
            f.brief.performed(),
            vec![
                ("approval:1".to_owned(), "allow".to_owned()),
                ("ask:2".to_owned(), "later".to_owned())
            ]
        );
        let sent = f.transport.sent()[before..].to_vec();
        assert_eq!(
            texts(&sent)[0],
            "1 \u{2014} Allowed.\n2 \u{2014} Later.\n(\u{201c}undo\u{201d} reverts the last one for a few seconds)"
        );
        assert_eq!(clips(&sent), vec!["1: Allowed. 2: Later."]);
        assert!(f.stub.calls().is_empty());
        assert_eq!(
            f.speech
                .transcribed
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn signal_read_back_is_answered_by_number() {
        let f = fixture().await;
        let before = briefed(&f).await;
        f.chan.handle_envelope(env(OWNER, 2, "3 allow")).await;
        assert!(f.brief.performed().is_empty());
        assert_eq!(
            texts(&f.transport.sent()[before..]),
            vec![
                "3 \u{2014} Build fixer \u{2014} delete the target folder \u{2014} allow, right? Reply \u{201c}3 yes\u{201d} or \u{201c}3 no\u{201d}."
            ]
        );
        f.chan.handle_envelope(env(OWNER, 3, "3 yes")).await;
        assert_eq!(
            f.brief.performed(),
            vec![("approval:3".to_owned(), "allow".to_owned())]
        );
        f.chan.handle_envelope(env(OWNER, 4, "undo")).await;
        assert_eq!(f.brief.performed()[1].1, "undo allow");
    }

    #[tokio::test]
    async fn signal_plain_text_and_other_senders_still_reach_the_agent() {
        let f = fixture().await;
        briefed(&f).await;
        f.chan
            .handle_envelope(env(OWNER, 2, "use 2 threads for the build"))
            .await;
        f.chan.handle_envelope(env(FRIEND, 3, "brief me")).await;
        let calls = f.stub.calls();
        assert!(
            calls.iter().any(
                |c| matches!(c, Call::SendInput(_, t, _) if t == "use 2 threads for the build")
            )
        );
        assert!(
            calls
                .iter()
                .any(|c| matches!(c, Call::SendInput(_, t, _) if t == "brief me"))
        );
        assert_eq!(f.brief.log(), vec!["start surface=Signal"]);
    }
}
