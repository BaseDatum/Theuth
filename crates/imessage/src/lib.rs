//! Built-in iMessage channel frontend for the daemon (macOS, `ehmo/imsg`, design 258).
//!
//! Mirrors `crates/whatsapp` and `crates/signal`:
//! - [`contract`]: shared wire/status types, vault secret names (`imessage.*`), transport/host traits
//! - [`state`]: handle normalization, allowlist, thread bindings, echo suppression
//! - [`auth`]: Apple ID SRP-6a sign-in & 2FA via native masked `SecretRequestCard`, vault state bundle
//! - [`imsg_transport`]: real macOS `ehmo/imsg` transport (compiled when `target_os = "macos"` and `backend-imsg`)
//! - [`mock_transport`]: deterministic offline transport for unit tests and isolated live demos
//! - [`channel`]: inbound routing, slash commands, agent reply streaming, courier reconnect loop
//! - [`user`]: `message_user via=imessage` [`agent::UserSink`] delivery
//! - [`rpc_messaging`]: `imessage_*` owner-audience RPC methods
//! - [`settings_ui`]: status indicator and plain-text diagnostics

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

/// Apple ID sign-in, 2FA, BAA registration, and encrypted vault bundle sync.
pub mod auth;
/// Inbound routing, agent reply streaming, and APNs courier supervision.
pub mod channel;
/// Shared wire/config/status types, vault keys, and transport traits.
pub mod contract;
/// Real `ehmo/imsg` protocol transport (macOS + `backend-imsg`).
#[cfg(all(target_os = "macos", feature = "backend-imsg"))]
pub mod imsg_transport;
/// Deterministic offline transport for tests and isolated live demos.
pub mod mock_transport;
/// Messaging RPC methods and typed clients.
pub mod rpc_messaging;
/// Status indicators and plain-text summaries.
pub mod settings_ui;
/// Persistent config, handle normalization, allowlist, and thread bindings.
pub mod state;
/// `message_user via=imessage` [`agent::UserSink`] implementation.
pub mod user;

pub use contract::{
    CHANNEL_NAME, ChannelDeliverFile, ChannelDeliverParams, ChannelDeliverResult, ChannelState,
    DoctorReport, HostBridge, IMessageConfig, IMessageConfigPatch, IMessageOwner, IMessageStatus,
    IMessageTransport, InboundAttachment, InboundMsg, LoginResult, MAX_CHUNK_CHARS,
    SECRET_APPLE_ID, SECRET_PASSWORD, SECRET_PREFIX, SECRET_STATE_BUNDLE, SECRET_TWOFA,
    SendReceipt, TOOL_ALLOW, TOOL_OWNER_SET, TOOL_REMOVE_ALLOWED, TOOL_SIGN_IN, TOOL_STATUS,
    ThreadBinding, strings,
};

/// Registry name of the built-in iMessage actor.
pub const IMESSAGE_ACTOR: &str = "imessage";

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([rpc_messaging::rpc_module(server)])
        .expect("imessage RPC composition")
}

/// Bus event: iMessage authentication / APNs courier state change.
///
/// Uses a globally unique tag (`IMessageStateChanged`) so `rpc_compose::client_mirror`
/// never collides with `SignalEvent` or `WhatsAppEvent`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum IMessageEvent {
    /// Lifecycle state changed (e.g. `unconfigured` → `awaiting_two_factor` → `connected`).
    IMessageStateChanged {
        /// Lifecycle phase (`unconfigured`, `awaiting_two_factor`, `needs_registration`,
        /// `connecting`, `connected`, `disconnected`, `blocked`, `error`, `daemon_only`).
        phase: String,
        /// Active handle when connected (stripped on public wire).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        handle: Option<String>,
        /// Human-readable status or disconnect/block reason, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        reason: Option<String>,
        /// Reconnect backoff in seconds when disconnected.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
        retry_in_secs: Option<u64>,
    },
}

