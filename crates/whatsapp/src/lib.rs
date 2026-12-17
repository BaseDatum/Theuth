//! WhatsApp plugin: a phone-side frontend for the daemon.
//!
//! Mirrors `crates/signal`:
//! - [`transport`], [`wa_rs`], [`whatsmeow`], [`mock`], [`text`], [`error`]:
//!   backend-neutral WhatsApp protocol tier.
//! - [`channel`]: link/connect supervisor, inbound messages → agent asks,
//!   outbound text / reactions / typing.
//! - [`commands`]: slash command parser & dispatcher.
//! - [`approvals`]: approval codes, prompts, reaction/text resolution.
//! - [`asks`]: `ask_user` prompt queue & reply handling.
//! - [`sharing`]: `/share` command and live-share owner notices.
//! - [`user`]: `message_user` [`agent::UserSink`] delivery.
//! - [`rpc_messaging`]: `whatsapp_*` RPC methods.
//!
//! - commands on the `"whatsapp"` actor: [`Link`], [`Status`], [`Allow`],
//!   [`RemoveAllowed`], [`SetOwner`], [`Unlink`]
//! - events: [`WhatsAppEvent`]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tools::{Risk, Tool, ToolCx, ToolOutput};

/// Messaging RPC methods and typed clients.
pub mod rpc_messaging;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([rpc_messaging::rpc_module(server)])
        .expect("whatsapp RPC composition")
}

pub mod approvals;
pub mod asks;
pub mod brief;
pub mod channel;
pub mod commands;
pub mod error;
pub mod media;
pub mod mock;
pub mod sharing;
pub mod text;
pub mod transport;
pub mod user;
#[cfg(feature = "backend-whatsapp-rust")]
pub mod wa_rs;
#[cfg(feature = "backend-whatsmeow")]
pub mod whatsmeow;

pub use transport::{
    ChatKind, InboundMessage, InboundReaction, InboundReceipt, Jid, LinkState, MediaAttachment,
    MediaKind, MediaRef, MessageId, MessageTarget, PairCode, QrCode, ReceiptKind, ReplyTo, Result,
    TransportError, TransportEvent, TypingEvent, TypingState, WhatsAppTransport,
};

/// Registry name of the plugin's actor.
pub const WHATSAPP_ACTOR: &str = "whatsapp";

/// Default companion device name shown in WhatsApp › Linked devices.
pub const DEFAULT_DEVICE_NAME: &str = "theuth";

/// Effective companion device name: `raw` when non-blank, else [`DEFAULT_DEVICE_NAME`].
pub(crate) fn effective_device_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_DEVICE_NAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// `[whatsapp]` config section.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WhatsAppConfig {
    /// The daemon starts the channel when linked.
    pub enabled: bool,
    /// Shown in the phone's Linked devices list.
    pub device_name: String,
    /// Owner E.164; owner-only commands. Empty until linked.
    pub owner: String,
    /// More E.164s allowed to talk; each gets its own thread.
    pub allowed: Vec<String>,
    /// Diagrams (`json-render`, `mermaid`, `openui` fences) go out as PNG
    /// attachments drawn by a connected desktop/web client; `false` sends
    /// their text fallback instead.
    pub pictures: bool,
}

impl Default for WhatsAppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            device_name: "theuth".into(),
            owner: String::new(),
            allowed: Vec::new(),
            pictures: true,
        }
    }
}

/// Bus event: link/connection state. Any UI renders it; a UI that receives
/// `LinkUrl` shows the payload as a QR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum WhatsAppEvent {
    /// A QR payload to scan from the primary phone; rotates while pairing.
    LinkUrl {
        /// Raw WhatsApp QR string rendered as a QR code by UIs.
        url: String,
        /// Unix ms after which the QR expires and a fresh one follows.
        expires_at_ms: u64,
    },
    /// Linking completed.
    Linked {
        /// The account's E.164.
        number: String,
    },
    /// Receiving messages.
    Connected,
    /// Stream ended; reconnecting after `retry_in_secs`.
    Disconnected {
        /// Backoff before the next attempt.
        retry_in_secs: u64,
    },
    /// Registration lost (device removed on the phone); back to `LinkUrl`.
    Unlinked,
    /// Terminal mode: the channel only runs in `t --headless`.
    DaemonOnly,
    /// Unlinked and idle: no connection to WhatsApp until the user requests Link.
    NotLinked,
    /// Pairing QR expired or watcher lease lapsed; press Link for a fresh QR.
    LinkExpired,
    /// WhatsApp server refused pairing.
    LinkRefused {
        /// Human-readable refusal reason from the transport/server.
        reason: String,
    },
}

impl wire::WireEvent for WhatsAppEvent {
    const TOPIC: &'static str = "whatsapp.events";
    /// The device-link QR payload links the account.
    const DROP: &'static [&'static str] = &["LinkUrl"];
    /// The owner's phone number; `Linked` itself stays public.
    const STRIP: &'static [&'static str] = &["Linked.number"];
}

/// Declare wire contracts before starting producers, even when disabled.
pub async fn declare_wire(rt: &runtime::Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<WhatsAppEvent>().await
}

/// `ask` → [`WhatsAppStatus`]: the last [`WhatsAppEvent`] plus trust and threads.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Status;

