//! Pluggable installer and detached-restarter abstractions per [`InstallKind`].
//!
//! - [`CliBinaryInstaller`] (`LinuxHeadless`, `CloudNode`, `SandboxVm`, `Windows`):
//!   downloads the signed payload, verifies minisign + optional ML-DSA-65, unpacks
//!   with probe, and atomically swaps via `platform::files::replace_executable`.
//! - [`HomebrewInstaller`] (`HomebrewCli`): runs `brew upgrade --formula theuth`
//!   and verifies `brew list --versions theuth`.
//! - [`DesktopHostInstaller`] (`MacosApp`): delegates check/download/verify and
//!   install-and-relaunch to the running `theuth-desktop` Tauri host over its
//!   private `<data_dir>/desktop-update.json` loopback endpoint, so remote
//!   updates execute the exact same desktop updater path as Settings › "Install
//!   and restart".
//! - [`RefusingInstaller`] (`Container` or non-updateable installs): refuses
//!   immediately with the diagnostic reason without touching disk.
//!
//! Tests inject [`FakeInstaller`] and [`FakeRestarter`] so real binaries and
//! host processes are never touched.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use kameo::actor::ActorRef;
use runtime::Runtime;
use semver::Version;
use serde::Deserialize;

use crate::detect::InstallKind;
use crate::{
    DownloadError, Outcome, UpdateActor, UpdateConfig, UpdatePhase, brew_upgrade,
    build_http_client, download, install, payload_temp_ext, resolve_chain,
};

/// Callback invoked whenever an installer transitions phases.
pub type PhaseCallback = Arc<dyn Fn(UpdatePhase, Option<String>, String) + Send + Sync>;

/// Resolved release manifest summary returned by [`Installer::check_latest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCandidate {
    /// Target release version string (e.g. `"2.34.0"`).
    pub version: String,
    /// Download URL of the release payload.
    pub url: String,
    /// Tauri-encoded minisign signature.
    pub signature: String,
    /// Optional base64url ML-DSA-65 signature (design 241 §3.4).
    pub signature_pq: Option<String>,
    /// Manifest endpoint that supplied this candidate.
    pub endpoint: String,
}

/// Request context passed into [`Installer::install_release`].
#[derive(Clone)]
pub struct InstallContext {
    /// Engine data directory (`<data_dir>/updates/` holds staging archives).
    pub data_dir: PathBuf,
    /// Running executable path (canonicalized when available).
    pub exe: PathBuf,
    /// Detected installation kind of the running binary.
    pub kind: InstallKind,
    /// Current running semver version.
    pub current: Version,
    /// Version already applied on disk by an earlier check, if any.
    pub already_applied: Option<String>,
    /// Release config (channel, explicit url, etc.).
    pub cfg: UpdateConfig,
    /// Manifest `platforms` key for `(kind, os, arch)`.
    pub platform_key: String,
    /// Minisign public key (Tauri base64 `.pub`).
    pub pubkey_b64: String,
    /// Optional ML-DSA-65 release public key text.
    pub pubkey_pq: String,
    /// Optional progress callback invoked on each phase transition.
    pub on_phase: Option<PhaseCallback>,
}

impl InstallContext {
    /// Emit a phase transition through `on_phase` if installed.
    pub fn emit(&self, phase: UpdatePhase, version: Option<&str>, message: impl Into<String>) {
        if let Some(cb) = &self.on_phase {
            cb(phase, version.map(str::to_owned), message.into());
        }
    }
}

/// Pluggable release checker and installer, one implementation per [`InstallKind`].
#[async_trait::async_trait]
pub trait Installer: Send + Sync {
    /// Check the configured release manifest(s) for a newer eligible release
    /// without downloading or modifying disk.
    async fn check_latest(&self, ctx: &InstallContext) -> anyhow::Result<Option<ReleaseCandidate>>;

    /// Check, download, verify, and atomically install a newer release on disk.
    /// Returns [`Outcome::UpToDate`] when already current, [`Outcome::Applied`]
    /// when the new binary/bundle is in place, or an error without corrupting
    /// the running installation.
    async fn install_release(&self, ctx: &InstallContext) -> anyhow::Result<Outcome>;
}

