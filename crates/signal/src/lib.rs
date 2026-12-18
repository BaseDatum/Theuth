//! Signal plugin: a phone-side frontend for the daemon (design doc 09).
//!
//! The protocol tier ([`transport`], [`presage`], [`text`], [`error`],
//! [`mock`]) is copied from jarvis and frozen (09 §2.1–2.2). Everything else
//! is theuth glue: [`channel`] supervises link/connect and turns envelopes into
//! agent asks; [`commands`] answers slash commands; [`approvals`] routes
//! approval requests to the phone and reactions back; [`user`] delivers
//! `message_user` text and files (24 §6).
//!
//! - commands on the `"signal"` actor: [`Link`], [`Status`], [`Allow`],
//!   [`RemoveAllowed`], [`SetOwner`], [`Unlink`]
//! - events: [`SignalEvent`]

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
use transport::SignalTransport;

/// Messaging RPC methods and typed clients.
pub mod rpc_messaging;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([rpc_messaging::rpc_module(server)]).expect("signal RPC composition")
}

pub mod approvals;
pub mod asks;
pub mod brief;
pub mod channel;
pub mod commands;
pub mod error;
#[cfg(test)]
pub mod mock;
pub mod presage;
pub mod sharing;
pub mod text;
pub mod transport;
pub mod user;

/// Registry name of the plugin's actor.
pub const SIGNAL_ACTOR: &str = "signal";

/// `[signal]` config section (09 §12).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SignalConfig {
    /// The daemon starts the channel when linked.
    pub enabled: bool,
    /// Shown in the phone's Linked devices list.
    pub device_name: String,
    /// Owner E.164; owner-only commands. Empty until linked.
    pub owner: String,
    /// More E.164s allowed to talk; each gets its own thread.
    pub allowed: Vec<String>,
    /// Diagrams (`json-render`, `mermaid`, `openui` fences) go out as PNG
    /// attachments drawn by a connected desktop/web client (164 D9); `false`
    /// sends their text fallback instead (164 D7, D10).
    pub pictures: bool,
}

impl Default for SignalConfig {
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

/// Bus event: link/connection state (09 §4). Any UI renders it; a UI that
/// receives `LinkUrl` shows the URL as a QR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum SignalEvent {
    /// A provisioning URL to scan from the primary phone; single use, ~90 s.
    LinkUrl {
        /// `sgnl://linkdevice?...`.
        url: String,
        /// Unix ms after which the URL is dead and a fresh one follows.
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
    /// Unlinked and idle: no provisioning connection until the user requests Link.
    NotLinked,
    /// Provisioning URL expired or watcher lease lapsed; press Link for a fresh QR.
    LinkExpired,
}

impl wire::WireEvent for SignalEvent {
    const TOPIC: &'static str = "signal.events";
    /// 216 §7.3 (a): the device-link URL links the account.
    const DROP: &'static [&'static str] = &["LinkUrl"];
    /// 216 §7.3 (d): the owner's phone number; `Linked` itself stays public.
    const STRIP: &'static [&'static str] = &["Linked.number"];
}

/// Declare wire contracts before starting producers, even when disabled.
pub async fn declare_wire(rt: &runtime::Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<SignalEvent>().await
}

/// `ask` → [`SignalStatus`]: the last [`SignalEvent`] plus trust and threads.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Status;

/// Snapshot served by [`Status`], `/signal status`, `signal_status` and RPC.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SignalStatus {
    /// Last state event; `None` before the supervisor has reported.
    pub state: Option<SignalEvent>,
    /// `presage.db` holds a registration.
    pub registered: bool,
    /// The linked account's number, when registered.
    pub number: Option<String>,
    /// Owner E.164.
    pub owner: String,
    /// Allowed E.164s (excluding the owner).
    pub allowed: Vec<String>,
    /// Contact → live session bindings (09 §6).
    pub threads: Vec<(String, SessionId)>,
}

