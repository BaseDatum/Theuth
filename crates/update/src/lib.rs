//! Update plugin: check the release manifest, verify, replace `theuth` on disk;
//! never ask (design doc 39).
//!
//! Public surface consumed by other plugins:
//! - commands on the [`UPDATE_ACTOR`] actor ([`UpdateActor`]): [`Status`]
//! - events: [`UpdateReady`]
//! - [`run_once`] for `t --update`

/// Pure install-kind detection and updateability evaluation.
pub mod detect;
/// Pluggable per-kind installers and detached restarters.
pub mod installer;
/// Per-node update status (`node_update_status` / `node_update_status_all`).
pub mod node_status;
/// Settings RPC methods and typed clients.
pub mod rpc_settings;
/// Engine-side relay stage reporter (STAGE CONTRACT v2).
pub mod stage;

pub use detect::{
    Flavor, InstallKind, InstallProbe, MockInstallProbe, SystemInstallProbe, Updateability,
    detect_install_kind, evaluate_updateability, flavored_platform_key, platform_key_for,
};
pub use node_status::{NodeUpdateState, NodeUpdateStatus};

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([rpc_settings::rpc_module(server)]).expect("update RPC composition")
}

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use base64::Engine as _;
use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use minisign_verify::{PublicKey, Signature};
use runtime::Runtime;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;

/// Registry name of the [`UpdateActor`].
pub const UPDATE_ACTOR: &str = "update";

/// Primary release manifest on GitHub Releases (39 §3.1).
pub const GITHUB_URL: &str =
    "https://github.com/BaseDatum/Theuth/releases/latest/download/latest.json";

/// Secondary release manifest on Wasabi S3 (39 §3.1).
pub const WASABI_URL: &str = "https://s3.us-central-1.wasabisys.com/theuth-releases/latest.json";

/// Tertiary release manifest on self-hosted S3 (39 §3.1).
pub const S3_URL: &str = "https://s3.rwx.dev/theuth/releases/latest.json";

/// Dev channel release manifest on self-hosted S3.
pub const DEV_URL: &str = "https://s3.rwx.dev/theuth/releases/latest-dev.json";

/// Default release manifest endpoints, tried in order (GitHub Releases -> Wasabi S3 -> self-hosted S3).
pub const DEFAULT_URLS: &[&str] = &[GITHUB_URL, WASABI_URL, S3_URL];

/// Primary manifest URL (39 §3.1). Kept for callers expecting `update::URL`;
/// `update.url` overrides the default fallback chain.
pub const URL: &str = GITHUB_URL;

/// The minisign public key every payload is verified against (39 §5.1), in
/// Tauri's encoding (the `.pub` file, base64). Shared with the desktop's
/// `tauri.conf.json` by value; the release script checks the two match.
pub const PUBKEY: &str = include_str!("../pubkey.txt");

/// Optional ML-DSA-65 release public key (design 241 §3.4).
///
/// Empty until the owner generates the release keypair with
/// `cargo run -p pqsig --example release_keygen` and commits the public key
/// here; while empty, post-quantum verification is a no-op.
pub const PUBKEY_PQ: &str = include_str!("../pubkey_pq.txt");

/// Delay before the first check after start (39 §9).
const FIRST_CHECK: Duration = Duration::from_secs(60);
/// Default interval between manifest checks (39 §9).
const EVERY: Duration = Duration::from_secs(30 * 60);
/// Upper bound of the per-tick jitter added to [`EVERY`] (39 §9).
const JITTER_SECS: u64 = 120;
/// Safe lower bound for `update.interval_secs`.
const MIN_INTERVAL_SECS: u64 = 60;
/// Cadence for checking restart readiness once an update is applied on disk on
/// a managed daemon (39 §3.4), without re-fetching the network manifest.
const IDLE_POLL: Duration = Duration::from_secs(30);
/// Connect and read timeout on every request (39 §3.2 step 1).
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// A service daemon exits for restart only after this long without a turn (39 §3.4).
const IDLE_BEFORE_EXIT: Duration = Duration::from_secs(10 * 60);
/// `brew upgrade` budget (39 §3.2 step H).
const BREW_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// `EX_TEMPFAIL`: non-zero, so launchd/systemd restart the daemon (39 §3.4).
const EXIT_RESTART: i32 = 75;

/// Release channel for self-updates (`update.channel`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    /// Production releases (`latest.json`).
    #[default]
    Stable,
    /// Pre-release dev builds (`latest-dev.json`) plus newer stable releases.
    Dev,
}

impl UpdateChannel {
    /// Canonical lowercase name (`"stable"` or `"dev"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Dev => "dev",
        }
    }
}

impl std::fmt::Display for UpdateChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for UpdateChannel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "dev" => Ok(Self::Dev),
            _ => Err(format!("update channel: {s:?} is not stable | dev")),
        }
    }
}

/// Current self-update settings returned by `update_settings_get` and `update_settings_set`.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct UpdateSettings {
    /// Active release channel (`"stable"` or `"dev"`).
    pub channel: UpdateChannel,
    /// Whether background self-updates are enabled.
    pub enabled: bool,
}

/// `update:` config section (39 §7).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// `false`: the harness never touches the network for this.
    pub enabled: bool,
    /// Optional single manifest URL override (e.g. a scratch bucket or local mock).
    /// When unset (`None` or blank), channel endpoints are tried in order.
    pub url: Option<String>,
    /// Optional override for the manifest check interval in seconds.
    /// Defaults to [`EVERY`] (30 min); clamped to a minimum of 60 s.
    #[serde(default)]
    pub interval_secs: Option<u64>,
    /// Release channel (`stable` | `dev`). Defaults to `stable`.
    #[serde(default)]
    pub channel: UpdateChannel,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            url: None,
            interval_secs: None,
            channel: UpdateChannel::Stable,
        }
    }
}

impl UpdateConfig {
    /// Trimmed explicit `update.url` override, if configured and non-empty.
    pub fn custom_url(&self) -> Option<&str> {
        self.url.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }

    /// Manifest URLs to try in order.
    ///
    /// When `url` is explicitly configured, returns only that single URL with no
    /// fallback regardless of `channel`. Otherwise returns [`DEFAULT_URLS`] on
    /// `stable`, or [`DEV_URL`] followed by [`DEFAULT_URLS`] on `dev`.
    pub fn endpoints(&self) -> Vec<&str> {
        if let Some(url) = self.custom_url() {
            return vec![url];
        }
        match self.channel {
            UpdateChannel::Stable => DEFAULT_URLS.to_vec(),
            UpdateChannel::Dev => {
                let mut urls = Vec::with_capacity(1 + DEFAULT_URLS.len());
                urls.push(DEV_URL);
                urls.extend_from_slice(DEFAULT_URLS);
                urls
            }
        }
    }

    /// Interval between manifest checks: `interval_secs` clamped to at least
    /// 60 s, or [`EVERY`] (30 min) when unset.
    pub fn check_interval(&self) -> Duration {
        match self.interval_secs {
            Some(secs) => Duration::from_secs(secs.max(MIN_INTERVAL_SECS)),
            None => EVERY,
        }
    }
}

/// Event: a newer version was verified and is on disk (`applied: true`), or
/// exists but the binary's directory is not writable (`applied: false`)
/// (39 §3.2). Published once per version.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct UpdateReady {
    /// The version that is ready (`0.2.0`).
    pub version: String,
    /// `true`: the next start of `theuth` runs it. `false`: `t --update`
    /// (with `sudo`) installs it.
    pub applied: bool,
}

impl wire::WireEvent for UpdateReady {
    const TOPIC: &'static str = "update.ready";
    const VERSION: u32 = 1;
}

/// Phase of an in-flight remote or local self-update (`update.progress`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    /// Checking release manifests.
    Checking,
    /// Downloading the release payload.
    Downloading,
    /// Verifying cryptographic signatures and integrity.
    Verifying,
    /// Staging and atomically swapping the binary or bundle.
    Installing,
    /// Scheduling a detached engine restart into the installed release.
    Restarting,
    /// Completed with no restart needed (e.g. already up to date).
    Done,
    /// Update failed; the previous binary remains intact.
    Failed,
}

/// Additive wire event emitted during `update_apply` so remote callers over the
/// mesh can track progress phases (`update.progress`).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct UpdateProgress {
    /// Current update lifecycle phase.
    pub phase: UpdatePhase,
    /// Target (or current) release version when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub version: Option<String>,
    /// Human-readable status or error detail.
    pub message: String,
}

impl wire::WireEvent for UpdateProgress {
    const TOPIC: &'static str = "update.progress";
    const VERSION: u32 = 1;
}

/// Declare wire contracts before starting producers, including disabled services.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<UpdateReady>().await?;
    rt.register_wire_event::<UpdateProgress>().await
}

/// Outcome status for `update_apply`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UpdateApplyStatus {
    /// Already running the latest same-major release.
    UpToDate,
    /// A newer release is in place on disk and the managed daemon is restarting into it.
    Applied,
}

/// Result of the `update_apply` RPC.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct UpdateApplyResult {
    /// Whether an update was applied or the engine is already up to date.
    pub status: UpdateApplyStatus,
    /// Running version before applying.
    pub from: String,
    /// Version installed on disk (`None` when `up_to_date`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub to: Option<String>,
    /// `true` when the managed daemon is draining and exiting (`75`) to restart.
    pub restarting: bool,
}

/// `ask` → `Option<UpdateReady>`: the latest event, if any (39 §4.3).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status;

/// Outcome of asking [`UpdateActor`] whether a managed daemon should exit for
/// restart now or keep polling on [`IDLE_POLL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, kameo::Reply)]
enum RestartDecision {
    /// Ready to drain and exit with [`EXIT_RESTART`].
    Restart,
    /// Applied update is pending on a managed daemon, waiting for the
    /// idle/unattached window.
    WaitIdle,
    /// Nothing applied, or not under a service manager.
    None,
}

/// Deduplication key for the `INFO` log emitted while a managed daemon waits
/// for the restart window (changes only on version or state transition, never
/// on the ticking idle countdown).
#[derive(Clone, Debug, PartialEq, Eq)]
enum WaitReason {
    UnknownAttached,
    Blocked {
        attached: usize,
        active_turns: usize,
        idle_pending: bool,
    },
}

/// `ask` (internal, from the tick task) → [`RestartDecision`]: carries what a
/// manifest check found; the actor publishes it when it is news, then checks
/// restart readiness (39 §3.4).
struct Landed(Option<UpdateReady>);

/// `ask` (internal, from the tick task on [`IDLE_POLL`]) → [`RestartDecision`]:
/// re-checks restart readiness without touching the network.
struct ShouldRestart;

/// `ask` (internal, from `update_apply`) → `Result<ApplyContext, String>`: validates that
/// remote apply is enabled and snapshots the config and current applied version.
struct PreflightApply;

#[derive(Clone, kameo::Reply)]
struct ApplyContext {
    rt: Runtime,
    cfg: UpdateConfig,
    already_applied: Option<String>,
    apply_lock: Arc<tokio::sync::Mutex<()>>,
    restarting: bool,
    probe: Arc<dyn InstallProbe>,
    kind: InstallKind,
    installer: Arc<dyn installer::Installer>,
    restarter: Arc<dyn installer::Restarter>,
    current_override: Option<Version>,
    pubkey_b64: String,
    pubkey_pq: String,
}

/// `ask` (internal) → [`LocalStatusSnapshot`]: immediate in-memory snapshot for
/// `node_update_status` without blocking the actor mailbox on network I/O.
pub(crate) struct LocalStatusSnapshotReq;

#[derive(Clone, kameo::Reply)]
pub(crate) struct LocalStatusSnapshot {
    pub status: NodeUpdateStatus,
    pub check_ctx: Option<(Arc<dyn installer::Installer>, installer::InstallContext)>,
}

/// `ask` (internal) → `()`: cache a freshly discovered `latest_version` on the actor.
pub(crate) struct RecordLatest(pub Option<String>);

/// `ask` (internal) → [`NodeUpdateStatus`]: cached local status without triggering a network check.
pub struct LocalNodeStatus;

/// `ask` (internal, from `update_apply`) → `bool`: records any newly observed [`UpdateReady`]
/// and claims the single restart trigger (`true` iff the caller should spawn drain + exit 75).
struct CommitApply(Option<UpdateReady>);

/// `ask` (internal, from [`installer::SystemRestarter`]) → `()`: clears `restarting` and `ready`
/// if a delegated desktop-host install handoff fails before shutdown so the node can report
/// failure and accept a retry instead of staying stuck in `Updating`.
pub(crate) struct ResetRestart;

/// `ask` → [`UpdateSettings`]: current live channel and enabled state.
pub struct GetSettings;

/// `ask` → [`UpdateSettings`]: update the live channel and wake the tick loop for an immediate check.
pub struct SetChannel(pub UpdateChannel);

/// `ask` (internal, from the tick task) → [`ConfigSnapshot`]: live config for the next check.
struct GetConfig;

#[derive(kameo::Reply)]
struct ConfigSnapshot(UpdateConfig);

/// `ask` (internal, from the tick loop) → [`NotifyHandle`]: wake handle for immediate checks.
struct GetCheckNotify;

#[derive(kameo::Reply)]
struct NotifyHandle(Arc<tokio::sync::Notify>);

/// Injectable options for spawning an isolated [`UpdateActor`] in tests.
pub struct UpdateActorOptions {
    /// Update configuration (`enabled`, `channel`, `url`, `interval_secs`).
    pub cfg: UpdateConfig,
    /// Whether to behave as a debug build (refuses `update_apply`).
    pub debug_build: bool,
    /// Injectable environment probe for install-kind and writability checks.
    pub probe: Arc<dyn InstallProbe>,
    /// Optional installer override; `None` selects the production installer for the detected kind.
    pub installer: Option<Arc<dyn installer::Installer>>,
    /// Detached process restarter invoked after an update is staged and committed.
    pub restarter: Arc<dyn installer::Restarter>,
    /// Optional current-version override for isolated tests; `None` uses `platform::version::get()`.
    pub current_override: Option<Version>,
    /// Optional minisign public key override; `None` uses [`PUBKEY`].
    pub pubkey_b64: Option<String>,
    /// Optional ML-DSA-65 release public key override; `None` uses [`PUBKEY_PQ`].
    pub pubkey_pq: Option<String>,
    /// Optional callback reporting external stream attachment count.
    pub attached: Option<Arc<dyn Fn() -> usize + Send + Sync>>,
}

/// The [`UPDATE_ACTOR`] actor.
#[derive(kameo::Actor)]
pub struct UpdateActor {
    rt: Runtime,
    cfg: UpdateConfig,
    ready: Option<UpdateReady>,
    latest_known: Option<String>,
    attached: Option<Arc<dyn Fn() -> usize + Send + Sync>>,
    probe: Arc<dyn InstallProbe>,
    installer: Option<Arc<dyn installer::Installer>>,
    restarter: Arc<dyn installer::Restarter>,
    current_override: Option<Version>,
    pubkey_b64: String,
    pubkey_pq: String,
    debug_build: bool,
    restarting: bool,
    apply_lock: Arc<tokio::sync::Mutex<()>>,
    check_now: Arc<tokio::sync::Notify>,
    /// When the last turn started or ended; `now` at spawn so a fresh daemon
    /// never exits inside its first [`IDLE_BEFORE_EXIT`].
    last_turn: Instant,
    /// In-flight turns keyed by `(session, turn)`.
    active_turns: HashSet<(runtime::SessionId, runtime::TurnId)>,
    /// Last `(version, reason)` logged at `INFO` while waiting to restart.
    waiting_logged: Option<(String, WaitReason)>,
}

impl UpdateActor {
    /// Spawn a customized [`UpdateActor`] (used by tests to inject mock probes,
    /// fake installers, and fake restarters).
    pub fn spawn_custom(rt: Runtime, opts: UpdateActorOptions) -> ActorRef<Self> {
        Self::spawn_with_mailbox(
            Self {
                rt,
                cfg: opts.cfg,
                ready: None,
                latest_known: None,
                attached: opts.attached,
                probe: opts.probe,
                installer: opts.installer,
                restarter: opts.restarter,
                current_override: opts.current_override,
                pubkey_b64: opts.pubkey_b64.unwrap_or_else(|| PUBKEY.to_owned()),
                pubkey_pq: opts.pubkey_pq.unwrap_or_else(|| PUBKEY_PQ.to_owned()),
                debug_build: opts.debug_build,
                restarting: false,
                apply_lock: Arc::new(tokio::sync::Mutex::new(())),
                check_now: Arc::new(tokio::sync::Notify::new()),
                last_turn: Instant::now(),
                active_turns: HashSet::new(),
                waiting_logged: None,
            },
            runtime::subscriber_mailbox(),
        )
    }

    fn updateability(&self) -> Updateability {
        evaluate_updateability(self.probe.as_ref(), &self.cfg, self.debug_build)
    }

    fn effective_current_version(&self) -> Option<Version> {
        self.current_override
            .clone()
            .or_else(|| current_version().ok())
    }

    fn effective_installer(&self, kind: InstallKind) -> Arc<dyn installer::Installer> {
        self.installer
            .clone()
            .unwrap_or_else(|| installer::installer_for_kind(kind))
    }

    fn build_local_status(&self) -> NodeUpdateStatus {
        let u = self.updateability();
        let current = self.effective_current_version().map(|v| v.to_string());
        let applied = self.ready.as_ref().is_some_and(|r| r.applied);
        let latest = self
            .ready
            .as_ref()
            .map(|r| r.version.clone())
            .or_else(|| self.latest_known.clone());
        let state = if self.restarting {
            NodeUpdateState::Updating
        } else if applied {
            NodeUpdateState::Applied
        } else if latest
            .as_deref()
            .is_some_and(|l| current.as_deref() != Some(l))
        {
            NodeUpdateState::Available
        } else {
            NodeUpdateState::UpToDate
        };
        NodeUpdateStatus {
            peer: String::new(),
            name: None,
            state,
            current_version: current,
            latest_version: latest,
            applied,
            install_kind: Some(u.kind),
            can_update: u.can_update,
            reason: u.reason,
        }
    }

    fn evaluate_restart(&mut self) -> RestartDecision {
        // 39 §3.4: (a) under a service manager, (b) nobody attached,
        // (c) no turn in flight and idle for IDLE_BEFORE_EXIT.
        if self.restarting {
            return RestartDecision::None;
        }
        let Some(ready) = self.ready.as_ref().filter(|r| r.applied) else {
            self.waiting_logged = None;
            return RestartDecision::None;
        };
        if !self.probe.service_managed() {
            self.waiting_logged = None;
            return RestartDecision::None;
        }
        let attached = self.attached.as_ref().map(|f| f());
        let active_turns = self.active_turns.len();
        let idle_remaining = IDLE_BEFORE_EXIT.saturating_sub(self.last_turn.elapsed());
        if attached == Some(0) && active_turns == 0 && idle_remaining.is_zero() {
            self.waiting_logged = None;
            self.restarting = true;
            tracing::info!("update: {} in place, exiting for restart", ready.version);
            return RestartDecision::Restart;
        }
        let reason = match attached {
            Some(attached) => WaitReason::Blocked {
                attached,
                active_turns,
                idle_pending: !idle_remaining.is_zero(),
            },
            None => WaitReason::UnknownAttached,
        };
        let key = (ready.version.clone(), reason);
        if self.waiting_logged.as_ref() != Some(&key) {
            match attached {
                Some(count) => tracing::info!(
                    "update: {} applied, waiting for restart window (attached={count}, active_turns={active_turns}, idle_remaining={}s)",
                    ready.version,
                    idle_remaining.as_secs(),
                ),
                None => tracing::info!(
                    "update: {} applied, waiting for restart window (attached=unknown, active_turns={active_turns}, idle_remaining={}s)",
                    ready.version,
                    idle_remaining.as_secs(),
                ),
            }
            self.waiting_logged = Some(key);
        }
        RestartDecision::WaitIdle
    }
}

impl Message<Status> for UpdateActor {
    type Reply = Option<UpdateReady>;
    async fn handle(&mut self, _: Status, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ready.clone()
    }
}

impl Message<LocalNodeStatus> for UpdateActor {
    type Reply = NodeUpdateStatus;
    async fn handle(
        &mut self,
        _: LocalNodeStatus,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.build_local_status()
    }
}

impl Message<LocalStatusSnapshotReq> for UpdateActor {
    type Reply = LocalStatusSnapshot;
    async fn handle(
        &mut self,
        _: LocalStatusSnapshotReq,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let status = self.build_local_status();
        let should_check = self.ready.is_none()
            && self.latest_known.is_none()
            && (self.installer.is_some() || (self.cfg.enabled && !self.debug_build));
        let check_ctx = if should_check
            && let Some(current) = self.effective_current_version()
            && let Some(kind) = status.install_kind
        {
            let platform_key = platform_key_for(kind, self.probe.os(), self.probe.arch());
            let exe = self
                .probe
                .current_exe()
                .unwrap_or_else(|| PathBuf::from("t"));
            Some((
                self.effective_installer(kind),
                installer::InstallContext {
                    data_dir: self.rt.data_dir.clone(),
                    exe,
                    kind,
                    current,
                    already_applied: None,
                    cfg: self.cfg.clone(),
                    platform_key,
                    pubkey_b64: self.pubkey_b64.clone(),
                    pubkey_pq: self.pubkey_pq.clone(),
                    on_phase: None,
                },
            ))
        } else {
            None
        };
        LocalStatusSnapshot { status, check_ctx }
    }
}