/// Parameters for a detached post-ack restart scheduled via [`Restarter`].
#[derive(Clone)]
pub struct RestartPlan {
    /// Engine runtime (shutdown token, data dir, wire bus, stage reporter).
    pub rt: Runtime,
    /// Update actor to reset if a desktop-host handoff fails before shutdown.
    pub actor: ActorRef<UpdateActor>,
    /// Detected install kind of the running binary.
    pub kind: InstallKind,
    /// Version currently running.
    pub from: String,
    /// Target release version being installed, if known.
    pub to: Option<String>,
}

/// Detached process restarter, invoked only after the RPC acknowledgement is
/// ready to be sent.
pub trait Restarter: Send + Sync {
    /// Schedule a detached restart that survives the caller dropping its RPC
    /// connection. Must return immediately without blocking the RPC handler.
    fn schedule_restart(&self, plan: RestartPlan);
}

/// Resolve the latest eligible release from `ctx.cfg` endpoints for `ctx.platform_key`.
async fn resolve_latest_candidate(
    ctx: &InstallContext,
) -> anyhow::Result<Option<ReleaseCandidate>> {
    let client = build_http_client()?;
    let endpoints: Vec<&str> = ctx.cfg.endpoints();
    if endpoints.is_empty() {
        anyhow::bail!("no update endpoints configured");
    }
    if ctx.cfg.custom_url().is_none() && ctx.cfg.channel == crate::UpdateChannel::Dev {
        let dev = resolve_chain(
            &client,
            &[crate::DEV_URL],
            &ctx.platform_key,
            &ctx.current,
            crate::UpdateChannel::Dev,
        )
        .await;
        let stable = resolve_chain(
            &client,
            crate::DEFAULT_URLS,
            &ctx.platform_key,
            &ctx.current,
            crate::UpdateChannel::Dev,
        )
        .await;
        let chosen = match (
            dev.candidate.map(|(c, _)| c),
            stable.candidate.map(|(c, _)| c),
        ) {
            (Some(d), Some(s)) => {
                if d.remote > s.remote {
                    Some(d)
                } else {
                    Some(s)
                }
            }
            (Some(d), None) => Some(d),
            (None, Some(s)) => Some(s),
            (None, None) => {
                if stable.up_to_date
                    || dev.up_to_date
                    || (stable.errors.is_empty() && stable.missing_platform)
                {
                    return Ok(None);
                }
                let mut errors = dev.errors;
                errors.extend(stable.errors);
                if errors.is_empty() {
                    return Ok(None);
                }
                anyhow::bail!("all update endpoints failed: {}", errors.join("; "));
            }
        };
        return Ok(chosen.map(|c| ReleaseCandidate {
            version: c.version,
            url: c.platform.url,
            signature: c.platform.signature,
            signature_pq: c.platform.signature_pq,
            endpoint: c.endpoint,
        }));
    }

    let res = resolve_chain(
        &client,
        &endpoints,
        &ctx.platform_key,
        &ctx.current,
        ctx.cfg.channel,
    )
    .await;
    if res.up_to_date {
        return Ok(None);
    }
    if let Some((c, _)) = res.candidate {
        return Ok(Some(ReleaseCandidate {
            version: c.version,
            url: c.platform.url,
            signature: c.platform.signature,
            signature_pq: c.platform.signature_pq,
            endpoint: c.endpoint,
        }));
    }
    if res.errors.is_empty() && res.missing_platform {
        return Ok(None);
    }
    if res.errors.len() == 1 {
        anyhow::bail!("update check failed: {}", res.errors[0]);
    }
    anyhow::bail!("all update endpoints failed: {}", res.errors.join("; "));
}

/// Standalone CLI binary installer (`LinuxHeadless`, `CloudNode`, `SandboxVm`, `Windows`).
#[derive(Clone, Copy, Debug, Default)]
pub struct CliBinaryInstaller;

#[async_trait::async_trait]
impl Installer for CliBinaryInstaller {
    async fn check_latest(&self, ctx: &InstallContext) -> anyhow::Result<Option<ReleaseCandidate>> {
        resolve_latest_candidate(ctx).await
    }