impl SignalStatus {
    /// Whether this snapshot represents a live linked account rather than a
    /// stale on-disk store file.
    #[must_use]
    pub fn is_live_linked(&self) -> bool {
        match &self.state {
            Some(SignalEvent::Linked { .. } | SignalEvent::Connected) => true,
            Some(
                SignalEvent::LinkUrl { .. }
                | SignalEvent::Unlinked
                | SignalEvent::NotLinked
                | SignalEvent::LinkExpired
                | SignalEvent::DaemonOnly,
            ) => false,
            Some(SignalEvent::Disconnected { .. }) | None => self.registered,
        }
    }
}

/// `ask` → `Result<String, String>`: start linking if not registered and
/// return the current provisioning URL. Completion arrives as
/// [`SignalEvent::Linked`]. Terminal mode answers `Err` with the CLI hint.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Link;

/// `ask` → `Result<(), String>`: renew (`watching: true`) or release
/// (`watching: false`) the provisioning QR watcher lease (TTL 45 s).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct LinkWatch {
    /// `true` renews the watcher lease; `false` releases it and stops provisioning.
    pub watching: bool,
}

/// `ask` → `Result<(), String>`: add an E.164 to `signal.allowed` (config
/// file and live list).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Allow(pub String);

/// `ask` → `Result<(), String>`: remove an E.164 from `signal.allowed`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoveAllowed(pub String);

/// `ask` → `Result<SignalOwner, String>`: validate and set `signal.owner`
/// live and in `config.yaml` without linking or unlinking.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetOwner(pub String);

/// Wire response for `signal_owner_set`.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SignalOwner {
    /// Normalised E.164 owner phone number.
    pub owner: String,
}

/// `ask` → `Result<(), String>`: stop the pump, delete `presage.db`, return
/// to linking. Threads are kept (09 §11.4).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Unlink;

/// `t --link-signal` inputs (09 §11.1, 12 §3).
pub struct LinkOpts {
    /// Owner E.164; prompted on a TTY when absent and not already configured.
    pub owner: Option<String>,
    /// Overrides config `signal.device_name`.
    pub device_name: Option<String>,
}

/// The plugin. `channel: true` (headless) opens the presage store and runs
/// the channel; `false` registers the actor and tools only (09 §3).
/// `link: Some(_)` pairs one-shot instead: QR, persist owner/device name,
/// cancel shutdown (12 §3).
pub struct SignalPlugin {
    /// Run the receive/send channel (daemon mode).
    pub channel: bool,
    /// Pair as a linked device and exit instead of starting.
    pub link: Option<LinkOpts>,
}

/// Terminal-mode answer to [`Link`] (09 §11.1).
const DAEMON_HINT: &str = "signal runs in the daemon (t --headless); link with t --link-signal";

/// How long the terminal-mode `signal_link` tool waits for the first URL.
const FIRST_URL_WAIT: Duration = Duration::from_secs(30);

/// Normalize `s` and check it is E.164: `+` followed by 8–15 digits.
pub fn e164(s: &str) -> Result<String, String> {
    chat_common::e164(s)
}

/// YAML value for a string key: double-quoted (`+1…` would otherwise parse as an int).
fn yaml_str(s: &str) -> String {
    chat_common::yaml_str(s)
}

/// `signal.allowed` as a single-line YAML flow list of quoted strings.
fn yaml_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| yaml_str(s)).collect();
    format!("[{}]", quoted.join(", "))
}

/// Delete `<data_dir>/signal/presage.db` and its `-wal`/`-shm` siblings.
pub(crate) fn delete_store(data_dir: &Path) -> std::io::Result<()> {
    delete_store_in(&data_dir.join("signal"))
}