/// Snapshot served by [`Status`], `/whatsapp status`, `whatsapp_status` and RPC.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WhatsAppStatus {
    /// Last state event; `None` before the supervisor has reported.
    pub state: Option<WhatsAppEvent>,
    /// `wa.db` holds a registration.
    pub registered: bool,
    /// The linked account's number, when registered.
    pub number: Option<String>,
    /// Companion device name shown in WhatsApp › Linked devices (default `"theuth"`).
    pub device_name: String,
    /// Owner E.164.
    pub owner: String,
    /// Allowed E.164s (excluding the owner).
    pub allowed: Vec<String>,
    /// Contact → live session bindings.
    pub threads: Vec<(String, SessionId)>,
}

impl WhatsAppStatus {
    /// Whether this snapshot represents a live linked account rather than a
    /// stale on-disk store file.
    #[must_use]
    pub fn is_live_linked(&self) -> bool {
        match &self.state {
            Some(WhatsAppEvent::Linked { .. } | WhatsAppEvent::Connected) => true,
            Some(
                WhatsAppEvent::LinkUrl { .. }
                | WhatsAppEvent::Unlinked
                | WhatsAppEvent::NotLinked
                | WhatsAppEvent::LinkExpired
                | WhatsAppEvent::LinkRefused { .. }
                | WhatsAppEvent::DaemonOnly,
            ) => false,
            Some(WhatsAppEvent::Disconnected { .. }) | None => self.registered,
        }
    }
}

/// `ask` → `Result<String, String>`: start linking if not registered and
/// return the current QR payload. Completion arrives as
/// [`WhatsAppEvent::Linked`]. Terminal mode answers `Err` with the CLI hint.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Link;

/// `ask` → `Result<(), String>`: renew (`watching: true`) or release
/// (`watching: false`) the pairing QR watcher lease (TTL 45 s).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct LinkWatch {
    /// `true` renews the watcher lease; `false` releases it and stops pairing.
    pub watching: bool,
}

/// `ask` → `Result<(), String>`: add an E.164 to `whatsapp.allowed` (config
/// file and live list).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Allow(pub String);

/// `ask` → `Result<(), String>`: remove an E.164 from `whatsapp.allowed`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoveAllowed(pub String);

/// `ask` → `Result<WhatsAppOwner, String>`: validate and set `whatsapp.owner`
/// live and in `config.yaml` without linking or unlinking.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetOwner(pub String);

/// Wire response for `whatsapp_owner_set`.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WhatsAppOwner {
    /// Normalised E.164 owner phone number.
    pub owner: String,
}

/// `ask` → `Result<(), String>`: stop the pump, delete `wa.db`, return
/// to linking. Threads are kept.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Unlink;

/// `t --link-whatsapp` inputs.
pub struct LinkOpts {
    /// Owner E.164; prompted on a TTY when absent and not already configured.
    pub owner: Option<String>,
    /// Overrides config `whatsapp.device_name`.
    pub device_name: Option<String>,
}

/// The plugin. `channel: true` (headless) opens the WhatsApp store and runs
/// the channel; `false` registers the actor and tools only.
/// `link: Some(_)` pairs one-shot instead: QR, persist owner/device name,
/// cancel shutdown.
pub struct WhatsAppPlugin {
    /// Run the receive/send channel (daemon mode).
    pub channel: bool,
    /// Pair as a linked device and exit instead of starting.
    pub link: Option<LinkOpts>,
}

/// Terminal-mode answer to [`Link`].
const DAEMON_HINT: &str =
    "whatsapp runs in the daemon (t --headless); link with t --link-whatsapp";

/// How long the terminal-mode `whatsapp_link` tool waits for the first QR payload.
const FIRST_URL_WAIT: Duration = Duration::from_secs(30);

/// Path to the persistent WhatsApp SQLite store (`<data_dir>/whatsapp/wa.db`).
#[must_use]
pub fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join("whatsapp").join("wa.db")
}

/// Normalize `s` and check it is E.164: `+` followed by 8–15 digits.
pub fn e164(s: &str) -> std::result::Result<String, String> {
    chat_common::e164(s)
}

/// YAML value for a string key: double-quoted (`+1…` would otherwise parse as an int).
fn yaml_str(s: &str) -> String {
    chat_common::yaml_str(s)
}

/// `whatsapp.allowed` as a single-line YAML flow list of quoted strings.
fn yaml_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| yaml_str(s)).collect();
    format!("[{}]", quoted.join(", "))
}

/// Delete `<data_dir>/whatsapp/wa.db` and its `-wal`/`-shm` siblings.
fn delete_store(data_dir: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(data_dir.join("whatsapp")) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("wa.db") {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Constructs the compiled-in [`WhatsAppTransport`] backend.
#[allow(unused_variables)]
fn default_transport(device_name: &str) -> Arc<dyn WhatsAppTransport> {
    #[cfg(feature = "backend-whatsapp-rust")]
    {
        Arc::new(wa_rs::WaRsTransport::with_device_name(device_name))
    }
    #[cfg(all(
        not(feature = "backend-whatsapp-rust"),
        feature = "backend-whatsmeow"
    ))]
    {
        Arc::new(whatsmeow::WhatsmeowTransport::with_device_name(device_name))
    }
    #[cfg(all(
        not(feature = "backend-whatsapp-rust"),
        not(feature = "backend-whatsmeow")
    ))]
    {
        Arc::new(mock::MockTransport::new())
    }
}

/// The `"whatsapp"` actor: control surface for the channel (daemon) or the
/// terminal-mode stand-in that only answers `Status` and edits config.
#[derive(kameo::Actor)]
pub struct WhatsApp {
    handle: Option<channel::Handle>,
    cfg: WhatsAppConfig,
    data_dir: PathBuf,
    config_path: PathBuf,
}

