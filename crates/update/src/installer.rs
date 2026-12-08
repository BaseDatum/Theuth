//! Pluggable installer and detached-restarter abstractions per [`InstallKind`].
//!
//! Every installation kind has an implementation that works headlessly (zero
//! desktop/Tauri dependency):
//! - [`CliBinaryInstaller`] (`LinuxHeadless`, `CloudNode`, `SandboxVm`, `Windows`):
//!   downloads the signed payload, verifies minisign + optional ML-DSA-65, unpacks
//!   with probe, and atomically swaps via `platform::files::replace_executable`.
//! - [`HomebrewInstaller`] (`HomebrewCli`): runs `brew upgrade --formula theuth`
//!   and verifies `brew list --versions theuth`.
//! - [`MacosAppInstaller`] (`MacosApp`): downloads the signed `darwin-<arch>`
//!   `.app.tar.gz`, verifies signatures, extracts `<App>.app` into a sibling
//!   staging directory, and atomically swaps the bundle without Tauri.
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
use runtime::Runtime;
use semver::Version;

use crate::detect::{InstallKind, macos_bundle_dir};
use crate::{
    DownloadError, MAX_ENTRY, Outcome, UpdateConfig, UpdatePhase, brew_upgrade, build_http_client,
    download, install, payload_temp_ext, resolve_chain,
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

/// Detached process restarter, invoked only after the RPC acknowledgement is
/// ready to be sent.
pub trait Restarter: Send + Sync {
    /// Schedule a detached restart that survives the caller dropping its RPC
    /// connection. Must return immediately without blocking the RPC handler.
    fn schedule_restart(&self, rt: Runtime, kind: InstallKind, exe: Option<PathBuf>);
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
        if !crate::writable(dir) {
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

/// Headless macOS `.app` bundle installer (`MacosApp`, zero Tauri dependency).
///
/// Downloads and verifies the `darwin-<arch>` `.app.tar.gz` release archive,
/// extracts the `.app` directory into a sibling temporary path beside the
/// running bundle, validates `Contents/MacOS/` exists, and swaps atomically
/// (restoring the previous bundle if the replacement rename fails).
#[derive(Clone, Copy, Debug, Default)]
pub struct MacosAppInstaller;

#[async_trait::async_trait]
impl Installer for MacosAppInstaller {
    async fn check_latest(&self, ctx: &InstallContext) -> anyhow::Result<Option<ReleaseCandidate>> {
        resolve_latest_candidate(ctx).await
    }

    async fn install_release(&self, ctx: &InstallContext) -> anyhow::Result<Outcome> {
        ctx.emit(UpdatePhase::Checking, None, "Checking release manifest");
        let bundle = macos_bundle_dir(&ctx.exe).ok_or_else(|| {
            anyhow::anyhow!("macOS app bundle path could not be derived from executable")
        })?;
        let parent = bundle
            .parent()
            .context("macOS app bundle has no parent directory")?;
        if !crate::writable(parent) || !crate::writable(&bundle) {
            return Err(anyhow::anyhow!(
                "macOS app bundle {} is not writable without administrator privileges (sudo)",
                bundle.display()
            ));
        }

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

        let updates = ctx.data_dir.join("updates");
        tokio::fs::create_dir_all(&updates)
            .await
            .with_context(|| updates.display().to_string())?;
        let archive = updates.join(format!(
            "theuth_app_{version}.{:016x}.tar.gz.part",
            rand::random::<u64>()
        ));
        let client = build_http_client()?;

        ctx.emit(
            UpdatePhase::Downloading,
            Some(&version),
            format!("Downloading macOS app bundle {version}"),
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
                    format!("Verified macOS app bundle {version}"),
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
            format!("Swapping macOS app bundle to {version}"),
        );
        let res = install_macos_bundle(&archive, &bundle);
        let _ = std::fs::remove_file(&archive);
        res?;
        tracing::info!("update: applied macOS app {} -> {version}", ctx.current);
        Ok(Outcome::Applied {
            from: ctx.current.to_string(),
            to: version,
        })
    }
}

/// Extract a verified `.app.tar.gz` archive into a sibling temp directory and
/// atomically replace `bundle_dest` (rolling back on error).
pub(crate) fn install_macos_bundle(archive_path: &Path, bundle_dest: &Path) -> anyhow::Result<()> {
    let parent = bundle_dest
        .parent()
        .context("bundle destination has no parent directory")?;
    let nonce = format!("{}-{:016x}", std::process::id(), rand::random::<u64>());
    let stage_root = parent.join(format!(".theuth-app-stage-{nonce}"));
    std::fs::create_dir_all(&stage_root)
        .with_context(|| format!("create {}", stage_root.display()))?;

    let extract_res = (|| -> anyhow::Result<PathBuf> {
        let file = std::fs::File::open(archive_path)
            .with_context(|| format!("open {}", archive_path.display()))?;
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let mut app_root: Option<PathBuf> = None;

        for entry in archive.entries().context("macOS app tarball")? {
            let mut entry = entry.context("tarball entry")?;
            let rel = entry.path().context("tarball entry path")?.into_owned();
            // Reject absolute paths and path traversal (`..`).
            for comp in rel.components() {
                match comp {
                    std::path::Component::Normal(_) | std::path::Component::CurDir => {}
                    _ => anyhow::bail!("unsafe tarball path: {}", rel.display()),
                }
            }
            let size = entry.header().size().context("tarball entry size")?;
            if size > MAX_ENTRY {
                anyhow::bail!("tarball entry {} exceeds size limit", rel.display());
            }
            if app_root.is_none()
                && let Some(first) = rel.components().find_map(|c| match c {
                    std::path::Component::Normal(s) => Some(s),
                    _ => None,
                })
            {
                let first_path = Path::new(first);
                if first_path.extension().is_some_and(|e| e == "app") {
                    app_root = Some(stage_root.join(first_path));
                }
            }
            entry
                .unpack_in(&stage_root)
                .with_context(|| format!("unpack {}", rel.display()))?;
        }

        let staged_app = app_root.context("macOS archive did not contain a .app bundle")?;
        if !staged_app.join("Contents/MacOS").is_dir() {
            anyhow::bail!(
                "staged macOS bundle {} is missing Contents/MacOS",
                staged_app.display()
            );
        }
        Ok(staged_app)
    })();

    let staged_app = match extract_res {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&stage_root);
            return Err(e);
        }
    };

    let backup = parent.join(format!(".theuth-app-old-{nonce}"));
    if bundle_dest.exists()
        && let Err(e) = std::fs::rename(bundle_dest, &backup)
    {
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(e).with_context(|| format!("move old bundle {}", bundle_dest.display()));
    }

    if let Err(e) = std::fs::rename(&staged_app, bundle_dest) {
        if backup.exists() {
            let _ = std::fs::rename(&backup, bundle_dest);
        }
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(e).with_context(|| format!("swap bundle into {}", bundle_dest.display()));
    }

    let _ = std::fs::remove_dir_all(&backup);
    let _ = std::fs::remove_dir_all(&stage_root);
    Ok(())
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
        InstallKind::MacosApp => Arc::new(MacosAppInstaller),
        InstallKind::LinuxHeadless
        | InstallKind::CloudNode
        | InstallKind::SandboxVm
        | InstallKind::Windows => Arc::new(CliBinaryInstaller),
    }
}

