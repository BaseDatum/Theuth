//! 39 §3.3: the desktop app checks, downloads and verifies in the background
//! and installs at quit, after the sidecar is stopped. Nothing here opens a
//! window; the webview only receives `update-ready` and `update-check-state`.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Emitter, Manager, Url, Wry};
use tauri_plugin_updater::{Config, Update, UpdaterBuilder, UpdaterExt};
use tokio::time::Instant;

/// Dev channel manifest URL on self-hosted S3 (mirrors `update::DEV_URL`).
const DEV_URL: &str = "https://s3.rwx.dev/theuth/releases/latest-dev.json";

/// Manifest endpoints in strict preference order (mirrors `tauri.conf.json`
/// `plugins.updater.endpoints`): self-hosted S3 first, then GitHub, then Wasabi S3.
const FALLBACK_URLS: &[&str] = &[
    "https://s3.rwx.dev/theuth/releases/latest.json",
    "https://github.com/BaseDatum/Theuth/releases/latest/download/latest.json",
    "https://s3.us-central-1.wasabisys.com/theuth-releases/latest.json",
];

/// Optional ML-DSA-65 release public key shared by value with `crates/update` (design 241 §3.4).
///
/// Empty until the owner commits the real key generated with
/// `cargo run -p pqsig --example release_keygen`; while empty, PQ verification is a no-op.
const PUBKEY_PQ: &str = include_str!("../../update/pubkey_pq.txt");

/// Extract the optional `signature_pq` string for the chosen platform from
/// `Update::raw_json`.
///
/// `tauri-plugin-updater` sets `Update::target` to the OS name (e.g. `"darwin"`)
/// unless explicitly overridden, while static `latest.json` keys its `platforms`
/// map by `<os>-<arch>` (e.g. `"darwin-aarch64"`). Match `download_url` first (accepting
/// `platforms[target]` only if its `url` equals `download_url`), and fall back to a
/// top-level `signature_pq` for dynamic manifests.
fn extract_signature_pq<'a>(
    raw_json: &'a serde_json::Value,
    target: &str,
    download_url: &str,
) -> Option<&'a str> {
    if let Some(platforms) = raw_json.get("platforms").and_then(|v| v.as_object()) {
        let parsed_want = download_url.parse::<Url>().ok();
        let url_matches = |entry: &serde_json::Value| {
            entry.get("url").and_then(|v| v.as_str()).is_some_and(|u| {
                u == download_url
                    || parsed_want
                        .as_ref()
                        .is_some_and(|want| u.parse::<Url>().ok().as_ref() == Some(want))
            })
        };
        if let Some(entry) = platforms.get(target).filter(|e| url_matches(e)) {
            return entry.get("signature_pq").and_then(|v| v.as_str());
        }
        let entry = platforms.values().find(|entry| url_matches(entry))?;
        return entry.get("signature_pq").and_then(|v| v.as_str());
    }
    raw_json.get("signature_pq").and_then(|v| v.as_str())
}

/// Verify the optional ML-DSA-65 release signature from `raw_json` over `bytes`
/// before staging or installing a desktop update (design 241 §3.4).
fn verify_pq_release_with(
    pubkey_pq: &str,
    raw_json: &serde_json::Value,
    target: &str,
    version: &str,
    download_url: &str,
    bytes: &[u8],
) -> anyhow::Result<()> {
    use sha2::{Digest as _, Sha256};

    if pqsig::parse_release_pubkey(pubkey_pq)
        .map_err(|e| anyhow::anyhow!("update: invalid PQ release pubkey: {e}"))?
        .is_none()
    {
        return Ok(());
    }
    let sig_pq = extract_signature_pq(raw_json, target, download_url);
    let sha: [u8; 32] = Sha256::digest(bytes).into();
    pqsig::verify_release_optional(pubkey_pq, version, download_url, &sha, sig_pq, true)
        .map_err(|e| anyhow::anyhow!("update: PQ signature does not verify for {version}: {e}"))
}

fn verify_pq_release(update: &Update, bytes: &[u8]) -> anyhow::Result<()> {
    verify_pq_release_with(
        PUBKEY_PQ,
        &update.raw_json,
        &update.target,
        &update.version,
        update.download_url.as_str(),
        bytes,
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Channel {
    #[default]
    Stable,
    Dev,
}

fn parse_channel(raw: &str) -> Channel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dev" => Channel::Dev,
        _ => Channel::Stable,
    }
}

fn configured_channel(data_dir: &Path) -> Channel {
    if let Ok(env) = std::env::var("THEUTH_UPDATE__CHANNEL")
        && !env.trim().is_empty()
    {
        return parse_channel(&env);
    }
    configured_channel_from_file(data_dir)
}

fn configured_channel_from_file(data_dir: &Path) -> Channel {
    std::fs::read_to_string(data_dir.join("config.yaml"))
        .ok()
        .and_then(|s| serde_yaml::from_str::<serde_yaml::Value>(&s).ok())
        .and_then(|v| v.get("update")?.get("channel")?.as_str().map(parse_channel))
        .unwrap_or(Channel::Stable)
}

fn configured_url(data_dir: &Path) -> Option<Url> {
    if let Ok(raw) = std::env::var("THEUTH_UPDATE_URL") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.parse::<Url>().ok();
        }
    }
    std::fs::read_to_string(data_dir.join("config.yaml"))
        .ok()
        .and_then(|s| serde_yaml::from_str::<serde_yaml::Value>(&s).ok())
        .and_then(|v| {
            v.get("update")?
                .get("url")?
                .as_str()
                .map(str::trim)
                .map(str::to_owned)
        })
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<Url>().ok())
}

/// Shared version-selection rule (mirrors `update::is_candidate`):
/// - Always install strictly newer versions with the same major.
/// - On `Stable`, allow switching back from a `-dev*` pre-release to a same-major
///   stable (non-prerelease) build even when it compares lower.
fn should_install_parts(
    current_major: u64,
    current_pre: &str,
    remote_major: u64,
    remote_pre: &str,
    remote_gt_current: bool,
    remote_ne_current: bool,
    channel: Channel,
) -> bool {
    if remote_gt_current && remote_major == current_major {
        return true;
    }
    channel == Channel::Stable
        && current_pre.starts_with("dev")
        && remote_pre.is_empty()
        && remote_major == current_major
        && remote_ne_current
}

type ParsedSemver<'a> = ((u64, u64, u64), Option<&'a str>);

/// Parse `major.minor.patch` with optional leading `v`, `-prerelease`, and `+build`.
fn parse_semver(raw: &str) -> Option<ParsedSemver<'_>> {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = trimmed.split_once('+').map_or(trimmed, |(v, _)| v);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        _ => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(((major, minor, patch), pre))
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    for (ai, bi) in a.split('.').zip(b.split('.')) {
        let ord = match (ai.parse::<u64>(), bi.parse::<u64>()) {
            (Ok(an), Ok(bn)) => an.cmp(&bn),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => ai.cmp(bi),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.split('.').count().cmp(&b.split('.').count())
}

/// SemVer 2.0.0 comparison for choosing the higher candidate between dev and stable manifests.
fn compare_semver(a: &str, b: &str) -> Ordering {
    let (Some((ca, pa)), Some((cb, pb))) = (parse_semver(a), parse_semver(b)) else {
        return a.cmp(b);
    };
    match ca.cmp(&cb) {
        Ordering::Equal => match (pa, pb) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(pa), Some(pb)) => compare_prerelease(pa, pb),
        },
        other => other,
    }
}

fn is_dev_version(version: &str) -> bool {
    parse_semver(version).is_some_and(|(_, pre)| pre.is_some_and(|p| p.starts_with("dev")))
}

/// True when a previously staged `-dev*` update should be dropped because the user switched
/// back to the `Stable` channel (and no explicit `override_url` is set).
fn should_drop_staged(channel: Channel, has_override: bool, held: Option<&str>) -> bool {
    !has_override && channel == Channel::Stable && held.is_some_and(is_dev_version)
}

fn builder_for_channel(app: &AppHandle, channel: Channel) -> UpdaterBuilder {
    app.updater_builder()
        .version_comparator(move |current, release| {
            should_install_parts(
                current.major,
                current.pre.as_str(),
                release.version.major,
                release.version.pre.as_str(),
                release.version > current,
                release.version != current,
                channel,
            )
        })
}

fn clear_pending(app: &AppHandle) {
    if let Ok(mut p) = app.state::<Pending>().update.lock() {
        *p = None;
    }
}

/// A verified update waiting for `RunEvent::Exit` (39 §3.3: bytes stay in memory).
/// `restart`: Settings › General asked to install now; the quit handshake relaunches instead of exiting.
/// `check_lock`: serializes manual and background checks so they never double-download.
#[derive(Default)]
pub struct Pending {
    pub update: Mutex<Option<(Update, Vec<u8>)>>,
    pub restart: AtomicBool,
    check_lock: tokio::sync::Mutex<()>,
}

/// Progress of an in-flight desktop update check, emitted on `update-check-state`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "phase", rename_all = "lowercase")]
enum CheckState<'a> {
    Checking,
    Downloading {
        version: &'a str,
        done: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
    },
    Idle,
}

fn emit_check_state(app: &AppHandle, state: CheckState<'_>) {
    let _ = app.emit("update-check-state", state);
}

/// Emits `{ phase: "idle" }` on scope exit, before `check_lock` is released.
struct IdleOnDrop<'a> {
    app: &'a AppHandle,
}

impl Drop for IdleOnDrop<'_> {
    fn drop(&mut self) {
        emit_check_state(self.app, CheckState::Idle);
    }
}

/// 39 §9: same schedule as the harness.
const FIRST_CHECK: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const JITTER_MAX_SECS: u64 = 5 * 60;
/// Maximum time a download may go without receiving any bytes before it is
/// cancelled as stalled so failover can try the next endpoint.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Progress events during download are throttled to at most once every 250 ms or every 1%.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(250);