impl WhatsApp {
    fn persist_allowed(&self) -> std::result::Result<(), String> {
        runtime::write_config_value(
            &self.config_path,
            "whatsapp",
            "allowed",
            &yaml_list(&self.cfg.allowed),
        )
        .map_err(|e| format!("write {}: {e}", self.config_path.display()))
    }
}

impl Message<Link> for WhatsApp {
    type Reply = std::result::Result<String, String>;

    async fn handle(&mut self, _: Link, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.link().await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<LinkWatch> for WhatsApp {
    type Reply = std::result::Result<(), String>;

    async fn handle(&mut self, m: LinkWatch, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.link_watch(m.watching).await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<Status> for WhatsApp {
    type Reply = WhatsAppStatus;

    async fn handle(&mut self, _: Status, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.status().await,
            None => WhatsAppStatus {
                state: Some(WhatsAppEvent::DaemonOnly),
                registered: false,
                number: None,
                device_name: effective_device_name(&self.cfg.device_name),
                owner: self.cfg.owner.clone(),
                allowed: self.cfg.allowed.clone(),
                threads: channel::Threads::load(&self.data_dir).all(),
            },
        }
    }
}

impl Message<Allow> for WhatsApp {
    type Reply = std::result::Result<(), String>;

    async fn handle(&mut self, m: Allow, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let n = e164(&m.0)?;
        if let Some(h) = &self.handle {
            h.allow(n.clone()).await?;
        }
        if !self.cfg.allowed.contains(&n) {
            self.cfg.allowed.push(n);
        }
        self.persist_allowed()
    }
}

impl Message<RemoveAllowed> for WhatsApp {
    type Reply = std::result::Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveAllowed,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let n = e164(&m.0)?;
        if let Some(h) = &self.handle {
            h.remove_allowed(n.clone()).await?;
        }
        self.cfg.allowed.retain(|a| *a != n);
        self.persist_allowed()
    }
}

impl Message<SetOwner> for WhatsApp {
    type Reply = std::result::Result<WhatsAppOwner, String>;

    async fn handle(&mut self, m: SetOwner, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let owner = chat_common::persist_owner(&self.config_path, "whatsapp", &m.0)?;
        self.cfg.owner = owner.clone();
        self.cfg.allowed.retain(|a| *a != owner);
        if let Some(h) = &self.handle {
            h.set_owner(owner.clone());
        }
        Ok(WhatsAppOwner { owner })
    }
}

/// Validate `owner` as E.164, persist `whatsapp.owner` to `config.yaml`, and
/// update the running `"whatsapp"` actor (if any) without linking or unlinking.
pub async fn set_owner(
    rt: &runtime::Runtime,
    owner: String,
) -> std::result::Result<WhatsAppOwner, String> {
    let normalized = e164(&owner)?;
    match ActorRef::<WhatsApp>::lookup(WHATSAPP_ACTOR) {
        Ok(Some(actor)) => match actor.ask(SetOwner(normalized.clone())).await {
            Ok(res) => return Ok(res),
            Err(kameo::error::SendError::ActorNotRunning(_)) => {}
            Err(e) => return Err(e.to_string()),
        },
        Ok(None) => {}
        Err(e) => return Err(e.to_string()),
    }
    let config_path = rt.data_dir.join("config.yaml");
    let owner = chat_common::persist_owner(&config_path, "whatsapp", &normalized)?;
    Ok(WhatsAppOwner { owner })
}

impl Message<Unlink> for WhatsApp {
    type Reply = std::result::Result<(), String>;

    async fn handle(&mut self, _: Unlink, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.unlink().await,
            None => delete_store(&self.data_dir).map_err(|e| format!("delete wa.db: {e}")),
        }
    }
}

#[async_trait::async_trait]
impl runtime::Plugin for WhatsAppPlugin {
    fn name(&self) -> &'static str {
        "whatsapp"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: WhatsAppConfig = rt.section("whatsapp").unwrap_or_else(|e| {
            tracing::debug!("no [whatsapp] config section, using defaults: {e}");
            WhatsAppConfig::default()
        });
        let config_path = rt.data_dir.join("config.yaml");
        if let Some(opts) = self.link {
            pair(cfg, &rt.data_dir, &config_path, opts).await?;
            rt.shutdown.cancel();
            return Ok(());
        }
        if !cfg.enabled {
            tracing::info!("whatsapp disabled by config");
            return Ok(());
        }
        let handle = self.channel.then(|| {
            let transport = default_transport(&cfg.device_name);
            channel::spawn(transport, cfg.clone(), rt.clone())
        });
        let cfg_for_tool = cfg.clone();
        let sink = handle.clone();
        let actor = WhatsApp::spawn(WhatsApp {
            handle,
            cfg,
            data_dir: rt.data_dir.clone(),
            config_path: config_path.clone(),
        });
        actor.register(WHATSAPP_ACTOR)?;
        rt.release_on_scope_stop(actor);
        if sink.is_some() {
            agent::unregister_sink_on_scope_stop(rt, "whatsapp");
        }

        let rt = rt.clone();
        let daemon = self.channel;
        tokio::spawn(async move {
            let Some(reg) = rt
                .lookup_when::<tools::ToolRegistry>(tools::REGISTRY_ACTOR)
                .await
            else {
                return;
            };
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(WhatsAppLinkTool {
                    data_dir: rt.data_dir.clone(),
                    config_path,
                    cfg: cfg_for_tool,
                    daemon,
                    link: Mutex::new(None),
                })))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(WhatsAppStatusTool)))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(WhatsAppOwnerSetTool {
                    rt: rt.clone(),
                })))
                .await;
            if let Some(sink) = sink
                && let Some(user) = rt
                    .lookup_when::<agent::UserChannels>(agent::USER_ACTOR)
                    .await
            {
                let _ = user.ask(agent::RegisterUserSink(Arc::new(sink))).await;
            }
        });
        Ok(())
    }
}