/// Map a raw transport or Apple error string into a short, non-sensitive public category
/// (`blocked`, `registration_needed`, `auth_failed`, `network`, or `unknown`).
#[must_use]
pub fn classify_error_reason(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    match trimmed {
        "blocked" => return "blocked",
        "auth_failed" => return "auth_failed",
        "network" => return "network",
        "registration_needed" => return "registration_needed",
        "unknown" => return "unknown",
        _ => {}
    }
    if channel::is_apple_blocked(trimmed) {
        return "blocked";
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("id-register")
        || lower.contains("ids_cert")
        || lower.contains("no registered handle")
        || lower.contains("not registered")
        || lower.contains("registration")
        || lower.contains("baa")
    {
        return "registration_needed";
    }
    if lower.contains("auth")
        || lower.contains("login")
        || lower.contains("password")
        || lower.contains("credential")
        || lower.contains("2fa")
        || lower.contains("two-factor")
        || lower.contains("two factor")
        || lower.contains("grandslam")
        || lower.contains("mme")
        || lower.contains("unauthorized")
        || lower.contains("401")
        || lower.contains("403")
        || lower.contains("sign in")
        || lower.contains("sign-in")
        || lower.contains("expired")
        || lower.contains("token")
    {
        return "auth_failed";
    }
    if lower.contains("network")
        || lower.contains("connect")
        || lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("eof")
        || lower.contains("reset")
        || lower.contains("broken pipe")
        || lower.contains("dns")
        || lower.contains("tls")
        || lower.contains("socket")
        || lower.contains("courier")
        || lower.contains("apns")
        || lower.contains("unreachable")
        || lower.contains("refused")
        || lower.contains("closed")
        || lower.contains("offline")
        || lower.contains("503")
        || lower.contains("502")
        || lower.contains("504")
    {
        return "network";
    }
    "unknown"
}

impl IMessageEvent {
    /// Convert a [`ChannelState`] transition into its wire [`IMessageEvent`].
    ///
    /// Public `reason` values are strictly mapped to short category labels
    /// (`blocked`, `auth_failed`, `network`, `registration_needed`, `unknown`) so raw
    /// transport or Apple error strings are never exposed on the event wire.
    #[must_use]
    pub fn from_state(state: &ChannelState) -> Self {
        let phase = channel::phase_name(state).to_owned();
        match state {
            ChannelState::Connected { handle } => Self::IMessageStateChanged {
                phase,
                handle: Some(handle.clone()),
                reason: None,
                retry_in_secs: None,
            },
            ChannelState::Disconnected {
                retry_in_secs,
                reason,
            } => Self::IMessageStateChanged {
                phase,
                handle: None,
                reason: Some(classify_error_reason(reason).to_owned()),
                retry_in_secs: Some(*retry_in_secs),
            },
            ChannelState::Blocked { .. } => Self::IMessageStateChanged {
                phase,
                handle: None,
                reason: Some("blocked".to_owned()),
                retry_in_secs: None,
            },
            ChannelState::Error { message } => Self::IMessageStateChanged {
                phase,
                handle: None,
                reason: Some(classify_error_reason(message).to_owned()),
                retry_in_secs: None,
            },
            ChannelState::Unconfigured
            | ChannelState::AwaitingTwoFactor { .. }
            | ChannelState::NeedsRegistration { .. }
            | ChannelState::Connecting
            | ChannelState::DaemonOnly => Self::IMessageStateChanged {
                phase,
                handle: None,
                reason: None,
                retry_in_secs: None,
            },
        }
    }
}

impl wire::WireEvent for IMessageEvent {
    const TOPIC: &'static str = "imessage.events";
    /// Strip the active handle on public wire; phase/status remains public.
    const STRIP: &'static [&'static str] = &["IMessageStateChanged.handle"];
}

/// Declare wire contracts before starting producers, even when disabled.
pub async fn declare_wire(rt: &runtime::Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<IMessageEvent>().await
}