impl Message<RecordLatest> for UpdateActor {
    type Reply = ();
    async fn handle(&mut self, m: RecordLatest, _: &mut Context<Self, Self::Reply>) {
        self.latest_known = m.0;
    }
}

impl Message<PreflightApply> for UpdateActor {
    type Reply = Result<ApplyContext, String>;
    async fn handle(
        &mut self,
        _: PreflightApply,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let u = self.updateability();
        if !u.can_update {
            return Err(u
                .reason
                .unwrap_or_else(|| "update_apply is disabled".to_owned()));
        }
        Ok(ApplyContext {
            rt: self.rt.clone(),
            cfg: self.cfg.clone(),
            already_applied: self
                .ready
                .as_ref()
                .filter(|r| r.applied)
                .map(|r| r.version.clone()),
            apply_lock: Arc::clone(&self.apply_lock),
            restarting: self.restarting,
            probe: Arc::clone(&self.probe),
            kind: u.kind,
            installer: self.effective_installer(u.kind),
            restarter: Arc::clone(&self.restarter),
            current_override: self.current_override.clone(),
            pubkey_b64: self.pubkey_b64.clone(),
            pubkey_pq: self.pubkey_pq.clone(),
        })
    }
}

impl Message<CommitApply> for UpdateActor {
    type Reply = bool;
    async fn handle(&mut self, m: CommitApply, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Some(ready) = m.0
            && self.ready.as_ref() != Some(&ready)
        {
            self.rt.publish(ready.clone()).await;
            self.ready = Some(ready);
        }
        if self.ready.as_ref().is_some_and(|r| r.applied) && !self.restarting {
            self.restarting = true;
            return true;
        }
        false
    }
}

impl Message<ResetRestart> for UpdateActor {
    type Reply = ();
    async fn handle(&mut self, _: ResetRestart, _: &mut Context<Self, Self::Reply>) {
        self.restarting = false;
        self.ready = None;
    }
}

impl Message<agent::AgentEvent> for UpdateActor {
    type Reply = ();
    async fn handle(&mut self, ev: agent::AgentEvent, _: &mut Context<Self, Self::Reply>) {
        match ev {
            agent::AgentEvent::TurnStarted { session, turn, .. }
            | agent::AgentEvent::TurnResumed { session, turn, .. } => {
                self.active_turns.insert((session, turn));
                self.last_turn = Instant::now();
            }
            agent::AgentEvent::TurnFinished { session, turn, .. }
            | agent::AgentEvent::TurnSuspended { session, turn, .. } => {
                self.active_turns.remove(&(session, turn));
                self.last_turn = Instant::now();
            }
            agent::AgentEvent::SessionDeleted { session }
            | agent::AgentEvent::SessionClosing { session, .. }
            | agent::AgentEvent::SessionOwnerChanged {
                session,
                here: false,
                ..
            } => {
                let before = self.active_turns.len();
                self.active_turns.retain(|(s, _)| *s != session);
                if self.active_turns.len() != before {
                    self.last_turn = Instant::now();
                }
            }
            _ => {}
        }
    }
}

impl Message<Landed> for UpdateActor {
    type Reply = RestartDecision;
    async fn handle(&mut self, m: Landed, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Some(ready) = m.0
            && self.ready.as_ref() != Some(&ready)
        {
            self.rt.publish(ready.clone()).await;
            self.ready = Some(ready);
        }
        self.evaluate_restart()
    }
}

impl Message<ShouldRestart> for UpdateActor {
    type Reply = RestartDecision;
    async fn handle(
        &mut self,
        _: ShouldRestart,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.evaluate_restart()
    }
}

impl Message<GetSettings> for UpdateActor {
    type Reply = UpdateSettings;
    async fn handle(&mut self, _: GetSettings, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        UpdateSettings {
            channel: self.cfg.channel,
            enabled: self.cfg.enabled,
        }
    }
}

impl Message<SetChannel> for UpdateActor {
    type Reply = UpdateSettings;
    async fn handle(&mut self, m: SetChannel, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let changed = self.cfg.channel != m.0;
        self.cfg.channel = m.0;
        if changed && self.ready.as_ref().is_some_and(|r| !r.applied) {
            self.ready = None;
        }
        self.check_now.notify_one();
        UpdateSettings {
            channel: self.cfg.channel,
            enabled: self.cfg.enabled,
        }
    }
}

impl Message<GetConfig> for UpdateActor {
    type Reply = ConfigSnapshot;
    async fn handle(&mut self, _: GetConfig, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        ConfigSnapshot(self.cfg.clone())
    }
}

impl Message<GetCheckNotify> for UpdateActor {
    type Reply = NotifyHandle;
    async fn handle(
        &mut self,
        _: GetCheckNotify,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        NotifyHandle(Arc::clone(&self.check_now))
    }
}

/// What one foreground check did (`t --update`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The manifest names nothing newer for this platform.
    UpToDate,
    /// The binary on disk is now `to`; the running process is still `from`.
    Applied {
        /// Running version.
        from: String,
        /// Installed version.
        to: String,
    },
    /// Newer exists but `path` is not writable by this user.
    Available {
        /// The version in the manifest.
        version: String,
        /// The file that would have been replaced.
        path: PathBuf,
    },
}

impl Outcome {
    fn ready(self) -> Option<UpdateReady> {
        match self {
            Self::UpToDate => None,
            Self::Applied { to, .. } => Some(UpdateReady {
                version: to,
                applied: true,
            }),
            Self::Available { version, .. } => Some(UpdateReady {
                version,
                applied: false,
            }),
        }
    }
}

/// `latest.json` (39 §3.1); keys this binary does not use are ignored.
#[derive(Deserialize)]
struct Manifest {
    version: String,
    platforms: HashMap<String, Platform>,
}

/// One `platforms` entry: the tarball and its `.sig` file contents, plus an
/// optional ML-DSA-65 signature (`signature_pq`, design 241 §3.4).
#[derive(Clone, Deserialize)]
struct Platform {
    url: String,
    signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature_pq: Option<String>,
}

/// 39 §1.7: newer, same major.
fn newer(current: &Version, remote: &Version) -> bool {
    remote > current && remote.major == current.major
}

/// Whether `remote` is an eligible update for `current` on `channel`:
/// - Always true when `remote` is strictly newer with the same major.
/// - On [`UpdateChannel::Stable`], also permits switching back from a `-dev*`
///   pre-release to a same-major stable (no pre-release) build even when it
///   compares lower. Normal downgrades remain refused.
pub fn is_candidate(current: &Version, remote: &Version, channel: UpdateChannel) -> bool {
    if newer(current, remote) {
        return true;
    }
    channel == UpdateChannel::Stable
        && current.pre.as_str().starts_with("dev")
        && remote.pre.is_empty()
        && remote.major == current.major
        && remote != current
}

fn current_version() -> anyhow::Result<Version> {
    Version::parse(platform::version::get()).context("the product version is not semver")
}

/// Tauri's encoding: base64 of the minisign text file (`.pub` / `.sig`).
fn tauri_b64(s: &str) -> anyhow::Result<String> {
    let bin = base64::prelude::BASE64_STANDARD.decode(s.trim())?;
    Ok(String::from_utf8(bin)?)
}

fn pubkey_from(b64: &str) -> anyhow::Result<PublicKey> {
    let text = tauri_b64(b64).map_err(|_| anyhow::anyhow!("update: pubkey not configured"))?;
    PublicKey::decode(&text).map_err(|_| anyhow::anyhow!("update: pubkey not configured"))
}

/// One check-and-apply in the foreground (39 §3.2 `t --update`).
/// `data_dir` is the harness data dir; the tarball is spooled under
/// `<data_dir>/updates/`.
pub async fn run_once(cfg: &UpdateConfig, data_dir: &Path) -> anyhow::Result<Outcome> {
    check_and_apply(cfg, data_dir, &current_version()?, None).await
}

async fn fetch_manifest(client: &reqwest::Client, url: &str) -> anyhow::Result<Manifest> {
    client
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?
        .error_for_status()
        .with_context(|| format!("GET {url}"))?
        .json()
        .await
        .with_context(|| format!("GET {url}"))
}

struct Candidate {
    remote: Version,
    version: String,
    platform: Platform,
    endpoint: String,
}

enum InstallAttempt {
    Done(Outcome),
    Transport(String),
}

struct ChainResolution {
    candidate: Option<(Candidate, usize)>,
    up_to_date: bool,
    missing_platform: bool,
    errors: Vec<String>,
}

/// 39 §3.2 steps 0–4 and H. `applied`: the version an earlier tick already
/// put in place, so a tick does not re-download what is already on disk
/// (and brew is invoked at most once per manifest version).
async fn check_and_apply(
    cfg: &UpdateConfig,
    data_dir: &Path,
    current: &Version,
    applied: Option<&str>,
) -> anyhow::Result<Outcome> {
    // Step 0: where am I?
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .context("current_exe")?;
    check_and_apply_for_config(
        cfg,
        DEV_URL,
        DEFAULT_URLS,
        data_dir,
        &exe,
        current,
        applied,
        PUBKEY,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn check_and_apply_for_config(
    cfg: &UpdateConfig,
    dev_url: &str,
    stable_endpoints: &[&str],
    data_dir: &Path,
    exe: &Path,
    current: &Version,
    applied: Option<&str>,
    pubkey_b64: &str,
) -> anyhow::Result<Outcome> {
    if let Some(url) = cfg.custom_url() {
        // Explicit `update.url` overrides everything (single URL, no fallback) regardless of channel.
        return check_and_apply_with_channel(
            &[url],
            data_dir,
            exe,
            current,
            applied,
            pubkey_b64,
            PUBKEY_PQ,
            cfg.channel,
        )
        .await;
    }
    match cfg.channel {
        UpdateChannel::Stable => {
            check_and_apply_with_channel(
                stable_endpoints,
                data_dir,
                exe,
                current,
                applied,
                pubkey_b64,
                PUBKEY_PQ,
                UpdateChannel::Stable,
            )
            .await
        }
        UpdateChannel::Dev => {
            check_and_apply_dev_with(
                dev_url,
                stable_endpoints,
                data_dir,
                exe,
                current,
                applied,
                pubkey_b64,
                PUBKEY_PQ,
            )
            .await
        }
    }
}

fn build_http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(HTTP_TIMEOUT)
        .read_timeout(HTTP_TIMEOUT)
        .user_agent(format!("theuth/{}", platform::version::get()))
        .build()?)
}

fn host_platform_key() -> String {
    flavored_platform_key(
        InstallKind::LinuxHeadless,
        std::env::consts::OS,
        std::env::consts::ARCH,
        Flavor::current(),
    )
}