/// Delete `presage.db` and its `-wal`/`-shm` siblings inside `signal_dir`.
pub(crate) fn delete_store_in(signal_dir: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(signal_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("presage.db")
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// The `"signal"` actor: control surface for the channel (daemon) or the
/// terminal-mode stand-in that only answers `Status` and edits config.
#[derive(kameo::Actor)]
pub struct Signal {
    handle: Option<channel::Handle>,
    cfg: SignalConfig,
    data_dir: PathBuf,
    config_path: PathBuf,
}

impl Signal {
    fn persist_allowed(&self) -> Result<(), String> {
        runtime::write_config_value(
            &self.config_path,
            "signal",
            "allowed",
            &yaml_list(&self.cfg.allowed),
        )
        .map_err(|e| format!("write {}: {e}", self.config_path.display()))
    }
}

impl Message<Link> for Signal {
    type Reply = Result<String, String>;

    async fn handle(&mut self, _: Link, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.link().await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<LinkWatch> for Signal {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: LinkWatch, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.link_watch(m.watching).await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<Status> for Signal {
    type Reply = SignalStatus;

    async fn handle(&mut self, _: Status, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.status().await,
            None => SignalStatus {
                state: Some(SignalEvent::DaemonOnly),
                registered: false,
                number: None,
                owner: self.cfg.owner.clone(),
                allowed: self.cfg.allowed.clone(),
                threads: channel::Threads::load(&self.data_dir).all(),
            },
        }
    }
}

impl Message<Allow> for Signal {
    type Reply = Result<(), String>;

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

impl Message<RemoveAllowed> for Signal {
    type Reply = Result<(), String>;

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

impl Message<SetOwner> for Signal {
    type Reply = Result<SignalOwner, String>;

    async fn handle(&mut self, m: SetOwner, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let owner = chat_common::persist_owner(&self.config_path, "signal", &m.0)?;
        self.cfg.owner = owner.clone();
        self.cfg.allowed.retain(|a| *a != owner);
        if let Some(h) = &self.handle {
            h.set_owner(owner.clone());
        }
        Ok(SignalOwner { owner })
    }
}

/// Validate `owner` as E.164, persist `signal.owner` to `config.yaml`, and
/// update the running `"signal"` actor (if any) without linking or unlinking.
pub async fn set_owner(rt: &runtime::Runtime, owner: String) -> Result<SignalOwner, String> {
    let normalized = e164(&owner)?;
    match ActorRef::<Signal>::lookup(SIGNAL_ACTOR) {
        Ok(Some(actor)) => match actor.ask(SetOwner(normalized.clone())).await {
            Ok(res) => return Ok(res),
            Err(kameo::error::SendError::ActorNotRunning(_)) => {}
            Err(e) => return Err(e.to_string()),
        },
        Ok(None) => {}
        Err(e) => return Err(e.to_string()),
    }
    let config_path = rt.data_dir.join("config.yaml");
    let owner = chat_common::persist_owner(&config_path, "signal", &normalized)?;
    Ok(SignalOwner { owner })
}

impl Message<Unlink> for Signal {
    type Reply = Result<(), String>;

    async fn handle(&mut self, _: Unlink, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.unlink().await,
            None => delete_store(&self.data_dir).map_err(|e| format!("delete presage.db: {e}")),
        }
    }
}

#[async_trait::async_trait]
impl runtime::Plugin for SignalPlugin {
    fn name(&self) -> &'static str {
        "signal"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: SignalConfig = rt.section("signal").unwrap_or_else(|e| {
            tracing::debug!("no [signal] config section, using defaults: {e}");
            SignalConfig::default()
        });
        let config_path = rt.data_dir.join("config.yaml");
        if let Some(opts) = self.link {
            pair(cfg, &rt.data_dir, &config_path, opts).await?;
            rt.shutdown.cancel();
            return Ok(());
        }
        if !cfg.enabled {
            tracing::info!("signal disabled by config");
            return Ok(());
        }
        let handle = self.channel.then(|| {
            let transport: Arc<dyn SignalTransport> =
                Arc::new(presage::PresageTransport::new(&rt.data_dir));
            channel::spawn(transport, cfg.clone(), rt.clone())
        });
        let cfg_for_tool = cfg.clone();
        let sink = handle.clone();
        let actor = Signal::spawn(Signal {
            handle,
            cfg,
            data_dir: rt.data_dir.clone(),
            config_path: config_path.clone(),
        });
        actor.register(SIGNAL_ACTOR)?;
        // Hub-only gating (design doc 224): a stopped scope frees the name and the sink.
        rt.release_on_scope_stop(actor);
        if sink.is_some() {
            agent::unregister_sink_on_scope_stop(rt, "signal");
        }

        // First use of the registry (00 §4, 12 §2).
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
                .ask(tools::RegisterTool(Arc::new(SignalLinkTool {
                    data_dir: rt.data_dir.clone(),
                    config_path,
                    cfg: cfg_for_tool,
                    daemon,
                    link: Mutex::new(None),
                })))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(SignalStatusTool)))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(SignalOwnerSetTool {
                    rt: rt.clone(),
                })))
                .await;
            // Outbound user channel for `message_user` (24 §6).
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

/// `t --link-signal` (09 §11.1): pair, print the QR, persist
/// `signal.owner`/`signal.device_name`. Runs regardless of `signal.enabled`.
async fn pair(
    mut cfg: SignalConfig,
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
            "scan from Signal → Settings → Linked devices (expires in ~90 s; a fresh code follows):\n\n{}\n{url}\n",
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
                        "{e}; set signal.owner in {} yourself",
                        config_path.display()
                    );
                    String::new()
                }
            }
        }
    };
    if !owner.is_empty() {
        runtime::write_config_value(config_path, "signal", "owner", &yaml_str(&owner))?;
    }
    runtime::write_config_value(config_path, "signal", "device_name", &cfg.device_name)?;
    println!("linked as {number}; owner {owner}; run t --headless");
    Ok(())
}