/// Extract `(host, effective_port)` to match a failed download URL against manifest endpoints.
fn endpoint_key(url: &Url) -> Option<(String, Option<u16>)> {
    url.host_str()
        .map(|host| (host.to_owned(), url.port_or_known_default()))
}

/// Return the slice of `endpoints` strictly after whichever endpoint matches `failed_download_url`.
/// If none match, return all `endpoints`.
fn remaining_fallback_urls<'a>(endpoints: &'a [Url], failed_download_url: &Url) -> &'a [Url] {
    let failed_key = endpoint_key(failed_download_url);
    let start_idx = endpoints
        .iter()
        .position(|u| endpoint_key(u) == failed_key)
        .map_or(0, |i| i + 1);
    &endpoints[start_idx..]
}

fn parsed_fallback_urls() -> Vec<Url> {
    FALLBACK_URLS
        .iter()
        .filter_map(|raw| raw.parse::<Url>().ok())
        .collect()
}

/// Throttles download progress updates to at most every 250 ms or each 1% increment.
struct ProgressTracker {
    done: u64,
    total: Option<u64>,
    last_emit_at: Option<Instant>,
    last_emit_pct: Option<u64>,
    last_emit_done: u64,
}

impl ProgressTracker {
    fn new() -> Self {
        Self {
            done: 0,
            total: None,
            last_emit_at: None,
            last_emit_pct: None,
            last_emit_done: 0,
        }
    }

    fn record(
        &mut self,
        chunk_len: usize,
        content_length: Option<u64>,
        now: Instant,
    ) -> Option<(u64, Option<u64>)> {
        self.done = self.done.saturating_add(chunk_len as u64);
        if content_length.is_some() {
            self.total = content_length;
        }
        let pct = self
            .total
            .filter(|&t| t > 0)
            .map(|t| (self.done.saturating_mul(100) / t).min(100));

        let time_elapsed = self
            .last_emit_at
            .is_none_or(|prev| now.duration_since(prev) >= PROGRESS_THROTTLE);
        let pct_advanced = match (pct, self.last_emit_pct) {
            (Some(cur), Some(prev)) => cur > prev,
            (Some(_), None) => true,
            _ => false,
        };

        if time_elapsed || pct_advanced {
            self.last_emit_at = Some(now);
            self.last_emit_pct = pct;
            self.last_emit_done = self.done;
            Some((self.done, self.total))
        } else {
            None
        }
    }

    fn finish(&mut self) -> Option<(u64, Option<u64>)> {
        if self.done > self.last_emit_done {
            self.last_emit_done = self.done;
            Some((self.done, self.total))
        } else {
            None
        }
    }
}

trait UpdateCandidate {
    fn version(&self) -> &str;
    fn download_url(&self) -> &Url;
}

impl UpdateCandidate for Update {
    fn version(&self) -> &str {
        &self.version
    }

    fn download_url(&self) -> &Url {
        &self.download_url
    }
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

trait UpdateDownloader: Sync {
    type Candidate: UpdateCandidate + Send + Sync;

    fn check_endpoint(&self, url: Url) -> BoxFuture<'_, anyhow::Result<Option<Self::Candidate>>>;

    fn download<'a>(
        &'a self,
        candidate: &'a Self::Candidate,
        on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send + 'static>,
        on_finish: Box<dyn FnOnce() + Send + 'static>,
    ) -> BoxFuture<'a, anyhow::Result<Vec<u8>>>;
}

struct TauriDownloader {
    app: AppHandle,
    channel: Channel,
}

impl UpdateDownloader for TauriDownloader {
    type Candidate = Update;

    fn check_endpoint(&self, url: Url) -> BoxFuture<'_, anyhow::Result<Option<Update>>> {
        Box::pin(async move {
            let u = builder_for_channel(&self.app, self.channel)
                .endpoints(vec![url])?
                .build()?
                .check()
                .await?;
            Ok(u)
        })
    }

    fn download<'a>(
        &'a self,
        candidate: &'a Update,
        on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send + 'static>,
        on_finish: Box<dyn FnOnce() + Send + 'static>,
    ) -> BoxFuture<'a, anyhow::Result<Vec<u8>>> {
        Box::pin(async move {
            candidate
                .download(on_chunk, on_finish)
                .await
                .map_err(anyhow::Error::from)
        })
    }
}

/// Owned progress/stage events emitted while downloading, verifying, and staging an update.
#[derive(Clone, Debug, PartialEq, Eq)]
enum UpdateStageEvent {
    Downloading {
        version: String,
        done: u64,
        total: Option<u64>,
    },
    Verifying {
        version: String,
    },
    Ready {
        version: String,
    },
}

type StageSink = Arc<dyn Fn(UpdateStageEvent) + Send + Sync>;

enum DownloadOutcome<C> {
    Downloaded(C, Vec<u8>),
    KeepExisting(Option<String>),
}

/// Download `candidate` with throttled progress reporting and an idle watchdog.
/// If no bytes arrive for `idle_timeout`, the download future is dropped (discarding
/// any partial bytes) and an error is returned after logging at `warn`.
async fn download_with_watchdog<D: UpdateDownloader>(
    downloader: &D,
    candidate: &D::Candidate,
    idle_timeout: Duration,
    emit: &StageSink,
) -> anyhow::Result<Vec<u8>> {
    let version = candidate.version().to_owned();
    let endpoint = candidate.download_url().clone();
    emit(UpdateStageEvent::Downloading {
        version: version.clone(),
        done: 0,
        total: None,
    });

    let started_at = Instant::now();
    let last_progress_ms = Arc::new(AtomicU64::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let tracker = Arc::new(Mutex::new(ProgressTracker::new()));

    let chunk_progress = Arc::clone(&last_progress_ms);
    let chunk_tracker = Arc::clone(&tracker);
    let chunk_emit = Arc::clone(emit);
    let chunk_version = version.clone();
    let on_chunk = move |chunk_len: usize, content_length: Option<u64>| {
        let now = Instant::now();
        if chunk_len > 0 {
            let elapsed_ms = u64::try_from(now.saturating_duration_since(started_at).as_millis())
                .unwrap_or(u64::MAX);
            chunk_progress.store(elapsed_ms, SeqCst);
        }
        let update = chunk_tracker
            .lock()
            .ok()
            .and_then(|mut t| t.record(chunk_len, content_length, now));
        if let Some((done, total)) = update {
            chunk_emit(UpdateStageEvent::Downloading {
                version: chunk_version.clone(),
                done,
                total,
            });
        }
    };

    let finish_flag = Arc::clone(&finished);
    let finish_tracker = Arc::clone(&tracker);
    let finish_emit = Arc::clone(emit);
    let finish_version = version.clone();
    let on_finish = move || {
        finish_flag.store(true, SeqCst);
        let update = finish_tracker.lock().ok().and_then(|mut t| t.finish());
        if let Some((done, total)) = update {
            finish_emit(UpdateStageEvent::Downloading {
                version: finish_version.clone(),
                done,
                total,
            });
        }
    };

    let watchdog = async {
        loop {
            if finished.load(SeqCst) {
                std::future::pending::<()>().await;
            }
            let last_ms = last_progress_ms.load(SeqCst);
            let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            let idle = Duration::from_millis(elapsed_ms.saturating_sub(last_ms));
            if idle >= idle_timeout {
                return;
            }
            let remaining = idle_timeout.saturating_sub(idle);
            tokio::time::sleep(remaining.max(Duration::from_millis(1))).await;
        }
    };

    let result = tokio::select! {
        res = downloader.download(candidate, Box::new(on_chunk), Box::new(on_finish)) => res,
        () = watchdog => {
            Err(anyhow::anyhow!(
                "download stalled (no bytes for {:?})",
                idle_timeout
            ))
        }
    };

    if let Err(ref err) = result {
        tracing::warn!(
            endpoint = %endpoint,
            error = %err,
            "update: download of {version} failed from {endpoint}: {err}"
        );
    }

    result
}

/// Download `primary` with watchdog protection; on failure or stall, fail over
/// through the remaining `fallback_endpoints` in order using the same watchdog.
async fn download_with_failover<D: UpdateDownloader>(
    downloader: &D,
    primary: D::Candidate,
    fallback_endpoints: &[Url],
    allow_fallback: bool,
    idle_timeout: Duration,
    held_version: impl Fn() -> Option<String> + Send,
    emit: &StageSink,
) -> anyhow::Result<DownloadOutcome<D::Candidate>> {
    match download_with_watchdog(downloader, &primary, idle_timeout, emit).await {
        Ok(bytes) => Ok(DownloadOutcome::Downloaded(primary, bytes)),
        Err(primary_err) => {
            if !allow_fallback {
                return Err(primary_err);
            }
            let remaining: Vec<Url> =
                remaining_fallback_urls(fallback_endpoints, primary.download_url()).to_vec();
            if remaining.is_empty() {
                return Err(primary_err);
            }

            let mut fallback_errors = vec![format!("{}: {primary_err}", primary.download_url())];
            for fallback_url in remaining {
                tracing::warn!(
                    endpoint = %fallback_url,
                    "update: falling back to {fallback_url} for {}",
                    primary.version()
                );
                let fallback_update = match downloader.check_endpoint(fallback_url.clone()).await {
                    Ok(Some(u)) => u,
                    Ok(None) => {
                        tracing::warn!(
                            endpoint = %fallback_url,
                            "update: fallback endpoint {fallback_url} reported no update"
                        );
                        fallback_errors.push(format!("{fallback_url}: reported no update"));
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(
                            endpoint = %fallback_url,
                            error = %e,
                            "update: fallback check failed for {fallback_url}: {e}"
                        );
                        fallback_errors.push(format!("{fallback_url}: check failed: {e}"));
                        continue;
                    }
                };
                if let Some(existing) = keep_staged(held_version(), Some(fallback_update.version()))
                {
                    return Ok(DownloadOutcome::KeepExisting(existing));
                }
                match download_with_watchdog(downloader, &fallback_update, idle_timeout, emit).await
                {
                    Ok(fallback_bytes) => {
                        return Ok(DownloadOutcome::Downloaded(fallback_update, fallback_bytes));
                    }
                    Err(e) => {
                        fallback_errors.push(format!(
                            "{}: download failed: {e}",
                            fallback_update.download_url()
                        ));
                    }
                }
            }

            anyhow::bail!(
                "all update download endpoints failed: {}",
                fallback_errors.join("; ")
            );
        }
    }
}

/// Download (with watchdog + failover), verify, stage, and emit `Ready`.
#[allow(clippy::too_many_arguments)]
async fn download_verify_and_stage<D: UpdateDownloader>(
    downloader: &D,
    primary: D::Candidate,
    fallback_endpoints: &[Url],
    allow_fallback: bool,
    idle_timeout: Duration,
    held_version: impl Fn() -> Option<String> + Send,
    verify: fn(&D::Candidate, &[u8]) -> anyhow::Result<()>,
    stage: impl FnOnce(D::Candidate, Vec<u8>) + Send,
    emit: StageSink,
) -> anyhow::Result<Option<String>> {
    let (update, bytes) = match download_with_failover(
        downloader,
        primary,
        fallback_endpoints,
        allow_fallback,
        idle_timeout,
        held_version,
        &emit,
    )
    .await?
    {
        DownloadOutcome::Downloaded(u, b) => (u, b),
        DownloadOutcome::KeepExisting(existing) => return Ok(existing),
    };
    let version = update.version().to_owned();
    emit(UpdateStageEvent::Verifying {
        version: version.clone(),
    });
    verify(&update, &bytes)?;
    tracing::info!("update: {version} verified, installs at quit");
    stage(update, bytes);
    emit(UpdateStageEvent::Ready {
        version: version.clone(),
    });
    Ok(Some(version))
}

/// The updater plugin with the 39 §1.7 rule (plus dev→stable switch-back on stable).
pub fn plugin() -> TauriPlugin<Wry, Config> {
    tauri_plugin_updater::Builder::new()
        .default_version_comparator(|current, release| {
            should_install_parts(
                current.major,
                current.pre.as_str(),
                release.version.major,
                release.version.pre.as_str(),
                release.version > current,
                release.version != current,
                Channel::Stable,
            )
        })
        .build()
}

/// Spawn the check loop. Debug builds never check (39 §3.2).
pub fn start(app: &AppHandle) {
    if cfg!(debug_assertions) {
        tracing::debug!("update: debug build, not checking");
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            if let Err(e) = check(&app).await {
                tracing::warn!("update: check failed: {e:#}");
            }
            let jitter = Duration::from_secs(rand::random_range(0..=JITTER_MAX_SECS));
            tokio::time::sleep(EVERY + jitter).await;
        }
    });
}