async fn resolve_chain(
    client: &reqwest::Client,
    endpoints: &[&str],
    key: &str,
    current: &Version,
    channel: UpdateChannel,
) -> ChainResolution {
    let mut errors: Vec<String> = Vec::new();
    let mut missing_platform = false;

    for (idx, &endpoint) in endpoints.iter().enumerate() {
        let has_next = idx + 1 < endpoints.len();
        let manifest = match fetch_manifest(client, endpoint).await {
            Ok(m) => m,
            Err(e) => {
                if has_next {
                    tracing::debug!(
                        "update: manifest {endpoint} failed ({e:#}); trying next endpoint"
                    );
                } else {
                    tracing::debug!("update: manifest {endpoint} failed: {e:#}");
                }
                errors.push(format!("{endpoint}: {e:#}"));
                continue;
            }
        };
        let remote = match Version::parse(&manifest.version)
            .with_context(|| format!("manifest version {:?}", manifest.version))
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("update: manifest {endpoint} invalid version: {e:#}");
                errors.push(format!("{endpoint}: {e:#}"));
                continue;
            }
        };
        if !is_candidate(current, &remote, channel) {
            return ChainResolution {
                candidate: None,
                up_to_date: true,
                missing_platform,
                errors,
            };
        }
        let version = manifest.version;
        let Some(platform) = manifest.platforms.get(key).cloned() else {
            if has_next {
                tracing::warn!(
                    "update: {version} from {endpoint} has no `{key}` entry; trying next endpoint"
                );
            } else {
                tracing::debug!("update: {version} from {endpoint} has no `{key}` entry");
            }
            missing_platform = true;
            continue;
        };
        return ChainResolution {
            candidate: Some((
                Candidate {
                    remote,
                    version,
                    platform,
                    endpoint: endpoint.to_owned(),
                },
                idx + 1,
            )),
            up_to_date: false,
            missing_platform,
            errors,
        };
    }

    ChainResolution {
        candidate: None,
        up_to_date: false,
        missing_platform,
        errors,
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_candidate(
    client: &reqwest::Client,
    candidate: Candidate,
    data_dir: &Path,
    exe: &Path,
    current: &Version,
    applied: Option<&str>,
    pubkey_b64: &str,
    pubkey_pq: &str,
    homebrew: bool,
    has_next: bool,
) -> anyhow::Result<InstallAttempt> {
    let version = candidate.version;
    let platform = candidate.platform;
    let endpoint = candidate.endpoint;
    let done = Outcome::Applied {
        from: current.to_string(),
        to: version.clone(),
    };
    if applied == Some(version.as_str()) {
        return Ok(InstallAttempt::Done(done));
    }

    // Step H: the package manager's file is the package manager's.
    if homebrew {
        brew_upgrade(&version).await?;
        tracing::info!("update: applied {current} -> {version}");
        return Ok(InstallAttempt::Done(done));
    }

    // Step 4: can we replace it?
    let dir = exe.parent().context("current_exe has no parent")?;
    if !writable(dir) {
        tracing::info!(
            "update: {version} is available but {} is not writable; `sudo t --update` installs it",
            exe.display()
        );
        return Ok(InstallAttempt::Done(Outcome::Available {
            version,
            path: exe.to_path_buf(),
        }));
    }

    // Steps 2–3: download + verify, extract, rename.
    let updates = data_dir.join("updates");
    tokio::fs::create_dir_all(&updates)
        .await
        .with_context(|| updates.display().to_string())?;
    // Private name: another updater (other process or this one's foreground
    // `--update` beside the tick loop) must never truncate the payload this
    // one verified and is about to unpack.
    let ext = payload_temp_ext(&platform.url);
    let archive = updates.join(format!(
        "theuth_{version}.{:016x}.{ext}.part",
        rand::random::<u64>()
    ));
    match download(
        client,
        &version,
        &platform.url,
        &platform.signature,
        platform.signature_pq.as_deref(),
        &archive,
        pubkey_b64,
        pubkey_pq,
    )
    .await
    {
        Ok(()) => {
            let result = install(&archive, exe).await;
            let _ = std::fs::remove_file(&archive);
            result?;
            tracing::info!("update: applied {current} -> {version}");
            Ok(InstallAttempt::Done(done))
        }
        Err(DownloadError::Transport(e)) => {
            let _ = std::fs::remove_file(&archive);
            if has_next {
                tracing::warn!(
                    "update: download {} (from {endpoint}) failed ({e:#}); trying next endpoint",
                    platform.url
                );
            } else {
                tracing::warn!(
                    "update: download {} (from {endpoint}) failed: {e:#}",
                    platform.url
                );
            }
            Ok(InstallAttempt::Transport(format!(
                "{endpoint} (payload {}): {e:#}",
                platform.url
            )))
        }
        Err(DownloadError::Fatal(e)) => {
            let _ = std::fs::remove_file(&archive);
            Err(e)
        }
    }
}

fn finish_chain_errors(errors: &[String], missing_platform: bool) -> anyhow::Result<Outcome> {
    if errors.is_empty() && missing_platform {
        return Ok(Outcome::UpToDate);
    }
    if errors.len() == 1 {
        anyhow::bail!("update failed: {}", errors[0]);
    }
    anyhow::bail!("all update endpoints failed: {}", errors.join("; "));
}

#[allow(clippy::too_many_arguments)]
async fn check_and_apply_chain_from(
    client: &reqwest::Client,
    endpoints: &[&str],
    key: &str,
    data_dir: &Path,
    exe: &Path,
    current: &Version,
    applied: Option<&str>,
    pubkey_b64: &str,
    pubkey_pq: &str,
    homebrew: bool,
    channel: UpdateChannel,
    mut errors: Vec<String>,
    mut missing_platform: bool,
) -> anyhow::Result<Outcome> {
    let mut offset = 0;
    while offset < endpoints.len() {
        let res = resolve_chain(client, &endpoints[offset..], key, current, channel).await;
        errors.extend(res.errors);
        missing_platform |= res.missing_platform;
        if res.up_to_date {
            return Ok(Outcome::UpToDate);
        }
        let Some((candidate, next_rel)) = res.candidate else {
            break;
        };
        offset += next_rel;
        let has_next = offset < endpoints.len();
        match apply_candidate(
            client, candidate, data_dir, exe, current, applied, pubkey_b64, pubkey_pq, homebrew,
            has_next,
        )
        .await?
        {
            InstallAttempt::Done(outcome) => return Ok(outcome),
            InstallAttempt::Transport(err) => errors.push(err),
        }
    }
    finish_chain_errors(&errors, missing_platform)
}

#[cfg(test)]
async fn check_and_apply_with(
    endpoints: &[&str],
    data_dir: &Path,
    exe: &Path,
    current: &Version,
    applied: Option<&str>,
    pubkey_b64: &str,
) -> anyhow::Result<Outcome> {
    check_and_apply_with_pq(
        endpoints, data_dir, exe, current, applied, pubkey_b64, PUBKEY_PQ,
    )
    .await
}

#[cfg(test)]
async fn check_and_apply_with_pq(
    endpoints: &[&str],
    data_dir: &Path,
    exe: &Path,
    current: &Version,
    applied: Option<&str>,
    pubkey_b64: &str,
    pubkey_pq: &str,
) -> anyhow::Result<Outcome> {
    check_and_apply_with_channel(
        endpoints,
        data_dir,
        exe,
        current,
        applied,
        pubkey_b64,
        pubkey_pq,
        UpdateChannel::Stable,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn check_and_apply_with_channel(
    endpoints: &[&str],
    data_dir: &Path,
    exe: &Path,
    current: &Version,
    applied: Option<&str>,
    pubkey_b64: &str,
    pubkey_pq: &str,
    channel: UpdateChannel,
) -> anyhow::Result<Outcome> {
    if endpoints.is_empty() {
        anyhow::bail!("no update endpoints configured");
    }
    let homebrew = exe.to_string_lossy().contains("/Cellar/theuth/");
    let client = build_http_client()?;
    let key = host_platform_key();
    check_and_apply_chain_from(
        &client,
        endpoints,
        &key,
        data_dir,
        exe,
        current,
        applied,
        pubkey_b64,
        pubkey_pq,
        homebrew,
        channel,
        Vec::new(),
        false,
    )
    .await
}

/// Dev-channel selection: resolve both the dev manifest and the stable fallback
/// chain, then install the highest version that is newer than `current` and has
/// this platform's key.
#[allow(clippy::too_many_arguments)]
async fn check_and_apply_dev_with(
    dev_url: &str,
    stable_endpoints: &[&str],
    data_dir: &Path,
    exe: &Path,
    current: &Version,
    applied: Option<&str>,
    pubkey_b64: &str,
    pubkey_pq: &str,
) -> anyhow::Result<Outcome> {
    if stable_endpoints.is_empty() {
        anyhow::bail!("no update endpoints configured");
    }
    let homebrew = exe.to_string_lossy().contains("/Cellar/theuth/");
    let client = build_http_client()?;
    let key = host_platform_key();

    let dev = resolve_chain(&client, &[dev_url], &key, current, UpdateChannel::Dev).await;
    let stable = resolve_chain(&client, stable_endpoints, &key, current, UpdateChannel::Dev).await;

    let dev_candidate = dev.candidate.map(|(c, _)| c);
    let stable_candidate = stable.candidate;

    match (dev_candidate, stable_candidate) {
        (Some(dev_c), Some((stable_c, next_stable_idx))) => {
            if dev_c.remote > stable_c.remote {
                match apply_candidate(
                    &client, dev_c, data_dir, exe, current, applied, pubkey_b64, pubkey_pq,
                    homebrew, false,
                )
                .await?
                {
                    InstallAttempt::Done(outcome) => Ok(outcome),
                    InstallAttempt::Transport(err) => anyhow::bail!("update failed: {err}"),
                }
            } else {
                let has_next = next_stable_idx < stable_endpoints.len();
                match apply_candidate(
                    &client, stable_c, data_dir, exe, current, applied, pubkey_b64, pubkey_pq,
                    homebrew, has_next,
                )
                .await?
                {
                    InstallAttempt::Done(outcome) => Ok(outcome),
                    InstallAttempt::Transport(err) => {
                        let mut errors = stable.errors;
                        errors.push(err);
                        check_and_apply_chain_from(
                            &client,
                            &stable_endpoints[next_stable_idx..],
                            &key,
                            data_dir,
                            exe,
                            current,
                            applied,
                            pubkey_b64,
                            pubkey_pq,
                            homebrew,
                            UpdateChannel::Dev,
                            errors,
                            stable.missing_platform,
                        )
                        .await
                    }
                }
            }
        }
        (Some(dev_c), None) => {
            match apply_candidate(
                &client, dev_c, data_dir, exe, current, applied, pubkey_b64, pubkey_pq, homebrew,
                false,
            )
            .await?
            {
                InstallAttempt::Done(outcome) => Ok(outcome),
                InstallAttempt::Transport(err) => anyhow::bail!("update failed: {err}"),
            }
        }
        (None, Some((stable_c, next_stable_idx))) => {
            let has_next = next_stable_idx < stable_endpoints.len();
            match apply_candidate(
                &client, stable_c, data_dir, exe, current, applied, pubkey_b64, pubkey_pq,
                homebrew, has_next,
            )
            .await?
            {
                InstallAttempt::Done(outcome) => Ok(outcome),
                InstallAttempt::Transport(err) => {
                    let mut errors = stable.errors;
                    errors.push(err);
                    check_and_apply_chain_from(
                        &client,
                        &stable_endpoints[next_stable_idx..],
                        &key,
                        data_dir,
                        exe,
                        current,
                        applied,
                        pubkey_b64,
                        pubkey_pq,
                        homebrew,
                        UpdateChannel::Dev,
                        errors,
                        stable.missing_platform,
                    )
                    .await
                }
            }
        }
        (None, None) => {
            let stable_ok =
                stable.up_to_date || (stable.errors.is_empty() && stable.missing_platform);
            if stable_ok || dev.up_to_date {
                return Ok(Outcome::UpToDate);
            }
            let mut errors = dev.errors;
            errors.extend(stable.errors);
            finish_chain_errors(&errors, dev.missing_platform || stable.missing_platform)
        }
    }
}

/// Step H: `brew upgrade --formula theuth`, then confirm the Cellar holds `version`.
async fn brew_upgrade(version: &str) -> anyhow::Result<()> {
    let out = tokio::time::timeout(
        BREW_TIMEOUT,
        tokio::process::Command::new("brew")
            .args(["upgrade", "--formula", "theuth"])
            .env("HOMEBREW_AUTO_UPDATE_SECS", "0")
            .env("HOMEBREW_NO_ENV_HINTS", "1")
            .env("HOMEBREW_NO_INSTALL_CLEANUP", "1")
            .output(),
    )
    .await
    .context("brew upgrade: timed out")?
    .context("brew upgrade")?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    tracing::debug!(
        "update: brew upgrade: {}\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout).trim(),
        stderr.trim()
    );
    if !out.status.success() {
        anyhow::bail!(
            "brew upgrade: {}",
            stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("failed")
        );
    }
    let out = tokio::process::Command::new("brew")
        .args(["list", "--versions", "theuth"])
        .output()
        .await
        .context("brew list")?;
    let listed = String::from_utf8_lossy(&out.stdout);
    if !listed.split_whitespace().any(|v| v == version) {
        anyhow::bail!(
            "brew upgrade ran but `brew list --versions theuth` says `{}`",
            listed.trim()
        );
    }
    Ok(())
}

/// Step 4 probe: can this user create a file in `dir`?
fn writable(dir: &Path) -> bool {
    let probe = dir.join(".theuth-update-probe");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

enum DownloadError {
    /// HTTP/network failure fetching the payload — eligible for endpoint fallback.
    Transport(anyhow::Error),
    /// Signature verification, pubkey, or local filesystem failure — fatal.
    Fatal(anyhow::Error),
}

/// Step 2: stream `url` to `dest`, hashing as it lands; verify against
/// `signature` (Tauri-encoded `.sig`) and optional ML-DSA-65 `signature_pq`
/// (design 241 §3.4) before returning. `dest` is left in place on error for
/// the caller to remove.
#[allow(clippy::too_many_arguments)]
async fn download(
    client: &reqwest::Client,
    version: &str,
    url: &str,
    signature: &str,
    signature_pq: Option<&str>,
    dest: &Path,
    pubkey_b64: &str,
    pubkey_pq: &str,
) -> Result<(), DownloadError> {
    let pk = pubkey_from(pubkey_b64).map_err(DownloadError::Fatal)?;
    let sig = Signature::decode(
        &tauri_b64(signature)
            .context("signature encoding")
            .map_err(DownloadError::Fatal)?,
    )
    .context("signature")
    .map_err(DownloadError::Fatal)?;
    let mut verifier = pk
        .verify_stream(&sig)
        .context("signature")
        .map_err(DownloadError::Fatal)?;
    let mut hasher = Sha256::new();
    let mut resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {url}"))
        .map_err(DownloadError::Transport)?
        .error_for_status()
        .with_context(|| format!("GET {url}"))
        .map_err(DownloadError::Transport)?;
    let mut file = tokio::fs::File::create(dest)
        .await
        .with_context(|| dest.display().to_string())
        .map_err(DownloadError::Fatal)?;
    while let Some(chunk) = resp
        .chunk()
        .await
        .with_context(|| format!("read {url}"))
        .map_err(DownloadError::Transport)?
    {
        verifier.update(&chunk);
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(|e| {
            DownloadError::Fatal(anyhow::Error::new(e).context(dest.display().to_string()))
        })?;
    }
    file.flush().await.map_err(|e| {
        DownloadError::Fatal(anyhow::Error::new(e).context(dest.display().to_string()))
    })?;
    drop(file);
    verifier
        .finalize()
        .context("signature does not verify")
        .map_err(DownloadError::Fatal)?;
    let sha: [u8; 32] = hasher.finalize().into();
    pqsig::verify_release_optional(pubkey_pq, version, url, &sha, signature_pq, true)
        .context("PQ signature does not verify")
        .map_err(DownloadError::Fatal)?;
    Ok(())
}

/// Prefix of the app parser helper beside `theuth` (46 §2.1): the file is
/// `theuth-app-parser-<library sha256 hex>`, immutable per hash.
const HELPER_PREFIX: &str = "theuth-app-parser-";
/// Prefix of the documents helper beside `theuth` (59 §3.2): the file is
/// `theuth-documents-<protocol version>`, immutable per version.
const DOC_HELPER_PREFIX: &str = "theuth-documents-";
/// Upper bound on one archive entry. A release `theuth` is ~330 MB today, the
/// helper ~60 MiB; the bound only stops a runaway header, not a real build.
const MAX_ENTRY: u64 = 2 << 30;
/// `theuth.new --app-parser-hash` budget: the probe answers from a constant.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Temp-file extension derived from a payload URL (format detection in
/// [`unpack`] inspects magic bytes rather than the filename).
fn payload_temp_ext(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if path.ends_with(".zip") {
        "zip"
    } else if path.ends_with(".tar.gz") || path.ends_with(".tgz") {
        "tar.gz"
    } else {
        "pkg"
    }
}

/// `theuth-app-parser-<64 lowercase hex>` (with `exe_suffix`, e.g. `""` on Unix
/// or `".exe"` on Windows).
fn is_helper_name(name: &str, exe_suffix: &str) -> bool {
    name.strip_prefix(HELPER_PREFIX)
        .and_then(|rest| rest.strip_suffix(exe_suffix))
        .is_some_and(|h| {
            h.len() == 64
                && h.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
}

/// `theuth-documents-<digits and dots>` (with `exe_suffix`, e.g. `""` on Unix
/// or `".exe"` on Windows).
fn is_doc_helper_name(name: &str, exe_suffix: &str) -> bool {
    name.strip_prefix(DOC_HELPER_PREFIX)
        .and_then(|rest| rest.strip_suffix(exe_suffix))
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

/// Step 3: the payload (`.tar.gz` on Unix, `.zip` on Windows) holds `t` / `t.exe`,
/// at most one `theuth-app-parser-<hash>[.exe]` and at most one
/// `theuth-documents-<version>[.exe]` (regular files, nothing else). All land beside
/// `exe` as `<stem>.new.<pid>-<nonce>[.exe]`, `chmod 755`; when the payload ships an
/// app-parser entry, the new `theuth` is asked which hash it was compiled against and
/// must name the one shipped beside it (the entry is a compatibility stub since the
/// in-process parser, apps-inproc-as-built-P1.md, and optional so a later release can
/// drop it); then swap: helper first, then `theuth`, so a `theuth` that exists always
/// has its helper. Same directory, so each swap is an atomic rename and the running
/// image is untouched (39 §2.2 `ETXTBSY`); on Windows the running `t.exe` goes
/// through `self-replace` (58 §0.5).
/// The staging names are private to this install (created with `create_new`),
/// so two updaters aimed at one `theuth` never probe, rename, or delete each
/// other's files: the pair that lands is always the pair that was probed. A
/// helper already installed under the payload's hash is kept, not replaced:
/// the name is the library hash, one ABI contract per name, and a running
/// `theuth` may be spawning it. Old helpers are never removed here: any number of
/// older `theuth` processes may still spawn theirs (46 §2.1).
// ponytail: helpers accumulate one file per library hash; sweep them from a
// place that knows every live `theuth` (a `t --gc-helpers` on the newest
// binary) if the directory ever gets noisy.
async fn install(archive: &Path, exe: &Path) -> anyhow::Result<()> {
    let dir = exe.parent().context("current_exe has no parent")?;
    let tag = format!(".new.{}-{:016x}", std::process::id(), rand::random::<u64>());
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result = match unpack(archive, exe, dir, &tag, &mut staged) {
        // `unpack` sorts `t` last.
        Ok(hash) => match &hash {
            Some(hash) => probe(&staged[staged.len() - 1].0, hash).await,
            None => Ok(()),
        }
        .and_then(|()| {
            for (new, dest) in &staged {
                if dest != exe && dest.exists() {
                    let _ = std::fs::remove_file(new);
                    continue;
                }
                platform::files::replace_executable(new, dest)
                    .with_context(|| format!("replace {}", dest.display()))?;
            }
            Ok(())
        }),
        Err(e) => Err(e),
    };
    if result.is_err() {
        // Only files this install created: never another updater's stage.
        for (new, _) in &staged {
            let _ = std::fs::remove_file(new);
        }
    }
    result
}

/// Run the signature-verified new binary once: `--app-parser-hash` prints the
/// library hash it embeds, which must be the helper in the same payload; a
/// `theuth` that could never find its helper is not installed.
async fn probe(new_theuth: &Path, hash: &str) -> anyhow::Result<()> {
    let mut cmd = tokio::process::Command::new(new_theuth);
    cmd.arg("--app-parser-hash")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    platform::process::hide_console(cmd.as_std_mut());
    let out = tokio::time::timeout(PROBE_TIMEOUT, cmd.output())
        .await
        .context("probe `t.new --app-parser-hash`: timed out")?
        .context("probe `t.new --app-parser-hash`")?;
    let got = String::from_utf8_lossy(&out.stdout);
    let got = got.trim();
    if !out.status.success() {
        anyhow::bail!(
            "probe `t.new --app-parser-hash`: {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    if got != hash {
        anyhow::bail!("payload helper is {HELPER_PREFIX}{hash} but the new t wants {got:?}");
    }
    Ok(())
}

enum ArchiveFormat {
    TarGz,
    Zip,
}

fn detect_archive_format(file: &mut std::fs::File) -> anyhow::Result<ArchiveFormat> {
    use std::io::{Read as _, Seek as _};

    let mut magic = [0u8; 4];
    let mut n = 0;
    while n < magic.len() {
        let read = file.read(&mut magic[n..]).context("read archive header")?;
        if read == 0 {
            break;
        }
        n += read;
    }
    file.rewind().context("rewind archive")?;

    let head = &magic[..n];
    if head == b"PK\x03\x04" || head == b"PK\x05\x06" {
        Ok(ArchiveFormat::Zip)
    } else if head.starts_with(b"\x1f\x8b") {
        Ok(ArchiveFormat::TarGz)
    } else {
        anyhow::bail!("unrecognized update archive format (magic: {head:02x?})");
    }
}

fn exe_suffix_for(exe: &Path) -> &'static str {
    if exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        ".exe"
    } else {
        ""
    }
}

fn validate_bare_name(raw: &str) -> anyhow::Result<&str> {
    if raw.is_empty() || raw == "." || raw == ".." || raw.contains(['/', '\\', '\0', ':']) {
        anyhow::bail!("invalid path characters");
    }
    let mut components = Path::new(raw).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(raw),
        _ => anyhow::bail!("not a single path component"),
    }
}

struct UnpackState<'a> {
    exe: &'a Path,
    dir: &'a Path,
    tag: &'a str,
    exe_suffix: &'a str,
    cli_name: String,
    theuth: bool,
    helper: Option<String>,
    doc_helper: bool,
}

impl<'a> UnpackState<'a> {
    fn new(exe: &'a Path, dir: &'a Path, tag: &'a str, exe_suffix: &'a str) -> Self {
        Self {
            exe,
            dir,
            tag,
            exe_suffix,
            cli_name: format!("t{exe_suffix}"),
            theuth: false,
            helper: None,
            doc_helper: false,
        }
    }

    fn stage_entry(
        &mut self,
        name: &str,
        reader: &mut impl std::io::Read,
        staged: &mut Vec<(PathBuf, PathBuf)>,
    ) -> anyhow::Result<()> {
        let (dup, dest) = if name == self.cli_name {
            (
                std::mem::replace(&mut self.theuth, true),
                self.exe.to_path_buf(),
            )
        } else if is_helper_name(name, self.exe_suffix) {
            let hash = name
                .strip_prefix(HELPER_PREFIX)
                .and_then(|rest| rest.strip_suffix(self.exe_suffix))
                .expect("validated by is_helper_name");
            (
                self.helper.replace(hash.to_owned()).is_some(),
                self.dir.join(name),
            )
        } else if is_doc_helper_name(name, self.exe_suffix) {
            (
                std::mem::replace(&mut self.doc_helper, true),
                self.dir.join(name),
            )
        } else {
            anyhow::bail!("archive entry `{name}`: unexpected");
        };
        if dup {
            anyhow::bail!("archive entry `{name}`: duplicate");
        }
        let stem = name.strip_suffix(self.exe_suffix).unwrap_or(name);
        let new = self
            .dir
            .join(format!("{stem}{}{}", self.tag, self.exe_suffix));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&new)
            .with_context(|| new.display().to_string())?;
        staged.push((new.clone(), dest));
        let copied = std::io::copy(&mut std::io::Read::take(reader, MAX_ENTRY + 1), &mut file)
            .with_context(|| new.display().to_string())?;
        if copied > MAX_ENTRY {
            anyhow::bail!("archive entry `{name}`: exceeds {MAX_ENTRY} bytes");
        }
        drop(file);
        platform::files::set_executable(&new).with_context(|| new.display().to_string())?;
        Ok(())
    }

    fn finish(self, staged: &mut [(PathBuf, PathBuf)]) -> anyhow::Result<Option<String>> {
        if !self.theuth {
            anyhow::bail!("archive has no `{}` entry", self.cli_name);
        }
        // Commit order: helper first, `t` last.
        staged.sort_by_key(|(_, dest)| dest == self.exe);
        Ok(self.helper)
    }
}

/// Extract the validated entries from a `.tar.gz` or `.zip` payload to
/// `<stem><tag><exe_suffix>`, each created fresh (`create_new`) so the path is
/// provably this install's; `staged` is filled in commit order (helpers, then
/// `theuth`), including on error so the caller can clean up. Returns the app
/// parser entry's 64-hex hash (without any `.exe` suffix), if the payload has one.
fn unpack(
    archive_path: &Path,
    exe: &Path,
    dir: &Path,
    tag: &str,
    staged: &mut Vec<(PathBuf, PathBuf)>,
) -> anyhow::Result<Option<String>> {
    unpack_with_suffix(archive_path, exe, dir, tag, exe_suffix_for(exe), staged)
}

fn unpack_with_suffix(
    archive_path: &Path,
    exe: &Path,
    dir: &Path,
    tag: &str,
    exe_suffix: &str,
    staged: &mut Vec<(PathBuf, PathBuf)>,
) -> anyhow::Result<Option<String>> {
    let mut file =
        std::fs::File::open(archive_path).with_context(|| archive_path.display().to_string())?;
    let format = detect_archive_format(&mut file)?;
    let mut state = UnpackState::new(exe, dir, tag, exe_suffix);
    match format {
        ArchiveFormat::TarGz => {
            let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
            for entry in archive.entries().context("tarball")? {
                let mut entry = entry.context("tarball entry")?;
                let name = {
                    let path = entry.path().context("tarball entry path")?;
                    let raw = path
                        .to_str()
                        .with_context(|| format!("tarball entry {path:?}: not a bare file name"))?;
                    validate_bare_name(raw)
                        .with_context(|| format!("tarball entry {path:?}: not a bare file name"))?
                        .to_owned()
                };
                if entry.header().entry_type() != tar::EntryType::Regular {
                    anyhow::bail!("tarball entry `{name}`: not a regular file");
                }
                let size = entry.header().size().context("tarball entry size")?;
                if size > MAX_ENTRY {
                    anyhow::bail!("tarball entry `{name}`: {size} bytes exceeds {MAX_ENTRY}");
                }
                state.stage_entry(&name, &mut entry, staged)?;
            }
        }
        ArchiveFormat::Zip => {
            let mut archive = zip::ZipArchive::new(file).context("zip archive")?;
            for i in 0..archive.len() {
                let mut entry = archive.by_index(i).context("zip entry")?;
                let raw = entry.name().context("zip entry name")?.into_owned();
                let name = validate_bare_name(&raw)
                    .with_context(|| format!("zip entry {raw:?}: not a bare file name"))?
                    .to_owned();
                if !entry.is_file()
                    || entry.unix_mode().is_some_and(|m| {
                        let ft = m & 0o170000;
                        ft != 0 && ft != 0o100000
                    })
                {
                    anyhow::bail!("zip entry `{name}`: not a regular file");
                }
                let size = entry.size();
                if size > MAX_ENTRY {
                    anyhow::bail!("zip entry `{name}`: {size} bytes exceeds {MAX_ENTRY}");
                }
                state.stage_entry(&name, &mut entry, staged)?;
            }
        }
    }
    state.finish(staged)
}

/// True when `exe` is the desktop app's bundled `t` sidecar rather than a
/// standalone CLI install (39 §3.3). The desktop app updates the whole bundle
/// through `tauri-plugin-updater`; running the CLI self-updater inside the
/// sidecar would conflict with the bundle (Windows) or report bogus
/// "`t --update` on the node" prompts (Linux AppImage / `.deb` / `.rpm`).
fn is_bundled_sidecar(exe: &Path, appdir: Option<&Path>, has_parent_pid: bool) -> bool {
    if has_parent_pid {
        return true;
    }
    let s = exe.to_string_lossy();
    if s.contains(".app/Contents/MacOS/") || s.contains(".app\\Contents\\MacOS\\") {
        return true;
    }
    if appdir.is_some_and(|d| !d.as_os_str().is_empty() && exe.starts_with(d)) {
        return true;
    }
    exe.parent().is_some_and(|dir| {
        dir.join("theuth-desktop").is_file() || dir.join("theuth-desktop.exe").is_file()
    })
}

fn running_as_bundled_sidecar() -> bool {
    if std::env::var_os("THEUTH_PARENT_PID").is_some() {
        return true;
    }
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    let appdir_canon = appdir.as_deref().and_then(|d| d.canonicalize().ok());
    let Ok(raw_exe) = std::env::current_exe() else {
        return false;
    };
    if is_bundled_sidecar(&raw_exe, appdir.as_deref(), false) {
        return true;
    }
    raw_exe.canonicalize().is_ok_and(|canon_exe| {
        canon_exe != raw_exe
            && is_bundled_sidecar(
                &canon_exe,
                appdir_canon.as_deref().or(appdir.as_deref()),
                false,
            )
    })
}

/// The plugin (39 §3.2): registers [`UpdateActor`] as [`UPDATE_ACTOR`]; runs
/// the tick loop only when this process owns its binary and is a release build.
pub struct UpdatePlugin;

#[async_trait::async_trait]
impl runtime::Plugin for UpdatePlugin {
    fn name(&self) -> &'static str {
        "update"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: UpdateConfig = rt.section("update").unwrap_or_else(|e| {
            tracing::debug!("no [update] config section, using defaults: {e}");
            UpdateConfig::default()
        });
        use wire::RuntimeWire as _;
        let feed_rt = rt.clone();
        let probe: Arc<dyn InstallProbe> =
            Arc::new(SystemInstallProbe::with_data_dir(rt.data_dir.clone()));
        let u = evaluate_updateability(probe.as_ref(), &cfg, cfg!(debug_assertions));
        let actor = UpdateActor::spawn_with_mailbox(
            UpdateActor {
                rt: rt.clone(),
                cfg: cfg.clone(),
                ready: None,
                latest_known: None,
                attached: Some(Arc::new(move || feed_rt.wire_external_stream_count())),
                probe,
                installer: None,
                restarter: Arc::new(installer::SystemRestarter),
                current_override: None,
                pubkey_b64: PUBKEY.to_owned(),
                pubkey_pq: PUBKEY_PQ.to_owned(),
                debug_build: cfg!(debug_assertions),
                restarting: false,
                apply_lock: Arc::new(tokio::sync::Mutex::new(())),
                check_now: Arc::new(tokio::sync::Notify::new()),
                last_turn: Instant::now(),
                active_turns: HashSet::new(),
                waiting_logged: None,
            },
            runtime::subscriber_mailbox(),
        );
        actor.register(UPDATE_ACTOR)?;
        // The actor always registers so `update_status` and `node_update_status`
        // can report install kind and updateability even when background checks
        // do not run.
        if !cfg.enabled {
            tracing::info!("update disabled by config");
            return Ok(());
        }
        if cfg!(debug_assertions) {
            tracing::debug!("update: debug build, not checking");
            return Ok(());
        }
        if running_as_bundled_sidecar() {
            tracing::debug!("update: bundled sidecar, the app owns it");
            return Ok(());
        }
        if u.kind == InstallKind::Container {
            tracing::debug!("update: running inside container, not checking");
            return Ok(());
        }
        let current = match current_version() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("update unavailable: {e:#}");
                return Ok(());
            }
        };
        rt.subscribe::<UpdateActor, agent::AgentEvent>(&actor).await;
        spawn_ticks(rt.clone(), actor, cfg, current);
        Ok(())
    }
}