// ---------------------------------------------------------------------------------------------
// Actor messages.

/// `ask` → [`IMessageStatus`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Status;

/// `ask` → `Result<(), String>`: trigger native masked Apple ID sign-in card.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SignIn;

/// `ask` → `Result<(), String>`: trigger native masked 6-digit 2FA card.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SubmitTwoFa;

/// `ask` → `Result<(), String>`: run one-time SEP BAA device registration and connect.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Register(pub Option<String>);

/// `ask` → `Result<String, String>`: verify live IDS registration without loopback.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Verify;

/// `ask` → `Result<(), String>`: sign out, wipe runtime state, delete `imessage.*` secrets.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SignOut;

/// `ask` → `Result<(), String>`: add an email or phone handle to `imessage.allowed`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Allow(pub String);

/// `ask` → `Result<(), String>`: remove a handle from `imessage.allowed`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoveAllowed(pub String);

/// `ask` → `Result<IMessageOwner, String>`: set `imessage.owner` live and in `config.yaml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetOwner(pub String);

/// `ask` → `Result<(), String>`: configure or clear the SEP BAA signer URL or command.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetBaaSigner(pub String);

const DAEMON_HINT: &str =
    "imessage runs in the daemon (t --headless); open Settings > Channels > iMessage";

fn yaml_str(s: &str) -> String {
    chat_common::yaml_str(s)
}

fn yaml_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| yaml_str(s)).collect();
    format!("[{}]", quoted.join(", "))
}

fn persist_owner_config(config_path: &Path, raw: &str) -> Result<String, String> {
    let norm = state::normalize_handle(raw)?;
    runtime::write_config_value(config_path, CHANNEL_NAME, "owner", &yaml_str(&norm))
        .map_err(|e| format!("write {}: {e}", config_path.display()))?;
    Ok(norm)
}

/// The `"imessage"` actor: control surface for the channel (daemon) or terminal-mode stand-in.
#[derive(kameo::Actor)]
pub struct IMessage {
    handle: Option<channel::Handle>,
    cfg: IMessageConfig,
    data_dir: PathBuf,
    config_path: PathBuf,
}

impl IMessage {
    fn persist_allowed(&self) -> Result<(), String> {
        runtime::write_config_value(
            &self.config_path,
            CHANNEL_NAME,
            "allowed",
            &yaml_list(&self.cfg.allowed),
        )
        .map_err(|e| format!("write {}: {e}", self.config_path.display()))
    }

    fn persist_baa_signer(&self) -> Result<(), String> {
        let cmd_yaml = match self
            .cfg
            .baa_signer_cmd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(cmd) => yaml_str(cmd),
            None => "~".to_owned(),
        };
        let url_yaml = match self
            .cfg
            .baa_signer_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(url) => yaml_str(url),
            None => "~".to_owned(),
        };
        runtime::write_config_value(&self.config_path, CHANNEL_NAME, "baa_signer_cmd", &cmd_yaml)
            .map_err(|e| format!("write {}: {e}", self.config_path.display()))?;
        runtime::write_config_value(&self.config_path, CHANNEL_NAME, "baa_signer_url", &url_yaml)
            .map_err(|e| format!("write {}: {e}", self.config_path.display()))?;
        Ok(())
    }
}

impl Message<Status> for IMessage {
    type Reply = IMessageStatus;

    async fn handle(&mut self, _: Status, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.status().await,
            None => {
                let st = state::IMessageState::load_with_config(
                    &self.data_dir.join(CHANNEL_NAME),
                    &self.cfg,
                );
                let baa_signer = st
                    .config
                    .baa_signer_cmd
                    .clone()
                    .or_else(|| st.config.baa_signer_url.clone());
                IMessageStatus {
                    state: ChannelState::DaemonOnly,
                    apple_id_masked: None,
                    self_handle: st.config.self_handle.clone(),
                    owner: (!st.config.owner.is_empty()).then(|| st.config.owner.clone()),
                    allowed: st.config.allowed.clone(),
                    threads: st.threads.values().cloned().collect(),
                    doctor: DoctorReport::default(),
                    baa_signer,
                    sent_count: 0,
                    received_count: 0,
                }
            }
        }
    }
}