fn held_version(app: &AppHandle) -> Option<String> {
    app.state::<Pending>()
        .update
        .lock()
        .ok()
        .and_then(|p| p.as_ref().map(|(u, _)| u.version.clone()))
}

/// True when `candidate` is strictly newer than `held`.
/// Falls back to string inequality if either string is not a `major.minor.patch` semver.
fn is_newer_version(candidate: &str, held: &str) -> bool {
    if candidate == held {
        return false;
    }
    match (parse_semver(candidate), parse_semver(held)) {
        (Some(_), Some(_)) => compare_semver(candidate, held) == Ordering::Greater,
        _ => true,
    }
}

/// Decides whether `check()` can return immediately without downloading:
/// - `Some(existing)` when nothing newer than `held` was found (returns `Some(held)` if staged, else `None`),
/// - `None` when `candidate` is newer and should be downloaded.
fn keep_staged(held: Option<String>, candidate: Option<&str>) -> Option<Option<String>> {
    match (held, candidate) {
        (Some(h), None) => Some(Some(h)),
        (None, None) => Some(None),
        (Some(h), Some(c)) if !is_newer_version(c, &h) => Some(Some(h)),
        _ => None,
    }
}

/// Phase observer passed into [`check_inner`] so the local desktop update host can stream
/// `checking` → `downloading` → `verifying` phases back to the engine during remote updates.
type PhaseObserver = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;

/// One check: serialize → manifest → compare → download (minisign-verified) → park in [`Pending`].
/// `Some(version)` when an update is parked (now or from an earlier check), `None` when current.
async fn check(app: &AppHandle) -> anyhow::Result<Option<String>> {
    check_inner(app, None).await
}

async fn check_inner(
    app: &AppHandle,
    observer: Option<PhaseObserver>,
) -> anyhow::Result<Option<String>> {
    let pending = app.state::<Pending>();
    let _check_guard = pending.check_lock.lock().await;
    let _idle = IdleOnDrop { app };
    emit_check_state(app, CheckState::Checking);
    if let Some(obs) = &observer {
        obs("checking", None);
    }
    check_locked(app, observer).await
}

async fn check_locked(
    app: &AppHandle,
    observer: Option<PhaseObserver>,
) -> anyhow::Result<Option<String>> {
    // Re-read `<data_dir>/config.yaml` on every check so channel changes take effect
    // without restarting the desktop app.
    let data_dir = crate::launch::data_dir();
    let channel = configured_channel(&data_dir);

    // 39 §7: explicit `THEUTH_UPDATE_URL` or `update.url` overrides everything regardless of channel.
    let override_url = configured_url(&data_dir);
    let has_override = override_url.is_some();

    let (candidate, from_dev) = if let Some(url) = override_url {
        let u = builder_for_channel(app, channel)
            .endpoints(vec![url])?
            .build()?
            .check()
            .await?;
        (u, false)
    } else if channel == Channel::Dev {
        let dev_url: Url = DEV_URL.parse()?;
        let (dev_candidate, dev_ok, dev_err) = match builder_for_channel(app, Channel::Dev)
            .endpoints(vec![dev_url])?
            .build()?
            .check()
            .await
        {
            Ok(Some(u)) => (Some(u), true, None),
            Ok(None) => (None, true, None),
            Err(
                tauri_plugin_updater::Error::TargetNotFound(_)
                | tauri_plugin_updater::Error::TargetsNotFound(_),
            ) => {
                tracing::debug!("update: dev manifest has no entry for this platform");
                (None, true, None)
            }
            Err(e) => {
                tracing::warn!(
                    endpoint = %DEV_URL,
                    error = %e,
                    "update: dev manifest check failed for {DEV_URL}: {e}"
                );
                (None, false, Some(e))
            }
        };

        let (stable_candidate, stable_ok, stable_err) = match builder_for_channel(app, Channel::Dev)
            .build()?
            .check()
            .await
        {
            Ok(Some(u)) => (Some(u), true, None),
            Ok(None) => (None, true, None),
            Err(
                tauri_plugin_updater::Error::TargetNotFound(_)
                | tauri_plugin_updater::Error::TargetsNotFound(_),
            ) => (None, true, None),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "update: stable manifest check failed: {e}"
                );
                (None, false, Some(e))
            }
        };

        match (dev_candidate, stable_candidate) {
            (Some(dev), Some(stable)) => {
                if compare_semver(&dev.version, &stable.version).is_gt() {
                    (Some(dev), true)
                } else {
                    (Some(stable), false)
                }
            }
            (Some(dev), None) => (Some(dev), true),
            (None, Some(stable)) => (Some(stable), false),
            (None, None) => {
                if !dev_ok && !stable_ok {
                    match (dev_err, stable_err) {
                        (Some(de), Some(se)) => {
                            anyhow::bail!("dev check failed ({de}); stable check failed ({se})")
                        }
                        (Some(e), None) | (None, Some(e)) => return Err(e.into()),
                        (None, None) => {}
                    }
                }
                (None, false)
            }
        }
    } else {
        let u = builder_for_channel(app, Channel::Stable)
            .build()?
            .check()
            .await?;
        (u, false)
    };

    let mut held = held_version(app);
    if should_drop_staged(channel, has_override, held.as_deref()) {
        clear_pending(app);
        held = None;
    }

    if let Some(existing) = keep_staged(held, candidate.as_ref().map(|u| u.version.as_str())) {
        return Ok(existing);
    }
    let update = candidate.expect("keep_staged returns Some when candidate is None");
    verify_install_target(&update.version)?;
    let downloader = TauriDownloader {
        app: app.clone(),
        channel,
    };
    let fallback_urls = parsed_fallback_urls();
    let emit_app = app.clone();
    let last_downloading = Mutex::new(None::<String>);
    let emit: StageSink = Arc::new(move |event: UpdateStageEvent| match event {
        UpdateStageEvent::Downloading {
            version,
            done,
            total,
        } => {
            if let Some(obs) = &observer {
                let is_new = last_downloading.lock().ok().is_some_and(|mut prev| {
                    if prev.as_deref() == Some(version.as_str()) {
                        false
                    } else {
                        *prev = Some(version.clone());
                        true
                    }
                });
                if is_new {
                    obs("downloading", Some(&version));
                }
            }
            emit_check_state(
                &emit_app,
                CheckState::Downloading {
                    version: &version,
                    done,
                    total,
                },
            );
        }
        UpdateStageEvent::Verifying { version } => {
            if let Some(obs) = &observer {
                obs("verifying", Some(&version));
            }
        }
        UpdateStageEvent::Ready { version } => {
            if let Some(obs) = &observer {
                obs("installing", Some(&version));
            }
            if let Err(e) = emit_app.emit("update-ready", serde_json::json!({ "version": version }))
            {
                tracing::warn!(error = %e, "update: failed to emit update-ready");
            }
        }
    });
    let held_app = app.clone();
    let stage_app = app.clone();
    download_verify_and_stage(
        &downloader,
        update,
        &fallback_urls,
        !has_override && !from_dev,
        IDLE_TIMEOUT,
        move || held_version(&held_app),
        verify_pq_release,
        move |u, bytes| {
            if let Ok(mut p) = stage_app.state::<Pending>().update.lock() {
                *p = Some((u, bytes));
            }
        },
        emit,
    )
    .await
}