/// Core tick loop (39 §3.2, §3.4): checks the manifest at [`FIRST_CHECK`], then
/// every `interval + rand(0..jitter_secs)`. Once an applied update is pending
/// on a managed daemon (`RestartDecision::WaitIdle`), polls [`ShouldRestart`]
/// every [`IDLE_POLL`] without re-fetching the network manifest until
/// `next_manifest_check` arrives or the daemon becomes ready to restart.
///
/// Returns `true` when the daemon should drain and exit with [`EXIT_RESTART`],
/// or `false` if shutdown was signalled or the actor stopped.
async fn run_tick_loop<F, Fut>(
    rt: Runtime,
    me: ActorRef<UpdateActor>,
    interval: Duration,
    jitter_secs: u64,
    mut check: F,
) -> bool
where
    F: FnMut(Option<String>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Outcome>>,
{
    let Ok(NotifyHandle(check_now)) = me.ask(GetCheckNotify).await else {
        return false;
    };
    let mut next_manifest_check = Instant::now() + FIRST_CHECK;
    let mut decision = RestartDecision::None;
    loop {
        let next_wake = if decision == RestartDecision::WaitIdle {
            next_manifest_check.min(Instant::now() + IDLE_POLL)
        } else {
            next_manifest_check
        };
        let forced_check = tokio::select! {
            () = rt.shutdown.cancelled() => return false,
            () = check_now.notified() => true,
            () = tokio::time::sleep_until(next_wake) => false,
        };
        let next = if forced_check || Instant::now() >= next_manifest_check {
            let applied = me
                .ask(Status)
                .await
                .ok()
                .flatten()
                .filter(|r| r.applied)
                .map(|r| r.version);
            let found = match check(applied).await {
                Ok(outcome) => outcome.ready(),
                Err(e) => {
                    tracing::warn!("update: {e:#}");
                    None
                }
            };
            let jitter = if jitter_secs > 0 {
                Duration::from_secs(rand::random_range(0..jitter_secs))
            } else {
                Duration::ZERO
            };
            next_manifest_check = Instant::now() + interval + jitter;
            me.ask(Landed(found)).await.ok()
        } else {
            me.ask(ShouldRestart).await.ok()
        };
        match next {
            Some(RestartDecision::Restart) => return true,
            Some(d) => decision = d,
            None => return false,
        }
    }
}

/// Drain the engine and exit with [`EXIT_RESTART`] (`75`) so launchd/systemd
/// restarts it into the newly installed binary (39 §3.4, 109 §9.3).
async fn drain_and_exit(rt: &Runtime) -> ! {
    // 109 §9.3: a drain precedes the swap; the token then
    // lets the jobs actor kill its groups as on any exit.
    agent::supervisor::drain_engine(rt, "update").await;
    rt.shutdown.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
    std::process::exit(EXIT_RESTART)
}

/// The tick loop (39 §3.2): network in the task, state in the actor.
fn spawn_ticks(rt: Runtime, me: ActorRef<UpdateActor>, cfg: UpdateConfig, current: Version) {
    let interval = cfg.check_interval();
    tokio::spawn(async move {
        let rt_for_check = rt.clone();
        let rt_for_restart = rt.clone();
        let me_for_check = me.clone();
        let should_restart = run_tick_loop(rt, me, interval, JITTER_SECS, move |applied| {
            let me = me_for_check.clone();
            let data_dir = rt_for_check.data_dir.clone();
            let current = current.clone();
            async move {
                let ConfigSnapshot(cfg) = me
                    .ask(GetConfig)
                    .await
                    .map_err(|e| anyhow::anyhow!("update actor unavailable: {e}"))?;
                check_and_apply(&cfg, &data_dir, &current, applied.as_deref()).await
            }
        })
        .await;
        if should_restart {
            drain_and_exit(&rt_for_restart).await;
        }
    });
}

/// In-memory override used by `update_settings_get`/`set` when `update.enabled` is false
/// and no [`UpdateActor`] is registered.
#[derive(Clone, Default)]
struct DisabledChannelOverride(Arc<std::sync::Mutex<Option<UpdateChannel>>>);

/// Read the current update settings (`channel` and `enabled`).
pub async fn settings_get(rt: &Runtime) -> Result<UpdateSettings, String> {
    let actor = ActorRef::<UpdateActor>::lookup(UPDATE_ACTOR).ok().flatten();
    settings_get_with(rt, actor.as_ref()).await
}

async fn settings_get_with(
    rt: &Runtime,
    actor: Option<&ActorRef<UpdateActor>>,
) -> Result<UpdateSettings, String> {
    if let Some(actor) = actor {
        return actor
            .ask(GetSettings)
            .await
            .map_err(|e| format!("update actor unavailable: {e}"));
    }
    let cfg: UpdateConfig = rt.section("update").unwrap_or_default();
    let overridden = rt
        .extension(DisabledChannelOverride::default)
        .0
        .lock()
        .ok()
        .and_then(|g| *g);
    Ok(UpdateSettings {
        channel: overridden.unwrap_or(cfg.channel),
        enabled: cfg.enabled,
    })
}

/// Persist `update.channel` to `<data_dir>/config.yaml`, update the live
/// [`UpdateActor`]'s config if running, and wake the tick loop for an immediate check.
pub async fn settings_set(rt: &Runtime, channel: UpdateChannel) -> Result<UpdateSettings, String> {
    let actor = ActorRef::<UpdateActor>::lookup(UPDATE_ACTOR).ok().flatten();
    settings_set_with(rt, actor.as_ref(), channel).await
}

async fn settings_set_with(
    rt: &Runtime,
    actor: Option<&ActorRef<UpdateActor>>,
    channel: UpdateChannel,
) -> Result<UpdateSettings, String> {
    let path = rt.data_dir.join("config.yaml");
    runtime::write_config_value(&path, "update", "channel", channel.as_str())
        .map_err(|e| format!("config.yaml: {e}"))?;
    if let Some(actor) = actor {
        return actor
            .ask(SetChannel(channel))
            .await
            .map_err(|e| format!("update actor unavailable: {e}"));
    }
    if let Ok(mut guard) = rt.extension(DisabledChannelOverride::default).0.lock() {
        *guard = Some(channel);
    }
    let cfg: UpdateConfig = rt.section("update").unwrap_or_default();
    Ok(UpdateSettings {
        channel,
        enabled: cfg.enabled,
    })
}

/// On-demand check-and-apply for the `update_apply` RPC: validates that updates
/// are supported for this node's install kind, runs the per-kind [`installer::Installer`]
/// (emitting `update.progress` wire events and reporting relay stages), and if a
/// release was applied (or was already applied on disk and not yet running),
/// schedules a detached restart via [`installer::Restarter`] so the RPC
/// acknowledgement is returned before the engine drains/restarts and a dropped
/// caller connection cannot interrupt it.
pub async fn apply_now(actor: &ActorRef<UpdateActor>) -> Result<UpdateApplyResult, String> {
    let preflight = actor.ask(PreflightApply).await.map_err(|e| match e {
        kameo::error::SendError::HandlerError(msg) => msg,
        other => format!("update actor unavailable: {other}"),
    })?;
    let _guard = preflight.apply_lock.lock().await;

    // Re-read state under the lock in case a concurrent call or tick already applied/restarted.
    let ctx = actor.ask(PreflightApply).await.map_err(|e| match e {
        kameo::error::SendError::HandlerError(msg) => msg,
        other => format!("update actor unavailable: {other}"),
    })?;

    let current = match ctx.current_override.clone() {
        Some(v) => v,
        None => current_version().map_err(|e| format!("update unavailable: {e:#}"))?,
    };
    let from = current.to_string();

    if ctx.restarting
        && let Some(to) = ctx.already_applied
    {
        return Ok(UpdateApplyResult {
            status: UpdateApplyStatus::Applied,
            from,
            to: Some(to),
            restarting: true,
        });
    }

    let already_applied = ctx.already_applied.clone();
    let rt = ctx.rt.clone();
    let reporter = stage::stage_reporter(&rt);
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<UpdateProgress>();
    let rt_pub = rt.clone();
    let pub_task = tokio::spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            rt_pub.publish(ev).await;
        }
    });

    let reporter_cb = reporter.clone();
    let from_cb = from.clone();
    let ev_tx_cb = ev_tx.clone();
    let on_phase: installer::PhaseCallback = Arc::new(move |phase, version, message| {
        let _ = ev_tx_cb.send(UpdateProgress {
            phase,
            version: version.clone(),
            message,
        });
        match phase {
            UpdatePhase::Downloading => {
                reporter_cb.report(stage::Stage::Downloading, &from_cb, version, None);
            }
            UpdatePhase::Installing => {
                reporter_cb.report(stage::Stage::Installing, &from_cb, version, None);
            }
            _ => {}
        }
    });

    let exe = ctx
        .probe
        .current_exe()
        .unwrap_or_else(|| PathBuf::from("t"));
    let platform_key = platform_key_for(ctx.kind, ctx.probe.os(), ctx.probe.arch());
    let install_ctx = installer::InstallContext {
        data_dir: rt.data_dir.clone(),
        exe: exe.clone(),
        kind: ctx.kind,
        current: current.clone(),
        already_applied: already_applied.clone(),
        cfg: ctx.cfg.clone(),
        platform_key,
        pubkey_b64: ctx.pubkey_b64.clone(),
        pubkey_pq: ctx.pubkey_pq.clone(),
        on_phase: Some(on_phase),
    };

    let outcome = ctx.installer.install_release(&install_ctx).await;
    drop(install_ctx);

    let kind = ctx.kind;
    let restarter = Arc::clone(&ctx.restarter);
    let result = match outcome {
        Ok(Outcome::Applied { from, to }) => {
            let _ = ev_tx.send(UpdateProgress {
                phase: UpdatePhase::Restarting,
                version: Some(to.clone()),
                message: format!("Restarting into {to}"),
            });
            reporter.report(stage::Stage::Restarting, &from, Some(to.clone()), None);
            let spawn = actor
                .ask(CommitApply(Some(UpdateReady {
                    version: to.clone(),
                    applied: true,
                })))
                .await
                .map_err(|e| format!("update actor unavailable: {e}"))?;
            if spawn {
                tracing::info!("update_apply: {to} in place, scheduling detached restart");
                restarter.schedule_restart(installer::RestartPlan {
                    rt: rt.clone(),
                    actor: actor.clone(),
                    kind,
                    from: from.clone(),
                    to: Some(to.clone()),
                });
            }
            Ok(UpdateApplyResult {
                status: UpdateApplyStatus::Applied,
                from,
                to: Some(to),
                restarting: true,
            })
        }
        Ok(Outcome::UpToDate) => {
            if let Some(to) = already_applied {
                let _ = ev_tx.send(UpdateProgress {
                    phase: UpdatePhase::Restarting,
                    version: Some(to.clone()),
                    message: format!("Restarting into already-applied {to}"),
                });
                reporter.report(stage::Stage::Restarting, &from, Some(to.clone()), None);
                let spawn = actor
                    .ask(CommitApply(None))
                    .await
                    .map_err(|e| format!("update actor unavailable: {e}"))?;
                if spawn {
                    tracing::info!(
                        "update_apply: already-applied {to} on disk, scheduling detached restart"
                    );
                    restarter.schedule_restart(installer::RestartPlan {
                        rt: rt.clone(),
                        actor: actor.clone(),
                        kind,
                        from: from.clone(),
                        to: Some(to.clone()),
                    });
                }
                Ok(UpdateApplyResult {
                    status: UpdateApplyStatus::Applied,
                    from,
                    to: Some(to),
                    restarting: true,
                })
            } else {
                let _ = ev_tx.send(UpdateProgress {
                    phase: UpdatePhase::Done,
                    version: Some(from.clone()),
                    message: format!("Already up to date ({from})"),
                });
                Ok(UpdateApplyResult {
                    status: UpdateApplyStatus::UpToDate,
                    from,
                    to: None,
                    restarting: false,
                })
            }
        }
        Ok(Outcome::Available { version, path }) => {
            let _ = actor
                .ask(CommitApply(Some(UpdateReady {
                    version: version.clone(),
                    applied: false,
                })))
                .await;
            let err = format!(
                "update {version} is available but {} is not writable; run `sudo t --update` on the host",
                path.display()
            );
            let _ = ev_tx.send(UpdateProgress {
                phase: UpdatePhase::Failed,
                version: Some(version.clone()),
                message: err.clone(),
            });
            reporter.report(
                stage::Stage::Failed,
                &from,
                Some(version),
                Some(err.clone()),
            );
            Err(err)
        }
        Err(e) => {
            if let Some(to) = already_applied {
                tracing::warn!(
                    "update_apply: manifest check failed ({e:#}); restarting into already-applied {to}"
                );
                let _ = ev_tx.send(UpdateProgress {
                    phase: UpdatePhase::Restarting,
                    version: Some(to.clone()),
                    message: format!("Restarting into already-applied {to}"),
                });
                reporter.report(stage::Stage::Restarting, &from, Some(to.clone()), None);
                let spawn = actor
                    .ask(CommitApply(None))
                    .await
                    .map_err(|err| format!("update actor unavailable: {err}"))?;
                if spawn {
                    restarter.schedule_restart(installer::RestartPlan {
                        rt: rt.clone(),
                        actor: actor.clone(),
                        kind,
                        from: from.clone(),
                        to: Some(to.clone()),
                    });
                }
                Ok(UpdateApplyResult {
                    status: UpdateApplyStatus::Applied,
                    from,
                    to: Some(to),
                    restarting: true,
                })
            } else {
                let msg = format!("{e:#}");
                let _ = ev_tx.send(UpdateProgress {
                    phase: UpdatePhase::Failed,
                    version: None,
                    message: msg.clone(),
                });
                reporter.report(stage::Stage::Failed, &from, None, Some(msg.clone()));
                Err(msg)
            }
        }
    };

    drop(ev_tx);
    let _ = pub_task.await;
    result
}