    async fn install_release(&self, ctx: &InstallContext) -> anyhow::Result<Outcome> {
        ctx.emit(UpdatePhase::Checking, None, "Checking release manifest");
        let client = build_http_client()?;
        let endpoints: Vec<&str> = ctx.cfg.endpoints();
        if endpoints.is_empty() {
            anyhow::bail!("no update endpoints configured");
        }
        let Some(candidate) = resolve_latest_candidate(ctx).await? else {
            return Ok(Outcome::UpToDate);
        };
        let version = candidate.version.clone();
        if ctx.already_applied.as_deref() == Some(version.as_str()) {
            return Ok(Outcome::Applied {
                from: ctx.current.to_string(),
                to: version,
            });
        }
        let dir = ctx
            .exe
            .parent()
            .context("current_exe has no parent directory")?;
        if !platform::files::writable(dir) {
            return Ok(Outcome::Available {
                version,
                path: ctx.exe.clone(),
            });
        }

        let updates = ctx.data_dir.join("updates");
        tokio::fs::create_dir_all(&updates)
            .await
            .with_context(|| updates.display().to_string())?;
        let ext = payload_temp_ext(&candidate.url);
        let archive = updates.join(format!(
            "theuth_{version}.{:016x}.{ext}.part",
            rand::random::<u64>()
        ));

        ctx.emit(
            UpdatePhase::Downloading,
            Some(&version),
            format!("Downloading release {version}"),
        );
        let dl = download(
            &client,
            &version,
            &candidate.url,
            &candidate.signature,
            candidate.signature_pq.as_deref(),
            &archive,
            &ctx.pubkey_b64,
            &ctx.pubkey_pq,
        )
        .await;
        match dl {
            Ok(()) => {
                ctx.emit(
                    UpdatePhase::Verifying,
                    Some(&version),
                    format!("Verified release {version}"),
                );
            }
            Err(DownloadError::Transport(e)) | Err(DownloadError::Fatal(e)) => {
                let _ = std::fs::remove_file(&archive);
                return Err(e);
            }
        }

        ctx.emit(
            UpdatePhase::Installing,
            Some(&version),
            format!("Installing release {version}"),
        );
        let res = install(&archive, &ctx.exe).await;
        let _ = std::fs::remove_file(&archive);
        res?;
        tracing::info!("update: applied {} -> {version}", ctx.current);
        Ok(Outcome::Applied {
            from: ctx.current.to_string(),
            to: version,
        })
    }
}

/// Homebrew tap CLI installer (`HomebrewCli`).
#[derive(Clone, Copy, Debug, Default)]
pub struct HomebrewInstaller;

#[async_trait::async_trait]
impl Installer for HomebrewInstaller {
    async fn check_latest(&self, ctx: &InstallContext) -> anyhow::Result<Option<ReleaseCandidate>> {
        resolve_latest_candidate(ctx).await
    }

    async fn install_release(&self, ctx: &InstallContext) -> anyhow::Result<Outcome> {
        ctx.emit(UpdatePhase::Checking, None, "Checking release manifest");
        let Some(candidate) = resolve_latest_candidate(ctx).await? else {
            return Ok(Outcome::UpToDate);
        };
        let version = candidate.version;
        if ctx.already_applied.as_deref() == Some(version.as_str()) {
            return Ok(Outcome::Applied {
                from: ctx.current.to_string(),
                to: version,
            });
        }
        ctx.emit(
            UpdatePhase::Installing,
            Some(&version),
            format!("Running brew upgrade for {version}"),
        );
        brew_upgrade(&version).await?;
        tracing::info!("update: applied {} -> {version} via Homebrew", ctx.current);
        Ok(Outcome::Applied {
            from: ctx.current.to_string(),
            to: version,
        })
    }
}

/// Discovery record written by `theuth-desktop` at `<data_dir>/desktop-update.json` (mode `0600`).
pub const DESKTOP_UPDATE_FILE: &str = "desktop-update.json";

/// Read timeout per NDJSON chunk while the desktop host checks/downloads/verifies an update
/// (desktop's own download idle watchdog is 60 s).
const DESKTOP_HOST_CHECK_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// Timeout for the desktop host `POST /update/install` handoff request.
const DESKTOP_HOST_INSTALL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct DesktopUpdateRecord {
    pub pid: u32,
    pub port: u16,
    pub token: String,
}