impl Message<SignIn> for IMessage {
    type Reply = Result<(), String>;

    async fn handle(&mut self, _: SignIn, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.sign_in().await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<SubmitTwoFa> for IMessage {
    type Reply = Result<(), String>;

    async fn handle(&mut self, _: SubmitTwoFa, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.submit_twofa().await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<Register> for IMessage {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Register, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.register(m.0).await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<Verify> for IMessage {
    type Reply = Result<String, String>;

    async fn handle(&mut self, _: Verify, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.verify().await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<SignOut> for IMessage {
    type Reply = Result<(), String>;

    async fn handle(&mut self, _: SignOut, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        match &self.handle {
            Some(h) => h.sign_out().await,
            None => Err(DAEMON_HINT.into()),
        }
    }
}

impl Message<Allow> for IMessage {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Allow, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let norm = match &self.handle {
            Some(h) => h.allow(&m.0)?,
            None => {
                let norm = state::normalize_handle(&m.0)?;
                if !self.cfg.owner.is_empty() && norm == self.cfg.owner {
                    return Err(strings::ERR_OWNER_IS_ALREADY_OWNER.into());
                }
                norm
            }
        };
        if !self.cfg.allowed.contains(&norm) {
            self.cfg.allowed.push(norm);
        }
        self.persist_allowed()
    }
}

impl Message<RemoveAllowed> for IMessage {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveAllowed,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let norm = match &self.handle {
            Some(h) => h.remove_allowed(&m.0)?,
            None => {
                let norm = state::normalize_handle(&m.0)?;
                if !self.cfg.allowed.contains(&norm) {
                    return Err(strings::ERR_HANDLE_NOT_ALLOWED.into());
                }
                norm
            }
        };
        self.cfg.allowed.retain(|a| *a != norm);
        self.persist_allowed()
    }
}

impl Message<SetOwner> for IMessage {
    type Reply = Result<IMessageOwner, String>;

    async fn handle(&mut self, m: SetOwner, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let owner = persist_owner_config(&self.config_path, &m.0)?;
        self.cfg.owner = owner.clone();
        self.cfg.allowed.retain(|a| *a != owner);
        if let Some(h) = &self.handle {
            let _ = h.set_owner(&owner);
        }
        let _ = self.persist_allowed();
        Ok(IMessageOwner { owner })
    }
}

impl Message<SetBaaSigner> for IMessage {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: SetBaaSigner, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let trimmed = m.0.trim();
        if trimmed.is_empty() {
            self.cfg.baa_signer_cmd = None;
            self.cfg.baa_signer_url = None;
        } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            self.cfg.baa_signer_url = Some(trimmed.to_owned());
            self.cfg.baa_signer_cmd = None;
        } else {
            self.cfg.baa_signer_cmd = Some(trimmed.to_owned());
            self.cfg.baa_signer_url = None;
        }
        if let Some(h) = &self.handle {
            h.set_baa_signer(trimmed)?;
        } else {
            let mut st = state::IMessageState::load(&self.data_dir.join(CHANNEL_NAME));
            st.set_baa_signer(trimmed)?;
        }
        self.persist_baa_signer()
    }
}

/// Validate `owner` (email or E.164 phone), persist `imessage.owner` to `config.yaml`, and
/// update the running `"imessage"` actor (if any) without signing out.
pub async fn set_owner(rt: &runtime::Runtime, owner: String) -> Result<IMessageOwner, String> {
    let normalized = state::normalize_handle(&owner)?;
    match ActorRef::<IMessage>::lookup(IMESSAGE_ACTOR) {
        Ok(Some(actor)) => match actor.ask(SetOwner(normalized.clone())).await {
            Ok(res) => return Ok(res),
            Err(kameo::error::SendError::ActorNotRunning(_)) => {}
            Err(e) => return Err(e.to_string()),
        },
        Ok(None) => {}
        Err(e) => return Err(e.to_string()),
    }
    let config_path = rt.data_dir.join("config.yaml");
    let owner = persist_owner_config(&config_path, &normalized)?;
    Ok(IMessageOwner { owner })
}

// ---------------------------------------------------------------------------------------------
// Transport selection and Plugin implementation.

fn mock_env_enabled() -> bool {
    std::env::var("THEUTH_IMESSAGE_MOCK")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn mock_enabled(cfg: &IMessageConfig) -> bool {
    cfg.mock || mock_env_enabled()
}

fn default_transport(data_dir: &Path, cfg: &IMessageConfig) -> Arc<dyn IMessageTransport> {
    let imsg_dir = data_dir.join(CHANNEL_NAME);
    if mock_enabled(cfg) {
        let handle = cfg
            .self_handle
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("mailto:imessage-mock@theuth.local");
        let ops_log = Some(imsg_dir.join("mock_ops.jsonl"));
        tracing::info!(handle, "imessage: using MockTransport (mock mode enabled)");
        return Arc::new(mock_transport::MockTransport::ready(handle, ops_log));
    }

    #[cfg(all(target_os = "macos", feature = "backend-imsg"))]
    {
        Arc::new(imsg_transport::ImsgTransport::new(imsg_dir.join("runtime")))
    }

    #[cfg(not(all(target_os = "macos", feature = "backend-imsg")))]
    {
        Arc::new(UnsupportedOsTransport)
    }
}

#[cfg(not(all(target_os = "macos", feature = "backend-imsg")))]
struct UnsupportedOsTransport;

#[cfg(not(all(target_os = "macos", feature = "backend-imsg")))]
impl IMessageTransport for UnsupportedOsTransport {
    fn doctor(&self) -> DoctorReport {
        DoctorReport {
            summary: "iMessage backend is only available on macOS with feature `backend-imsg`"
                .into(),
            ..DoctorReport::default()
        }
    }
    fn login(&self, _: &str, _: &str) -> Result<LoginResult, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn submit_2fa(&self, _: &str, _: &str, _: &str) -> Result<LoginResult, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn register_device(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<String, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn verify_registration(&self, _: bool) -> Result<String, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn connect(&self) -> Result<String, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn poll(&self, _: u64, _: &Path) -> Result<Vec<InboundMsg>, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn send_text(&self, _: &str, _: &str) -> Result<SendReceipt, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn send_file(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<SendReceipt, String> {
        Err("iMessage is only supported on macOS".into())
    }
    fn send_typing(&self, _: &str, _: bool) -> Result<(), String> {
        Ok(())
    }
    fn sign_out(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The built-in iMessage plugin. `channel: true` (headless hub) starts the APNs courier
/// and registers the `UserSink`; `channel: false` registers the control actor and tools only.
pub struct IMessagePlugin {
    /// Run the receive/send channel (daemon hub mode).
    pub channel: bool,
}

#[async_trait::async_trait]
impl runtime::Plugin for IMessagePlugin {
    fn name(&self) -> &'static str {
        CHANNEL_NAME
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let mut patch: IMessageConfigPatch = rt.section(CHANNEL_NAME).unwrap_or_else(|e| {
            tracing::debug!("no [imessage] config section, using defaults: {e}");
            IMessageConfigPatch::default()
        });
        if mock_env_enabled() {
            patch.mock = Some(true);
        }
        let imessage_dir = rt.data_dir.join(CHANNEL_NAME);
        let cfg = state::IMessageState::load_with_patch(&imessage_dir, &patch).config;
        if !cfg.enabled {
            tracing::info!("imessage disabled by config");
            return Ok(());
        }
        let config_path = rt.data_dir.join("config.yaml");

        let handle = self.channel.then(|| {
            let transport = default_transport(&rt.data_dir, &cfg);
            channel::spawn_with_patch(transport, patch, rt.clone())
        });
        let sink = handle.clone();
        let actor = IMessage::spawn(IMessage {
            handle,
            cfg,
            data_dir: rt.data_dir.clone(),
            config_path,
        });
        actor.register(IMESSAGE_ACTOR)?;
        rt.release_on_scope_stop(actor);
        if sink.is_some() {
            agent::unregister_sink_on_scope_stop(rt, CHANNEL_NAME);
        }

        let rt = rt.clone();
        tokio::spawn(async move {
            let Some(reg) = rt
                .lookup_when::<tools::ToolRegistry>(tools::REGISTRY_ACTOR)
                .await
            else {
                return;
            };
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(IMessageStatusTool)))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(IMessageSignInTool {
                    rt: rt.clone(),
                })))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(IMessageOwnerSetTool {
                    rt: rt.clone(),
                })))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(IMessageAllowTool)))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(IMessageRemoveAllowedTool)))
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

// ---------------------------------------------------------------------------------------------
// Agent tools: imessage_status, imessage_sign_in, imessage_owner_set, imessage_allow,
// imessage_remove_allowed.

/// Arguments for [`IMessageStatusTool`]: none.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct IMessageStatusArgs {}

/// Inspect iMessage connection state, masked Apple ID, doctor report, trust lists, and threads.
pub struct IMessageStatusTool;

#[async_trait::async_trait]
impl Tool for IMessageStatusTool {
    const NAME: &'static str = TOOL_STATUS;
    const RISK: Risk = Risk::ReadOnly;
    type Args = IMessageStatusArgs;

