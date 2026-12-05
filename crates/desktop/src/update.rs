//! 39 §3.3: the desktop app checks, downloads and verifies in the background
//! and installs at quit, after the sidecar is stopped. Nothing here opens a
//! window; the webview only receives `update-ready` and `update-check-state`.

use std::cmp::Ordering;
use std::path::Path;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Emitter, Manager, Url, Wry};
use tauri_plugin_updater::{Config, Update, UpdaterBuilder, UpdaterExt};

/// Dev channel manifest URL on self-hosted S3 (mirrors `update::DEV_URL`).
const DEV_URL: &str = "https://s3.rwx.dev/theuth/releases/latest-dev.json";

/// Fallback manifest URLs tried in order on download failure (mirrors `update::DEFAULT_URLS`
/// after GitHub and entries 2–3 of `tauri.conf.json`: Wasabi S3 first, then self-hosted S3).
const FALLBACK_URLS: &[&str] = &[
    "https://s3.us-central-1.wasabisys.com/theuth-releases/latest.json",
    "https://s3.rwx.dev/theuth/releases/latest.json",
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

/// Parse `major.minor.patch` with optional leading `v`, `-prerelease`, and `+build`.
fn parse_semver(raw: &str) -> Option<((u64, u64, u64), Option<&str>)> {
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
    Downloading { version: &'a str },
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
                tracing::debug!("update: {e}");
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

/// One check: serialize → manifest → compare → download (minisign-verified) → park in [`Pending`].
/// `Some(version)` when an update is parked (now or from an earlier check), `None` when current.
async fn check(app: &AppHandle) -> anyhow::Result<Option<String>> {
    let pending = app.state::<Pending>();
    let _check_guard = pending.check_lock.lock().await;
    let _idle = IdleOnDrop { app };
    emit_check_state(app, CheckState::Checking);
    check_locked(app).await
}

async fn check_locked(app: &AppHandle) -> anyhow::Result<Option<String>> {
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
                tracing::debug!("update: dev manifest check failed: {e}");
                (None, false, Some(e))
            }
        };

        let (stable_candidate, stable_ok, stable_err) =
            match builder_for_channel(app, Channel::Dev).build()?.check().await {
                Ok(Some(u)) => (Some(u), true, None),
                Ok(None) => (None, true, None),
                Err(
                    tauri_plugin_updater::Error::TargetNotFound(_)
                    | tauri_plugin_updater::Error::TargetsNotFound(_),
                ) => (None, true, None),
                Err(e) => {
                    tracing::debug!("update: stable manifest check failed: {e}");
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
    let mut update = candidate.expect("keep_staged returns Some when candidate is None");
    verify_install_target(&update.version)?;
    emit_check_state(
        app,
        CheckState::Downloading {
            version: &update.version,
        },
    );
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => bytes,
        Err(primary_err) => {
            if has_override || from_dev {
                return Err(primary_err.into());
            }
            // Start after whichever fallback host already served the failed download,
            // preserving strict order: GitHub -> Wasabi S3 -> self-hosted S3.
            let failed_host = update.download_url.host_str().map(str::to_owned);
            let start_idx = FALLBACK_URLS
                .iter()
                .position(|raw| {
                    raw.parse::<Url>()
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_owned))
                        == failed_host
                })
                .map_or(0, |i| i + 1);
            let remaining = &FALLBACK_URLS[start_idx..];
            if remaining.is_empty() {
                return Err(primary_err.into());
            }

            let mut fallback_errors = vec![format!("{}: {primary_err}", update.download_url)];
            let mut recovered: Option<(Update, Vec<u8>)> = None;

            for &fallback_str in remaining {
                let fallback_url: Url = fallback_str.parse()?;
                tracing::warn!(
                    "update: download of {} failed; falling back to {fallback_str}",
                    update.version
                );
                let fallback_update = match builder_for_channel(app, channel)
                    .endpoints(vec![fallback_url])?
                    .build()?
                    .check()
                    .await
                {
                    Ok(Some(u)) => u,
                    Ok(None) => {
                        fallback_errors.push(format!("{fallback_str}: reported no update"));
                        continue;
                    }
                    Err(e) => {
                        fallback_errors.push(format!("{fallback_str}: check failed: {e}"));
                        continue;
                    }
                };
                if let Some(existing) =
                    keep_staged(held_version(app), Some(&fallback_update.version))
                {
                    return Ok(existing);
                }
                emit_check_state(
                    app,
                    CheckState::Downloading {
                        version: &fallback_update.version,
                    },
                );
                match fallback_update.download(|_, _| {}, || {}).await {
                    Ok(fallback_bytes) => {
                        recovered = Some((fallback_update, fallback_bytes));
                        break;
                    }
                    Err(e) => {
                        fallback_errors.push(format!(
                            "{}: download failed: {e}",
                            fallback_update.download_url
                        ));
                    }
                }
            }

            let Some((fallback_update, fallback_bytes)) = recovered else {
                anyhow::bail!(
                    "all update download endpoints failed: {}",
                    fallback_errors.join("; ")
                );
            };
            update = fallback_update;
            fallback_bytes
        }
    };
    verify_pq_release(&update, &bytes)?;
    let version = update.version.clone();
    tracing::info!("update: {version} verified, installs at quit");
    if let Ok(mut p) = app.state::<Pending>().update.lock() {
        *p = Some((update, bytes));
    }
    app.emit("update-ready", serde_json::json!({ "version": version }))?;
    Ok(Some(version))
}

/// Settings › General › Check for updates: the same check as the loop, on demand.
#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<String>, String> {
    check(&app).await.map_err(|e| format!("{e:#}"))
}

/// Settings › General › Install and restart: the same quit as the menu's (163 D7: overlay titled "Restarting to
/// update", RPC `shutdown`, the quit worker), the bundle swap in `RunEvent::Exit`, then the relaunch.
#[tauri::command]
pub fn install_update(app: AppHandle) -> Result<(), String> {
    let pending = app.state::<Pending>();
    if pending.update.lock().is_ok_and(|p| p.is_none()) {
        return Err("no update downloaded".into());
    }
    pending.restart.store(true, SeqCst);
    crate::quit::request(&app);
    Ok(())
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
        assert!(!should_install_parts(2, "", 2, "", false, true, Channel::Stable));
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
            serde_json::to_value(CheckState::Downloading { version: "2.34.0" }).unwrap(),
            serde_json::json!({ "phase": "downloading", "version": "2.34.0" })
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
        let url = "https://s3.rwx.dev/theuth/releases/2.40.0/theuth_2.40.0_macos-aarch64.app.tar.gz";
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
            verify_pq_release_with(&pubkey_pq, &mismatched_target, "darwin", version, &url, bytes)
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
}