/// Unicode half-block QR without quiet zone (09 §11); one renderer, owned by `link` (31 §14).
pub use link::qr;

/// One-shot linking outside the daemon (09 §11.1): opens the store, refuses
/// when already registered, rotates provisioning URLs per 09 §3.1 (each
/// passed to `on_url`) until the phone scans one, returns the account number.
pub async fn link_oneshot(
    data_dir: &Path,
    cfg: &SignalConfig,
    mut on_url: impl FnMut(&str),
) -> anyhow::Result<String> {
    let t = presage::PresageTransport::new(data_dir);
    if t.is_registered().await? {
        let number = t
            .account()
            .await
            .ok()
            .flatten()
            .map_or_else(|| "<unknown>".to_owned(), |r| r.number);
        anyhow::bail!("already linked as {number}; t --headless to run, /signal unlink to relink");
    }
    let mut expired: u32 = 0;
    let mut faults: u32 = 0;
    loop {
        let attempt = match t.link_device(&cfg.device_name).await {
            Ok(a) => a,
            Err(e) => {
                let delay = chat_common::backoff_delay(faults);
                faults += 1;
                tracing::warn!(error = %e, retry_in = ?delay, "link_device failed");
                tokio::time::sleep(delay).await;
                continue;
            }
        };
        faults = 0;
        on_url(&attempt.url.0);
        match attempt.done.await {
            Ok(()) => break,
            Err(e) => {
                expired += 1;
                let pause = if expired >= channel::MAX_FAST_LINK_ATTEMPTS {
                    channel::LINK_SLOW_PAUSE
                } else {
                    channel::LINK_CHAIN_PAUSE
                };
                tracing::info!(error = %e, attempt = expired, pause = ?pause, "link attempt ended; fresh URL follows");
                tokio::time::sleep(pause).await;
            }
        }
    }
    t.account()
        .await?
        .map(|r| r.number)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow::anyhow!("linked, but the account number is not known yet"))
}

/// Tool text for a provisioning URL.
fn link_text(url: &str, tail: &str) -> String {
    format!(
        "scan this from Signal → Settings → Linked devices:\n\n{}\n{url}\n({tail})",
        qr(url)
    )
}

/// Arguments for [`SignalLinkTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct SignalLinkArgs {
    /// Owner E.164 (`+15551234567`) written to `signal.owner`; owner-only commands come from it.
    pub owner: Option<String>,
}

/// Terminal-mode in-process link: latest URL receiver + the `link_oneshot` task.
type InflightLink = (watch::Receiver<Option<String>>, tokio::task::JoinHandle<()>);

/// Starts linking and returns the QR to scan (09 §11.3).
pub struct SignalLinkTool {
    data_dir: PathBuf,
    config_path: PathBuf,
    cfg: SignalConfig,
    daemon: bool,
    /// Terminal mode: the one-shot link, if one is running.
    link: Mutex<Option<InflightLink>>,
}