    fn description(&self) -> String {
        "iMessage connection state, masked Apple ID, certificate health, owner, allowed handles, and active threads.".into()
    }

    async fn call(&self, _: IMessageStatusArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let Ok(Some(actor)) = ActorRef::<IMessage>::lookup(IMESSAGE_ACTOR) else {
            return Ok(ToolOutput::ok("imessage is not running"));
        };
        let st = actor.ask(Status).await?;
        let text = settings_ui::render_text_fallback(&st);
        Ok(ToolOutput::ok(text))
    }
}

/// Arguments for [`IMessageSignInTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct IMessageSignInArgs {
    /// Optional owner handle (email or E.164 phone) written to `imessage.owner` before sign-in.
    pub owner: Option<String>,
}

/// Start Apple ID sign-in through the native masked `SecretRequestCard`.
pub struct IMessageSignInTool {
    rt: runtime::Runtime,
}

#[async_trait::async_trait]
impl Tool for IMessageSignInTool {
    const NAME: &'static str = TOOL_SIGN_IN;
    const RISK: Risk = Risk::Mutating;
    type Args = IMessageSignInArgs;

    fn description(&self) -> String {
        "Start iMessage Apple ID sign-in via the native masked SecretRequestCard (passwords are never read in chat). Optionally sets the owner handle.".into()
    }