/// Settings › General › Check for updates: the same check as the loop, on demand.
#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<String>, String> {
    check(&app).await.map_err(|e| format!("{e:#}"))
}

/// Core of [`install_update`]: verifies a verified update is staged, arms `restart`,
/// and invokes `request_quit` (in production: [`crate::quit::request`]).
fn trigger_install_and_restart<T>(
    staged: &Mutex<Option<T>>,
    restart: &AtomicBool,
    request_quit: impl FnOnce(),
) -> Result<(), String> {
    if staged.lock().is_ok_and(|p| p.is_none()) {
        return Err("no update downloaded".into());
    }
    restart.store(true, SeqCst);
    request_quit();
    Ok(())
}

/// Settings › General › Install and restart: the same quit as the menu's (163 D7: overlay titled "Restarting to
/// update", RPC `shutdown`, the quit worker), the bundle swap in `RunEvent::Exit`, then the relaunch.
///
/// Both the desktop Settings button and remote `update_apply` (handed off via [`start_host`]) execute
/// this exact function so there is one install-and-relaunch path.
#[tauri::command]
pub fn install_update(app: AppHandle) -> Result<(), String> {
    let pending = app.state::<Pending>();
    trigger_install_and_restart(&pending.update, &pending.restart, || {
        crate::quit::request(&app);
    })
}

/// Discovery record written atomically at `<data_dir>/desktop-update.json` (mode `0600`)
/// while `theuth-desktop` is running so the bundled engine sidecar hands remote `update_apply`
/// requests to the desktop updater instead of running a parallel installer.
const DESKTOP_UPDATE_FILE: &str = "desktop-update.json";
const HOST_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);
const HOST_MAX_HEADER_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct DesktopUpdateRecord {
    pid: u32,
    port: u16,
    token: String,
}

trait UpdateHostBackend: Send + Sync {
    fn check(&self, on_phase: PhaseObserver) -> BoxFuture<'_, anyhow::Result<Option<String>>>;
    fn install(&self) -> Result<(), String>;
}

struct TauriUpdateHostBackend {
    app: AppHandle,
}

impl UpdateHostBackend for TauriUpdateHostBackend {
    fn check(&self, on_phase: PhaseObserver) -> BoxFuture<'_, anyhow::Result<Option<String>>> {
        Box::pin(async move { check_inner(&self.app, Some(on_phase)).await })
    }

    fn install(&self) -> Result<(), String> {
        install_update(self.app.clone())
    }
}

struct DesktopUpdateHost {
    abort: tokio::task::AbortHandle,
    record_path: PathBuf,
    pid: u32,
    port: u16,
    #[cfg_attr(not(test), allow(dead_code))]
    token: String,
}

impl DesktopUpdateHost {
    async fn bind(data_dir: PathBuf, backend: Arc<dyn UpdateHostBackend>) -> anyhow::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let pid = std::process::id();
        let token = hex::encode(rand::random::<[u8; 32]>());

        std::fs::create_dir_all(&data_dir)?;
        let record_path = data_dir.join(DESKTOP_UPDATE_FILE);
        let record = DesktopUpdateRecord {
            pid,
            port,
            token: token.clone(),
        };
        let bytes = serde_json::to_vec(&record)?;
        platform::files::write_private(&record_path, &bytes)?;

        let expected_auth = format!("Bearer {token}");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let backend = Arc::clone(&backend);
                let expected_auth = expected_auth.clone();
                tokio::spawn(async move {
                    handle_host_connection(stream, &expected_auth, backend).await;
                });
            }
        });

        Ok(Self {
            abort: handle.abort_handle(),
            record_path,
            pid,
            port,
            token,
        })
    }

    fn shutdown(self) {
        self.abort.abort();
        remove_record_if_pid(&self.record_path, self.pid);
    }
}

fn remove_record_if_pid(path: &Path, pid: u32) {
    let owned = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<DesktopUpdateRecord>(&b).ok())
        .is_some_and(|r| r.pid == pid);
    if owned {
        let _ = std::fs::remove_file(path);
    }
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

async fn write_json_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    body: &serde_json::Value,
) {
    use tokio::io::AsyncWriteExt as _;
    let payload = body.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(payload.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn write_ndjson_chunk(stream: &mut tokio::net::TcpStream, line: &str) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let chunk = format!("{:x}\r\n{line}\n\r\n", line.len() + 1);
    stream.write_all(chunk.as_bytes()).await?;
    stream.flush().await
}

async fn handle_host_connection(
    mut stream: tokio::net::TcpStream,
    expected_auth: &str,
    backend: Arc<dyn UpdateHostBackend>,
) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let mut req = Vec::with_capacity(512);
    let mut buf = [0u8; 1024];
    let header_end = tokio::time::timeout(HOST_HEADER_READ_TIMEOUT, async {
        loop {
            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                return Some(pos);
            }
            if req.len() >= HOST_MAX_HEADER_BYTES {
                return None;
            }
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
    })
    .await
    .ok()
    .flatten();

    let Some(header_end) = header_end else {
        return;
    };
    let head = String::from_utf8_lossy(&req[..header_end]);
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();

    let authorized = lines.any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("authorization") && ct_eq(v.trim(), expected_auth)
        })
    });
    if !authorized {
        write_json_response(
            &mut stream,
            "401 Unauthorized",
            &serde_json::json!({ "error": "unauthorized" }),
        )
        .await;
        return;
    }

    match (method, path) {
        ("POST", "/update/check") => {
            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            if stream.write_all(hdr.as_bytes()).await.is_err() || stream.flush().await.is_err() {
                return;
            }
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let tx_cb = tx.clone();
            let observer: PhaseObserver = Arc::new(move |phase, version| {
                let line = match version {
                    Some(v) => serde_json::json!({ "phase": phase, "version": v }).to_string(),
                    None => serde_json::json!({ "phase": phase }).to_string(),
                };
                let _ = tx_cb.send(line);
            });

            let check_task = tokio::spawn(async move {
                let result = backend.check(observer).await;
                let final_line = match result {
                    Ok(Some(version)) => {
                        serde_json::json!({ "outcome": "ready", "version": version }).to_string()
                    }
                    Ok(None) => serde_json::json!({ "outcome": "up_to_date" }).to_string(),
                    Err(e) => {
                        serde_json::json!({ "outcome": "error", "message": format!("{e:#}") })
                            .to_string()
                    }
                };
                let _ = tx.send(final_line);
            });

            while let Some(line) = rx.recv().await {
                if write_ndjson_chunk(&mut stream, &line).await.is_err() {
                    break;
                }
            }
            let _ = check_task.await;
            let _ = stream.write_all(b"0\r\n\r\n").await;
            let _ = stream.flush().await;
        }
        ("POST", "/update/install") => match backend.install() {
            Ok(()) => {
                write_json_response(&mut stream, "200 OK", &serde_json::json!({ "ok": true }))
                    .await;
            }
            Err(msg) => {
                write_json_response(
                    &mut stream,
                    "409 Conflict",
                    &serde_json::json!({ "error": msg }),
                )
                .await;
            }
        },
        _ => {
            write_json_response(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({ "error": "not found" }),
            )
            .await;
        }
    }
}

static UPDATE_HOST: OnceLock<Mutex<Option<DesktopUpdateHost>>> = OnceLock::new();

fn host_slot() -> &'static Mutex<Option<DesktopUpdateHost>> {
    UPDATE_HOST.get_or_init(|| Mutex::new(None))
}

/// Start the private loopback update host so the bundled engine sidecar can hand remote
/// `update_apply` requests to this desktop app's [`check_inner`] and [`install_update`].
pub fn start_host(app: &AppHandle) {
    let data_dir = crate::launch::data_dir();
    let backend: Arc<dyn UpdateHostBackend> = Arc::new(TauriUpdateHostBackend { app: app.clone() });
    match tauri::async_runtime::block_on(DesktopUpdateHost::bind(data_dir, backend)) {
        Ok(host) => {
            tracing::info!(
                port = host.port,
                pid = host.pid,
                "update: started desktop update host"
            );
            let mut guard = host_slot().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = guard.replace(host) {
                old.shutdown();
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "update: failed to start desktop update host");
        }
    }
}

/// Stop the desktop update host and remove `<data_dir>/desktop-update.json` if owned by this PID.
/// Idempotent: safe to call from both `RunEvent::Exit` and `quit::on_exit`.
pub fn shutdown_host() {
    let taken = host_slot().lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(host) = taken {
        host.shutdown();
    }
}

/// Exit the process so `RunEvent::Exit` runs [`install_pending`].
///
/// - macOS: always `app.exit(0)`; [`install_pending`] spawns a detached post-exit
///   relaunch helper when [`install_update`] asked for a restart, avoiding Tauri's
///   synchronous `open -n` while the old PID is still alive.
/// - Windows: always `app.exit(0)`; [`install_pending`] configures NSIS `/UPDATE`
///   via `restart_after_install`, and `update.install` exits directly.
/// - Linux (and other desktops): `app.request_restart()` when [`install_update`]
///   asked for a restart so Tauri relaunches `$APPIMAGE`, otherwise `app.exit(0)`.
///
/// Any thread: both methods only post to the event loop.
pub fn exit(app: &AppHandle) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        app.exit(0);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if app.state::<Pending>().restart.load(SeqCst) {
            app.request_restart();
        } else {
            app.exit(0);
        }
    }
}