/// `t --link-whatsapp`: pair, print the QR, persist
/// `whatsapp.owner`/`whatsapp.device_name`. Runs regardless of `whatsapp.enabled`.
async fn pair(
    mut cfg: WhatsAppConfig,
    data_dir: &Path,
    config_path: &Path,
    opts: LinkOpts,
) -> anyhow::Result<()> {
    if let Some(n) = opts.device_name {
        cfg.device_name = n;
    }
    let owner = opts
        .owner
        .map(|o| e164(&o))
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let number = link_oneshot(data_dir, &cfg, |url| {
        println!(
            "scan from WhatsApp → Settings → Linked devices (a fresh code follows automatically):\n\n{}\n{url}\n",
            qr(url)
        );
    })
    .await?;
    let owner = match owner {
        Some(o) => o,
        None if !cfg.owner.is_empty() => cfg.owner.clone(),
        None => {
            use std::io::{IsTerminal, Write};
            let mut line = String::new();
            if std::io::stdin().is_terminal() {
                print!("owner number (E.164, e.g. +15551234567): ");
                std::io::stdout().flush()?;
                std::io::stdin().read_line(&mut line)?;
            }
            match e164(line.trim()) {
                Ok(o) => o,
                Err(e) => {
                    eprintln!(
                        "{e}; set whatsapp.owner in {} yourself",
                        config_path.display()
                    );
                    String::new()
                }
            }
        }
    };
    if !owner.is_empty() {
        runtime::write_config_value(config_path, "whatsapp", "owner", &yaml_str(&owner))?;
    }
    runtime::write_config_value(config_path, "whatsapp", "device_name", &cfg.device_name)?;
    println!("linked as {number}; owner {owner}; run t --headless");
    Ok(())
}

/// Unicode half-block QR without quiet zone; one renderer, owned by `link`.
pub use link::qr;

/// One-shot linking outside the daemon: opens the store, refuses when already
/// registered, rotates QR payloads (each passed to `on_url`) until the phone
/// scans one, returns the account E.164 number.
pub async fn link_oneshot(
    data_dir: &Path,
    cfg: &WhatsAppConfig,
    on_url: impl FnMut(&str),
) -> anyhow::Result<String> {
    let transport = default_transport(&cfg.device_name);
    link_oneshot_with(transport, &store_path(data_dir), on_url).await
}

async fn link_oneshot_with(
    transport: Arc<dyn WhatsAppTransport>,
    db_path: &Path,
    mut on_url: impl FnMut(&str),
) -> anyhow::Result<String> {
    use futures::StreamExt as _;

    let mut expired: u32 = 0;
    let mut faults: u32 = 0;
    let mut saw_pairing = false;
    loop {
        let mut events = transport.events();
        if let Err(e) = transport.connect(db_path).await {
            let delay = chat_common::backoff_delay(faults);
            faults = faults.saturating_add(1);
            tracing::warn!(error = %e, retry_in = ?delay, "whatsapp connect failed");
            tokio::time::sleep(delay).await;
            continue;
        }
        faults = 0;
        let mut reconnect = false;
        while let Some(ev) = events.next().await {
            match ev {
                TransportEvent::QrCode(qr) => {
                    saw_pairing = true;
                    on_url(&qr.code);
                }
                TransportEvent::LinkStateChanged {
                    state: LinkState::Pairing,
                } => {
                    saw_pairing = true;
                }
                TransportEvent::LinkStateChanged {
                    state: LinkState::Linked { jid },
                } => {
                    let number = jid
                        .to_e164()
                        .unwrap_or_else(|| jid.to_bare().to_string());
                    let _ = transport.disconnect().await;
                    if !saw_pairing {
                        anyhow::bail!(
                            "already linked as {number}; t --headless to run, /whatsapp unlink to relink"
                        );
                    }
                    return Ok(number);
                }
                TransportEvent::LinkStateChanged {
                    state: LinkState::Unlinked,
                } => {
                    let _ = transport.unlink().await;
                    reconnect = true;
                    break;
                }
                TransportEvent::LinkStateChanged {
                    state: LinkState::Disconnected { .. },
                } => {
                    reconnect = true;
                    break;
                }
                _ => {}
            }
        }
        if !reconnect {
            // Stream closed unexpectedly.
            let _ = transport.disconnect().await;
        }
        expired = expired.saturating_add(1);
        let pause = if expired >= channel::MAX_FAST_LINK_ATTEMPTS {
            channel::LINK_SLOW_PAUSE
        } else {
            channel::LINK_CHAIN_PAUSE
        };
        tracing::info!(attempt = expired, pause = ?pause, "whatsapp link cycle ended; fresh QR follows");
        tokio::time::sleep(pause).await;
    }
}

/// Tool text for a pairing QR payload.
fn link_text(url: &str, tail: &str) -> String {
    format!(
        "scan this from WhatsApp → Settings → Linked devices:\n\n{}\n{url}\n({tail})",
        qr(url)
    )
}

/// Arguments for [`WhatsAppLinkTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct WhatsAppLinkArgs {
    /// Owner E.164 (`+15551234567`) written to `whatsapp.owner`; owner-only commands come from it.
    pub owner: Option<String>,
}