    async fn call(&self, args: IMessageSignInArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        if let Some(owner) = args.owner
            && let Err(e) = set_owner(&self.rt, owner).await
        {
            return Ok(ToolOutput::err(e));
        }
        let Ok(Some(actor)) = ActorRef::<IMessage>::lookup(IMESSAGE_ACTOR) else {
            return Ok(ToolOutput::err("imessage actor is not running"));
        };
        Ok(match actor.ask(SignIn).await {
            Ok(()) => {
                let st = actor.ask(Status).await?;
                ToolOutput::ok(channel::format_status_line(&st))
            }
            Err(e) => ToolOutput::err(e.to_string()),
        })
    }
}

/// Arguments for [`IMessageOwnerSetTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct IMessageOwnerSetArgs {
    /// Owner iMessage handle (email like `alice@example.com` or E.164 phone like `+15551234567`).
    pub owner: String,
}

/// Set or change `imessage.owner` live and in `config.yaml` without signing out.
pub struct IMessageOwnerSetTool {
    rt: runtime::Runtime,
}

#[async_trait::async_trait]
impl Tool for IMessageOwnerSetTool {
    const NAME: &'static str = TOOL_OWNER_SET;
    const RISK: Risk = Risk::Mutating;
    type Args = IMessageOwnerSetArgs;