impl SignalLinkTool {
    /// Current URL receiver, starting a one-shot link when none is running.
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
                    tracing::info!(%number, "signal linked");
                    if let Err(e) = runtime::write_config_value(
                        &config_path,
                        "signal",
                        "device_name",
                        &cfg.device_name,
                    ) {
                        tracing::warn!(error = %e, "write signal.device_name");
                    }
                }
                Err(e) => tracing::warn!(error = %e, "signal link failed"),
            }
        });
        *guard = Some((rx.clone(), task));
        rx
    }
}

#[async_trait::async_trait]
impl Tool for SignalLinkTool {
    const NAME: &'static str = "signal_link";
    const RISK: Risk = Risk::Mutating;
    type Args = SignalLinkArgs;

    fn description(&self) -> String {
        "Link this machine as a Signal device: returns a QR code to scan from the phone's Signal → Settings → Linked devices. Optionally sets the owner number.".into()
    }

    async fn call(&self, args: SignalLinkArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if let Some(owner) = args.owner {
            let owner = match e164(&owner) {
                Ok(o) => o,
                Err(e) => return Ok(ToolOutput::err(e)),
            };
            runtime::write_config_value(&self.config_path, "signal", "owner", &yaml_str(&owner))?;
        }
        if self.daemon {
            let Ok(Some(actor)) = ActorRef::<Signal>::lookup(SIGNAL_ACTOR) else {
                return Ok(ToolOutput::err("signal actor is not running"));
            };
            return Ok(match actor.ask(Link).await {
                Ok(url) => ToolOutput::ok(link_text(
                    &url,
                    "expires in ~90 s; a fresh code follows in the daemon log",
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
                "expires in ~90 s; call signal_link again for a fresh code",
            )),
            None => ToolOutput::err(
                "no provisioning URL within 30 s (already linked, or the store is busy); see the log",
            ),
        })
    }
}

/// Arguments for [`SignalStatusTool`]: none.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct SignalStatusArgs {}

/// The 09 §4 snapshot as text.
pub struct SignalStatusTool;

#[async_trait::async_trait]
impl Tool for SignalStatusTool {
    const NAME: &'static str = "signal_status";
    const RISK: Risk = Risk::ReadOnly;
    type Args = SignalStatusArgs;

    fn description(&self) -> String {
        "Signal link/connection state, owner, allowed numbers and phone threads.".into()
    }

    async fn call(&self, _: SignalStatusArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Ok(Some(actor)) = ActorRef::<Signal>::lookup(SIGNAL_ACTOR) else {
            return Ok(ToolOutput::err("signal actor is not running"));
        };
        let s = actor.ask(Status).await?;
        Ok(ToolOutput::ok(render_status(&s)))
    }
}

/// Arguments for [`SignalOwnerSetTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct SignalOwnerSetArgs {
    /// Owner E.164 (`+15551234567`) written to `signal.owner`; owner-only commands come from it.
    pub owner: String,
}

/// Set or change `signal.owner` live without linking or unlinking.
pub struct SignalOwnerSetTool {
    rt: runtime::Runtime,
}

#[async_trait::async_trait]
impl Tool for SignalOwnerSetTool {
    const NAME: &'static str = "signal_owner_set";
    const RISK: Risk = Risk::Mutating;
    type Args = SignalOwnerSetArgs;

    fn description(&self) -> String {
        "Set or change the Signal owner E.164 phone number live (and in config) without linking or unlinking.".into()
    }

    async fn call(&self, args: SignalOwnerSetArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match set_owner(&self.rt, args.owner).await {
            Ok(res) => Ok(ToolOutput::ok(format!("owner: {}", res.owner))),
            Err(e) => Ok(ToolOutput::err(e)),
        }
    }
}