/// Production detached restarter.
///
/// Spawns an independent Tokio task (never tied to the caller's RPC future) so
/// a dropped connection after acknowledgement cannot cancel the restart.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRestarter;

impl Restarter for SystemRestarter {
    fn schedule_restart(&self, rt: Runtime, kind: InstallKind, exe: Option<PathBuf>) {
        tokio::spawn(async move {
            // Allow the JSON-RPC response to flush on the wire before draining.
            tokio::time::sleep(Duration::from_millis(150)).await;
            if kind == InstallKind::MacosApp && !platform::service::managed() {
                if let Some(bundle) = exe.as_deref().and_then(macos_bundle_dir) {
                    agent::supervisor::drain_engine(&rt, "update").await;
                    rt.shutdown.cancel();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    relaunch_macos_bundle_detached(&bundle);
                    std::process::exit(0);
                }
            }
            crate::drain_and_exit(&rt).await;
        });
    }
}

/// Spawn a detached post-exit macOS `.app` relauncher (`open -n <bundle>`).
fn relaunch_macos_bundle_detached(bundle: &Path) {
    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};
        let pid = std::process::id();
        let script = format!(
            "while kill -0 {pid} 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open -n \"$1\""
        );
        let _ = Command::new("/bin/sh")
            .args(["-c", &script, "_", &bundle.to_string_lossy()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bundle;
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
    fn schedule_restart(&self, _rt: Runtime, kind: InstallKind, _exe: Option<PathBuf>) {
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