/// `RunEvent::Exit`, after `Launch::shutdown()`: swap the bundle (39 §3.3). 134 D10: the companion goes
/// first — on Windows `install` starts the NSIS setup (`/UPDATE`, in-place copy over `companion\`) and
/// `process::exit(0)`s, and a running `Theuth.Companion.exe` would lock every file under it. Idempotent
/// after the `RunEvent::Exit` call.
pub fn install_pending(app: &AppHandle) {
    let pending = app.state::<Pending>();
    let Some((update, bytes)) = pending.update.lock().ok().and_then(|mut p| p.take()) else {
        return;
    };
    if let Err(e) = verify_pq_release(&update, &bytes) {
        tracing::error!("update: install aborted: {e}");
        return;
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let restart = pending.restart.swap(false, SeqCst);
    #[cfg(target_os = "macos")]
    let bundle = bundle_dir().ok();
    #[cfg(target_os = "windows")]
    let update = update.restart_after_install(restart);
    crate::companion::terminate();
    match update.install(&bytes) {
        Ok(()) => {
            tracing::info!("update: installed {}", update.version);
            #[cfg(target_os = "macos")]
            if restart {
                match bundle {
                    Some(bundle) => relaunch_macos_after_exit(&bundle),
                    None => tracing::error!(
                        "update: cannot relaunch after install — bundle path unavailable"
                    ),
                }
            }
        }
        Err(e) => tracing::error!("update: install: {e}"),
    }
}

/// Verify that the current installation can be replaced in place before downloading.
#[cfg(target_os = "macos")]
fn verify_install_target(version: &str) -> anyhow::Result<()> {
    // The plugin escalates with an AppleScript password prompt when the bundle
    // is not ours to rename (39 §1.1: no dialogs); a root-owned .app is skipped.
    let app_dir = bundle_dir()?;
    if !bundle_writable(&app_dir) {
        anyhow::bail!("{} is not writable, skipping {version}", app_dir.display());
    }
    Ok(())
}

/// Verify that the current installation can be replaced in place before downloading.
#[cfg(target_os = "windows")]
fn verify_install_target(version: &str) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    verify_windows_install_target(&exe, version, platform::files::writable)
}

/// Verify that the current installation can be replaced in place before downloading.
#[cfg(target_os = "linux")]
fn verify_install_target(version: &str) -> anyhow::Result<()> {
    // Inside an AppImage, `current_exe()` resolves inside the read-only FUSE mount
    // (`/tmp/.mount_...`), so inspect `$APPIMAGE` directly instead.
    let appimage = std::env::var_os("APPIMAGE");
    verify_linux_appimage_target(appimage.as_deref(), version, platform::files::writable)
}

/// Fallback for other desktop targets without an in-app update target.
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn verify_install_target(version: &str) -> anyhow::Result<()> {
    anyhow::bail!("in-app updates are not supported on this platform, skipping {version}");
}

/// `<x>.app` from `<x>.app/Contents/MacOS/theuth-desktop`.
#[cfg(target_os = "macos")]
fn bundle_dir() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    bundle_dir_from(&exe)
}

#[cfg(any(target_os = "macos", test))]
fn bundle_dir_from(exe: &Path) -> anyhow::Result<PathBuf> {
    exe.ancestors()
        .nth(3)
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow::anyhow!("{} is not inside a .app", exe.display()))
}

/// The plugin renames `dir` aside and a new one in: needs write on `dir` and its parent.
#[cfg(target_os = "macos")]
fn bundle_writable(dir: &Path) -> bool {
    dir.parent().is_some_and(platform::files::writable) && platform::files::writable(dir)
}

#[cfg(any(target_os = "windows", test))]
fn verify_windows_install_target(
    exe: &Path,
    version: &str,
    is_writable: impl Fn(&Path) -> bool,
) -> anyhow::Result<()> {
    let install_dir = exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| anyhow::anyhow!("{} has no parent directory", exe.display()))?;
    if !is_writable(install_dir) {
        anyhow::bail!(
            "{} is not writable, skipping {version}",
            install_dir.display()
        );
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn verify_linux_appimage_target(
    appimage: Option<&std::ffi::OsStr>,
    version: &str,
    is_writable: impl Fn(&Path) -> bool,
) -> anyhow::Result<()> {
    let Some(raw) = appimage.filter(|s| !s.is_empty()) else {
        anyhow::bail!(
            "Installed outside an AppImage — update through your package manager (apt/dnf) or download the latest package"
        );
    };
    let path = PathBuf::from(raw);
    if !path.is_file() {
        anyhow::bail!(
            "AppImage {} does not exist, skipping {version}",
            path.display()
        );
    }
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        anyhow::bail!(
            "AppImage {} has no parent directory, skipping {version}",
            path.display()
        );
    };
    if !is_writable(parent) || !is_writable(&path) {
        anyhow::bail!("{} is not writable, skipping {version}", path.display());
    }
    Ok(())
}

/// Detached macOS relaunch helper script: wait for the exiting PID to disappear (up to 10s),
/// re-register the newly swapped `.app` with LaunchServices, then `open` without `-n` or
/// forwarded `--args`/`--autostart` so LaunchServices restores the pinned Dock tile and a
/// clean TCC responsible-process identity.
#[cfg(any(target_os = "macos", test))]
const MACOS_RELAUNCH_SCRIPT: &str = concat!(
    r#"pid="$1"; app="$2"; i=0; "#,
    r#"while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 200 ]; do sleep 0.05; i=$((i + 1)); done; "#,
    r#"/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$app" >/dev/null 2>&1 || true; "#,
    r#"exec /usr/bin/open "$app""#,
);

#[cfg(any(target_os = "macos", test))]
fn macos_relaunch_command(pid: u32, bundle: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(MACOS_RELAUNCH_SCRIPT)
        .arg("theuth-relaunch")
        .arg(pid.to_string())
        .arg(bundle.as_os_str());
    cmd
}