    fn description(&self) -> String {
        "Set or change the iMessage owner handle (email or E.164 phone) live and in config without signing out.".into()
    }

    async fn call(&self, args: IMessageOwnerSetArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(match set_owner(&self.rt, args.owner).await {
            Ok(IMessageOwner { owner }) => ToolOutput::ok(format!("iMessage owner set to {owner}")),
            Err(e) => ToolOutput::err(e),
        })
    }
}

/// Arguments for [`IMessageAllowTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct IMessageAllowArgs {
    /// Email or E.164 phone handle to allow to message theuth over iMessage.
    pub handle: String,
}

/// Add a handle to `imessage.allowed`.
pub struct IMessageAllowTool;

#[async_trait::async_trait]
impl Tool for IMessageAllowTool {
    const NAME: &'static str = TOOL_ALLOW;
    const RISK: Risk = Risk::Mutating;
    type Args = IMessageAllowArgs;

    fn description(&self) -> String {
        "Allow an email or E.164 phone handle to talk to theuth over iMessage.".into()
    }

    async fn call(&self, args: IMessageAllowArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let Ok(Some(actor)) = ActorRef::<IMessage>::lookup(IMESSAGE_ACTOR) else {
            return Ok(ToolOutput::err("imessage actor is not running"));
        };
        let norm = match state::normalize_handle(&args.handle) {
            Ok(h) => h,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        Ok(match actor.ask(Allow(norm.clone())).await {
            Ok(()) => ToolOutput::ok(format!("Allowed iMessage handle {norm}")),
            Err(e) => ToolOutput::err(e.to_string()),
        })
    }
}

/// Arguments for [`IMessageRemoveAllowedTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct IMessageRemoveAllowedArgs {
    /// Email or E.164 phone handle to remove from `imessage.allowed`.
    pub handle: String,
}

/// Remove a handle from `imessage.allowed`.
pub struct IMessageRemoveAllowedTool;

#[async_trait::async_trait]
impl Tool for IMessageRemoveAllowedTool {
    const NAME: &'static str = TOOL_REMOVE_ALLOWED;
    const RISK: Risk = Risk::Mutating;
    type Args = IMessageRemoveAllowedArgs;

    fn description(&self) -> String {
        "Remove an email or E.164 phone handle from the iMessage allowed list.".into()
    }