/// Terminal-mode in-process link: latest QR receiver + the `link_oneshot` task.
type InflightLink = (watch::Receiver<Option<String>>, tokio::task::JoinHandle<()>);

/// Starts linking and returns the QR to scan.
pub struct WhatsAppLinkTool {
    data_dir: PathBuf,
    config_path: PathBuf,
    cfg: WhatsAppConfig,
    daemon: bool,
    /// Terminal mode: the one-shot link, if one is running.
    link: Mutex<Option<InflightLink>>,
}

impl WhatsAppLinkTool {
    /// Current QR receiver, starting a one-shot link when none is running.
    fn terminal_link(&self) -> watch::Receiver<Option<String>> {
        let mut guard = self.link.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((rx, task)) = &*guard
            && !task.is_finished()
        {
            return rx.clone();
        }
        let (tx, rx) = watch::channel(None);
        let data_dir = self.data_dir.clone();
        let config_path = self.config_path.clone();
        let cfg = self.cfg.clone();
        let task = tokio::spawn(async move {
            match link_oneshot(&data_dir, &cfg, |u| drop(tx.send(Some(u.to_owned())))).await {
                Ok(number) => {
                    tracing::info!(%number, "whatsapp linked");
                    if let Err(e) = runtime::write_config_value(
                        &config_path,
                        "whatsapp",
                        "device_name",
                        &cfg.device_name,
                    ) {
                        tracing::warn!(error = %e, "write whatsapp.device_name");
                    }
                }
                Err(e) => tracing::warn!(error = %e, "whatsapp link failed"),
            }
        });
        *guard = Some((rx.clone(), task));
        rx
    }
}

#[async_trait::async_trait]
impl Tool for WhatsAppLinkTool {
    const NAME: &'static str = "whatsapp_link";
    const RISK: Risk = Risk::Mutating;
    type Args = WhatsAppLinkArgs;

    fn description(&self) -> String {
        "Link this machine as a WhatsApp device: returns a QR code to scan from the phone's WhatsApp → Settings → Linked devices. Optionally sets the owner number.".into()
    }

    async fn call(&self, args: WhatsAppLinkArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if let Some(owner) = args.owner {
            let owner = match e164(&owner) {
                Ok(o) => o,
                Err(e) => return Ok(ToolOutput::err(e)),
            };
            runtime::write_config_value(
                &self.config_path,
                "whatsapp",
                "owner",
                &yaml_str(&owner),
            )?;
        }
        if self.daemon {
            let Ok(Some(actor)) = ActorRef::<WhatsApp>::lookup(WHATSAPP_ACTOR) else {
                return Ok(ToolOutput::err("whatsapp actor is not running"));
            };
            return Ok(match actor.ask(Link).await {
                Ok(url) => ToolOutput::ok(link_text(
                    &url,
                    "expires in ~60 s; a fresh code follows in the daemon log",
                )),
                Err(e) => ToolOutput::err(e.to_string()),
            });
        }
        let mut rx = self.terminal_link();
        let url = tokio::time::timeout(FIRST_URL_WAIT, rx.wait_for(|u| u.is_some()))
            .await
            .ok()
            .and_then(|r| r.ok())
            .and_then(|u| u.clone());
        Ok(match url {
            Some(url) => ToolOutput::ok(link_text(
                &url,
                "expires in ~60 s; call whatsapp_link again for a fresh code",
            )),
            None => ToolOutput::err(
                "no QR code within 30 s (already linked, or the store is busy); see the log",
            ),
        })
    }
}

/// Arguments for [`WhatsAppStatusTool`]: none.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct WhatsAppStatusArgs {}

/// The [`WhatsAppStatus`] snapshot as text.
pub struct WhatsAppStatusTool;

#[async_trait::async_trait]
impl Tool for WhatsAppStatusTool {
    const NAME: &'static str = "whatsapp_status";
    const RISK: Risk = Risk::ReadOnly;
    type Args = WhatsAppStatusArgs;

    fn description(&self) -> String {
        "WhatsApp link/connection state, owner, allowed numbers and phone threads.".into()
    }

    async fn call(&self, _: WhatsAppStatusArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Ok(Some(actor)) = ActorRef::<WhatsApp>::lookup(WHATSAPP_ACTOR) else {
            return Ok(ToolOutput::err("whatsapp actor is not running"));
        };
        let s = actor.ask(Status).await?;
        Ok(ToolOutput::ok(render_status(&s)))
    }
}

/// Arguments for [`WhatsAppOwnerSetTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct WhatsAppOwnerSetArgs {
    /// Owner E.164 (`+15551234567`) written to `whatsapp.owner`; owner-only commands come from it.
    pub owner: String,
}

/// Set or change `whatsapp.owner` live without linking or unlinking.
pub struct WhatsAppOwnerSetTool {
    rt: runtime::Runtime,
}

#[async_trait::async_trait]
impl Tool for WhatsAppOwnerSetTool {
    const NAME: &'static str = "whatsapp_owner_set";
    const RISK: Risk = Risk::Mutating;
    type Args = WhatsAppOwnerSetArgs;

    fn description(&self) -> String {
        "Set or change the WhatsApp owner E.164 phone number live (and in config) without linking or unlinking.".into()
    }

    async fn call(&self, args: WhatsAppOwnerSetArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match set_owner(&self.rt, args.owner).await {
            Ok(res) => Ok(ToolOutput::ok(format!("owner: {}", res.owner))),
            Err(e) => Ok(ToolOutput::err(e)),
        }
    }
}