#[cfg(target_os = "macos")]
fn relaunch_macos_after_exit(bundle: &Path) {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    let mut cmd = macos_relaunch_command(std::process::id(), bundle);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe and touches no parent state; putting the helper in
    // its own session lets it outlive this exiting process cleanly.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    match cmd.spawn().map(drop) {
        Ok(()) => {
            tracing::info!(
                bundle = %bundle.display(),
                "update: scheduled post-exit macOS relaunch"
            );
        }
        Err(e) => {
            tracing::error!(
                bundle = %bundle.display(),
                "update: failed to spawn macOS relaunch helper: {e}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("desktop-update-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn bundle_dir_from_extracts_app_bundle() {
        assert_eq!(
            bundle_dir_from(Path::new(
                "/Applications/theuth.app/Contents/MacOS/theuth-desktop"
            ))
            .unwrap(),
            PathBuf::from("/Applications/theuth.app")
        );
        assert_eq!(
            bundle_dir_from(Path::new(
                "/Users/sky/Applications/theuth beta.app/Contents/MacOS/theuth-desktop"
            ))
            .unwrap(),
            PathBuf::from("/Users/sky/Applications/theuth beta.app")
        );
        let err = bundle_dir_from(Path::new("/usr/bin/theuth-desktop")).unwrap_err();
        assert!(err.to_string().contains("not inside a .app"), "{err}");
        assert!(
            bundle_dir_from(Path::new("/Applications/theuth.app/theuth-desktop")).is_err(),
            "wrong nesting depth must fail"
        );
    }

    #[test]
    fn verify_windows_install_target_checks_parent_writability() {
        let exe = Path::new("/Program Files/theuth/theuth-desktop.exe");
        assert!(
            verify_windows_install_target(exe, "2.33.0", |d| d
                == Path::new("/Program Files/theuth"))
            .is_ok()
        );

        let err = verify_windows_install_target(exe, "2.33.0", |_| false).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("theuth"), "{msg}");
        assert!(msg.contains("2.33.0"), "{msg}");
        assert!(msg.contains("not writable"), "{msg}");

        let no_parent =
            verify_windows_install_target(Path::new("theuth-desktop.exe"), "2.33.0", |_| true)
                .unwrap_err();
        assert!(
            no_parent.to_string().contains("no parent directory"),
            "{no_parent}"
        );
    }

    #[test]
    fn verify_linux_appimage_target_rejects_non_appimage() {
        for value in [None, Some(OsStr::new(""))] {
            let err = verify_linux_appimage_target(value, "2.33.0", |_| true).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AppImage"), "{msg}");
            assert!(!msg.contains(".app"), "must not mention macOS .app: {msg}");
        }
    }

    #[test]
    fn verify_linux_appimage_target_validates_existence_and_writability() {
        let dir = scratch("appimage");
        std::fs::create_dir_all(&dir).unwrap();
        let appimage = dir.join("theuth.AppImage");

        // Missing file fails before download.
        let missing = verify_linux_appimage_target(Some(appimage.as_os_str()), "2.33.0", |_| true)
            .unwrap_err();
        assert!(missing.to_string().contains("does not exist"), "{missing}");
        assert!(missing.to_string().contains("2.33.0"), "{missing}");

        // A directory path is rejected as not a file.
        let is_dir =
            verify_linux_appimage_target(Some(dir.as_os_str()), "2.33.0", |_| true).unwrap_err();
        assert!(is_dir.to_string().contains("does not exist"), "{is_dir}");

        std::fs::write(&appimage, b"fake-appimage").unwrap();

        // Both parent and file writable -> ok.
        assert!(
            verify_linux_appimage_target(Some(appimage.as_os_str()), "2.33.0", |_| true).is_ok()
        );

        // Parent not writable -> error.
        let err = verify_linux_appimage_target(Some(appimage.as_os_str()), "2.33.0", |p| {
            p != dir.as_path()
        })
        .unwrap_err();
        assert!(err.to_string().contains("not writable"), "{err}");
        assert!(err.to_string().contains("2.33.0"), "{err}");

        // AppImage file itself not writable -> error.
        let err = verify_linux_appimage_target(Some(appimage.as_os_str()), "2.33.0", |p| {
            p != appimage.as_path()
        })
        .unwrap_err();
        assert!(err.to_string().contains("not writable"), "{err}");
        assert!(err.to_string().contains("2.33.0"), "{err}");

        // On Unix, verify against the real `platform::files::writable` (`libc::access(W_OK)`).
        #[cfg(unix)]
        assert!(
            verify_linux_appimage_target(
                Some(appimage.as_os_str()),
                "2.33.0",
                platform::files::writable,
            )
            .is_ok()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn macos_relaunch_command_uses_positional_args_without_open_n() {
        let bundle = Path::new("/Applications/theuth's \"beta\" $HOME.app");
        let cmd = macos_relaunch_command(4242, bundle);
        assert_eq!(cmd.get_program(), OsStr::new("/bin/sh"));

        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(args.len(), 5);
        assert_eq!(args[0], OsStr::new("-c"));
        let script = args[1].to_str().expect("UTF-8 script");
        assert!(script.contains(r#"lsregister -f "$app""#), "{script}");
        assert!(script.contains(r#"exec /usr/bin/open "$app""#), "{script}");
        assert!(!script.contains("open -n"), "must not pass -n: {script}");
        assert!(
            !script.contains("--autostart") && !script.contains("--args"),
            "must not forward launch args: {script}"
        );
        assert!(
            !script.contains("theuth's"),
            "bundle path must never be interpolated into shell code: {script}"
        );
        assert_eq!(args[2], OsStr::new("theuth-relaunch"));
        assert_eq!(args[3], OsStr::new("4242"));
        assert_eq!(args[4], bundle.as_os_str());
    }

    #[test]
    fn configured_channel_reads_config_yaml_and_defaults_stable() {
        let dir = scratch("channel");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(configured_channel_from_file(&dir), Channel::Stable);

        std::fs::write(dir.join("config.yaml"), "update:\n  channel: dev\n").unwrap();
        assert_eq!(configured_channel_from_file(&dir), Channel::Dev);

        std::fs::write(dir.join("config.yaml"), "update:\n  channel: stable\n").unwrap();
        assert_eq!(configured_channel_from_file(&dir), Channel::Stable);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compare_semver_orders_dev_and_stable_correctly() {
        assert_eq!(
            compare_semver("2.33.5-dev.202611301351", "2.33.4"),
            Ordering::Greater
        );
        assert_eq!(
            compare_semver("2.33.5-dev.202611301351", "2.33.5"),
            Ordering::Less
        );
        assert_eq!(
            compare_semver("2.33.5-dev.202611301351", "2.33.5-dev.202611301400"),
            Ordering::Less
        );
        assert_eq!(compare_semver("2.33.5", "2.33.5"), Ordering::Equal);
    }

    #[test]
    fn should_install_parts_enforces_switch_back_and_no_normal_downgrade() {
        // Switch-back: -dev* -> lower same-major stable on Stable channel.
        assert!(should_install_parts(
            2,
            "dev.202611301351",
            2,
            "",
            false,
            true,
            Channel::Stable,
        ));
        // No switch-back on Dev channel.
        assert!(!should_install_parts(
            2,
            "dev.202611301351",
            2,
            "",
            false,
            true,
            Channel::Dev,
        ));
        // Normal downgrade stays refused.
        assert!(!should_install_parts(
            2,
            "",
            2,
            "",
            false,
            true,
            Channel::Stable
        ));
        // Cross-major stays refused.
        assert!(!should_install_parts(
            2,
            "dev.202611301351",
            3,
            "",
            true,
            true,
            Channel::Stable,
        ));
    }

    #[test]
    fn should_drop_staged_only_drops_dev_builds_when_switching_to_stable() {
        assert!(should_drop_staged(
            Channel::Stable,
            false,
            Some("2.34.0-dev.202611301351")
        ));
        assert!(!should_drop_staged(
            Channel::Dev,
            false,
            Some("2.34.0-dev.202611301351")
        ));
        assert!(!should_drop_staged(
            Channel::Stable,
            true,
            Some("2.34.0-dev.202611301351")
        ));
        assert!(!should_drop_staged(Channel::Stable, false, Some("2.34.0")));
        assert!(!should_drop_staged(Channel::Stable, false, None));
    }

    #[test]
    fn check_state_serializes_expected_phase_payloads() {
        assert_eq!(
            serde_json::to_value(CheckState::Checking).unwrap(),
            serde_json::json!({ "phase": "checking" })
        );
        assert_eq!(
            serde_json::to_value(CheckState::Downloading {
                version: "2.34.0",
                done: 0,
                total: None,
            })
            .unwrap(),
            serde_json::json!({ "phase": "downloading", "version": "2.34.0", "done": 0 })
        );
        assert_eq!(
            serde_json::to_value(CheckState::Downloading {
                version: "2.34.0",
                done: 240_000_000,
                total: Some(572_000_000),
            })
            .unwrap(),
            serde_json::json!({
                "phase": "downloading",
                "version": "2.34.0",
                "done": 240_000_000u64,
                "total": 572_000_000u64
            })
        );
        assert_eq!(
            serde_json::to_value(CheckState::Idle).unwrap(),
            serde_json::json!({ "phase": "idle" })
        );
    }

    #[test]
    fn keep_staged_keeps_pending_in_sync_unless_candidate_is_newer() {
        // Plain stage (nothing staged)
        assert_eq!(keep_staged(None, None), Some(None));
        assert_eq!(keep_staged(None, Some("2.34.0")), None);

        // Ready stage (v2.34.0 staged): pulled manifest, same version, or rollback keeps v2.34.0
        assert_eq!(
            keep_staged(Some("2.34.0".into()), None),
            Some(Some("2.34.0".into()))
        );
        assert_eq!(
            keep_staged(Some("2.34.0".into()), Some("2.34.0")),
            Some(Some("2.34.0".into()))
        );
        assert_eq!(
            keep_staged(Some("2.34.0".into()), Some("2.33.9")),
            Some(Some("2.34.0".into()))
        );
        assert_eq!(
            keep_staged(Some("2.34.0".into()), Some("2.34.0-rc.1")),
            Some(Some("2.34.0".into()))
        );

        // Newer release triggers a download
        assert_eq!(keep_staged(Some("2.34.0".into()), Some("2.34.1")), None);
        assert_eq!(keep_staged(Some("2.34.0".into()), Some("2.35.0")), None);
        assert_eq!(
            keep_staged(Some("2.34.0-rc.1".into()), Some("2.34.0")),
            None
        );
        assert_eq!(
            keep_staged(Some("2.34.0-rc.1".into()), Some("2.34.0-rc.2")),
            None
        );
    }

    #[tokio::test]
    async fn pending_check_lock_serializes_concurrent_checks() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let pending = Arc::new(Pending::default());
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let p = Arc::clone(&pending);
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_active);
            handles.push(tokio::spawn(async move {
                let _guard = p.check_lock.lock().await;
                let now = a.fetch_add(1, SeqCst) + 1;
                m.fetch_max(now, SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                a.fetch_sub(1, SeqCst);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(max_active.load(SeqCst), 1);
    }

    #[test]
    fn pq_release_verify_is_noop_when_pubkey_empty() {
        assert!(
            pqsig::parse_release_pubkey(PUBKEY_PQ).unwrap().is_none(),
            "committed PUBKEY_PQ must stay empty until the owner generates the release key"
        );
        let url =
            "https://s3.rwx.dev/theuth/releases/2.40.0/theuth_2.40.0_macos-aarch64.app.tar.gz";
        let bytes = b"fake-app-bundle-bytes";

        let without_pq = serde_json::json!({
            "version": "2.40.0",
            "platforms": {
                "darwin-aarch64": { "url": url, "signature": "minisig" }
            }
        });
        assert!(
            verify_pq_release_with(PUBKEY_PQ, &without_pq, "darwin", "2.40.0", url, bytes).is_ok()
        );

        let with_bogus_pq = serde_json::json!({
            "version": "2.40.0",
            "platforms": {
                "darwin-aarch64": { "url": url, "signature": "minisig", "signature_pq": "not-valid!!!" }
            }
        });
        assert!(
            verify_pq_release_with(PUBKEY_PQ, &with_bogus_pq, "darwin", "2.40.0", url, bytes)
                .is_ok()
        );
    }

    #[test]
    fn pq_release_verify_accepts_valid_and_rejects_bad_from_raw_json() {
        use sha2::{Digest as _, Sha256};

        let sk = pqsig::SigningKey::from_seed(&[0x31u8; pqsig::SEED_LEN]);
        let pubkey_pq = sk.verifying_key().to_b64url();
        let other_sk = pqsig::SigningKey::from_seed(&[0x88u8; pqsig::SEED_LEN]);

        let version = "2.40.0";
        let filename = "theuth_2.40.0_macos-aarch64.app.tar.gz";
        let url = format!("https://s3.rwx.dev/theuth/releases/{version}/{filename}");
        let bytes = b"signed-desktop-app-tarball";
        let sha: [u8; 32] = Sha256::digest(bytes).into();

        let valid_sig = pqsig::sign_release(&sk, version, filename, &sha).to_b64url();
        let wrong_key_sig = pqsig::sign_release(&other_sk, version, filename, &sha).to_b64url();
        let wrong_version_sig = pqsig::sign_release(&sk, "2.40.1", filename, &sha).to_b64url();
        let wrong_filename_sig =
            pqsig::sign_release(&sk, version, "other.app.tar.gz", &sha).to_b64url();

        // Static manifest: `Update.target` is `"darwin"`, manifest key is `"darwin-aarch64"`.
        let raw_static = serde_json::json!({
            "version": version,
            "platforms": {
                "darwin-aarch64": {
                    "url": url,
                    "signature": "minisig",
                    "signature_pq": valid_sig,
                }
            }
        });
        assert!(
            verify_pq_release_with(&pubkey_pq, &raw_static, "darwin", version, &url, bytes).is_ok()
        );
        // Also works when `target` directly names the platform key.
        assert!(
            verify_pq_release_with(
                &pubkey_pq,
                &raw_static,
                "darwin-aarch64",
                version,
                &url,
                bytes
            )
            .is_ok()
        );

        // When `platforms[target]` points to a DIFFERENT URL than `download_url`,
        // `extract_signature_pq` matches `download_url` first and does not take `platforms[target]`.
        let mismatched_target = serde_json::json!({
            "version": version,
            "platforms": {
                "darwin": {
                    "url": "https://s3.rwx.dev/theuth/releases/2.40.0/theuth_2.40.0_macos-x86_64.app.tar.gz",
                    "signature": "minisig-x86",
                    "signature_pq": wrong_key_sig,
                },
                "darwin-aarch64": {
                    "url": url,
                    "signature": "minisig",
                    "signature_pq": valid_sig,
                }
            }
        });
        assert!(
            verify_pq_release_with(
                &pubkey_pq,
                &mismatched_target,
                "darwin",
                version,
                &url,
                bytes
            )
            .is_ok()
        );

        // Dynamic manifest with top-level `signature_pq`.
        let raw_dynamic = serde_json::json!({
            "version": version,
            "url": url,
            "signature": "minisig",
            "signature_pq": valid_sig,
        });
        assert!(
            verify_pq_release_with(&pubkey_pq, &raw_dynamic, "darwin", version, &url, bytes)
                .is_ok()
        );

        // Tampered payload bytes -> rejected.
        assert!(
            verify_pq_release_with(
                &pubkey_pq,
                &raw_static,
                "darwin",
                version,
                &url,
                b"tampered-desktop-app-tarball"
            )
            .is_err()
        );

        // Missing, malformed, wrong-key, wrong-version, wrong-filename `signature_pq` -> rejected.
        for (label, sig_pq) in [
            ("missing", None),
            ("malformed", Some("not-b64!!!")),
            ("wrong key", Some(wrong_key_sig.as_str())),
            ("wrong version", Some(wrong_version_sig.as_str())),
            ("wrong filename", Some(wrong_filename_sig.as_str())),
        ] {
            let mut entry = serde_json::json!({
                "url": url,
                "signature": "minisig",
            });
            if let Some(s) = sig_pq {
                entry["signature_pq"] = serde_json::Value::String(s.to_owned());
            }
            let raw = serde_json::json!({
                "version": version,
                "platforms": { "darwin-aarch64": entry }
            });
            let err = verify_pq_release_with(&pubkey_pq, &raw, "darwin", version, &url, bytes)
                .unwrap_err();
            assert!(
                err.to_string().contains("PQ signature does not verify"),
                "{label}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn fallback_urls_order_s3_github_wasabi_and_start_idx() {
        assert_eq!(
            FALLBACK_URLS,
            &[
                "https://s3.rwx.dev/theuth/releases/latest.json",
                "https://github.com/BaseDatum/Theuth/releases/latest/download/latest.json",
                "https://s3.us-central-1.wasabisys.com/theuth-releases/latest.json",
            ]
        );
        let parsed = parsed_fallback_urls();
        assert_eq!(parsed.len(), 3);

        let s3_artifact: Url = "https://s3.rwx.dev/theuth/releases/2.40.1/theuth.app.tar.gz"
            .parse()
            .unwrap();
        assert_eq!(remaining_fallback_urls(&parsed, &s3_artifact), &parsed[1..]);

        let gh_artifact: Url =
            "https://github.com/BaseDatum/Theuth/releases/download/v2.40.1/theuth.app.tar.gz"
                .parse()
                .unwrap();
        assert_eq!(remaining_fallback_urls(&parsed, &gh_artifact), &parsed[2..]);

        let wasabi_artifact: Url =
            "https://s3.us-central-1.wasabisys.com/theuth-releases/2.40.1/theuth.app.tar.gz"
                .parse()
                .unwrap();
        assert!(remaining_fallback_urls(&parsed, &wasabi_artifact).is_empty());

        let unknown_artifact: Url = "https://cdn.example.invalid/theuth.app.tar.gz"
            .parse()
            .unwrap();
        assert_eq!(
            remaining_fallback_urls(&parsed, &unknown_artifact),
            parsed.as_slice()
        );
    }

    #[derive(Clone, Debug)]
    struct TestCandidate {
        version: String,
        download_url: Url,
    }

    impl UpdateCandidate for TestCandidate {
        fn version(&self) -> &str {
            &self.version
        }

        fn download_url(&self) -> &Url {
            &self.download_url
        }
    }

    struct HttpTestDownloader {
        client: reqwest::Client,
    }

    impl HttpTestDownloader {
        fn new() -> Self {
            Self {
                client: reqwest::Client::builder().no_proxy().build().unwrap(),
            }
        }
    }

    impl UpdateDownloader for HttpTestDownloader {
        type Candidate = TestCandidate;

        fn check_endpoint(&self, url: Url) -> BoxFuture<'_, anyhow::Result<Option<TestCandidate>>> {
            Box::pin(async move {
                let resp = self.client.get(url).send().await?.error_for_status()?;
                let json: serde_json::Value = resp.json().await?;
                let version = json["version"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing version"))?
                    .to_owned();
                let download_url = json["url"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing url"))?
                    .parse::<Url>()?;
                Ok(Some(TestCandidate {
                    version,
                    download_url,
                }))
            })
        }

        fn download<'a>(
            &'a self,
            candidate: &'a TestCandidate,
            mut on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send + 'static>,
            on_finish: Box<dyn FnOnce() + Send + 'static>,
        ) -> BoxFuture<'a, anyhow::Result<Vec<u8>>> {
            Box::pin(async move {
                let mut resp = self
                    .client
                    .get(candidate.download_url.clone())
                    .send()
                    .await?
                    .error_for_status()?;
                let content_length = resp.content_length();
                let mut buf = Vec::new();
                while let Some(chunk) = resp.chunk().await? {
                    on_chunk(chunk.len(), content_length);
                    buf.extend_from_slice(&chunk);
                }
                on_finish();
                Ok(buf)
            })
        }
    }

    async fn spawn_fake_update_server(
        version: &'static str,
        total_len: usize,
        send_len: usize,
        fill_byte: u8,
        stall_after_send: bool,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let mut read = 0usize;
                    while read < buf.len() {
                        let Ok(n) = stream.read(&mut buf[read..]).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        read += n;
                        if buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let Ok(req) = std::str::from_utf8(&buf[..read]) else {
                        return;
                    };
                    let Some(path) = req.lines().next().and_then(|l| l.split_whitespace().nth(1))
                    else {
                        return;
                    };
                    match path {
                        "/latest.json" => {
                            let body = serde_json::json!({
                                "version": version,
                                "url": format!("http://{addr}/artifact.bin"),
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.flush().await;
                        }
                        "/artifact.bin" => {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
                            );
                            if stream.write_all(header.as_bytes()).await.is_err() {
                                return;
                            }
                            let chunk = vec![fill_byte; 64 * 1024];
                            let mut sent = 0usize;
                            while sent < send_len {
                                let n = (send_len - sent).min(chunk.len());
                                if stream.write_all(&chunk[..n]).await.is_err() {
                                    return;
                                }
                                sent += n;
                            }
                            let _ = stream.flush().await;
                            if stall_after_send {
                                // Keep the socket open indefinitely without sending more bytes.
                                let _keep_open = stream;
                                std::future::pending::<()>().await;
                            }
                        }
                        _ => {
                            let _ = stream
                                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                                .await;
                        }
                    }
                });
            }
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn stalled_http_download_fails_over_to_next_endpoint_with_progress_and_ready() {
        const ONE_MIB: usize = 1024 * 1024;
        const TWO_MIB: usize = 2 * ONE_MIB;

        let (addr1, srv1) = spawn_fake_update_server("2.40.1", TWO_MIB, ONE_MIB, 0xAA, true).await;
        let (addr2, srv2) = spawn_fake_update_server("2.40.1", TWO_MIB, TWO_MIB, 0xBB, false).await;

        let ep1_manifest: Url = format!("http://{addr1}/latest.json").parse().unwrap();
        let ep2_manifest: Url = format!("http://{addr2}/latest.json").parse().unwrap();
        let endpoints = [ep1_manifest.clone(), ep2_manifest];

        let downloader = HttpTestDownloader::new();
        let primary = downloader
            .check_endpoint(ep1_manifest)
            .await
            .unwrap()
            .unwrap();

        type StagedPayload = Arc<Mutex<Option<(TestCandidate, Vec<u8>)>>>;
        let events: Arc<Mutex<Vec<UpdateStageEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let staged: StagedPayload = Arc::new(Mutex::new(None));

        let events_sink = Arc::clone(&events);
        let staged_sink = Arc::clone(&staged);
        let sink: StageSink = Arc::new(move |ev| {
            events_sink.lock().unwrap().push(ev);
        });
        let outcome = download_verify_and_stage(
            &downloader,
            primary,
            &endpoints,
            true,
            Duration::from_secs(1),
            || None,
            |_, _| Ok(()),
            move |candidate, bytes| {
                *staged_sink.lock().unwrap() = Some((candidate, bytes));
            },
            sink,
        )
        .await;

        srv1.abort();
        srv2.abort();

        assert_eq!(outcome.unwrap(), Some("2.40.1".to_owned()));

        let (winner, bytes) = staged.lock().unwrap().take().expect("update was staged");
        assert_eq!(
            winner.download_url.as_str(),
            format!("http://{addr2}/artifact.bin")
        );
        assert_eq!(bytes.len(), TWO_MIB);
        assert!(
            bytes.iter().all(|&b| b == 0xBB),
            "staged payload must come solely from endpoint 2 without partial bytes from endpoint 1"
        );

        let recorded = events.lock().unwrap();
        let zero_starts: Vec<usize> = recorded
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                UpdateStageEvent::Downloading {
                    done: 0,
                    total: None,
                    ..
                } => Some(i),
                _ => None,
            })
            .collect();
        assert_eq!(
            zero_starts.len(),
            2,
            "expected Downloading(endpoint1) then fresh Downloading(endpoint2), got: {recorded:?}"
        );

        let ep1_slice = &recorded[zero_starts[0]..zero_starts[1]];
        assert!(
            ep1_slice.iter().any(|e| matches!(
                e,
                UpdateStageEvent::Downloading {
                    done,
                    total: Some(t),
                    ..
                } if *done > 0 && *done <= ONE_MIB as u64 && *t == TWO_MIB as u64
            )),
            "endpoint 1 must emit progress before stalling: {ep1_slice:?}"
        );

        let ep2_slice = &recorded[zero_starts[1]..];
        assert!(
            ep2_slice.iter().any(|e| matches!(
                e,
                UpdateStageEvent::Downloading {
                    done,
                    total: Some(t),
                    ..
                } if *done == TWO_MIB as u64 && *t == TWO_MIB as u64
            )),
            "endpoint 2 must emit progress reaching full size: {ep2_slice:?}"
        );
        assert_eq!(
            recorded.last(),
            Some(&UpdateStageEvent::Ready {
                version: "2.40.1".to_owned()
            }),
            "final emitted event must be Ready: {recorded:?}"
        );
    }

    #[tokio::test]
    async fn stalled_download_logs_warn_naming_endpoint() {
        use tracing::instrument::WithSubscriber as _;
        use tracing_subscriber::layer::SubscriberExt as _;

        #[derive(Clone, Default)]
        struct CaptureLayer {
            events: Arc<Mutex<Vec<(tracing::Level, String)>>>,
        }

        struct FieldRecorder(String);

        impl tracing::field::Visit for FieldRecorder {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if !self.0.is_empty() {
                    self.0.push(' ');
                }
                self.0.push_str(&format!("{}={:?}", field.name(), value));
            }

            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if !self.0.is_empty() {
                    self.0.push(' ');
                }
                self.0.push_str(&format!("{}={}", field.name(), value));
            }
        }

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _ctx: tracing_subscriber::layer::Context<'_, S>,
            ) {
                let mut rec = FieldRecorder(String::new());
                event.record(&mut rec);
                self.events
                    .lock()
                    .unwrap()
                    .push((*event.metadata().level(), rec.0));
            }
        }

        const ONE_MIB: usize = 1024 * 1024;
        const TWO_MIB: usize = 2 * ONE_MIB;

        let (addr1, srv1) = spawn_fake_update_server("2.40.1", TWO_MIB, ONE_MIB, 0xAA, true).await;
        let stalled_url = format!("http://{addr1}/artifact.bin");
        let candidate = TestCandidate {
            version: "2.40.1".to_owned(),
            download_url: stalled_url.parse().unwrap(),
        };

        let capture = CaptureLayer::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        let downloader = HttpTestDownloader::new();

        let noop_sink: StageSink = Arc::new(|_| {});
        let res =
            download_with_watchdog(&downloader, &candidate, Duration::from_secs(1), &noop_sink)
                .with_subscriber(subscriber)
                .await;

        srv1.abort();

        let err = res.expect_err("stalled download must error");
        assert!(err.to_string().contains("stalled"), "{err}");

        let logged = capture.events.lock().unwrap();
        assert!(
            logged.iter().any(|(level, text)| {
                *level == tracing::Level::WARN
                    && text.contains(&stalled_url)
                    && text.contains("stalled")
            }),
            "expected WARN event naming stalled endpoint {stalled_url}, captured: {logged:?}"
        );
    }

    #[tokio::test]
    async fn desktop_update_host_reaches_same_install_function_as_button() {
        struct MockHostBackend {
            staged: Arc<Mutex<Option<String>>>,
            restart: Arc<AtomicBool>,
            quit_calls: Arc<AtomicU64>,
            check_result: Arc<Mutex<Result<Option<String>, String>>>,
        }

        impl UpdateHostBackend for MockHostBackend {
            fn check(
                &self,
                on_phase: PhaseObserver,
            ) -> BoxFuture<'_, anyhow::Result<Option<String>>> {
                let staged = Arc::clone(&self.staged);
                let check_result = Arc::clone(&self.check_result);
                Box::pin(async move {
                    on_phase("checking", None);
                    let res = check_result.lock().unwrap().clone();
                    match res {
                        Ok(Some(ver)) => {
                            on_phase("downloading", Some(&ver));
                            on_phase("verifying", Some(&ver));
                            *staged.lock().unwrap() = Some(ver.clone());
                            on_phase("installing", Some(&ver));
                            Ok(Some(ver))
                        }
                        Ok(None) => Ok(None),
                        Err(msg) => anyhow::bail!("{msg}"),
                    }
                })
            }

            fn install(&self) -> Result<(), String> {
                let quit_calls = Arc::clone(&self.quit_calls);
                trigger_install_and_restart(&self.staged, &self.restart, move || {
                    quit_calls.fetch_add(1, SeqCst);
                })
            }
        }

        let dir = scratch("desktop-host");
        std::fs::create_dir_all(&dir).unwrap();
        let staged = Arc::new(Mutex::new(None::<String>));
        let restart = Arc::new(AtomicBool::new(false));
        let quit_calls = Arc::new(AtomicU64::new(0));
        let check_result = Arc::new(Mutex::new(Ok(Some("2.46.0".to_owned()))));

        let backend: Arc<dyn UpdateHostBackend> = Arc::new(MockHostBackend {
            staged: Arc::clone(&staged),
            restart: Arc::clone(&restart),
            quit_calls: Arc::clone(&quit_calls),
            check_result: Arc::clone(&check_result),
        });
        let host = DesktopUpdateHost::bind(dir.clone(), backend).await.unwrap();

        // Discovery record is written with our pid, port, and token.
        let rec: DesktopUpdateRecord =
            serde_json::from_slice(&std::fs::read(dir.join(DESKTOP_UPDATE_FILE)).unwrap()).unwrap();
        assert_eq!(rec.pid, std::process::id());
        assert_eq!(rec.port, host.port);
        assert_eq!(rec.token, host.token);

        let client = reqwest::Client::new();
        let base = format!("http://127.0.0.1:{}", host.port);

        // 1. Missing or wrong token is rejected with 401 and does not run install.
        let unauth = client
            .post(format!("{base}/update/install"))
            .header("Authorization", "Bearer wrong-token")
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(quit_calls.load(SeqCst), 0);

        // 2. Calling install before anything is staged fails cleanly with the exact
        // same error as the desktop button (`no update downloaded`).
        let no_staged = client
            .post(format!("{base}/update/install"))
            .header("Authorization", format!("Bearer {}", host.token))
            .send()
            .await
            .unwrap();
        assert_eq!(no_staged.status(), reqwest::StatusCode::CONFLICT);
        let err_body: serde_json::Value = no_staged.json().await.unwrap();
        assert_eq!(err_body["error"], "no update downloaded");
        assert!(!restart.load(SeqCst));
        assert_eq!(quit_calls.load(SeqCst), 0);

        // 3. Calling `/update/check` streams checking -> downloading -> verifying -> ready
        // and stages the update in `Pending`.
        let check_resp = client
            .post(format!("{base}/update/check"))
            .header("Authorization", format!("Bearer {}", host.token))
            .send()
            .await
            .unwrap();
        assert_eq!(check_resp.status(), reqwest::StatusCode::OK);
        let body = check_resp.text().await.unwrap();
        let lines: Vec<serde_json::Value> = body
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines,
            vec![
                serde_json::json!({ "phase": "checking" }),
                serde_json::json!({ "phase": "downloading", "version": "2.46.0" }),
                serde_json::json!({ "phase": "verifying", "version": "2.46.0" }),
                serde_json::json!({ "phase": "installing", "version": "2.46.0" }),
                serde_json::json!({ "outcome": "ready", "version": "2.46.0" }),
            ]
        );
        assert_eq!(staged.lock().unwrap().as_deref(), Some("2.46.0"));

        // 4. Calling `/update/install` runs the exact same `trigger_install_and_restart`
        // function that the desktop Settings button invokes.
        let install_resp = client
            .post(format!("{base}/update/install"))
            .header("Authorization", format!("Bearer {}", host.token))
            .send()
            .await
            .unwrap();
        assert_eq!(install_resp.status(), reqwest::StatusCode::OK);
        assert!(restart.load(SeqCst));
        assert_eq!(quit_calls.load(SeqCst), 1);

        // 5. Up-to-date and error outcomes stream cleanly on `/update/check`.
        *check_result.lock().unwrap() = Ok(None);
        let up_to_date = client
            .post(format!("{base}/update/check"))
            .header("Authorization", format!("Bearer {}", host.token))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let utd_lines: Vec<serde_json::Value> = up_to_date
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            utd_lines,
            vec![
                serde_json::json!({ "phase": "checking" }),
                serde_json::json!({ "outcome": "up_to_date" }),
            ]
        );

        *check_result.lock().unwrap() = Err("signature check failed".to_owned());
        let failed = client
            .post(format!("{base}/update/check"))
            .header("Authorization", format!("Bearer {}", host.token))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let fail_lines: Vec<serde_json::Value> = failed
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            fail_lines,
            vec![
                serde_json::json!({ "phase": "checking" }),
                serde_json::json!({ "outcome": "error", "message": "signature check failed" }),
            ]
        );

        // 6. Shutdown removes `desktop-update.json` when owned by our PID.
        host.shutdown();
        assert!(!dir.join(DESKTOP_UPDATE_FILE).exists());

        // Foreign PID's discovery file is preserved on `remove_record_if_pid`.
        let foreign = dir.join(DESKTOP_UPDATE_FILE);
        std::fs::write(
            &foreign,
            serde_json::json!({ "pid": 999_999, "port": 1234, "token": "other" }).to_string(),
        )
        .unwrap();
        remove_record_if_pid(&foreign, std::process::id());
        assert!(foreign.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