/// Plain-text rendering of a [`SignalStatus`].
pub fn render_status(s: &SignalStatus) -> String {
    let state = match &s.state {
        None => "unknown".to_owned(),
        Some(SignalEvent::LinkUrl { url, .. }) => format!("waiting for scan\n{}\n{url}", qr(url)),
        Some(SignalEvent::Linked { number }) => format!("linked as {number}"),
        Some(SignalEvent::Connected) => "connected".into(),
        Some(SignalEvent::Disconnected { retry_in_secs }) => {
            format!("disconnected; retry in {retry_in_secs} s")
        }
        Some(SignalEvent::Unlinked) => "unlinked; waiting to link".into(),
        Some(SignalEvent::NotLinked) => "not linked".into(),
        Some(SignalEvent::LinkExpired) => "link expired; press Link for a fresh code".into(),
        Some(SignalEvent::DaemonOnly) => "daemon only (runs in t --headless)".into(),
    };
    let mut out = format!(
        "state: {state}\nregistered: {}\nnumber: {}\nowner: {}\nallowed: {}\n",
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
    fn qr_fits_a_tool_card() {
        let url = "sgnl://linkdevice?uuid=AAAAAAAAAAAAAAAAAAAAAA&pub_key=BQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        // Payload must fit a real QR symbol at the same EC level link::qr uses (`EcLevel::L`).
        let code = qrcode::QrCode::with_error_correction_level(url, qrcode::EcLevel::L)
            .expect("Signal link URL must fit a QR code at EcLevel::L");
        let width = code.width();
        // link::qr renders Dense1x2 (2 module rows per line) with quiet_zone(false).
        let expected_lines = width.div_ceil(2);

        let s = qr(url);
        let lines: Vec<&str> = s.lines().collect();

        // (a) Fits a tool card (display columns / scalar values, not bytes).
        assert!(s.chars().count() < 2000, "chars={}", s.chars().count());
        assert!(lines.len() <= 40, "lines={}", lines.len());
        assert!(
            lines.iter().all(|l| l.chars().count() <= 80),
            "max line width={}",
            lines.iter().map(|l| l.chars().count()).max().unwrap_or(0),
        );

        // (b) Matches the expected QR geometry and only uses Dense1x2 half-block glyphs.
        assert_eq!(lines.len(), expected_lines, "width={width}");
        assert!(
            lines.iter().all(|l| l.chars().count() == width),
            "every QR row must be {width} columns wide",
        );
        assert!(
            s.chars().all(|c| matches!(c, '\n' | ' ' | '▀' | '▄' | '█')),
            "rendered QR must contain only half-block characters and newlines",
        );
    }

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
    async fn daemon_only_status_does_not_infer_registered_from_store_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("signal/presage.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"unpaired-store").unwrap();

        let actor = Signal::spawn(Signal {
            handle: None,
            cfg: SignalConfig::default(),
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        let st = actor.ask(Status).await.unwrap();
        assert_eq!(st.state, Some(SignalEvent::DaemonOnly));
        assert!(
            !st.registered,
            "daemon-only status must not treat presage.db existence as registered"
        );
        assert!(render_status(&st).contains("registered: false\n"));
    }

    #[test]
    fn render_status_uses_live_link_state_over_stale_registered_flag() {
        let pairing = SignalStatus {
            state: Some(SignalEvent::LinkUrl {
                url: "sgnl://linkdevice?uuid=u".into(),
                expires_at_ms: 0,
            }),
            registered: true,
            number: None,
            owner: String::new(),
            allowed: Vec::new(),
            threads: Vec::new(),
        };
        assert!(render_status(&pairing).contains("registered: false\n"));

        let unlinked = SignalStatus {
            state: Some(SignalEvent::Unlinked),
            registered: true,
            ..pairing.clone()
        };
        assert!(render_status(&unlinked).contains("registered: false\n"));

        let connected = SignalStatus {
            state: Some(SignalEvent::Connected),
            registered: false,
            ..pairing
        };
        assert!(render_status(&connected).contains("registered: true\n"));
    }

    static OWNER_RPC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn signal_owner_set_rpc_descriptor_matches_contract() {
        let descs = rpc_messaging::rpc_descriptors();
        let m = descs
            .methods
            .iter()
            .find(|m| m.name == "signal_owner_set")
            .expect("signal_owner_set descriptor");
        assert_eq!(m.owner, "signal");
        assert_eq!(m.audience, rpc_core::Audience::Owner);
        assert_eq!(m.params.len(), 1);
        assert_eq!(m.params[0].name, "owner");
        assert!(!m.params[0].optional);
    }

    #[tokio::test]
    async fn signal_owner_set_rejects_invalid_number() {
        use rpc_messaging::SignalMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let transport = mock::MockTransport::new();
        let cfg = SignalConfig {
            owner: "+15550001111".into(),
            ..SignalConfig::default()
        };
        let handle = channel::unstarted(Arc::new(transport), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = Signal::spawn(Signal {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        actor.register(SIGNAL_ACTOR).unwrap();

        let err = server
            .signal_owner_set("not-a-phone".into())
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
    async fn signal_owner_set_updates_config_status_and_live_is_owner() {
        use rpc_messaging::SignalMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let old_owner = "+15550001111";
        let new_owner_raw = "+1 (555) 777-8888";
        let new_owner = "+15557778888";
        let transport = mock::MockTransport::new();
        let cfg = SignalConfig {
            owner: old_owner.into(),
            ..SignalConfig::default()
        };
        let handle = channel::unstarted(Arc::new(transport), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = Signal::spawn(Signal {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        actor.register(SIGNAL_ACTOR).unwrap();

        assert!(chan.is_owner(old_owner));
        assert!(!chan.is_owner(new_owner));

        let res = server.signal_owner_set(new_owner_raw.into()).await.unwrap();
        assert_eq!(
            res,
            SignalOwner {
                owner: new_owner.into()
            }
        );

        // Config persisted.
        let yaml = std::fs::read_to_string(dir.path().join("config.yaml")).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed["signal"]["owner"].as_str(), Some(new_owner));

        // Status immediately reflects the new owner.
        let status = server.signal_status().await.unwrap();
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
    async fn signal_owner_set_preserves_linked_account_without_pairing_or_unlink() {
        use rpc_messaging::SignalMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let transport = mock::MockTransport::new();
        transport.set_account(Some(transport::Recipient {
            number: "+14092230336".into(),
            uuid: None,
        }));
        transport.script_connection(vec![], true);
        let cfg = SignalConfig {
            owner: "+15550001111".into(),
            ..SignalConfig::default()
        };
        let handle = channel::spawn(Arc::new(transport.clone()), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = Signal::spawn(Signal {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: dir.path().join("config.yaml"),
        });
        actor.register(SIGNAL_ACTOR).unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if server.signal_status().await.unwrap().is_live_linked() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("channel should connect as linked");

        let res = server
            .signal_owner_set("+15559990000".into())
            .await
            .unwrap();
        assert_eq!(res.owner, "+15559990000");

        let status = server.signal_status().await.unwrap();
        assert!(status.registered, "linked account must remain registered");
        assert!(
            status.is_live_linked(),
            "linked account must remain live linked"
        );
        assert_eq!(status.owner, "+15559990000");
        assert!(
            transport.is_registered().await.unwrap(),
            "transport must stay registered"
        );
        assert_eq!(transport.unlink_calls(), 0, "owner_set must never unlink");
        assert!(
            transport.linked_device_names().is_empty(),
            "owner_set must never start pairing"
        );
        assert!(chan.is_owner("+15559990000"));
        assert!(!chan.is_owner("+15550001111"));

        rt.shutdown.cancel();
        actor.kill();
        actor.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn signal_owner_set_on_linked_account_with_unset_owner() {
        use rpc_messaging::SignalMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.yaml");
        let initial_allowed_line = r#"  allowed: ["+15557770000"]"#;
        std::fs::write(
            &config_path,
            format!("signal:\n  owner: \"\"\n{initial_allowed_line}\n"),
        )
        .unwrap();

        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt.clone());
        let owner_number = "+15557770000";
        let owner_aci = uuid::Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        let transport = mock::MockTransport::new();
        transport.set_account(Some(transport::Recipient {
            number: "+14092230336".into(),
            uuid: None,
        }));
        transport.script_uuid(owner_number, owner_aci);
        transport.script_connection(vec![], true);
        let cfg = SignalConfig {
            owner: String::new(),
            allowed: vec![owner_number.into()],
            ..SignalConfig::default()
        };
        let handle = channel::spawn(Arc::new(transport.clone()), cfg.clone(), rt.clone());
        let chan = Arc::clone(&handle.chan);
        let actor = Signal::spawn(Signal {
            handle: Some(handle),
            cfg,
            data_dir: dir.path().to_path_buf(),
            config_path: config_path.clone(),
        });
        actor.register(SIGNAL_ACTOR).unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let st = server.signal_status().await.unwrap();
                if st.is_live_linked() && st.state == Some(SignalEvent::Connected) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("channel should connect as linked");

        // Before the call: status shows no owner and is_owner(anyone) is false.
        let status_before = server.signal_status().await.unwrap();
        assert!(status_before.registered);
        assert!(status_before.is_live_linked());
        assert_eq!(status_before.state, Some(SignalEvent::Connected));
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

        let incoming_before = transport.incoming_calls();
        let unlink_before = transport.unlink_calls();
        let cancel_link_before = transport.cancel_link_calls();
        let linked_names_before = transport.linked_device_names().len();

        let res = server.signal_owner_set(owner_number.into()).await.unwrap();
        assert_eq!(
            res,
            SignalOwner {
                owner: owner_number.into(),
            }
        );

        // Status reports the new owner and stays registered and live-linked.
        let status = server.signal_status().await.unwrap();
        assert_eq!(status.owner, owner_number);
        assert!(status.registered, "linked account must remain registered");
        assert!(
            status.is_live_linked(),
            "linked account must remain live linked"
        );
        assert_eq!(status.state, Some(SignalEvent::Connected));
        assert!(
            status.allowed.is_empty(),
            "live allowed list should exclude the owner"
        );
        assert!(
            transport.is_registered().await.unwrap(),
            "transport must stay registered"
        );

        // No new transport connect, pairing, cancel_link, or unlink operations.
        assert_eq!(
            transport.incoming_calls(),
            incoming_before,
            "owner_set must not reconnect incoming stream"
        );
        assert_eq!(
            transport.unlink_calls(),
            unlink_before,
            "owner_set must never unlink"
        );
        assert_eq!(
            transport.cancel_link_calls(),
            cancel_link_before,
            "owner_set must never cancel pairing"
        );
        assert_eq!(
            transport.linked_device_names().len(),
            linked_names_before,
            "owner_set must never start pairing"
        );

        // Live is_owner reflects the new owner immediately.
        assert!(chan.is_owner(owner_number));
        assert!(!chan.is_owner("+15550001111"));

        // config.yaml sets signal.owner and leaves signal.allowed untouched.
        let yaml = std::fs::read_to_string(&config_path).unwrap();
        assert!(
            yaml.lines().any(|l| l == initial_allowed_line),
            "signal.allowed line must not be rewritten or emptied:\n{yaml}"
        );
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed["signal"]["owner"].as_str(), Some(owner_number));
        assert_eq!(
            parsed["signal"]["allowed"],
            serde_yaml::Value::Sequence(vec![serde_yaml::Value::String(owner_number.into())])
        );

        // Being owner implies allowed even though set_owner removed the number
        // from the live allowed list: both is_allowed and resolve_sender work.
        assert!(
            chan.is_allowed(owner_number),
            "owner must still be allowed to message"
        );
        let resolved_pn = chan
            .resolve_sender(transport::Recipient {
                number: owner_number.into(),
                uuid: None,
            })
            .await;
        assert_eq!(resolved_pn.number, owner_number);
        assert!(chan.is_allowed(&resolved_pn.number));
        let resolved_aci = chan
            .resolve_sender(transport::Recipient {
                number: String::new(),
                uuid: Some(owner_aci),
            })
            .await;
        assert_eq!(resolved_aci.number, owner_number);
        assert_eq!(resolved_aci.uuid, Some(owner_aci));
        assert!(chan.is_allowed(&resolved_aci.number));

        rt.shutdown.cancel();
        actor.kill();
        actor.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn signal_owner_set_writes_config_when_actor_not_running() {
        use rpc_messaging::SignalMessagingApiServer as _;

        let _guard = OWNER_RPC_LOCK.lock().await;
        assert!(ActorRef::<Signal>::lookup(SIGNAL_ACTOR).unwrap().is_none());

        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = rpc_core::Server::new(rt);

        let res = server
            .signal_owner_set("1 555 222 3333".into())
            .await
            .unwrap();
        assert_eq!(res.owner, "+15552223333");

        let yaml = std::fs::read_to_string(dir.path().join("config.yaml")).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed["signal"]["owner"].as_str(), Some("+15552223333"));
    }
}