/// Read `<data_dir>/desktop-update.json` and verify the recorded desktop host PID is alive.
pub(crate) fn discover_desktop_host(data_dir: &Path) -> Option<DesktopUpdateRecord> {
    let bytes = std::fs::read(data_dir.join(DESKTOP_UPDATE_FILE)).ok()?;
    let rec: DesktopUpdateRecord = serde_json::from_slice(&bytes).ok()?;
    if rec.port == 0 || rec.token.trim().is_empty() || !platform::process::pid_alive(rec.pid) {
        return None;
    }
    Some(rec)
}

#[derive(Deserialize)]
struct DesktopHostLine {
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Delegating desktop app installer (`MacosApp`): hands check/download/verify to the
/// running `theuth-desktop` Tauri host (`POST /update/check`), then [`SystemRestarter`]
/// triggers `POST /update/install` which calls the exact same `install_update` command
/// as Settings › General › "Install and restart".
#[derive(Clone, Copy, Debug, Default)]
pub struct DesktopHostInstaller;

#[async_trait::async_trait]
impl Installer for DesktopHostInstaller {
    async fn check_latest(&self, ctx: &InstallContext) -> anyhow::Result<Option<ReleaseCandidate>> {
        resolve_latest_candidate(ctx).await
    }

    async fn install_release(&self, ctx: &InstallContext) -> anyhow::Result<Outcome> {
        let host = discover_desktop_host(&ctx.data_dir).ok_or_else(|| {
            anyhow::anyhow!("desktop app host is not running; open theuth.app to install updates")
        })?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(DESKTOP_HOST_CHECK_READ_TIMEOUT)
            .user_agent(format!("theuth/{}", platform::version::get()))
            .build()?;
        let url = format!("http://127.0.0.1:{}/update/check", host.port);
        let mut resp = client
            .post(&url)
            .bearer_auth(&host.token)
            .send()
            .await
            .with_context(|| "desktop app update host unreachable")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let msg = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or_else(|| format!("desktop update host HTTP {status}"));
            anyhow::bail!("{msg}");
        }

        let mut buf = Vec::new();
        let mut saw_installing = false;
        while let Some(chunk) = resp
            .chunk()
            .await
            .context("reading desktop update host progress stream")?
        {
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = buf.drain(..=pos).collect();
                let line = std::str::from_utf8(&raw)
                    .context("desktop update host sent non-UTF-8 line")?
                    .trim();
                if line.is_empty() {
                    continue;
                }
                if let Some(outcome) = handle_desktop_host_line(ctx, line, &mut saw_installing)? {
                    return Ok(outcome);
                }
            }
        }
        let tail = std::str::from_utf8(&buf)
            .context("desktop update host sent non-UTF-8 trailing bytes")?
            .trim();
        if !tail.is_empty()
            && let Some(outcome) = handle_desktop_host_line(ctx, tail, &mut saw_installing)?
        {
            return Ok(outcome);
        }

        anyhow::bail!("desktop update host closed stream before completing check")
    }
}

fn handle_desktop_host_line(
    ctx: &InstallContext,
    line: &str,
    saw_installing: &mut bool,
) -> anyhow::Result<Option<Outcome>> {
    let parsed: DesktopHostLine = serde_json::from_str(line)
        .with_context(|| format!("malformed desktop host event: {line}"))?;
    if let Some(phase) = parsed.phase.as_deref() {
        match phase {
            "checking" => ctx.emit(UpdatePhase::Checking, None, "Checking release manifest"),
            "downloading" => ctx.emit(
                UpdatePhase::Downloading,
                parsed.version.as_deref(),
                match parsed.version.as_deref() {
                    Some(v) => format!("Downloading desktop app update {v}"),
                    None => "Downloading desktop app update".to_owned(),
                },
            ),
            "verifying" => ctx.emit(
                UpdatePhase::Verifying,
                parsed.version.as_deref(),
                match parsed.version.as_deref() {
                    Some(v) => format!("Verifying desktop app update {v}"),
                    None => "Verifying desktop app update".to_owned(),
                },
            ),
            "installing" => {
                *saw_installing = true;
                ctx.emit(
                    UpdatePhase::Installing,
                    parsed.version.as_deref(),
                    match parsed.version.as_deref() {
                        Some(v) => format!("Handing off {v} to desktop app to install"),
                        None => "Handing off update to desktop app to install".to_owned(),
                    },
                );
            }
            _ => {}
        }
    }
    if let Some(outcome) = parsed.outcome.as_deref() {
        match outcome {
            "ready" => {
                let version = parsed
                    .version
                    .filter(|v| !v.trim().is_empty())
                    .context("desktop update host returned ready without version")?;
                if !*saw_installing {
                    ctx.emit(
                        UpdatePhase::Installing,
                        Some(&version),
                        format!("Handing off {version} to desktop app to install"),
                    );
                }
                return Ok(Some(Outcome::Applied {
                    from: ctx.current.to_string(),
                    to: version,
                }));
            }
            "up_to_date" => return Ok(Some(Outcome::UpToDate)),
            "error" => {
                let msg = parsed
                    .message
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| "desktop app update check failed".to_owned());
                anyhow::bail!("{msg}");
            }
            other => anyhow::bail!("desktop update host returned unknown outcome `{other}`"),
        }
    }
    Ok(None)
}