    async fn call(&self, args: IMessageRemoveAllowedArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let Ok(Some(actor)) = ActorRef::<IMessage>::lookup(IMESSAGE_ACTOR) else {
            return Ok(ToolOutput::err("imessage actor is not running"));
        };
        let norm = match state::normalize_handle(&args.handle) {
            Ok(h) => h,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        Ok(match actor.ask(RemoveAllowed(norm.clone())).await {
            Ok(()) => ToolOutput::ok(format!("Removed iMessage handle {norm}")),
            Err(e) => ToolOutput::err(e.to_string()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use figment::providers::Format as _;

    #[test]
    fn imessage_event_external_view_strips_handle_and_classifies_reasons() {
        let desc = wire::EventDescriptor::of::<IMessageEvent>();

        let connected = IMessageEvent::from_state(&ChannelState::Connected {
            handle: "mailto:bot@example.com".into(),
        });
        let raw_val = serde_json::to_value(&connected).unwrap();
        assert_eq!(raw_val["type"], "IMessageStateChanged");
        assert_eq!(raw_val["phase"], "connected");
        assert_eq!(raw_val["handle"], "mailto:bot@example.com");

        let external = desc
            .external_view(&raw_val)
            .expect("connected event is public");
        assert_eq!(external["type"], "IMessageStateChanged");
        assert_eq!(external["phase"], "connected");
        assert!(
            external.get("handle").is_none(),
            "external_view must strip handle, got {external}"
        );

        let disconn = IMessageEvent::from_state(&ChannelState::Disconnected {
            retry_in_secs: 5,
            reason: "TLS handshake EOF on courier 17.57.144.83:5223".into(),
        });
        let disconn_val = serde_json::to_value(&disconn).unwrap();
        assert_eq!(disconn_val["reason"], "network");
        assert_eq!(disconn_val["retry_in_secs"], 5);

        let blocked = IMessageEvent::from_state(&ChannelState::Blocked {
            reason: "Apple IDS status=6005 for dsid=99999".into(),
        });
        assert_eq!(serde_json::to_value(&blocked).unwrap()["reason"], "blocked");

        let auth_err = IMessageEvent::from_state(&ChannelState::Error {
            message: "GrandSlam SRP login failed: 401 unauthorized".into(),
        });
        assert_eq!(
            serde_json::to_value(&auth_err).unwrap()["reason"],
            "auth_failed"
        );

        let reg_err = IMessageEvent::from_state(&ChannelState::Error {
            message: "missing ids_cert.der; run id-register".into(),
        });
        assert_eq!(
            serde_json::to_value(&reg_err).unwrap()["reason"],
            "registration_needed"
        );

        let unknown_err = IMessageEvent::from_state(&ChannelState::Error {
            message: "unexpected internal state xyz".into(),
        });
        assert_eq!(
            serde_json::to_value(&unknown_err).unwrap()["reason"],
            "unknown"
        );
    }

    #[tokio::test]
    async fn actor_manages_owner_allowlist_and_baa_signer_in_config() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.yaml");
        let actor = IMessage::spawn(IMessage {
            handle: None,
            cfg: IMessageConfig::default(),
            data_dir: dir.path().to_path_buf(),
            config_path: config_path.clone(),
        });

        let owner = actor
            .ask(SetOwner("Owner@Example.com".into()))
            .await
            .unwrap();
        assert_eq!(owner.owner, "mailto:owner@example.com");

        actor.ask(Allow("+1 (555) 123-4567".into())).await.unwrap();
        actor
            .ask(SetBaaSigner("https://baa.internal/sign".into()))
            .await
            .unwrap();

        let status = actor.ask(Status).await.unwrap();
        assert_eq!(status.state, ChannelState::DaemonOnly);
        assert_eq!(status.owner.as_deref(), Some("mailto:owner@example.com"));
        assert_eq!(status.allowed, vec!["tel:+15551234567"]);
        assert_eq!(
            status.baa_signer.as_deref(),
            Some("https://baa.internal/sign")
        );

        let yaml = std::fs::read_to_string(&config_path).unwrap();
        assert!(yaml.contains("mailto:owner@example.com"));
        assert!(yaml.contains("tel:+15551234567"));
        assert!(yaml.contains("https://baa.internal/sign"));

        // Clearing BAA signer persists `~` in config.yaml and survives reload.
        actor.ask(SetBaaSigner(String::new())).await.unwrap();
        let cleared_status = actor.ask(Status).await.unwrap();
        assert_eq!(cleared_status.baa_signer, None);

        let patch: IMessageConfigPatch = figment::Figment::new()
            .merge(figment::providers::Yaml::file(&config_path))
            .extract_inner(CHANNEL_NAME)
            .unwrap();
        let reloaded =
            state::IMessageState::load_with_patch(&dir.path().join(CHANNEL_NAME), &patch);
        assert_eq!(reloaded.config.baa_signer_cmd, None);
        assert_eq!(reloaded.config.baa_signer_url, None);

        actor
            .ask(RemoveAllowed("+15551234567".into()))
            .await
            .unwrap();
        let after = actor.ask(Status).await.unwrap();
        assert!(after.allowed.is_empty());
    }
}