/// Plain-text rendering of a [`WhatsAppStatus`].
pub fn render_status(s: &WhatsAppStatus) -> String {
    let state = match &s.state {
        None => "unknown".to_owned(),
        Some(WhatsAppEvent::LinkUrl { url, .. }) => format!("waiting for scan\n{}\n{url}", qr(url)),
        Some(WhatsAppEvent::Linked { number }) => format!("linked as {number}"),
        Some(WhatsAppEvent::Connected) => "connected".into(),
        Some(WhatsAppEvent::Disconnected { retry_in_secs }) => {
            format!("disconnected; retry in {retry_in_secs} s")
        }
        Some(WhatsAppEvent::Unlinked) => "unlinked; waiting to link".into(),
        Some(WhatsAppEvent::NotLinked) => "not linked".into(),
        Some(WhatsAppEvent::LinkExpired) => "link expired; press Link for a fresh code".into(),
        Some(WhatsAppEvent::LinkRefused { reason }) => format!("link refused: {reason}"),
        Some(WhatsAppEvent::DaemonOnly) => "daemon only (runs in t --headless)".into(),
    };
    let device = effective_device_name(&s.device_name);
    let mut out = format!(
        "state: {state}\nregistered: {}\nnumber: {}\ndevice: {device}\nowner: {}\nallowed: {}\n",
        s.is_live_linked(),
        s.number.as_deref().unwrap_or("-"),
        if s.owner.is_empty() { "-" } else { &s.owner },
        if s.allowed.is_empty() {
            "-".to_owned()
        } else {
            s.allowed.join(", ")
        },
    );
    if s.threads.is_empty() {
        out.push_str("threads: -");
    } else {
        out.push_str("threads:");
        for (number, session) in &s.threads {
            out.push_str(&format!("\n  {number} → {session}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e164_validation() {
        assert_eq!(e164("+1 (555) 123-4567").unwrap(), "+15551234567");
        assert_eq!(e164("15551234567").unwrap(), "+15551234567");
        assert!(e164("+1234567").is_err());
        assert!(e164("+1234567890123456").is_err());
        assert!(e164("hello").is_err());
    }

    #[test]
    fn allowed_list_is_quoted_flow_yaml() {
        let l = yaml_list(&["+15551234567".into(), "+14445556666".into()]);
        assert_eq!(l, r#"["+15551234567", "+14445556666"]"#);
        let v: Vec<String> = serde_yaml::from_str(&l).unwrap();
        assert_eq!(v[0], "+15551234567");
    }

    #[test]
    fn yaml_str_round_trips_quote_backslash_newline() {
        let s = "a \"q\" \\ b\nc";
        let v: String = serde_yaml::from_str(&yaml_str(s)).unwrap();
        assert_eq!(v, s);
    }

    #[tokio::test]
    async fn link_oneshot_emits_qr_and_returns_linked_e164() {
        let transport = mock::MockTransport::new();
        transport.script_qr("2@test-qr-payload", 60);
        let t2 = transport.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            t2.complete_pairing(Jid::parse("14092230336@s.whatsapp.net").unwrap());
        });
        let mut seen = Vec::new();
        let num = link_oneshot_with(
            Arc::new(transport),
            Path::new("/tmp/test-wa-oneshot.db"),
            |u| seen.push(u.to_owned()),
        )
        .await
        .unwrap();
        assert_eq!(seen, vec!["2@test-qr-payload"]);
        assert_eq!(num, "+14092230336");
    }

    #[tokio::test]
    async fn link_oneshot_refuses_when_already_linked() {
        let transport = mock::MockTransport::new()
            .with_saved_session(Jid::parse("14092230336@s.whatsapp.net").unwrap());
        let err = link_oneshot_with(
            Arc::new(transport),
            Path::new("/tmp/test-wa-oneshot-linked.db"),
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("already linked as +14092230336"),
            "{err}"
        );
    }

    #[test]
    fn render_status_includes_device_name_with_default_fallback() {
        let sid = SessionId(uuid::Uuid::nil());
        let linked = WhatsAppStatus {
            state: Some(WhatsAppEvent::Connected),
            registered: true,
            number: Some("+15551234567".into()),
            device_name: "work-mac".into(),
            owner: "+15551234567".into(),
            allowed: vec!["+15559876543".into()],
            threads: vec![("+15551234567".into(), sid)],
        };
        let rendered = render_status(&linked);
        assert!(rendered.contains("state: connected\n"), "{rendered}");
        assert!(rendered.contains("device: work-mac\n"), "{rendered}");
        assert!(rendered.contains("number: +15551234567\n"), "{rendered}");
        assert!(rendered.contains("allowed: +15559876543\n"), "{rendered}");
        assert!(rendered.contains(&format!("  +15551234567 → {sid}")), "{rendered}");

        let blank_device = WhatsAppStatus {
            state: Some(WhatsAppEvent::DaemonOnly),
            registered: false,
            number: None,
            device_name: "   ".into(),
            owner: String::new(),
            allowed: Vec::new(),
            threads: Vec::new(),
        };
        let fallback = render_status(&blank_device);
        assert!(
            fallback.contains("device: theuth\n"),
            "blank device_name should fall back to default: {fallback}"
        );
        assert!(fallback.contains("threads: -"), "{fallback}");
    }

    #[tokio::test]
    async fn daemon_only_status_does_not_infer_registered_from_store_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = store_path(dir.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"unpaired-store").unwrap();

        let actor = WhatsApp::spawn(WhatsApp {
            handle: None,
            cfg: WhatsAppConfig::default(),
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        let st = actor.ask(Status).await.unwrap();
        assert_eq!(st.state, Some(WhatsAppEvent::DaemonOnly));
        assert!(
            !st.registered,
            "daemon-only status must not treat wa.db existence as registered"
        );
        assert!(render_status(&st).contains("registered: false\n"));
    }

    #[test]
    fn render_status_uses_live_link_state_over_stale_registered_flag() {
        let pairing = WhatsAppStatus {
            state: Some(WhatsAppEvent::LinkUrl {
                url: "2@qr".into(),
                expires_at_ms: 0,
            }),
            registered: true,
            number: None,
            device_name: "theuth".into(),
            owner: String::new(),
            allowed: Vec::new(),
            threads: Vec::new(),
        };
        assert!(render_status(&pairing).contains("registered: false\n"));

        let unlinked = WhatsAppStatus {
            state: Some(WhatsAppEvent::Unlinked),
            registered: true,
            ..pairing.clone()
        };
        assert!(render_status(&unlinked).contains("registered: false\n"));

        let connected = WhatsAppStatus {
            state: Some(WhatsAppEvent::Connected),
            registered: false,
            ..pairing
        };
        assert!(render_status(&connected).contains("registered: true\n"));
    }

    static OWNER_RPC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn whatsapp_owner_set_rpc_descriptor_matches_contract() {
        let descs = rpc_messaging::rpc_descriptors();
        let m = descs
            .methods
            .iter()
            .find(|m| m.name == "whatsapp_owner_set")
            .expect("whatsapp_owner_set descriptor");
        assert_eq!(m.owner, "whatsapp");
        assert_eq!(m.audience, rpc_core::Audience::Owner);
        assert_eq!(m.params.len(), 1);
        assert_eq!(m.params[0].name, "owner");
        assert!(!m.params[0].optional);
    }

    #[tokio::test]
    async fn whatsapp_owner_set_rejects_invalid_number() {
        use rpc_messaging::WhatsAppMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let transport = mock::MockTransport::new();
        let cfg = WhatsAppConfig {
            owner: "+15550001111".into(),
            ..WhatsAppConfig::default()
        };
        let handle = channel::unstarted(Arc::new(transport), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = WhatsApp::spawn(WhatsApp {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        actor.register(WHATSAPP_ACTOR).unwrap();

        let err = server
            .whatsapp_owner_set("not-a-phone".into())
            .await
            .unwrap_err();
        let expected = e164("not-a-phone").unwrap_err();
        assert!(
            err.message().contains(&expected),
            "expected e164 message `{expected}`, got `{}`",
            err.message()
        );
        assert!(chan.is_owner("+15550001111"));
        assert!(!dir.path().join("config.yaml").exists());

        actor.kill();
        actor.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn whatsapp_owner_set_updates_config_status_and_live_is_owner() {
        use rpc_messaging::WhatsAppMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let old_owner = "+15550001111";
        let new_owner_raw = "+1 (555) 777-8888";
        let new_owner = "+15557778888";
        let transport = mock::MockTransport::new();
        let cfg = WhatsAppConfig {
            owner: old_owner.into(),
            ..WhatsAppConfig::default()
        };
        let handle = channel::unstarted(Arc::new(transport), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = WhatsApp::spawn(WhatsApp {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        actor.register(WHATSAPP_ACTOR).unwrap();

        assert!(chan.is_owner(old_owner));
        assert!(!chan.is_owner(new_owner));

        let res = server
            .whatsapp_owner_set(new_owner_raw.into())
            .await
            .unwrap();
        assert_eq!(
            res,
            WhatsAppOwner {
                owner: new_owner.into()
            }
        );

        // Config persisted.
        let yaml = std::fs::read_to_string(dir.path().join("config.yaml")).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed["whatsapp"]["owner"].as_str(), Some(new_owner));

        // Status immediately reflects the new owner.
        let status = server.whatsapp_status().await.unwrap();
        assert_eq!(status.owner, new_owner);

        // Live channel actor's is_owner switched immediately.
        assert!(
            !chan.is_owner(old_owner),
            "old owner must no longer be owner"
        );
        assert!(chan.is_owner(new_owner), "new owner must be owner live");

        actor.kill();
        actor.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn whatsapp_owner_set_preserves_linked_account_without_pairing_or_unlink() {
        use rpc_messaging::WhatsAppMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let bot_jid = Jid::parse("14092230336@s.whatsapp.net").unwrap();
        let transport = mock::MockTransport::new().with_saved_session(bot_jid.clone());
        let cfg = WhatsAppConfig {
            owner: "+15550001111".into(),
            ..WhatsAppConfig::default()
        };
        let handle = channel::spawn(Arc::new(transport.clone()), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = WhatsApp::spawn(WhatsApp {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        actor.register(WHATSAPP_ACTOR).unwrap();

        // Wait until the spawned channel connects with its saved session.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if server.whatsapp_status().await.unwrap().is_live_linked() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("channel should connect as linked");

        let ops_before = transport.ops().len();
        let res = server
            .whatsapp_owner_set("+15559990000".into())
            .await
            .unwrap();
        assert_eq!(res.owner, "+15559990000");

        let status = server.whatsapp_status().await.unwrap();
        assert!(status.registered, "linked account must remain registered");
        assert!(
            status.is_live_linked(),
            "linked account must remain live linked"
        );
        assert_eq!(status.owner, "+15559990000");
        assert_eq!(
            transport.link_state(),
            LinkState::Linked { jid: bot_jid },
            "transport link state must stay Linked"
        );
        let new_ops = &transport.ops()[ops_before..];
        assert!(
            new_ops.is_empty(),
            "owner_set must not unlink or start pairing; unexpected transport ops: {new_ops:?}"
        );
        assert!(chan.is_owner("+15559990000"));
        assert!(!chan.is_owner("+15550001111"));

        rt.shutdown.cancel();
        actor.kill();
        actor.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn whatsapp_owner_set_on_linked_account_with_unset_owner() {
        use rpc_messaging::WhatsAppMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.yaml");
        let initial_allowed_line = r#"  allowed: ["+15557770000"]"#;
        std::fs::write(
            &config_path,
            format!("whatsapp:\n  owner: \"\"\n{initial_allowed_line}\n"),
        )
        .unwrap();

        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let bot_jid = Jid::parse("14092230336@s.whatsapp.net").unwrap();
        let owner_number = "+15557770000";
        let owner_pn = Jid::parse("15557770000@s.whatsapp.net").unwrap();
        let owner_lid = Jid::parse("999999@lid").unwrap();
        let transport = mock::MockTransport::new().with_saved_session(bot_jid.clone());
        transport.seed_pn_to_lid(&owner_pn, &owner_lid);
        let cfg = WhatsAppConfig {
            owner: String::new(),
            allowed: vec![owner_number.into()],
            ..WhatsAppConfig::default()
        };
        let handle = channel::spawn(Arc::new(transport.clone()), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = WhatsApp::spawn(WhatsApp {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: config_path.clone(),
        });
        actor.register(WHATSAPP_ACTOR).unwrap();

        // Wait until the spawned channel connects with its saved session.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let st = server.whatsapp_status().await.unwrap();
                if st.is_live_linked() && st.state == Some(WhatsAppEvent::Connected) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("channel should connect as linked");

        // Before the call: status shows no owner and is_owner(anyone) is false.
        let status_before = server.whatsapp_status().await.unwrap();
        assert!(status_before.registered);
        assert!(status_before.is_live_linked());
        assert_eq!(status_before.state, Some(WhatsAppEvent::Connected));
        assert!(
            status_before.owner.is_empty(),
            "status must report no owner before set, got {:?}",
            status_before.owner
        );
        assert_eq!(status_before.allowed, vec![owner_number]);
        assert!(!chan.is_owner(owner_number));
        assert!(!chan.is_owner("+15550001111"));
        assert!(!chan.is_owner(""));
        assert!(chan.is_allowed(owner_number));

        let ops_before = transport.ops().len();
        let res = server
            .whatsapp_owner_set(owner_number.into())
            .await
            .unwrap();
        assert_eq!(
            res,
            WhatsAppOwner {
                owner: owner_number.into(),
            }
        );

        // Status reports the new owner and stays registered and live-linked.
        let status = server.whatsapp_status().await.unwrap();
        assert_eq!(status.owner, owner_number);
        assert!(status.registered, "linked account must remain registered");
        assert!(
            status.is_live_linked(),
            "linked account must remain live linked"
        );
        assert_eq!(status.state, Some(WhatsAppEvent::Connected));
        assert!(
            status.allowed.is_empty(),
            "live allowed list should exclude the owner"
        );
        assert_eq!(
            transport.link_state(),
            LinkState::Linked { jid: bot_jid },
            "transport link state must stay Linked"
        );

        // No new transport ops (connect, pair, disconnect/logout, or unlink).
        let new_ops = &transport.ops()[ops_before..];
        assert!(
            new_ops.is_empty(),
            "owner_set must not connect, pair, disconnect, or unlink; unexpected transport ops: {new_ops:?}"
        );

        // Live is_owner reflects the new owner immediately.
        assert!(chan.is_owner(owner_number));
        assert!(!chan.is_owner("+15550001111"));

        // config.yaml sets whatsapp.owner and leaves whatsapp.allowed untouched.
        let yaml = std::fs::read_to_string(&config_path).unwrap();
        assert!(
            yaml.lines().any(|l| l == initial_allowed_line),
            "whatsapp.allowed line must not be rewritten or emptied:\n{yaml}"
        );
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed["whatsapp"]["owner"].as_str(), Some(owner_number));
        assert_eq!(
            parsed["whatsapp"]["allowed"],
            serde_yaml::Value::Sequence(vec![serde_yaml::Value::String(owner_number.into())])
        );

        // Being owner implies allowed even though set_owner removed the number
        // from the live allowed list: both is_allowed and resolve_sender work.
        assert!(
            chan.is_allowed(owner_number),
            "owner must still be allowed to message"
        );
        let resolved_pn = chan.resolve_sender(&owner_pn, None).await;
        assert_eq!(resolved_pn.number, owner_number);
        assert!(chan.is_allowed(&resolved_pn.number));
        let resolved_lid = chan.resolve_sender(&owner_lid, None).await;
        assert_eq!(resolved_lid.number, owner_number);
        assert_eq!(resolved_lid.lid, Some(owner_lid));
        assert!(chan.is_allowed(&resolved_lid.number));

        rt.shutdown.cancel();
        actor.kill();
        actor.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn whatsapp_owner_set_writes_config_when_actor_not_running() {
        use rpc_messaging::WhatsAppMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        assert!(
            ActorRef::<WhatsApp>::lookup(WHATSAPP_ACTOR)
                .unwrap()
                .is_none()
        );

        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt);

        let res = server
            .whatsapp_owner_set("1 555 222 3333".into())
            .await
            .unwrap();
        assert_eq!(res.owner, "+15552223333");

        let yaml = std::fs::read_to_string(dir.path().join("config.yaml")).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed["whatsapp"]["owner"].as_str(), Some("+15552223333"));
    }
}