/// Ask the running `theuth-desktop` Tauri host to execute `install_update` (the exact same
/// command invoked by Settings › General › "Install and restart").
async fn trigger_desktop_host_install(data_dir: &Path) -> anyhow::Result<()> {
    let host = discover_desktop_host(data_dir).ok_or_else(|| {
        anyhow::anyhow!("desktop app host is not running; open theuth.app to install updates")
    })?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(DESKTOP_HOST_INSTALL_TIMEOUT)
        .user_agent(format!("theuth/{}", platform::version::get()))
        .build()?;
    let url = format!("http://127.0.0.1:{}/update/install", host.port);
    let resp = client
        .post(&url)
        .bearer_auth(&host.token)
        .send()
        .await
        .with_context(|| "desktop app update host unreachable for install")?;
    if resp.status().is_success() {
        return Ok(());
    }
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
        .unwrap_or_else(|| format!("desktop update host install failed (HTTP {status})"));
    anyhow::bail!("{msg}");
}

/// Installer that always refuses with a diagnostic reason (e.g. containers).
#[derive(Clone, Debug)]
pub struct RefusingInstaller {
    /// Human-readable refusal reason returned by [`Installer::install_release`].
    pub reason: String,
}

#[async_trait::async_trait]
impl Installer for RefusingInstaller {
    async fn check_latest(&self, ctx: &InstallContext) -> anyhow::Result<Option<ReleaseCandidate>> {
        resolve_latest_candidate(ctx).await
    }

    async fn install_release(&self, _ctx: &InstallContext) -> anyhow::Result<Outcome> {
        anyhow::bail!("{}", self.reason)
    }
}

/// Construct the production [`Installer`] for `kind`.
pub fn installer_for_kind(kind: InstallKind) -> Arc<dyn Installer> {
    match kind {
        InstallKind::Container => Arc::new(RefusingInstaller {
            reason: "managed by its image: redeploy the container".to_owned(),
        }),
        InstallKind::HomebrewCli => Arc::new(HomebrewInstaller),
        InstallKind::MacosApp => Arc::new(DesktopHostInstaller),
        InstallKind::LinuxHeadless
        | InstallKind::CloudNode
        | InstallKind::SandboxVm
        | InstallKind::Windows => Arc::new(CliBinaryInstaller),
    }
}

/// Delay before starting drain/handoff after `update_apply` schedules a restart.
///
/// `UpdateSettingsApiServer::update_apply` is a `jsonrpsee` handler returning
/// `RpcResult<UpdateApplyResult>`, so neither `apply_now` nor `SystemRestarter`
/// owns the transport write half or a post-write flush hook: the JSON-RPC
/// response is serialized and written by the caller transport after the handler
/// returns:
/// - Local WebSocket (`crates/rpc/src/lib.rs`): `jsonrpsee` writes the ~100 B
///   frame to loopback TCP and drains in-flight calls on `rt.shutdown`.
/// - Mesh-forwarded `theuth/rpc/1` (`crates/agent/src/rpc_forward.rs::answer`):
///   immediately calls `write_all` + `flush` on the QUIC stream (and `serve`
///   only cancels `accept()`, not in-flight `answer` tasks).
/// - Paired-device Noise Link (`crates/link/src/conn.rs::dispatch`): enqueues
///   the raw response onto the connection writer channel.
///
/// 150 ms gives those in-process writes ample time to reach the OS/QUIC send
/// buffer before `drain_and_exit` (which also runs `drain_engine`, cancels
/// `rt.shutdown`, and sleeps another 100 ms before `exit(75)`) or
/// `trigger_desktop_host_install` (which initiates Tauri's orderly quit). If a
/// high-RTT WAN caller still drops before receiving the ack, `Stage::Restarting`
/// is already queued to the relay reporter and the UI update window treats a
/// socket drop under `update_apply` as an accepted restart rather than an error.
const POST_ACK_FLUSH_DELAY: Duration = Duration::from_millis(150);