#[cfg(test)]
async fn apply_with<F, Fut, R>(
    actor: &ActorRef<UpdateActor>,
    current: Version,
    check: F,
    mut on_restart: R,
) -> Result<UpdateApplyResult, String>
where
    F: FnOnce(UpdateConfig, PathBuf, Version, Option<String>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Outcome>>,
    R: FnMut(Runtime),
{
    let preflight = actor.ask(PreflightApply).await.map_err(|e| match e {
        kameo::error::SendError::HandlerError(msg) => msg,
        other => format!("update actor unavailable: {other}"),
    })?;
    let _guard = preflight.apply_lock.lock().await;

    // Re-read state under the lock in case a concurrent call or tick already applied/restarted.
    let ctx = actor.ask(PreflightApply).await.map_err(|e| match e {
        kameo::error::SendError::HandlerError(msg) => msg,
        other => format!("update actor unavailable: {other}"),
    })?;
    let from = current.to_string();
    if ctx.restarting
        && let Some(to) = ctx.already_applied
    {
        return Ok(UpdateApplyResult {
            status: UpdateApplyStatus::Applied,
            from,
            to: Some(to),
            restarting: true,
        });
    }

    let already_applied = ctx.already_applied;
    let outcome = check(
        ctx.cfg,
        ctx.rt.data_dir.clone(),
        current,
        already_applied.clone(),
    )
    .await;

    match outcome {
        Ok(Outcome::Applied { from, to }) => {
            let spawn = actor
                .ask(CommitApply(Some(UpdateReady {
                    version: to.clone(),
                    applied: true,
                })))
                .await
                .map_err(|e| format!("update actor unavailable: {e}"))?;
            if spawn {
                tracing::info!("update_apply: {to} in place, restarting managed daemon");
                on_restart(ctx.rt);
            }
            Ok(UpdateApplyResult {
                status: UpdateApplyStatus::Applied,
                from,
                to: Some(to),
                restarting: true,
            })
        }
        Ok(Outcome::UpToDate) => {
            if let Some(to) = already_applied {
                let spawn = actor
                    .ask(CommitApply(None))
                    .await
                    .map_err(|e| format!("update actor unavailable: {e}"))?;
                if spawn {
                    tracing::info!(
                        "update_apply: already-applied {to} on disk, restarting managed daemon"
                    );
                    on_restart(ctx.rt);
                }
                return Ok(UpdateApplyResult {
                    status: UpdateApplyStatus::Applied,
                    from,
                    to: Some(to),
                    restarting: true,
                });
            }
            Ok(UpdateApplyResult {
                status: UpdateApplyStatus::UpToDate,
                from,
                to: None,
                restarting: false,
            })
        }
        Ok(Outcome::Available { version, path }) => {
            let _ = actor
                .ask(CommitApply(Some(UpdateReady {
                    version: version.clone(),
                    applied: false,
                })))
                .await;
            Err(format!(
                "update {version} is available but {} is not writable; run `sudo t --update` on the host",
                path.display()
            ))
        }
        Err(e) => {
            if let Some(to) = already_applied {
                tracing::warn!(
                    "update_apply: manifest check failed ({e:#}); restarting into already-applied {to}"
                );
                let spawn = actor
                    .ask(CommitApply(None))
                    .await
                    .map_err(|err| format!("update actor unavailable: {err}"))?;
                if spawn {
                    on_restart(ctx.rt);
                }
                return Ok(UpdateApplyResult {
                    status: UpdateApplyStatus::Applied,
                    from,
                    to: Some(to),
                    restarting: true,
                });
            }
            Err(format!("{e:#}"))
        }
    }
}

#[cfg(test)]
mod remote_update_tests;
pub mod rpc_support;
#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn manifest_parses_and_ignores_extras() {
        let m: Manifest = serde_json::from_str(
            r#"{"version":"0.2.0","notes":"x","platforms":{
                "darwin-aarch64":{"url":"u","signature":"s"},
                "cli-linux-x86_64":{"url":"u2","signature":"s2","extra":1}}}"#,
        )
        .unwrap();
        assert_eq!(m.version, "0.2.0");
        assert_eq!(m.platforms["cli-linux-x86_64"].url, "u2");
    }

    #[test]
    fn newer_same_major_only() {
        assert!(newer(&v("0.1.0"), &v("0.2.0")));
        assert!(!newer(&v("0.1.0"), &v("0.0.9")));
        assert!(!newer(&v("0.1.0"), &v("1.0.0")));
        assert!(!newer(&v("0.1.0"), &v("0.1.0")));
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OLD_HASH: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    /// One tarball entry: name (written raw, so `..` and `/` reach the reader
    /// unfiltered), type, bytes, and the size the header claims.
    struct Entry<'a> {
        name: &'a str,
        kind: tar::EntryType,
        data: &'a [u8],
        claimed: Option<u64>,
    }

    fn file<'a>(name: &'a str, data: &'a [u8]) -> Entry<'a> {
        Entry {
            name,
            kind: tar::EntryType::Regular,
            data,
            claimed: None,
        }
    }

    fn typed(name: &str, kind: tar::EntryType) -> Entry<'_> {
        Entry {
            name,
            kind,
            data: b"",
            claimed: None,
        }
    }

    /// `.tar.gz` of `entries` at `<dir>/theuth_0.2.0.tar.gz.part`.
    fn tarball(dir: &Path, entries: &[Entry<'_>]) -> PathBuf {
        use std::io::Write as _;

        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        for e in entries {
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().name[..e.name.len()].copy_from_slice(e.name.as_bytes());
            header.set_entry_type(e.kind);
            header.set_size(e.claimed.unwrap_or(e.data.len() as u64));
            header.set_mode(0o644);
            if e.kind == tar::EntryType::Symlink {
                header.set_link_name("/etc/passwd").unwrap();
            }
            header.set_cksum();
            tar.append(&header, e.data).unwrap();
        }
        let mut gz = tar.into_inner().unwrap();
        gz.flush().unwrap();
        let path = dir.join("theuth_0.2.0.tar.gz.part");
        std::fs::write(&path, gz.finish().unwrap()).unwrap();
        path
    }

    /// A dir holding an old `theuth` and its old helper, as after a previous update.
    fn installed() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("t");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(
            dir.path().join(format!("{HELPER_PREFIX}{OLD_HASH}")),
            b"old helper",
        )
        .unwrap();
        (dir, exe)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| (*s).to_owned()).collect();
        v.sort();
        v
    }

    /// A stand-in `theuth`: answers `--app-parser-hash` with `hash`.
    fn fake_theuth(hash: &str) -> Vec<u8> {
        format!("#!/bin/sh\necho {hash}\n").into_bytes()
    }

    #[tokio::test]
    async fn install_replaces_exe_and_adds_helpers_keeping_the_old_one() {
        let (dir, exe) = installed();
        let helper = format!("{HELPER_PREFIX}{HASH}");
        let old_helper = format!("{HELPER_PREFIX}{OLD_HASH}");
        let doc_helper = format!("{DOC_HELPER_PREFIX}59.5");
        let new_theuth = fake_theuth(HASH);
        let tb = tarball(
            dir.path(),
            &[
                file(&helper, b"#!/bin/sh\necho helper\n"),
                file(&doc_helper, b"docs"),
                file("t", &new_theuth),
            ],
        );

        install(&tb, &exe).await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new_theuth);
        assert_eq!(
            std::fs::read(dir.path().join(&helper)).unwrap(),
            b"#!/bin/sh\necho helper\n"
        );
        assert_eq!(
            std::fs::read(dir.path().join(&doc_helper)).unwrap(),
            b"docs"
        );
        #[cfg(unix)]
        for f in [
            &exe,
            &dir.path().join(&helper),
            &dir.path().join(&doc_helper),
        ] {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(f).unwrap().permissions().mode() & 0o777,
                0o755,
                "{f:?}"
            );
        }
        assert_eq!(
            std::fs::read(dir.path().join(&old_helper)).unwrap(),
            b"old helper",
            "an older theuth may still be running"
        );
        assert_eq!(
            names(dir.path()),
            sorted(&[
                "t",
                &helper,
                &doc_helper,
                &old_helper,
                "theuth_0.2.0.tar.gz.part"
            ]),
            "no .new leftovers"
        );

        // A payload without the documents helper (pre-59) still installs.
        let tb = tarball(dir.path(), &[file(&helper, b"h2"), file("t", &new_theuth)]);
        install(&tb, &exe).await.unwrap();
        assert_eq!(
            std::fs::read(dir.path().join(&doc_helper)).unwrap(),
            b"docs"
        );

        // A payload without the app-parser entry (a release after the in-process parser drops the stub)
        // installs without the probe; every helper already beside `t` stays.
        let not_a_program = b"not a program".to_vec();
        let tb = tarball(dir.path(), &[file("t", &not_a_program)]);
        install(&tb, &exe).await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), not_a_program);
        assert_eq!(
            std::fs::read(dir.path().join(&helper)).unwrap(),
            b"#!/bin/sh\necho helper\n"
        );
        assert_eq!(
            std::fs::read(dir.path().join(&old_helper)).unwrap(),
            b"old helper"
        );
    }

    #[tokio::test]
    async fn install_rejects_bad_payloads_and_leaves_the_installation_intact() {
        use tar::EntryType::{Directory, Symlink};

        let helper = format!("{HELPER_PREFIX}{HASH}");
        let old_helper = format!("{HELPER_PREFIX}{OLD_HASH}");
        let upper = format!("{HELPER_PREFIX}{}", HASH.to_uppercase());
        let wants_old = fake_theuth(OLD_HASH);
        let cases: Vec<(&str, Vec<Entry<'_>>)> = vec![
            (
                "t compiled against another helper",
                vec![file("t", &wants_old), file(&helper, b"h")],
            ),
            (
                "t probe fails",
                vec![file("t", b"#!/bin/sh\nexit 3\n"), file(&helper, b"h")],
            ),
            (
                "t not executable",
                vec![file("t", b"not a program"), file(&helper, b"h")],
            ),
            ("no t", vec![file(&helper, b"h")]),
            (
                "unqualified helper",
                vec![file("t", b"new"), file("theuth-app-parser", b"h")],
            ),
            (
                "short hash",
                vec![file("t", b"new"), file("theuth-app-parser-abc123", b"h")],
            ),
            (
                "uppercase hash",
                vec![file("t", b"new"), file(&upper, b"h")],
            ),
            (
                "unqualified documents helper",
                vec![
                    file("t", b"new"),
                    file(&helper, b"h"),
                    file("theuth-documents", b"d"),
                ],
            ),
            (
                "documents helper with a non-version suffix",
                vec![
                    file("t", b"new"),
                    file(&helper, b"h"),
                    file("theuth-documents-59.5.new", b"d"),
                ],
            ),
            (
                "two documents helpers",
                vec![
                    file("t", b"new"),
                    file(&helper, b"h"),
                    file("theuth-documents-59.5", b"d"),
                    file("theuth-documents-59.6", b"d2"),
                ],
            ),
            (
                "two helpers",
                vec![
                    file("t", b"new"),
                    file(&helper, b"h"),
                    file(&old_helper, b"h2"),
                ],
            ),
            (
                "two t",
                vec![file("t", b"new"), file("t", b"new2"), file(&helper, b"h")],
            ),
            (
                "stray file",
                vec![
                    file("t", b"new"),
                    file(&helper, b"h"),
                    file("._t", b"applesauce"),
                ],
            ),
            (
                "traversal",
                vec![file("../theuth", b"new"), file(&helper, b"h")],
            ),
            ("absolute", vec![file("/t", b"new"), file(&helper, b"h")]),
            ("nested", vec![file("bin/t", b"new"), file(&helper, b"h")]),
            ("symlink t", vec![typed("t", Symlink), file(&helper, b"h")]),
            (
                "symlink helper",
                vec![file("t", b"new"), typed(&helper, Symlink)],
            ),
            (
                "directory",
                vec![
                    file("t", b"new"),
                    file(&helper, b"h"),
                    typed("d", Directory),
                ],
            ),
            (
                "oversized (header claims > MAX_ENTRY)",
                vec![
                    Entry {
                        name: "theuth",
                        kind: tar::EntryType::Regular,
                        data: b"new",
                        claimed: Some(MAX_ENTRY + 1),
                    },
                    file(&helper, b"h"),
                ],
            ),
        ];
        for (what, entries) in cases {
            let (dir, exe) = installed();
            let tb = tarball(dir.path(), &entries);
            let err = install(&tb, &exe).await.unwrap_err();
            assert_eq!(std::fs::read(&exe).unwrap(), b"old", "{what}: {err:#}");
            assert_eq!(
                std::fs::read(dir.path().join(&old_helper)).unwrap(),
                b"old helper",
                "{what}"
            );
            assert_eq!(
                names(dir.path()),
                sorted(&["t", &old_helper, "theuth_0.2.0.tar.gz.part"]),
                "{what}: staged files must be removed ({err:#})"
            );
        }
    }

    /// Two updaters aimed at one `theuth`, interleaved: A is parked inside its hash
    /// probe (its fake `theuth` waits for a gate file) while B fails, then another
    /// B succeeds; then A is released. Each install must probe, rename, and
    /// clean only its own stage: B's failure must not strip A's files, B's
    /// success must land B's own helper, and A must still land its pair.
    #[tokio::test]
    async fn concurrent_installs_never_touch_each_others_stage() {
        const B_HASH: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd";
        let (dir, exe) = installed();
        let scratch = tempfile::tempdir().unwrap();
        let gate = scratch.path().join("go");
        let helper_a = format!("{HELPER_PREFIX}{HASH}");
        let helper_b = format!("{HELPER_PREFIX}{B_HASH}");
        let old_helper = format!("{HELPER_PREFIX}{OLD_HASH}");
        let theuth_a = format!(
            "#!/bin/sh\nwhile [ ! -e '{}' ]; do sleep 0.01; done\necho {HASH}\n",
            gate.display()
        )
        .into_bytes();
        let theuth_b = fake_theuth(B_HASH);
        let theuth_b_bad = fake_theuth(OLD_HASH);
        let staged = |dir: &Path| {
            names(dir)
                .into_iter()
                .filter(|n| n.contains(".new."))
                .count()
        };

        let tb_a = tarball(
            scratch.path(),
            &[file(&helper_a, b"helper a"), file("t", &theuth_a)],
        );
        let a = tokio::spawn({
            let exe = exe.clone();
            async move { install(&tb_a, &exe).await }
        });
        while staged(dir.path()) < 2 {
            assert!(!a.is_finished(), "A cannot finish before the gate opens");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // B fails its probe while A is staged: A's files survive.
        let tb = tarball(
            scratch.path(),
            &[file(&helper_b, b"helper b"), file("t", &theuth_b_bad)],
        );
        install(&tb, &exe).await.unwrap_err();
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(staged(dir.path()), 2, "B's cleanup removed A's stage");
        assert!(!dir.path().join(&helper_b).exists());

        // B succeeds while A is staged: B's own theuth and helper land.
        let tb = tarball(
            scratch.path(),
            &[file(&helper_b, b"helper b"), file("t", &theuth_b)],
        );
        install(&tb, &exe).await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), theuth_b);
        assert_eq!(
            std::fs::read(dir.path().join(&helper_b)).unwrap(),
            b"helper b"
        );
        assert_eq!(staged(dir.path()), 2, "B's rename consumed A's stage");
        assert!(!a.is_finished());

        // A is released: the probed theuth A lands with helper A.
        std::fs::write(&gate, b"").unwrap();
        a.await.unwrap().unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), theuth_a);
        assert_eq!(
            std::fs::read(dir.path().join(&helper_a)).unwrap(),
            b"helper a"
        );
        assert_eq!(
            std::fs::read(dir.path().join(&helper_b)).unwrap(),
            b"helper b"
        );
        assert_eq!(
            names(dir.path()),
            sorted(&["t", &helper_a, &helper_b, &old_helper]),
            "no .new leftovers"
        );
    }

    /// Ephemeral test-only minisign keypair (secret key discarded) signing a
    /// 115-byte `.tar.gz` containing one regular file `t` = `b"new-theuth-binary"`.
    pub(super) const TEST_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkgQURCQTVEOTQyQ0QwNzZFNApSV1RrZHRBc2xGMjZyZnliM1d3bmZJYUlsU1AzcTZzWDFRNzRCVmY2eWU0SFE3bEl2eDNsdnZzYQo=";
    pub(super) const TEST_SIG: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIG1pbmlzaWduIHNlY3JldCBrZXkKUlVUa2R0QXNsRjI2cmE3MXg1bERJVXgzRDB2MXFHTGpSQk8za1VEME9OMnlHSm50ek40NTVXRlJhR2pLK2JWdW9EK0NUMUNLSGVnZFlrM1dsK3Z0Z05hVUMrRmFBTy8zRGd3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk1NjkzNjEwCWZpbGU6cGF5bG9hZC50YXIuZ3oJaGFzaGVkCkgwdk1DQkQwNEhYZEtXS1MySnBkdTZTeFRxTm95TThZQm90NURyZDJGZG9HdXY5enREMFNKQ1IyQ1MxWUlSK0w4blQ1YUF2TzlRbE1ycWVuZnBNQUJ3PT0K";
    const TEST_TGZ_B64: &str = "H4sIAAAAAAAA/+3OMQqDQBAF0D3KXkAYA+p5FATTWJiV4O0Vm0CqNDEp3mv+8Jv5JX1fHLqmOfPwnhG3+nWffRttl3JcsC2tj9IvOV/x6h/N47Mq07iWqRruc79svx4EAAAAAAAAAADAR3Z4WsXXACgAAA==";
    const TEST_BINARY: &[u8] = b"new-theuth-binary";

    fn test_tgz() -> Vec<u8> {
        base64::prelude::BASE64_STANDARD
            .decode(TEST_TGZ_B64)
            .unwrap()
    }

    struct MockServer {
        base_url: String,
        hits: Arc<std::sync::atomic::AtomicUsize>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl MockServer {
        fn hits(&self) -> usize {
            self.hits.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn url(&self, path: &str) -> String {
            format!("{}{path}", self.base_url)
        }
    }

    async fn spawn_mock_server(
        handler: impl Fn(&str) -> (u16, Vec<u8>) + Send + Sync + 'static,
    ) -> MockServer {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt as _;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let hits = Arc::clone(&hits_bg);
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = stream.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        req.extend_from_slice(&buf[..n]);
                        if req.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    hits.fetch_add(1, Ordering::SeqCst);
                    let first_line = String::from_utf8_lossy(&req);
                    let path = first_line
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, body) = handler(path);
                    let reason = match status {
                        200 => "OK",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "Error",
                    };
                    let head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        MockServer {
            base_url: format!("http://{addr}"),
            hits,
            task,
        }
    }

    fn manifest_json(version: &str, platform_key: &str, payload_url: &str, sig: &str) -> Vec<u8> {
        serde_json::json!({
            "version": version,
            "platforms": {
                platform_key: {
                    "url": payload_url,
                    "signature": sig,
                }
            }
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn constants_and_update_config_endpoints() {
        assert_eq!(URL, GITHUB_URL);
        assert_eq!(DEFAULT_URLS, &[GITHUB_URL, WASABI_URL, S3_URL]);

        let def = UpdateConfig::default();
        assert!(def.enabled);
        assert_eq!(def.url, None);
        assert_eq!(def.endpoints(), DEFAULT_URLS);

        let empty_yaml: UpdateConfig = serde_yaml::from_str("{}").unwrap();
        assert!(empty_yaml.enabled);
        assert_eq!(empty_yaml.endpoints(), DEFAULT_URLS);

        let disabled_yaml: UpdateConfig = serde_yaml::from_str("enabled: false\n").unwrap();
        assert!(!disabled_yaml.enabled);
        assert_eq!(disabled_yaml.endpoints(), DEFAULT_URLS);

        let null_url_yaml: UpdateConfig = serde_yaml::from_str("url: ~\n").unwrap();
        assert_eq!(null_url_yaml.endpoints(), DEFAULT_URLS);

        let blank_url_yaml: UpdateConfig = serde_yaml::from_str("url: \"   \"\n").unwrap();
        assert_eq!(blank_url_yaml.endpoints(), DEFAULT_URLS);

        let custom_yaml: UpdateConfig =
            serde_yaml::from_str("url: https://scratch.example/latest.json\n").unwrap();
        assert_eq!(
            custom_yaml.endpoints(),
            vec!["https://scratch.example/latest.json"]
        );
    }

    /// A release manifest carrying both flavours of the Linux CLI (`release-s3.sh`).
    fn two_flavour_manifest() -> Vec<u8> {
        serde_json::json!({
            "version": "2.2.0",
            "platforms": {
                "cli-linux-x86_64": {"url": "https://r.example/full.tar.gz", "signature": "s-full"},
                "cli-lite-linux-x86_64": {"url": "https://r.example/lite.tar.gz", "signature": "s-lite"},
            }
        })
        .to_string()
        .into_bytes()
    }

    async fn chosen_url(manifest: Vec<u8>, flavor: Flavor) -> Option<String> {
        let srv = spawn_mock_server(move |path| match path {
            "/latest.json" => (200, manifest.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        let url = srv.url("/latest.json");
        let key = flavored_platform_key(InstallKind::LinuxHeadless, "linux", "x86_64", flavor);
        let client = build_http_client().unwrap();
        let r = resolve_chain(
            &client,
            &[url.as_str()],
            &key,
            &v("2.1.0"),
            UpdateChannel::Stable,
        )
        .await;
        r.candidate.map(|(c, _)| c.platform.url)
    }

    // A lite node installs only `cli-lite-*` artefacts and a full node only full ones; a
    // manifest without the lite key is "no update" for a lite node, never the full tarball.
    #[tokio::test]
    async fn each_flavour_updates_only_to_its_own_artefact() {
        assert_eq!(
            chosen_url(two_flavour_manifest(), Flavor::Lite)
                .await
                .as_deref(),
            Some("https://r.example/lite.tar.gz")
        );
        assert_eq!(
            chosen_url(two_flavour_manifest(), Flavor::Full)
                .await
                .as_deref(),
            Some("https://r.example/full.tar.gz")
        );
        let full_only = manifest_json(
            "2.2.0",
            "cli-linux-x86_64",
            "https://r.example/full.tar.gz",
            "s",
        );
        assert_eq!(chosen_url(full_only, Flavor::Lite).await, None);
        for kind in [
            InstallKind::LinuxHeadless,
            InstallKind::HomebrewCli,
            InstallKind::MacosApp,
            InstallKind::Windows,
            InstallKind::CloudNode,
        ] {
            assert_eq!(
                flavored_platform_key(kind, "linux", "aarch64", Flavor::Lite),
                "cli-lite-linux-aarch64",
                "{kind:?}"
            );
        }
        assert_eq!(
            flavored_platform_key(InstallKind::MacosApp, "macos", "aarch64", Flavor::Full),
            "darwin-aarch64"
        );
    }

    #[tokio::test]
    async fn fallback_primary_succeeds_without_contacting_secondary() {
        let key = host_platform_key();
        let tgz = test_tgz();
        let payload_holder = Arc::new(std::sync::OnceLock::<String>::new());
        let payload_ref = Arc::clone(&payload_holder);
        let primary = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.2.0", &key, payload_ref.get().unwrap(), TEST_SIG),
            ),
            "/payload.tar.gz" => (200, tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        payload_holder.set(primary.url("/payload.tar.gz")).unwrap();

        let secondary = spawn_mock_server(|_| (200, Vec::new())).await;

        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let endpoints = [primary.url("/latest.json"), secondary.url("/latest.json")];
        let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

        let outcome = check_and_apply_with(
            &endpoint_refs,
            data_dir.path(),
            &exe,
            &v("2.1.0"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            Outcome::Applied {
                from: "2.1.0".into(),
                to: "2.2.0".into(),
            }
        );
        assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
        assert_eq!(primary.hits(), 2);
        assert_eq!(secondary.hits(), 0, "fallback must not be contacted");
        assert!(names(&data_dir.path().join("updates")).is_empty());
        drop(dir);
    }

    #[tokio::test]
    async fn fallback_primary_http_404_and_500_uses_secondary() {
        for status in [404u16, 500u16] {
            let primary = spawn_mock_server(move |_| (status, b"error".to_vec())).await;

            let key = host_platform_key();
            let tgz = test_tgz();
            let payload_holder = Arc::new(std::sync::OnceLock::<String>::new());
            let payload_ref = Arc::clone(&payload_holder);
            let secondary = spawn_mock_server(move |path| match path {
                "/latest.json" => (
                    200,
                    manifest_json("2.2.0", &key, payload_ref.get().unwrap(), TEST_SIG),
                ),
                "/payload.tar.gz" => (200, tgz.clone()),
                _ => (404, Vec::new()),
            })
            .await;
            payload_holder
                .set(secondary.url("/payload.tar.gz"))
                .unwrap();

            let (dir, exe) = installed();
            let data_dir = tempfile::tempdir().unwrap();
            let endpoints = [primary.url("/latest.json"), secondary.url("/latest.json")];
            let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

            let outcome = check_and_apply_with(
                &endpoint_refs,
                data_dir.path(),
                &exe,
                &v("2.1.0"),
                None,
                TEST_PUBKEY,
            )
            .await
            .unwrap();

            assert_eq!(
                outcome,
                Outcome::Applied {
                    from: "2.1.0".into(),
                    to: "2.2.0".into(),
                },
                "status {status}"
            );
            assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
            assert_eq!(primary.hits(), 1);
            assert_eq!(secondary.hits(), 2);
            drop(dir);
        }
    }

    #[tokio::test]
    async fn fallback_primary_payload_error_uses_secondary() {
        for payload_status in [500u16, 404u16] {
            let key = host_platform_key();
            let p_holder = Arc::new(std::sync::OnceLock::<String>::new());
            let p_ref = Arc::clone(&p_holder);
            let p_key = key.clone();
            let primary = spawn_mock_server(move |path| match path {
                "/latest.json" => (
                    200,
                    manifest_json("2.2.0", &p_key, p_ref.get().unwrap(), TEST_SIG),
                ),
                "/payload.tar.gz" => (payload_status, b"broken payload".to_vec()),
                _ => (404, Vec::new()),
            })
            .await;
            p_holder.set(primary.url("/payload.tar.gz")).unwrap();

            let tgz = test_tgz();
            let s_holder = Arc::new(std::sync::OnceLock::<String>::new());
            let s_ref = Arc::clone(&s_holder);
            let secondary = spawn_mock_server(move |path| match path {
                "/latest.json" => (
                    200,
                    manifest_json("2.2.0", &key, s_ref.get().unwrap(), TEST_SIG),
                ),
                "/payload.tar.gz" => (200, tgz.clone()),
                _ => (404, Vec::new()),
            })
            .await;
            s_holder.set(secondary.url("/payload.tar.gz")).unwrap();

            let (dir, exe) = installed();
            let data_dir = tempfile::tempdir().unwrap();
            let endpoints = [primary.url("/latest.json"), secondary.url("/latest.json")];
            let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

            let outcome = check_and_apply_with(
                &endpoint_refs,
                data_dir.path(),
                &exe,
                &v("2.1.0"),
                None,
                TEST_PUBKEY,
            )
            .await
            .unwrap();

            assert_eq!(
                outcome,
                Outcome::Applied {
                    from: "2.1.0".into(),
                    to: "2.2.0".into(),
                },
                "payload status {payload_status}"
            );
            assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
            assert_eq!(primary.hits(), 2, "primary manifest + failed payload");
            assert_eq!(secondary.hits(), 2, "secondary manifest + payload");
            assert!(
                names(&data_dir.path().join("updates")).is_empty(),
                "partial temp files must be cleaned up"
            );
            drop(dir);
        }
    }

    #[tokio::test]
    async fn fallback_primary_up_to_date_does_not_contact_secondary() {
        for remote_ver in ["2.1.0", "2.0.9", "3.0.0"] {
            let key = host_platform_key();
            let primary = spawn_mock_server(move |_| {
                (
                    200,
                    manifest_json(remote_ver, &key, "http://127.0.0.1:1/unused", TEST_SIG),
                )
            })
            .await;
            let secondary = spawn_mock_server(|_| (200, Vec::new())).await;

            let (dir, exe) = installed();
            let data_dir = tempfile::tempdir().unwrap();
            let endpoints = [primary.url("/latest.json"), secondary.url("/latest.json")];
            let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

            let outcome = check_and_apply_with(
                &endpoint_refs,
                data_dir.path(),
                &exe,
                &v("2.1.0"),
                None,
                TEST_PUBKEY,
            )
            .await
            .unwrap();

            assert_eq!(outcome, Outcome::UpToDate, "remote {remote_ver}");
            assert_eq!(primary.hits(), 1);
            assert_eq!(secondary.hits(), 0, "fallback must not be contacted");
            drop(dir);
        }
    }

    #[tokio::test]
    async fn fallback_both_endpoints_fail_returns_error() {
        let primary = spawn_mock_server(|_| (404, b"not found".to_vec())).await;
        let secondary = spawn_mock_server(|_| (500, b"boom".to_vec())).await;

        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let endpoints = [primary.url("/latest.json"), secondary.url("/latest.json")];
        let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

        let err = check_and_apply_with(
            &endpoint_refs,
            data_dir.path(),
            &exe,
            &v("2.1.0"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains(&endpoints[0]), "missing primary url: {msg}");
        assert!(msg.contains(&endpoints[1]), "missing secondary url: {msg}");
        assert_eq!(primary.hits(), 1);
        assert_eq!(secondary.hits(), 1);
        drop(dir);
    }

    #[tokio::test]
    async fn explicit_custom_url_does_not_fall_back() {
        let custom = spawn_mock_server(|_| (500, b"custom fail".to_vec())).await;
        let cfg = UpdateConfig {
            enabled: true,
            url: Some(custom.url("/latest.json")),
            interval_secs: None,
            channel: UpdateChannel::Stable,
        };
        let endpoints = cfg.endpoints();
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0], custom.url("/latest.json"));

        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let err = check_and_apply_with(
            &endpoints,
            data_dir.path(),
            &exe,
            &v("2.1.0"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains(&custom.url("/latest.json")));
        assert_eq!(custom.hits(), 1);
        drop(dir);
    }

    #[tokio::test]
    async fn fallback_primary_missing_platform_uses_secondary() {
        let primary = spawn_mock_server(|_| {
            (
                200,
                manifest_json(
                    "2.2.0",
                    "cli-otheros-otherarch",
                    "http://127.0.0.1:1/unused",
                    TEST_SIG,
                ),
            )
        })
        .await;

        let key = host_platform_key();
        let tgz = test_tgz();
        let s_holder = Arc::new(std::sync::OnceLock::<String>::new());
        let s_ref = Arc::clone(&s_holder);
        let secondary = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.2.0", &key, s_ref.get().unwrap(), TEST_SIG),
            ),
            "/payload.tar.gz" => (200, tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        s_holder.set(secondary.url("/payload.tar.gz")).unwrap();

        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let endpoints = [primary.url("/latest.json"), secondary.url("/latest.json")];
        let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

        let outcome = check_and_apply_with(
            &endpoint_refs,
            data_dir.path(),
            &exe,
            &v("2.1.0"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            Outcome::Applied {
                from: "2.1.0".into(),
                to: "2.2.0".into(),
            }
        );
        assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
        assert_eq!(primary.hits(), 1);
        assert_eq!(secondary.hits(), 2);
        drop(dir);
    }

    #[tokio::test]
    async fn bad_signature_is_rejected_and_leaves_exe_intact() {
        let key = host_platform_key();
        let mut tampered = test_tgz();
        tampered[0] ^= 0xff;
        let p_holder = Arc::new(std::sync::OnceLock::<String>::new());
        let p_ref = Arc::clone(&p_holder);
        let primary = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.2.0", &key, p_ref.get().unwrap(), TEST_SIG),
            ),
            "/payload.tar.gz" => (200, tampered.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        p_holder.set(primary.url("/payload.tar.gz")).unwrap();

        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let endpoints = [primary.url("/latest.json")];
        let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

        let err = check_and_apply_with(
            &endpoint_refs,
            data_dir.path(),
            &exe,
            &v("2.1.0"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("signature does not verify"));
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(names(&data_dir.path().join("updates")).is_empty());
        drop(dir);
    }

    #[test]
    fn update_config_check_interval_defaults_custom_and_clamps() {
        assert_eq!(EVERY, Duration::from_secs(30 * 60));
        assert_eq!(JITTER_SECS, 120);

        let def = UpdateConfig::default();
        assert_eq!(def.interval_secs, None);
        assert_eq!(def.check_interval(), Duration::from_secs(30 * 60));

        let custom = UpdateConfig {
            interval_secs: Some(600),
            ..UpdateConfig::default()
        };
        assert_eq!(custom.check_interval(), Duration::from_secs(600));

        let exact_min = UpdateConfig {
            interval_secs: Some(60),
            ..UpdateConfig::default()
        };
        assert_eq!(exact_min.check_interval(), Duration::from_secs(60));

        for too_low in [0, 1, 59] {
            let clamped = UpdateConfig {
                interval_secs: Some(too_low),
                ..UpdateConfig::default()
            };
            assert_eq!(
                clamped.check_interval(),
                Duration::from_secs(60),
                "interval_secs={too_low} must clamp to 60s"
            );
        }

        let from_empty: UpdateConfig = serde_yaml::from_str("{}").unwrap();
        assert_eq!(from_empty.check_interval(), Duration::from_secs(30 * 60));

        let from_null: UpdateConfig = serde_yaml::from_str("interval_secs: ~\n").unwrap();
        assert_eq!(from_null.check_interval(), Duration::from_secs(30 * 60));

        let from_custom: UpdateConfig = serde_yaml::from_str("interval_secs: 900\n").unwrap();
        assert_eq!(from_custom.check_interval(), Duration::from_secs(900));

        let from_clamped: UpdateConfig = serde_yaml::from_str("interval_secs: 15\n").unwrap();
        assert_eq!(from_clamped.check_interval(), Duration::from_secs(60));
    }

    async fn spawn_test_actor_with(
        cfg: UpdateConfig,
        managed: bool,
        debug_build: bool,
        bundled_sidecar: bool,
        attached: Arc<std::sync::atomic::AtomicUsize>,
    ) -> (Runtime, ActorRef<UpdateActor>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let probe: Arc<dyn InstallProbe> = if bundled_sidecar {
            Arc::new(
                MockInstallProbe::linux_headless("/tmp/t", true, managed)
                    .with_env("THEUTH_PARENT_PID", "1"),
            )
        } else {
            Arc::new(MockInstallProbe::linux_headless(
                "/usr/local/bin/t",
                true,
                managed,
            ))
        };
        let actor = UpdateActor::spawn_custom(
            rt.clone(),
            UpdateActorOptions {
                cfg,
                debug_build,
                probe,
                installer: None,
                restarter: Arc::new(installer::SystemRestarter),
                current_override: None,
                pubkey_b64: None,
                pubkey_pq: None,
                attached: Some(Arc::new(move || {
                    attached.load(std::sync::atomic::Ordering::SeqCst)
                })),
            },
        );
        rt.subscribe::<UpdateActor, agent::AgentEvent>(&actor).await;
        (rt, actor, dir)
    }

    async fn spawn_test_actor(
        managed: bool,
        attached: Arc<std::sync::atomic::AtomicUsize>,
    ) -> (Runtime, ActorRef<UpdateActor>, tempfile::TempDir) {
        spawn_test_actor_with(UpdateConfig::default(), managed, false, false, attached).await
    }

    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    fn turn_started_event(session: runtime::SessionId, turn: runtime::TurnId) -> agent::AgentEvent {
        agent::AgentEvent::TurnStarted {
            session,
            turn,
            text: "hi".into(),
            model: "test".into(),
            turn_seq: 1,
            channel: None,
        }
    }

    fn turn_finished_event(
        session: runtime::SessionId,
        turn: runtime::TurnId,
        stop_reason: &str,
    ) -> agent::AgentEvent {
        agent::AgentEvent::TurnFinished {
            session,
            turn,
            stop_reason: stop_reason.into(),
            usage: agent::Usage::default(),
            context: 0,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn managed_daemon_restarts_after_idle_without_waiting_for_every() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attached = Arc::new(AtomicUsize::new(0));
        let (rt, actor, _dir) = spawn_test_actor(true, Arc::clone(&attached)).await;
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_bg = Arc::clone(&checks);

        let task = tokio::spawn(run_tick_loop(
            rt.clone(),
            actor.clone(),
            EVERY,
            0,
            move |_applied| {
                checks_bg.fetch_add(1, Ordering::SeqCst);
                async {
                    Ok(Outcome::Applied {
                        from: "2.31.2".into(),
                        to: "2.32.0".into(),
                    })
                }
            },
        ));
        settle().await;

        // First check runs at FIRST_CHECK (60 s); daemon is only 60 s old (< 10 min idle).
        tokio::time::advance(FIRST_CHECK).await;
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(!task.is_finished(), "must wait for IDLE_BEFORE_EXIT");

        // Advance one IDLE_POLL at a time up to just before IDLE_BEFORE_EXIT (9m30s total):
        // still waiting, and no extra manifest fetch occurs.
        let polls_before_ready =
            (IDLE_BEFORE_EXIT - FIRST_CHECK).as_secs() / IDLE_POLL.as_secs() - 1;
        for _ in 0..polls_before_ready {
            tokio::time::advance(IDLE_POLL).await;
            settle().await;
            assert!(
                !task.is_finished(),
                "must not restart before IDLE_BEFORE_EXIT"
            );
        }
        assert_eq!(
            checks.load(Ordering::SeqCst),
            1,
            "idle polls must not re-fetch the network manifest"
        );

        // One more IDLE_POLL crosses IDLE_BEFORE_EXIT (10 min << EVERY 30 min): restarts now.
        tokio::time::advance(IDLE_POLL).await;
        settle().await;
        assert!(
            task.is_finished(),
            "must restart once IDLE_BEFORE_EXIT elapses"
        );
        assert!(task.await.unwrap());
        assert_eq!(checks.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn active_turn_blocks_restart_until_finished_and_idle() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attached = Arc::new(AtomicUsize::new(0));
        let (rt, actor, _dir) = spawn_test_actor(true, Arc::clone(&attached)).await;
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_bg = Arc::clone(&checks);

        let s1 = runtime::SessionId::new();
        let t1 = runtime::TurnId::new();
        let s2 = runtime::SessionId::new();
        let t2 = runtime::TurnId::new();
        let s3 = runtime::SessionId::new();
        let t3 = runtime::TurnId::new();
        let s4 = runtime::SessionId::new();
        let t4 = runtime::TurnId::new();

        // Start four turns via both TurnStarted and TurnResumed.
        rt.publish(turn_started_event(s1, t1)).await;
        rt.publish(agent::AgentEvent::TurnResumed {
            session: s2,
            turn: t2,
            kind: agent::durability::ResumeKind::Suspended,
            interrupted_at: chrono::Utc::now(),
            resumed_at: chrono::Utc::now(),
            partial_dropped: false,
            cause: agent::durability::ResumeCause::Update,
            from: None,
        })
        .await;
        rt.publish(turn_started_event(s3, t3)).await;
        rt.publish(turn_started_event(s4, t4)).await;
        settle().await;

        let task = tokio::spawn(run_tick_loop(
            rt.clone(),
            actor.clone(),
            EVERY,
            0,
            move |_applied| {
                checks_bg.fetch_add(1, Ordering::SeqCst);
                async {
                    Ok(Outcome::Applied {
                        from: "2.31.2".into(),
                        to: "2.32.0".into(),
                    })
                }
            },
        ));
        settle().await;

        // First check applies the update at t=60 s.
        tokio::time::advance(FIRST_CHECK).await;
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);

        // Advance well past IDLE_BEFORE_EXIT (15 min) while turns are still in flight.
        tokio::time::advance(IDLE_BEFORE_EXIT + Duration::from_secs(5 * 60)).await;
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(
            !task.is_finished(),
            "active turns must block restart even past IDLE_BEFORE_EXIT"
        );

        // End three of the four turns (normal, cancelled, error) — one still active.
        rt.publish(turn_finished_event(s1, t1, "end_turn")).await;
        rt.publish(turn_finished_event(s2, t2, "cancelled")).await;
        rt.publish(turn_finished_event(s3, t3, "error")).await;
        tokio::time::advance(IDLE_POLL).await;
        settle().await;
        assert!(
            !task.is_finished(),
            "remaining active turn must still block"
        );

        // End the final turn (suspended): active_turns becomes empty and idle clock resets.
        rt.publish(agent::AgentEvent::TurnSuspended {
            session: s4,
            turn: t4,
            reason: "transfer".into(),
            resume_at: None,
        })
        .await;
        settle().await;

        // Step IDLE_POLL up to just before IDLE_BEFORE_EXIT after the turn ended: still waiting.
        let polls_before_ready = IDLE_BEFORE_EXIT.as_secs() / IDLE_POLL.as_secs() - 1;
        for _ in 0..polls_before_ready {
            tokio::time::advance(IDLE_POLL).await;
            settle().await;
            assert!(
                !task.is_finished(),
                "ending a turn must reset the idle window"
            );
        }

        // Once IDLE_BEFORE_EXIT elapses after the turn ended: restarts cleanly.
        tokio::time::advance(IDLE_POLL).await;
        settle().await;
        assert!(task.is_finished(), "must restart once idle after turn ends");
        assert!(task.await.unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn attached_client_blocks_restart_until_detached_and_idle() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attached = Arc::new(AtomicUsize::new(1));
        let (rt, actor, _dir) = spawn_test_actor(true, Arc::clone(&attached)).await;
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_bg = Arc::clone(&checks);

        let task = tokio::spawn(run_tick_loop(
            rt.clone(),
            actor.clone(),
            EVERY,
            0,
            move |_applied| {
                checks_bg.fetch_add(1, Ordering::SeqCst);
                async {
                    Ok(Outcome::Applied {
                        from: "2.31.2".into(),
                        to: "2.32.0".into(),
                    })
                }
            },
        ));
        settle().await;

        // First check applies the update at t=60 s.
        tokio::time::advance(FIRST_CHECK).await;
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);

        // Advance past IDLE_BEFORE_EXIT while a client is attached.
        tokio::time::advance(IDLE_BEFORE_EXIT + Duration::from_secs(60)).await;
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(
            !task.is_finished(),
            "attached client must block restart even when idle"
        );

        // Client disconnects: next IDLE_POLL restarts without waiting for EVERY or re-fetching.
        attached.store(0, Ordering::SeqCst);
        tokio::time::advance(IDLE_POLL).await;
        settle().await;
        assert!(task.is_finished(), "must restart once client detaches");
        assert!(task.await.unwrap());
        assert_eq!(checks.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn unmanaged_daemon_does_not_restart() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attached = Arc::new(AtomicUsize::new(0));
        let (rt, actor, _dir) = spawn_test_actor(false, Arc::clone(&attached)).await;
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_bg = Arc::clone(&checks);

        let task = tokio::spawn(run_tick_loop(
            rt.clone(),
            actor.clone(),
            EVERY,
            0,
            move |_applied| {
                checks_bg.fetch_add(1, Ordering::SeqCst);
                async {
                    Ok(Outcome::Applied {
                        from: "2.31.2".into(),
                        to: "2.32.0".into(),
                    })
                }
            },
        ));
        settle().await;

        tokio::time::advance(FIRST_CHECK).await;
        settle().await;
        tokio::time::advance(IDLE_BEFORE_EXIT + Duration::from_secs(60)).await;
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(
            !task.is_finished(),
            "unmanaged daemon must never self-restart"
        );
        assert_eq!(
            actor.ask(Status).await.unwrap(),
            Some(UpdateReady {
                version: "2.32.0".into(),
                applied: true,
            })
        );

        rt.shutdown.cancel();
        assert!(!task.await.unwrap());
    }

    enum ZipEntry<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
    }

    fn zip_payload(dir: &Path, entries: &[ZipEntry<'_>]) -> PathBuf {
        use std::io::Write as _;

        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for entry in entries {
            match entry {
                ZipEntry::File(name, data) => {
                    w.start_file(*name, opts).unwrap();
                    w.write_all(data).unwrap();
                }
                ZipEntry::Dir(name) => {
                    w.add_directory(*name, opts).unwrap();
                }
                ZipEntry::Symlink(name, target) => {
                    w.add_symlink(*name, *target, opts).unwrap();
                }
            }
        }
        let bytes = w.finish().unwrap().into_inner();
        let path = dir.join("theuth_0.2.0.zip.part");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn installed_win() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("t.exe");
        std::fs::write(&exe, b"old-win").unwrap();
        std::fs::write(
            dir.path().join(format!("{HELPER_PREFIX}{OLD_HASH}.exe")),
            b"old win helper",
        )
        .unwrap();
        (dir, exe)
    }

    #[test]
    fn is_helper_name_accepts_unix_and_windows_suffixes() {
        let unix_helper = format!("{HELPER_PREFIX}{HASH}");
        let win_helper = format!("{HELPER_PREFIX}{HASH}.exe");
        let upper_unix = format!("{HELPER_PREFIX}{}", HASH.to_uppercase());
        let upper_win = format!("{HELPER_PREFIX}{}.exe", HASH.to_uppercase());

        // Unix (`""`).
        assert!(is_helper_name(&unix_helper, ""));
        assert!(!is_helper_name(&win_helper, ""));
        assert!(!is_helper_name("theuth-app-parser", ""));
        assert!(!is_helper_name("theuth-app-parser-abc123", ""));
        assert!(!is_helper_name(&upper_unix, ""));
        assert!(is_doc_helper_name("theuth-documents-59.5", ""));
        assert!(!is_doc_helper_name("theuth-documents-59.5.exe", ""));

        // Windows (`".exe"`).
        assert!(is_helper_name(&win_helper, ".exe"));
        assert!(!is_helper_name(&unix_helper, ".exe"));
        assert!(!is_helper_name("theuth-app-parser.exe", ".exe"));
        assert!(!is_helper_name("theuth-app-parser-.exe", ".exe"));
        assert!(!is_helper_name("theuth-app-parser-abc123.exe", ".exe"));
        assert!(!is_helper_name(
            &format!("{HELPER_PREFIX}{}a.exe", HASH),
            ".exe"
        ));
        assert!(!is_helper_name(&upper_win, ".exe"));
        assert!(is_doc_helper_name("theuth-documents-59.5.exe", ".exe"));
        assert!(!is_doc_helper_name("theuth-documents-59.5", ".exe"));
        assert!(!is_doc_helper_name("theuth-documents-59.5.new.exe", ".exe"));
    }

    #[test]
    fn payload_temp_ext_derives_from_url() {
        assert_eq!(
            payload_temp_ext("https://example.com/theuth_2.32.0_windows-x86_64.zip"),
            "zip"
        );
        assert_eq!(
            payload_temp_ext("https://example.com/theuth.zip?X-Amz-Signature=deadbeef"),
            "zip"
        );
        assert_eq!(
            payload_temp_ext("https://example.com/theuth_2.32.0_macos-aarch64.tar.gz"),
            "tar.gz"
        );
        assert_eq!(
            payload_temp_ext("https://example.com/theuth.tgz#frag"),
            "tar.gz"
        );
        assert_eq!(
            payload_temp_ext("https://example.com/latest/payload"),
            "pkg"
        );
    }

    #[test]
    fn is_bundled_sidecar_covers_macos_windows_linux_and_standalone() {
        // macOS .app bundle (both slash styles).
        assert!(is_bundled_sidecar(
            Path::new("/Applications/theuth.app/Contents/MacOS/t"),
            None,
            false,
        ));
        assert!(is_bundled_sidecar(
            Path::new(r"C:\theuth.app\Contents\MacOS\t"),
            None,
            false,
        ));

        // Windows desktop bundle: sibling `theuth-desktop.exe` beside `t.exe`.
        let win_bundle = tempfile::tempdir().unwrap();
        let win_exe = win_bundle.path().join("t.exe");
        std::fs::write(&win_exe, b"").unwrap();
        std::fs::write(win_bundle.path().join("theuth-desktop.exe"), b"").unwrap();
        assert!(is_bundled_sidecar(&win_exe, None, false));

        // Windows desktop-spawned sidecar via `THEUTH_PARENT_PID`.
        assert!(is_bundled_sidecar(Path::new(r"C:\tools\t.exe"), None, true,));

        // Linux package bundle (.deb/.rpm/AppImage): sibling `theuth-desktop` beside `t`.
        let linux_bundle = tempfile::tempdir().unwrap();
        let linux_exe = linux_bundle.path().join("t");
        std::fs::write(&linux_exe, b"").unwrap();
        std::fs::write(linux_bundle.path().join("theuth-desktop"), b"").unwrap();
        assert!(is_bundled_sidecar(&linux_exe, None, false));

        // Linux AppImage mount via `$APPDIR`.
        let appdir = Path::new("/tmp/.mount_theuthAbCdEf");
        assert!(is_bundled_sidecar(
            Path::new("/tmp/.mount_theuthAbCdEf/usr/bin/t"),
            Some(appdir),
            false,
        ));
        // Unrelated `$APPDIR` in environment must not suppress standalone CLI updates.
        assert!(!is_bundled_sidecar(
            Path::new("/usr/local/bin/t"),
            Some(appdir),
            false,
        ));
        // Empty `$APPDIR` must not match.
        assert!(!is_bundled_sidecar(
            Path::new("/usr/local/bin/t"),
            Some(Path::new("")),
            false,
        ));

        // Standalone CLI directory without `theuth-desktop` / `theuth-desktop.exe`.
        let standalone = tempfile::tempdir().unwrap();
        let standalone_unix = standalone.path().join("t");
        let standalone_win = standalone.path().join("t.exe");
        std::fs::write(&standalone_unix, b"").unwrap();
        std::fs::write(&standalone_win, b"").unwrap();
        assert!(!is_bundled_sidecar(&standalone_unix, None, false));
        assert!(!is_bundled_sidecar(&standalone_win, None, false));

        // A subdirectory named `theuth-desktop` is not a sibling executable file.
        std::fs::create_dir(standalone.path().join("theuth-desktop")).unwrap();
        assert!(!is_bundled_sidecar(&standalone_unix, None, false));

        // Homebrew Cellar install is standalone (updated via `brew upgrade`).
        assert!(!is_bundled_sidecar(
            Path::new("/opt/homebrew/Cellar/theuth/2.32.0/bin/t"),
            None,
            false,
        ));
    }

    #[tokio::test]
    async fn unpack_zip_stages_windows_exe_and_helpers() {
        let (dir, exe) = installed_win();
        let helper = format!("{HELPER_PREFIX}{HASH}.exe");
        let doc_helper = format!("{DOC_HELPER_PREFIX}59.5.exe");
        let zp = zip_payload(
            dir.path(),
            &[
                ZipEntry::File("t.exe", b"new-win-cli-binary"),
                ZipEntry::File(&helper, b"new-win-helper-binary"),
                ZipEntry::File(&doc_helper, b"new-win-docs-binary"),
            ],
        );

        let mut staged = Vec::new();
        let hash = unpack(&zp, &exe, dir.path(), ".new.42-deadbeef", &mut staged).unwrap();
        // Hash passed to `probe` must NOT carry `.exe`.
        assert_eq!(hash.as_deref(), Some(HASH));
        assert_eq!(staged.len(), 3);
        // `t.exe` is sorted last so helpers commit first.
        assert_eq!(staged[2].1, exe);
        assert_eq!(
            staged[2].0.file_name().and_then(|n| n.to_str()),
            Some("t.new.42-deadbeef.exe")
        );
        assert_eq!(std::fs::read(&staged[2].0).unwrap(), b"new-win-cli-binary");

        // Helper keeps `.exe` on both staged path and destination path beside `t.exe`.
        let helper_dest = dir.path().join(&helper);
        let helper_stage = staged
            .iter()
            .find(|(_, dest)| *dest == helper_dest)
            .expect("helper staged with .exe dest");
        let expected_helper_stage = format!("{HELPER_PREFIX}{HASH}.new.42-deadbeef.exe");
        assert_eq!(
            helper_stage.0.file_name().and_then(|n| n.to_str()),
            Some(expected_helper_stage.as_str())
        );
        assert_eq!(
            std::fs::read(&helper_stage.0).unwrap(),
            b"new-win-helper-binary"
        );

        let doc_dest = dir.path().join(&doc_helper);
        let doc_stage = staged
            .iter()
            .find(|(_, dest)| *dest == doc_dest)
            .expect("doc helper staged with .exe dest");
        assert_eq!(std::fs::read(&doc_stage.0).unwrap(), b"new-win-docs-binary");

        for (new, _) in &staged {
            let _ = std::fs::remove_file(new);
        }

        // End-to-end `install` of a `t.exe`-only zip (no app-parser probe) works on every OS.
        let zp_only_t = zip_payload(dir.path(), &[ZipEntry::File("t.exe", b"standalone-win")]);
        install(&zp_only_t, &exe).await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"standalone-win");
        assert_eq!(
            std::fs::read(dir.path().join(format!("{HELPER_PREFIX}{OLD_HASH}.exe"))).unwrap(),
            b"old win helper"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_zip_replaces_exe_and_probes_helper() {
        let (dir, exe) = installed_win();
        let helper = format!("{HELPER_PREFIX}{HASH}.exe");
        let old_helper = format!("{HELPER_PREFIX}{OLD_HASH}.exe");
        let new_theuth = fake_theuth(HASH);
        let zp = zip_payload(
            dir.path(),
            &[
                ZipEntry::File(&helper, b"win-helper"),
                ZipEntry::File("t.exe", &new_theuth),
            ],
        );

        install(&zp, &exe).await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new_theuth);
        assert_eq!(
            std::fs::read(dir.path().join(&helper)).unwrap(),
            b"win-helper"
        );
        assert_eq!(
            std::fs::read(dir.path().join(&old_helper)).unwrap(),
            b"old win helper"
        );
        assert_eq!(
            names(dir.path()),
            sorted(&["t.exe", &helper, &old_helper, "theuth_0.2.0.zip.part"]),
            "no .new leftovers"
        );

        // Probe mismatch in a `.zip` must abort and leave `t.exe` untouched.
        let wrong_t = fake_theuth(OLD_HASH);
        let zp_bad = zip_payload(
            dir.path(),
            &[
                ZipEntry::File(&helper, b"win-helper-2"),
                ZipEntry::File("t.exe", &wrong_t),
            ],
        );
        install(&zp_bad, &exe).await.unwrap_err();
        assert_eq!(std::fs::read(&exe).unwrap(), new_theuth);
        assert_eq!(
            names(dir.path()),
            sorted(&["t.exe", &helper, &old_helper, "theuth_0.2.0.zip.part"]),
            "failed zip probe must clean up staged files"
        );
    }

    #[tokio::test]
    async fn unpack_zip_rejects_bad_payloads_and_leaves_installation_intact() {
        let helper = format!("{HELPER_PREFIX}{HASH}.exe");
        let old_helper = format!("{HELPER_PREFIX}{OLD_HASH}.exe");
        let unix_helper = format!("{HELPER_PREFIX}{HASH}");
        let upper = format!("{HELPER_PREFIX}{}.exe", HASH.to_uppercase());

        let cases: Vec<(&str, Vec<ZipEntry<'_>>)> = vec![
            (
                "traversal forward slash",
                vec![
                    ZipEntry::File("../evil.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                ],
            ),
            (
                "traversal backslash",
                vec![
                    ZipEntry::File(r"..\evil.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                ],
            ),
            (
                "absolute unix path",
                vec![
                    ZipEntry::File("/t.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                ],
            ),
            (
                "drive-qualified windows path",
                vec![
                    ZipEntry::File(r"C:\t.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                ],
            ),
            (
                "nested forward slash",
                vec![
                    ZipEntry::File("bin/t.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                ],
            ),
            (
                "nested backslash",
                vec![
                    ZipEntry::File(r"bin\t.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                ],
            ),
            (
                "unexpected stray file",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                    ZipEntry::File("stray.dll", b"x"),
                ],
            ),
            (
                "cli binary missing .exe suffix",
                vec![ZipEntry::File("t", b"new"), ZipEntry::File(&helper, b"h")],
            ),
            (
                "helper missing .exe suffix",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::File(&unix_helper, b"h"),
                ],
            ),
            (
                "short helper hash",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::File("theuth-app-parser-abc123.exe", b"h"),
                ],
            ),
            (
                "uppercase helper hash",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::File(&upper, b"h"),
                ],
            ),
            (
                "unqualified helper",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::File("theuth-app-parser.exe", b"h"),
                ],
            ),
            (
                "two helpers",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::File(&helper, b"h1"),
                    ZipEntry::File(&old_helper, b"h2"),
                ],
            ),
            ("no t.exe", vec![ZipEntry::File(&helper, b"h")]),
            ("empty zip", vec![]),
            (
                "directory entry",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::File(&helper, b"h"),
                    ZipEntry::Dir("d/"),
                ],
            ),
            (
                "symlink t.exe",
                vec![
                    ZipEntry::Symlink("t.exe", "/etc/passwd"),
                    ZipEntry::File(&helper, b"h"),
                ],
            ),
            (
                "symlink helper",
                vec![
                    ZipEntry::File("t.exe", b"new"),
                    ZipEntry::Symlink(&helper, "/etc/passwd"),
                ],
            ),
        ];

        for (what, entries) in cases {
            let (dir, exe) = installed_win();
            let zp = zip_payload(dir.path(), &entries);
            let err = install(&zp, &exe).await.unwrap_err();
            assert_eq!(std::fs::read(&exe).unwrap(), b"old-win", "{what}: {err:#}");
            assert_eq!(
                std::fs::read(dir.path().join(&old_helper)).unwrap(),
                b"old win helper",
                "{what}"
            );
            assert_eq!(
                names(dir.path()),
                sorted(&["t.exe", &old_helper, "theuth_0.2.0.zip.part"]),
                "{what}: staged files must be removed ({err:#})"
            );
        }

        // Unrecognized magic bytes fail cleanly with a descriptive error.
        let (dir, exe) = installed_win();
        let junk = dir.path().join("theuth_0.2.0.pkg.part");
        std::fs::write(&junk, b"not an archive").unwrap();
        let err = install(&junk, &exe).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("unrecognized update archive format"),
            "unexpected error: {err:#}"
        );
        assert_eq!(std::fs::read(&exe).unwrap(), b"old-win");
    }

    #[tokio::test]
    async fn apply_rejects_disabled_debug_bundled_and_unmanaged() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cases = [
            (
                "config disabled",
                UpdateConfig {
                    enabled: false,
                    ..UpdateConfig::default()
                },
                true,
                false,
                false,
                "config",
            ),
            (
                "debug build",
                UpdateConfig::default(),
                true,
                true,
                false,
                "debug",
            ),
            (
                "desktop bundle",
                UpdateConfig::default(),
                true,
                false,
                true,
                "Tauri",
            ),
            (
                "unmanaged",
                UpdateConfig::default(),
                false,
                false,
                false,
                "service manager",
            ),
        ];

        for (label, cfg, managed, debug_build, bundled_sidecar, needle) in cases {
            let attached = Arc::new(AtomicUsize::new(0));
            let (_rt, actor, _dir) =
                spawn_test_actor_with(cfg, managed, debug_build, bundled_sidecar, attached).await;
            let checks = Arc::new(AtomicUsize::new(0));
            let restarts = Arc::new(AtomicUsize::new(0));
            let checks_bg = Arc::clone(&checks);
            let restarts_bg = Arc::clone(&restarts);

            let err = apply_with(
                &actor,
                v("2.1.0"),
                move |_, _, _, _| {
                    checks_bg.fetch_add(1, Ordering::SeqCst);
                    async { Ok(Outcome::UpToDate) }
                },
                move |_| {
                    restarts_bg.fetch_add(1, Ordering::SeqCst);
                },
            )
            .await
            .unwrap_err();

            assert!(
                err.contains(needle),
                "{label}: expected error mentioning {needle:?}, got: {err:?}"
            );
            assert_eq!(checks.load(Ordering::SeqCst), 0, "{label}: must not check");
            assert_eq!(
                restarts.load(Ordering::SeqCst),
                0,
                "{label}: must not restart"
            );
        }
    }

    #[tokio::test]
    async fn apply_downloads_verifies_replaces_and_triggers_restart_immediately() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let key = host_platform_key();
        let tgz = test_tgz();
        let holder = Arc::new(std::sync::OnceLock::<String>::new());
        let holder_ref = Arc::clone(&holder);
        let server = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.2.0", &key, holder_ref.get().unwrap(), TEST_SIG),
            ),
            "/payload.tar.gz" => (200, tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        holder.set(server.url("/payload.tar.gz")).unwrap();

        let (exe_dir, exe) = installed();
        let cfg = UpdateConfig {
            enabled: true,
            url: Some(server.url("/latest.json")),
            interval_secs: None,
            channel: UpdateChannel::Stable,
        };
        let attached = Arc::new(AtomicUsize::new(1));
        let (_rt, actor, _dir) = spawn_test_actor_with(cfg, true, false, false, attached).await;
        let restarts = Arc::new(AtomicUsize::new(0));
        let restarts_bg = Arc::clone(&restarts);
        let exe_for_check = exe.clone();

        let res = apply_with(
            &actor,
            v("2.1.0"),
            move |cfg, data_dir, current, applied| async move {
                let endpoints = cfg.endpoints();
                check_and_apply_with(
                    &endpoints,
                    &data_dir,
                    &exe_for_check,
                    &current,
                    applied.as_deref(),
                    TEST_PUBKEY,
                )
                .await
            },
            move |_| {
                restarts_bg.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();

        assert_eq!(
            res,
            UpdateApplyResult {
                status: UpdateApplyStatus::Applied,
                from: "2.1.0".into(),
                to: Some("2.2.0".into()),
                restarting: true,
            }
        );
        assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
        assert_eq!(restarts.load(Ordering::SeqCst), 1);
        assert_eq!(
            actor.ask(Status).await.unwrap(),
            Some(UpdateReady {
                version: "2.2.0".into(),
                applied: true,
            })
        );
        drop(exe_dir);
    }

    #[tokio::test]
    async fn apply_restarts_when_already_applied_and_deduplicates_second_call() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attached = Arc::new(AtomicUsize::new(1));
        let (_rt, actor, _dir) = spawn_test_actor(true, attached).await;
        // Simulate an update already applied by an earlier tick, not yet running.
        let _ = actor
            .ask(Landed(Some(UpdateReady {
                version: "2.2.0".into(),
                applied: true,
            })))
            .await
            .unwrap();

        let restarts = Arc::new(AtomicUsize::new(0));
        let restarts_bg = Arc::clone(&restarts);
        let res = apply_with(
            &actor,
            v("2.1.0"),
            |_, _, _, applied| async move {
                assert_eq!(applied.as_deref(), Some("2.2.0"));
                Ok(Outcome::UpToDate)
            },
            move |_| {
                restarts_bg.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();

        assert_eq!(
            res,
            UpdateApplyResult {
                status: UpdateApplyStatus::Applied,
                from: "2.1.0".into(),
                to: Some("2.2.0".into()),
                restarting: true,
            }
        );
        assert_eq!(restarts.load(Ordering::SeqCst), 1);

        // A second call while restart is already in flight must not double-trigger exit.
        let restarts_bg = Arc::clone(&restarts);
        let second = apply_with(
            &actor,
            v("2.1.0"),
            |_, _, _, _| async { unreachable!("must short-circuit when already restarting") },
            move |_| {
                restarts_bg.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();
        assert_eq!(second, res);
        assert_eq!(restarts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn apply_up_to_date_and_unwritable_outcomes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attached = Arc::new(AtomicUsize::new(0));
        let (_rt, actor, _dir) = spawn_test_actor(true, attached).await;
        let restarts = Arc::new(AtomicUsize::new(0));
        let restarts_bg = Arc::clone(&restarts);

        let res = apply_with(
            &actor,
            v("2.1.0"),
            |_, _, _, _| async { Ok(Outcome::UpToDate) },
            move |_| {
                restarts_bg.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();
        assert_eq!(
            res,
            UpdateApplyResult {
                status: UpdateApplyStatus::UpToDate,
                from: "2.1.0".into(),
                to: None,
                restarting: false,
            }
        );
        assert_eq!(restarts.load(Ordering::SeqCst), 0);

        let restarts_bg = Arc::clone(&restarts);
        let err = apply_with(
            &actor,
            v("2.1.0"),
            |_, _, _, _| async {
                Ok(Outcome::Available {
                    version: "2.2.0".into(),
                    path: PathBuf::from("/usr/local/bin/t"),
                })
            },
            move |_| {
                restarts_bg.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("not writable"), "{err}");
        assert!(err.contains("/usr/local/bin/t"), "{err}");
        assert_eq!(restarts.load(Ordering::SeqCst), 0);
        assert_eq!(
            actor.ask(Status).await.unwrap(),
            Some(UpdateReady {
                version: "2.2.0".into(),
                applied: false,
            })
        );
    }

    #[test]
    fn rpc_descriptors_include_update_apply_with_owner_audience() {
        let descs = rpc_settings::rpc_descriptors();
        let status = descs
            .methods
            .iter()
            .find(|m| m.name == "update_status")
            .expect("update_status descriptor");
        let apply = descs
            .methods
            .iter()
            .find(|m| m.name == "update_apply")
            .expect("update_apply descriptor");
        let get = descs
            .methods
            .iter()
            .find(|m| m.name == "update_settings_get")
            .expect("update_settings_get descriptor");
        let set = descs
            .methods
            .iter()
            .find(|m| m.name == "update_settings_set")
            .expect("update_settings_set descriptor");
        assert_eq!(apply.owner, "update");
        assert_eq!(apply.audience, status.audience);
        assert_eq!(get.owner, "update");
        assert_eq!(get.audience, status.audience);
        assert_eq!(set.owner, "update");
        assert_eq!(set.audience, status.audience);
    }

    #[test]
    fn update_config_channel_yaml_defaults_and_figment_env() {
        assert_eq!(
            DEV_URL,
            "https://s3.rwx.dev/theuth/releases/latest-dev.json"
        );
        assert_eq!(UpdateChannel::default(), UpdateChannel::Stable);
        assert_eq!(
            serde_json::to_string(&UpdateChannel::Stable).unwrap(),
            "\"stable\""
        );
        assert_eq!(
            serde_json::to_string(&UpdateChannel::Dev).unwrap(),
            "\"dev\""
        );
        assert_eq!(
            "stable".parse::<UpdateChannel>().unwrap(),
            UpdateChannel::Stable
        );
        assert_eq!("dev".parse::<UpdateChannel>().unwrap(), UpdateChannel::Dev);
        assert!("nightly".parse::<UpdateChannel>().is_err());

        let def = UpdateConfig::default();
        assert_eq!(def.channel, UpdateChannel::Stable);
        assert_eq!(def.endpoints(), DEFAULT_URLS);

        let empty_yaml: UpdateConfig = serde_yaml::from_str("{}").unwrap();
        assert_eq!(empty_yaml.channel, UpdateChannel::Stable);

        let dev_yaml: UpdateConfig = serde_yaml::from_str("channel: dev\n").unwrap();
        assert_eq!(dev_yaml.channel, UpdateChannel::Dev);
        assert_eq!(
            dev_yaml.endpoints(),
            vec![DEV_URL, GITHUB_URL, WASABI_URL, S3_URL]
        );

        let stable_yaml: UpdateConfig = serde_yaml::from_str("channel: stable\n").unwrap();
        assert_eq!(stable_yaml.channel, UpdateChannel::Stable);
        assert_eq!(stable_yaml.endpoints(), DEFAULT_URLS);

        // Explicit `url` overrides endpoints even when `channel: dev`.
        let custom_dev: UpdateConfig =
            serde_yaml::from_str("channel: dev\nurl: https://scratch.example/latest.json\n")
                .unwrap();
        assert_eq!(custom_dev.channel, UpdateChannel::Dev);
        assert_eq!(
            custom_dev.endpoints(),
            vec!["https://scratch.example/latest.json"]
        );

        // Figment `THEUTH_UPDATE__CHANNEL=dev` override.
        let fig = figment::Figment::new().merge(figment::providers::Serialized::defaults(
            serde_json::json!({
                "update": { "channel": "dev" }
            }),
        ));
        let extracted: UpdateConfig = fig.extract_inner("update").unwrap();
        assert_eq!(extracted.channel, UpdateChannel::Dev);
    }

    #[test]
    fn is_candidate_rules_for_stable_and_dev() {
        // Normal newer same-major works on both channels.
        assert!(is_candidate(
            &v("2.33.4"),
            &v("2.33.5-dev.202611301351"),
            UpdateChannel::Dev
        ));
        assert!(is_candidate(
            &v("2.33.5-dev.202611301351"),
            &v("2.33.5-dev.202611301400"),
            UpdateChannel::Dev
        ));
        assert!(is_candidate(
            &v("2.33.5-dev.202611301351"),
            &v("2.33.5"),
            UpdateChannel::Dev
        ));

        // Switch-back rule on stable: `-dev*` -> lower same-major stable is allowed.
        assert!(is_candidate(
            &v("2.33.5-dev.202611301351"),
            &v("2.33.4"),
            UpdateChannel::Stable
        ));
        // Switch-back does NOT apply on dev channel.
        assert!(!is_candidate(
            &v("2.33.5-dev.202611301351"),
            &v("2.33.4"),
            UpdateChannel::Dev
        ));
        // Switch-back never crosses major.
        assert!(!is_candidate(
            &v("2.33.5-dev.202611301351"),
            &v("3.0.0"),
            UpdateChannel::Stable
        ));
        // Switch-back refuses downgrading to an older pre-release.
        assert!(!is_candidate(
            &v("2.33.5-dev.202611301351"),
            &v("2.33.5-dev.202611301000"),
            UpdateChannel::Stable
        ));
        // Normal stable downgrade stays refused.
        assert!(!is_candidate(
            &v("2.33.5"),
            &v("2.33.4"),
            UpdateChannel::Stable
        ));
        // Non-dev prerelease downgrade stays refused.
        assert!(!is_candidate(
            &v("2.33.5-rc.1"),
            &v("2.33.4"),
            UpdateChannel::Stable
        ));
    }

    #[tokio::test]
    async fn dev_channel_picks_dev_manifest_when_newer() {
        let key = host_platform_key();
        let tgz = test_tgz();

        let dev_payload = Arc::new(std::sync::OnceLock::<String>::new());
        let dev_ref = Arc::clone(&dev_payload);
        let dev_key = key.clone();
        let dev_tgz = tgz.clone();
        let dev_server = spawn_mock_server(move |path| match path {
            "/latest-dev.json" => (
                200,
                manifest_json(
                    "2.33.5-dev.202611301351",
                    &dev_key,
                    dev_ref.get().unwrap(),
                    TEST_SIG,
                ),
            ),
            "/dev.tar.gz" => (200, dev_tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        dev_payload.set(dev_server.url("/dev.tar.gz")).unwrap();

        let stable_server = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.33.4", &key, "http://127.0.0.1:1/unused", TEST_SIG),
            ),
            _ => (404, Vec::new()),
        })
        .await;

        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let cfg = UpdateConfig {
            channel: UpdateChannel::Dev,
            ..UpdateConfig::default()
        };
        let stable_urls = [stable_server.url("/latest.json")];
        let stable_refs: Vec<&str> = stable_urls.iter().map(String::as_str).collect();

        let outcome = check_and_apply_for_config(
            &cfg,
            &dev_server.url("/latest-dev.json"),
            &stable_refs,
            data_dir.path(),
            &exe,
            &v("2.33.4"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            Outcome::Applied {
                from: "2.33.4".into(),
                to: "2.33.5-dev.202611301351".into(),
            }
        );
        assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
        assert_eq!(dev_server.hits(), 2, "dev manifest + dev payload");
        assert_eq!(stable_server.hits(), 1, "stable manifest checked");
        drop(dir);
    }

    #[tokio::test]
    async fn dev_channel_picks_stable_when_stable_is_newer_than_dev() {
        let key = host_platform_key();
        let tgz = test_tgz();

        let dev_key = key.clone();
        let dev_server = spawn_mock_server(move |path| match path {
            "/latest-dev.json" => (
                200,
                manifest_json(
                    "2.33.5-dev.202611301351",
                    &dev_key,
                    "http://127.0.0.1:1/unused-dev",
                    TEST_SIG,
                ),
            ),
            _ => (404, Vec::new()),
        })
        .await;

        let stable_payload = Arc::new(std::sync::OnceLock::<String>::new());
        let stable_ref = Arc::clone(&stable_payload);
        let stable_server = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.33.5", &key, stable_ref.get().unwrap(), TEST_SIG),
            ),
            "/stable.tar.gz" => (200, tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        stable_payload
            .set(stable_server.url("/stable.tar.gz"))
            .unwrap();

        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let cfg = UpdateConfig {
            channel: UpdateChannel::Dev,
            ..UpdateConfig::default()
        };
        let stable_urls = [stable_server.url("/latest.json")];
        let stable_refs: Vec<&str> = stable_urls.iter().map(String::as_str).collect();

        let outcome = check_and_apply_for_config(
            &cfg,
            &dev_server.url("/latest-dev.json"),
            &stable_refs,
            data_dir.path(),
            &exe,
            &v("2.33.4"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            Outcome::Applied {
                from: "2.33.4".into(),
                to: "2.33.5".into(),
            }
        );
        assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
        assert_eq!(
            dev_server.hits(),
            1,
            "dev manifest checked, payload skipped"
        );
        assert_eq!(stable_server.hits(), 2, "stable manifest + stable payload");
        drop(dir);
    }

    #[tokio::test]
    async fn dev_manifest_missing_platform_falls_back_to_stable_or_up_to_date() {
        let key = host_platform_key();
        let tgz = test_tgz();

        // Dev manifest only contains another platform.
        let dev_server = spawn_mock_server(|_| {
            (
                200,
                manifest_json(
                    "2.33.5-dev.202611301351",
                    "cli-otheros-otherarch",
                    "http://127.0.0.1:1/unused",
                    TEST_SIG,
                ),
            )
        })
        .await;

        // Case 1: stable has no newer version -> UpToDate.
        let stable_same_key = key.clone();
        let stable_same = spawn_mock_server(move |_| {
            (
                200,
                manifest_json(
                    "2.33.4",
                    &stable_same_key,
                    "http://127.0.0.1:1/unused",
                    TEST_SIG,
                ),
            )
        })
        .await;
        let (dir1, exe1) = installed();
        let data_dir1 = tempfile::tempdir().unwrap();
        let cfg = UpdateConfig {
            channel: UpdateChannel::Dev,
            ..UpdateConfig::default()
        };
        let urls1 = [stable_same.url("/latest.json")];
        let refs1: Vec<&str> = urls1.iter().map(String::as_str).collect();
        let outcome = check_and_apply_for_config(
            &cfg,
            &dev_server.url("/latest-dev.json"),
            &refs1,
            data_dir1.path(),
            &exe1,
            &v("2.33.4"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::UpToDate);
        assert_eq!(std::fs::read(&exe1).unwrap(), b"old");
        drop(dir1);

        // Case 2: stable has a newer version for this platform -> installs stable.
        let stable_payload = Arc::new(std::sync::OnceLock::<String>::new());
        let stable_ref = Arc::clone(&stable_payload);
        let stable_newer = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.33.5", &key, stable_ref.get().unwrap(), TEST_SIG),
            ),
            "/stable.tar.gz" => (200, tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        stable_payload
            .set(stable_newer.url("/stable.tar.gz"))
            .unwrap();
        let (dir2, exe2) = installed();
        let data_dir2 = tempfile::tempdir().unwrap();
        let urls2 = [stable_newer.url("/latest.json")];
        let refs2: Vec<&str> = urls2.iter().map(String::as_str).collect();
        let outcome = check_and_apply_for_config(
            &cfg,
            &dev_server.url("/latest-dev.json"),
            &refs2,
            data_dir2.path(),
            &exe2,
            &v("2.33.4"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            Outcome::Applied {
                from: "2.33.4".into(),
                to: "2.33.5".into(),
            }
        );
        assert_eq!(std::fs::read(&exe2).unwrap(), TEST_BINARY);
        drop(dir2);
    }

    #[tokio::test]
    async fn stable_channel_switches_back_from_dev_but_refuses_normal_downgrade() {
        let key = host_platform_key();
        let tgz = test_tgz();
        let payload = Arc::new(std::sync::OnceLock::<String>::new());
        let payload_ref = Arc::clone(&payload);
        let stable_server = spawn_mock_server(move |path| match path {
            "/latest.json" => (
                200,
                manifest_json("2.33.4", &key, payload_ref.get().unwrap(), TEST_SIG),
            ),
            "/stable.tar.gz" => (200, tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        payload.set(stable_server.url("/stable.tar.gz")).unwrap();

        let cfg = UpdateConfig {
            channel: UpdateChannel::Stable,
            ..UpdateConfig::default()
        };
        let urls = [stable_server.url("/latest.json")];
        let refs: Vec<&str> = urls.iter().map(String::as_str).collect();

        // Running a `-dev.` build on `channel: stable` installs the lower same-major stable.
        let (dir1, exe1) = installed();
        let data_dir1 = tempfile::tempdir().unwrap();
        let outcome = check_and_apply_for_config(
            &cfg,
            "http://127.0.0.1:1/unused-dev",
            &refs,
            data_dir1.path(),
            &exe1,
            &v("2.33.5-dev.202611301351"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            Outcome::Applied {
                from: "2.33.5-dev.202611301351".into(),
                to: "2.33.4".into(),
            }
        );
        assert_eq!(std::fs::read(&exe1).unwrap(), TEST_BINARY);
        drop(dir1);

        // Normal downgrade from stable 2.33.5 -> 2.33.4 stays refused.
        let (dir2, exe2) = installed();
        let data_dir2 = tempfile::tempdir().unwrap();
        let outcome = check_and_apply_for_config(
            &cfg,
            "http://127.0.0.1:1/unused-dev",
            &refs,
            data_dir2.path(),
            &exe2,
            &v("2.33.5"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();
        assert_eq!(outcome, Outcome::UpToDate);
        assert_eq!(std::fs::read(&exe2).unwrap(), b"old");
        drop(dir2);
    }

    #[tokio::test]
    async fn explicit_url_ignores_dev_channel() {
        let key = host_platform_key();
        let tgz = test_tgz();
        let payload = Arc::new(std::sync::OnceLock::<String>::new());
        let payload_ref = Arc::clone(&payload);
        let custom = spawn_mock_server(move |path| match path {
            "/custom.json" => (
                200,
                manifest_json("2.33.5", &key, payload_ref.get().unwrap(), TEST_SIG),
            ),
            "/payload.tar.gz" => (200, tgz.clone()),
            _ => (404, Vec::new()),
        })
        .await;
        payload.set(custom.url("/payload.tar.gz")).unwrap();

        let dev_server = spawn_mock_server(|_| (200, Vec::new())).await;
        let stable_server = spawn_mock_server(|_| (200, Vec::new())).await;

        let cfg = UpdateConfig {
            enabled: true,
            url: Some(custom.url("/custom.json")),
            interval_secs: None,
            channel: UpdateChannel::Dev,
        };
        let (dir, exe) = installed();
        let data_dir = tempfile::tempdir().unwrap();
        let stable_urls = [stable_server.url("/latest.json")];
        let stable_refs: Vec<&str> = stable_urls.iter().map(String::as_str).collect();

        let outcome = check_and_apply_for_config(
            &cfg,
            &dev_server.url("/latest-dev.json"),
            &stable_refs,
            data_dir.path(),
            &exe,
            &v("2.33.4"),
            None,
            TEST_PUBKEY,
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            Outcome::Applied {
                from: "2.33.4".into(),
                to: "2.33.5".into(),
            }
        );
        assert_eq!(custom.hits(), 2);
        assert_eq!(dev_server.hits(), 0, "explicit url must not contact dev");
        assert_eq!(
            stable_server.hits(),
            0,
            "explicit url must not contact stable"
        );
        drop(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn settings_set_persists_updates_actor_and_triggers_immediate_check() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attached = Arc::new(AtomicUsize::new(0));
        let (rt, actor, _dir) = spawn_test_actor(false, Arc::clone(&attached)).await;
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_bg = Arc::clone(&checks);
        let seen_channel = Arc::new(std::sync::Mutex::new(None::<UpdateChannel>));
        let seen_bg = Arc::clone(&seen_channel);
        let actor_for_loop = actor.clone();

        let task = tokio::spawn(run_tick_loop(
            rt.clone(),
            actor.clone(),
            EVERY,
            0,
            move |_applied| {
                let checks_bg = Arc::clone(&checks_bg);
                let seen_bg = Arc::clone(&seen_bg);
                let actor = actor_for_loop.clone();
                async move {
                    let ConfigSnapshot(cfg) = actor.ask(GetConfig).await.unwrap();
                    *seen_bg.lock().unwrap() = Some(cfg.channel);
                    checks_bg.fetch_add(1, Ordering::SeqCst);
                    Ok(Outcome::UpToDate)
                }
            },
        ));
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 0);

        let before = settings_get_with(&rt, Some(&actor)).await.unwrap();
        assert_eq!(
            before,
            UpdateSettings {
                channel: UpdateChannel::Stable,
                enabled: true,
            }
        );

        let after = settings_set_with(&rt, Some(&actor), UpdateChannel::Dev)
            .await
            .unwrap();
        assert_eq!(
            after,
            UpdateSettings {
                channel: UpdateChannel::Dev,
                enabled: true,
            }
        );

        // Persisted to <data_dir>/config.yaml.
        let yaml = std::fs::read_to_string(rt.data_dir.join("config.yaml")).unwrap();
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(parsed["update"]["channel"].as_str(), Some("dev"));

        // Immediate check ran without advancing past FIRST_CHECK.
        settle().await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert_eq!(*seen_channel.lock().unwrap(), Some(UpdateChannel::Dev));

        rt.shutdown.cancel();
        assert!(!task.await.unwrap());
    }

    fn manifest_json_with_pq(
        version: &str,
        platform_key: &str,
        payload_url: &str,
        sig: &str,
        sig_pq: Option<&str>,
    ) -> Vec<u8> {
        let mut entry = serde_json::json!({
            "url": payload_url,
            "signature": sig,
        });
        if let Some(spq) = sig_pq {
            entry["signature_pq"] = serde_json::Value::String(spq.to_owned());
        }
        serde_json::json!({
            "version": version,
            "platforms": {
                platform_key: entry,
            }
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn manifest_parses_optional_signature_pq() {
        let m: Manifest = serde_json::from_str(
            r#"{"version":"2.40.0","platforms":{
                "cli-linux-x86_64":{"url":"https://example.com/a.tar.gz","signature":"s"},
                "cli-macos-aarch64":{"url":"https://example.com/b.tar.gz","signature":"s2","signature_pq":"pqsig-b64"}}}"#,
        )
        .unwrap();
        assert_eq!(m.platforms["cli-linux-x86_64"].signature_pq, None);
        assert_eq!(
            m.platforms["cli-macos-aarch64"].signature_pq.as_deref(),
            Some("pqsig-b64")
        );
        assert!(
            pqsig::parse_release_pubkey(PUBKEY_PQ).unwrap().is_none(),
            "committed PUBKEY_PQ must stay empty until the owner generates the release key"
        );
    }

    #[tokio::test]
    async fn empty_pq_pubkey_accepts_with_and_without_signature_pq() {
        let key = host_platform_key();
        let tgz = test_tgz();

        for sig_pq in [None, Some("ignored-when-pubkey-empty")] {
            let payload_holder = Arc::new(std::sync::OnceLock::<String>::new());
            let payload_ref = Arc::clone(&payload_holder);
            let k = key.clone();
            let tgz_c = tgz.clone();
            let sig_pq_owned = sig_pq.map(str::to_owned);
            let server = spawn_mock_server(move |path| match path {
                "/latest.json" => (
                    200,
                    manifest_json_with_pq(
                        "2.2.0",
                        &k,
                        payload_ref.get().unwrap(),
                        TEST_SIG,
                        sig_pq_owned.as_deref(),
                    ),
                ),
                "/payload.tar.gz" => (200, tgz_c.clone()),
                _ => (404, Vec::new()),
            })
            .await;
            payload_holder.set(server.url("/payload.tar.gz")).unwrap();

            let (dir, exe) = installed();
            let data_dir = tempfile::tempdir().unwrap();
            let endpoints = [server.url("/latest.json")];
            let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

            let outcome = check_and_apply_with(
                &endpoint_refs,
                data_dir.path(),
                &exe,
                &v("2.1.0"),
                None,
                TEST_PUBKEY,
            )
            .await
            .unwrap();
            assert_eq!(
                outcome,
                Outcome::Applied {
                    from: "2.1.0".into(),
                    to: "2.2.0".into(),
                }
            );
            assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
            assert!(names(&data_dir.path().join("updates")).is_empty());
            drop(dir);
        }
    }

    #[tokio::test]
    async fn pq_pubkey_verifies_valid_and_rejects_invalid_without_touching_exe() {
        let key = host_platform_key();
        let tgz = test_tgz();
        let sha: [u8; 32] = Sha256::digest(&tgz).into();

        let sk = pqsig::SigningKey::from_seed(&[0x42u8; pqsig::SEED_LEN]);
        let pubkey_pq = sk.verifying_key().to_b64url();
        let other_sk = pqsig::SigningKey::from_seed(&[0x99u8; pqsig::SEED_LEN]);

        let valid_sig = pqsig::sign_release(&sk, "2.2.0", "payload.tar.gz", &sha).to_b64url();
        let wrong_key_sig =
            pqsig::sign_release(&other_sk, "2.2.0", "payload.tar.gz", &sha).to_b64url();
        let wrong_version_sig =
            pqsig::sign_release(&sk, "2.2.1", "payload.tar.gz", &sha).to_b64url();
        let wrong_filename_sig =
            pqsig::sign_release(&sk, "2.2.0", "other.tar.gz", &sha).to_b64url();

        // Happy path: valid Ed25519 + valid ML-DSA-65 signature installs the update.
        {
            let payload_holder = Arc::new(std::sync::OnceLock::<String>::new());
            let payload_ref = Arc::clone(&payload_holder);
            let k = key.clone();
            let tgz_c = tgz.clone();
            let sig_c = valid_sig.clone();
            let server = spawn_mock_server(move |path| match path {
                "/latest.json" => (
                    200,
                    manifest_json_with_pq(
                        "2.2.0",
                        &k,
                        payload_ref.get().unwrap(),
                        TEST_SIG,
                        Some(&sig_c),
                    ),
                ),
                "/payload.tar.gz" => (200, tgz_c.clone()),
                _ => (404, Vec::new()),
            })
            .await;
            payload_holder.set(server.url("/payload.tar.gz")).unwrap();

            let (dir, exe) = installed();
            let data_dir = tempfile::tempdir().unwrap();
            let endpoints = [server.url("/latest.json")];
            let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

            let outcome = check_and_apply_with_pq(
                &endpoint_refs,
                data_dir.path(),
                &exe,
                &v("2.1.0"),
                None,
                TEST_PUBKEY,
                &pubkey_pq,
            )
            .await
            .unwrap();
            assert_eq!(
                outcome,
                Outcome::Applied {
                    from: "2.1.0".into(),
                    to: "2.2.0".into(),
                }
            );
            assert_eq!(std::fs::read(&exe).unwrap(), TEST_BINARY);
            assert!(names(&data_dir.path().join("updates")).is_empty());
            drop(dir);
        }

        // Failure paths: missing, malformed, wrong key, wrong version, wrong filename.
        let bad_cases: &[(&str, Option<&str>)] = &[
            ("missing signature_pq", None),
            ("malformed signature_pq", Some("not-valid-base64!!!")),
            ("wrong signing key", Some(&wrong_key_sig)),
            ("wrong version", Some(&wrong_version_sig)),
            ("wrong filename", Some(&wrong_filename_sig)),
        ];
        for &(label, sig_pq) in bad_cases {
            let payload_holder = Arc::new(std::sync::OnceLock::<String>::new());
            let payload_ref = Arc::clone(&payload_holder);
            let k = key.clone();
            let tgz_c = tgz.clone();
            let sig_pq_owned = sig_pq.map(str::to_owned);
            let server = spawn_mock_server(move |path| match path {
                "/latest.json" => (
                    200,
                    manifest_json_with_pq(
                        "2.2.0",
                        &k,
                        payload_ref.get().unwrap(),
                        TEST_SIG,
                        sig_pq_owned.as_deref(),
                    ),
                ),
                "/payload.tar.gz" => (200, tgz_c.clone()),
                _ => (404, Vec::new()),
            })
            .await;
            payload_holder.set(server.url("/payload.tar.gz")).unwrap();

            let (dir, exe) = installed();
            let data_dir = tempfile::tempdir().unwrap();
            let endpoints = [server.url("/latest.json")];
            let endpoint_refs: Vec<&str> = endpoints.iter().map(String::as_str).collect();

            let err = check_and_apply_with_pq(
                &endpoint_refs,
                data_dir.path(),
                &exe,
                &v("2.1.0"),
                None,
                TEST_PUBKEY,
                &pubkey_pq,
            )
            .await
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("PQ signature does not verify"),
                "{label}: unexpected error: {err:#}"
            );
            assert_eq!(
                std::fs::read(&exe).unwrap(),
                b"old",
                "{label}: installed exe must remain untouched"
            );
            assert!(
                names(&data_dir.path().join("updates")).is_empty(),
                "{label}: partial download must be cleaned up"
            );
            drop(dir);
        }
    }
}