/// Production detached restarter.
///
/// Spawns an independent Tokio task (never tied to the caller's RPC future) so
/// a dropped connection after acknowledgement cannot cancel the restart.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRestarter;

impl Restarter for SystemRestarter {
    fn schedule_restart(&self, plan: RestartPlan) {
        tokio::spawn(async move {
            tokio::time::sleep(POST_ACK_FLUSH_DELAY).await;
            if plan.kind == InstallKind::MacosApp {
                match trigger_desktop_host_install(&plan.rt.data_dir).await {
                    Ok(()) => {
                        tracing::info!(
                            "update_apply: handed install-and-restart to desktop app host"
                        );
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        tracing::error!("update_apply: desktop host install handoff failed: {msg}");
                        plan.rt
                            .publish(crate::UpdateProgress {
                                phase: crate::UpdatePhase::Failed,
                                version: plan.to.clone(),
                                message: msg.clone(),
                            })
                            .await;
                        crate::stage::stage_reporter(&plan.rt).report(
                            crate::stage::Stage::Failed,
                            &plan.from,
                            plan.to.clone(),
                            Some(msg),
                        );
                        let _ = plan.actor.ask(crate::ResetRestart).await;
                    }
                }
                return;
            }
            crate::drain_and_exit(&plan.rt).await;
        });
    }
}

/// Configurable fake [`Installer`] for isolated tests (never touches real host binaries).
#[derive(Clone)]
pub struct FakeInstaller {
    inner: Arc<std::sync::Mutex<FakeInstallerState>>,
}

struct FakeInstallerState {
    latest: Option<String>,
    fail_at: Option<(UpdatePhase, String)>,
    new_binary_bytes: Option<Vec<u8>>,
    target_path: Option<PathBuf>,
    calls: Vec<String>,
    delay: Duration,
}

impl FakeInstaller {
    /// Fake installer that reports `latest` as available and succeeds.
    pub fn with_release(latest: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(FakeInstallerState {
                latest: Some(latest.into()),
                fail_at: None,
                new_binary_bytes: None,
                target_path: None,
                calls: Vec::new(),
                delay: Duration::ZERO,
            })),
        }
    }

    /// Fake installer that reports already up to date.
    pub fn up_to_date() -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(FakeInstallerState {
                latest: None,
                fail_at: None,
                new_binary_bytes: None,
                target_path: None,
                calls: Vec::new(),
                delay: Duration::ZERO,
            })),
        }
    }

    /// Configure the fake installer to fail at `phase` with `message`.
    pub fn fail_at(self, phase: UpdatePhase, message: impl Into<String>) -> Self {
        self.inner.lock().unwrap().fail_at = Some((phase, message.into()));
        self
    }

    /// Configure a scratch target file path and new contents to swap atomically on success.
    pub fn write_on_install(self, path: PathBuf, bytes: Vec<u8>) -> Self {
        {
            let mut g = self.inner.lock().unwrap();
            g.target_path = Some(path);
            g.new_binary_bytes = Some(bytes);
        }
        self
    }

    /// Add an artificial delay per phase.
    pub fn with_delay(self, delay: Duration) -> Self {
        self.inner.lock().unwrap().delay = delay;
        self
    }

    /// Recorded call log.
    pub fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
    }
}

#[async_trait::async_trait]
impl Installer for FakeInstaller {
    async fn check_latest(&self, ctx: &InstallContext) -> anyhow::Result<Option<ReleaseCandidate>> {
        let latest = {
            let mut g = self.inner.lock().unwrap();
            g.calls.push("check_latest".into());
            g.latest.clone()
        };
        let Some(ver) = latest else {
            return Ok(None);
        };
        let remote = Version::parse(&ver)?;
        if !crate::is_candidate(&ctx.current, &remote, ctx.cfg.channel) {
            return Ok(None);
        }
        Ok(Some(ReleaseCandidate {
            version: ver,
            url: "https://fake.invalid/release.tar.gz".into(),
            signature: "fake-sig".into(),
            signature_pq: None,
            endpoint: "https://fake.invalid/latest.json".into(),
        }))
    }

    async fn install_release(&self, ctx: &InstallContext) -> anyhow::Result<Outcome> {
        let (latest, fail_at, delay, target_path, new_bytes) = {
            let mut g = self.inner.lock().unwrap();
            g.calls.push("install_release".into());
            (
                g.latest.clone(),
                g.fail_at.clone(),
                g.delay,
                g.target_path.clone(),
                g.new_binary_bytes.clone(),
            )
        };

        ctx.emit(UpdatePhase::Checking, None, "Checking release manifest");
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some((UpdatePhase::Checking, msg)) = &fail_at {
            anyhow::bail!("{msg}");
        }

        let Some(version) = latest else {
            return Ok(Outcome::UpToDate);
        };
        let remote = Version::parse(&version)?;
        if !crate::is_candidate(&ctx.current, &remote, ctx.cfg.channel) {
            return Ok(Outcome::UpToDate);
        }

        ctx.emit(
            UpdatePhase::Downloading,
            Some(&version),
            format!("Downloading release {version}"),
        );
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some((UpdatePhase::Downloading, msg)) = &fail_at {
            anyhow::bail!("{msg}");
        }

        ctx.emit(
            UpdatePhase::Verifying,
            Some(&version),
            format!("Verifying release {version}"),
        );
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some((UpdatePhase::Verifying, msg)) = &fail_at {
            anyhow::bail!("{msg}");
        }

        ctx.emit(
            UpdatePhase::Installing,
            Some(&version),
            format!("Installing release {version}"),
        );
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some((UpdatePhase::Installing, msg)) = &fail_at {
            anyhow::bail!("{msg}");
        }

        if let (Some(path), Some(bytes)) = (target_path, new_bytes) {
            let tmp = path.with_extension("new.part");
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &path)?;
        }

        Ok(Outcome::Applied {
            from: ctx.current.to_string(),
            to: version,
        })
    }
}

/// Configurable fake [`Restarter`] for tests that records event ordering and
/// verifies detached execution after RPC acknowledgement.
#[derive(Clone)]
pub struct FakeRestarter {
    events: Arc<std::sync::Mutex<Vec<String>>>,
    delay: Duration,
    executed: Arc<AtomicBool>,
    done: Arc<tokio::sync::Notify>,
}

impl FakeRestarter {
    /// Create a new fake restarter sharing `events` with the test so call order
    /// across RPC return and detached restart execution can be asserted.
    pub fn new(events: Arc<std::sync::Mutex<Vec<String>>>, delay: Duration) -> Self {
        Self {
            events,
            delay,
            executed: Arc::new(AtomicBool::new(false)),
            done: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// True once the detached restart task finished running.
    pub fn executed(&self) -> bool {
        self.executed.load(Ordering::SeqCst)
    }

    /// Wait for the detached restart task to finish (with timeout).
    pub async fn wait_executed(&self, timeout: Duration) -> bool {
        if self.executed() {
            return true;
        }
        tokio::time::timeout(timeout, self.done.notified())
            .await
            .is_ok()
    }
}

impl Restarter for FakeRestarter {
    fn schedule_restart(&self, plan: RestartPlan) {
        let kind = plan.kind;
        self.events
            .lock()
            .unwrap()
            .push(format!("restart_scheduled:{}", kind.as_str()));
        let events = Arc::clone(&self.events);
        let delay = self.delay;
        let executed = Arc::clone(&self.executed);
        let done = Arc::clone(&self.done);
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            events
                .lock()
                .unwrap()
                .push(format!("restart_executed:{}", kind.as_str()));
            executed.store(true, Ordering::SeqCst);
            done.notify_waiters();
        });
    }
}
