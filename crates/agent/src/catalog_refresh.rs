//! Live `models.dev` HTTP fetcher, single-flight coordinator, periodic refresh task,
//! and atomic-rename-safe disk watcher (design 256).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kameo::actor::ActorRef;
use models::Catalog;
use models::catalog_live::ProviderCatalogDiff;
use tokio_util::sync::CancellationToken;

use crate::{Agents, ModelCatalogConfig, ModelCatalogStatus};

/// Delay after boot before the first automatic freshness check (keeps cold launch under 1s, 254).
pub const INITIAL_REFRESH_DELAY: Duration = Duration::from_secs(15);

/// How often the periodic loop wakes to compare wall-clock elapsed time since `fetched_at_ms`
/// against `refresh_interval_hours` (handles laptop sleep/wake cleanly).
pub const PERIODIC_CHECK_EVERY: Duration = Duration::from_secs(3600);

/// Polling interval for `<data_dir>/models.dev.json` and `<data_dir>/models.json` changes.
pub const FILE_WATCH_POLL: Duration = Duration::from_secs(2);

/// Settle debounce after observing a file fingerprint change before triggering reload.
pub const FILE_WATCH_DEBOUNCE: Duration = Duration::from_millis(250);

/// TCP/TLS connect timeout for `models.dev` fetches.
pub const FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Total request timeout for `models.dev` fetches.
pub const FETCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Result of one successful conditional GET against `models.dev`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogFetchOutcome {
    /// Upstream returned `200 OK`, parsed cleanly, and `<data_dir>/models.dev.json` was updated.
    Updated {
        /// New HTTP `ETag` header, if sent by upstream.
        etag: Option<String>,
        /// Fetch completion timestamp (Unix ms).
        fetched_at_ms: u64,
    },
    /// Upstream returned `304 Not Modified`; `<data_dir>/models.dev.json` was left untouched.
    NotModified {
        /// Effective `ETag` (updated if upstream returned one, else the previous ETag).
        etag: Option<String>,
        /// Confirmation timestamp (Unix ms).
        fetched_at_ms: u64,
    },
}

/// Shared coordinator for live `models.dev` refreshes and file-watcher self-write suppression.
///
/// Held as `Arc<CatalogRefreshCoordinator>` on [`Agents`] so manual RPC refreshes and periodic
/// refreshes run off the actor mailbox while staying strictly serialized (single-flight).
pub struct CatalogRefreshCoordinator {
    data_dir: PathBuf,
    refresh_lock: tokio::sync::Mutex<()>,
    refreshing: AtomicBool,
    self_written_fetched: parking_lot::Mutex<Option<FileFingerprint>>,
    self_written_user: parking_lot::Mutex<Option<FileFingerprint>>,
}

impl CatalogRefreshCoordinator {
    /// Create a coordinator scoped to `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            refresh_lock: tokio::sync::Mutex::new(()),
            refreshing: AtomicBool::new(false),
            self_written_fetched: parking_lot::Mutex::new(None),
            self_written_user: parking_lot::Mutex::new(None),
        }
    }

    /// Data directory containing `models.dev.json`, `models.dev.meta.json`, and `models.json`.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// House User-Agent string sent to `models.dev` (design 256 D5).
    pub fn user_agent() -> String {
        format!(
            "theuth/{} (+https://github.com/BaseDatum/Theuth)",
            platform::version::get()
        )
    }

    /// Whether a `models.dev` HTTP fetch is currently in flight.
    pub fn is_refreshing(&self) -> bool {
        self.refreshing.load(Ordering::Acquire)
    }

    /// Record the current on-disk fingerprint of `<data_dir>/models.dev.json` after theuth writes
    /// it so the file watcher skips that exact write without suppressing later external edits.
    pub fn mark_self_write_fetched(&self) {
        let fp = fingerprint(&models::catalog_live::fetched_path(&self.data_dir));
        *self.self_written_fetched.lock() = Some(fp);
    }

    /// Record the current on-disk fingerprint of `<data_dir>/models.json` after theuth writes
    /// it so the file watcher skips that exact write without suppressing later external edits.
    pub fn mark_self_write_user(&self) {
        let fp = fingerprint(&self.data_dir.join("models.json"));
        *self.self_written_user.lock() = Some(fp);
    }

    /// Record the current on-disk fingerprints of both `models.dev.json` and `models.json`.
    pub fn mark_self_write(&self) {
        self.mark_self_write_fetched();
        self.mark_self_write_user();
    }

    fn is_self_written_fetched(&self, fp: FileFingerprint) -> bool {
        *self.self_written_fetched.lock() == Some(fp)
    }

    fn is_self_written_user(&self, fp: FileFingerprint) -> bool {
        *self.self_written_user.lock() == Some(fp)
    }

    /// Build a [`ModelCatalogStatus`] snapshot from disk metadata, `catalog`, and `cfg`.
    /// Read-only; never performs network I/O.
    pub fn status(&self, catalog: &Catalog, cfg: &ModelCatalogConfig) -> ModelCatalogStatus {
        let meta = models::catalog_live::read_meta(&self.data_dir);
        let source = models::catalog_live::active_source(&self.data_dir);
        let (provider_count, model_count) = catalog.counts();
        ModelCatalogStatus {
            source,
            fetched_at_ms: meta.fetched_at_ms,
            last_attempt_at_ms: meta.last_attempt_at_ms,
            last_error: meta.last_error,
            last_error_at_ms: meta.last_error_at_ms,
            etag: meta.etag,
            provider_count,
            model_count,
            auto_refresh: cfg.auto_refresh && cfg.refresh_interval_hours > 0,
            refresh_interval_hours: cfg.refresh_interval_hours,
            refreshing: self.is_refreshing(),
            last_changed_at_ms: meta.last_changed_at_ms,
            last_diff: meta.last_diff,
        }
    }

    /// Fetch `url` with a conditional GET (`If-None-Match` when ETag exists AND `models.dev.json`
    /// is present on disk), validate/trim via [`models::catalog_live::trim_models_dev`], persist
    /// `models.dev.json` + `models.dev.meta.json` atomically, and return the outcome.
    ///
    /// On any error (offline, timeout, HTTP non-2xx, oversized body, malformed/empty JSON):
    /// - never modifies or deletes `<data_dir>/models.dev.json`;
    /// - records `last_attempt_at_ms`, `last_error`, and `last_error_at_ms` in `models.dev.meta.json`;
    /// - returns `Err(message)` using the frozen error string formats in design 256 §5.4.
    pub async fn fetch_and_persist(&self, url: &str) -> Result<CatalogFetchOutcome, String> {
        let _guard = self.refresh_lock.lock().await;
        let _refreshing = RefreshingGuard::new(&self.refreshing);

        let mut meta = models::catalog_live::read_meta(&self.data_dir);
        meta.last_attempt_at_ms = Some(now_ms());

        let record_err = |meta: &mut models::catalog_live::CatalogMeta,
                          err: String|
         -> Result<CatalogFetchOutcome, String> {
            meta.last_error = Some(err.clone());
            meta.last_error_at_ms = Some(now_ms());
            if let Err(write_err) = models::catalog_live::write_meta(&self.data_dir, meta) {
                tracing::warn!(error = %write_err, "failed to persist models.dev error metadata");
            }
            Err(err)
        };

        let client = match reqwest::Client::builder()
            .user_agent(Self::user_agent())
            .connect_timeout(FETCH_CONNECT_TIMEOUT)
            .timeout(FETCH_REQUEST_TIMEOUT)
            .build()
        {
            Ok(c) => c,
            Err(e) => return record_err(&mut meta, format!("models.dev HTTP client: {e}")),
        };

        let mut req = client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json");
        let has_cached_file = models::catalog_live::fetched_path(&self.data_dir).is_file();
        if has_cached_file {
            if let Some(etag) = meta.etag.as_deref() {
                req = req.header(reqwest::header::IF_NONE_MATCH, etag);
            }
            if let Some(last_modified) = meta.last_modified.as_deref() {
                req = req.header(reqwest::header::IF_MODIFIED_SINCE, last_modified);
            }
        }

        let mut resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = if e.is_timeout() {
                    timeout_error()
                } else {
                    format!("models.dev fetch failed: {e}")
                };
                return record_err(&mut meta, msg);
            }
        };

        let status = resp.status();
        let new_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let new_last_modified = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        if status == reqwest::StatusCode::NOT_MODIFIED {
            let done_ms = now_ms();
            meta.fetched_at_ms = Some(done_ms);
            if let Some(etag) = new_etag {
                meta.etag = Some(etag);
            }
            if let Some(last_modified) = new_last_modified {
                meta.last_modified = Some(last_modified);
            }
            meta.last_error = None;
            meta.last_error_at_ms = None;
            models::catalog_live::write_meta(&self.data_dir, &meta)?;
            return Ok(CatalogFetchOutcome::NotModified {
                etag: meta.etag,
                fetched_at_ms: done_ms,
            });
        }

        if !status.is_success() {
            let msg = format!(
                "HTTP {} {}",
                status.as_u16(),
                status.canonical_reason().unwrap_or("error")
            );
            return record_err(&mut meta, msg);
        }

        if resp
            .content_length()
            .is_some_and(|n| n > models::catalog_live::MAX_CATALOG_BYTES as u64)
        {
            return record_err(&mut meta, oversized_error());
        }

        let initial_cap = resp
            .content_length()
            .and_then(|n| usize::try_from(n).ok())
            .map_or(0, |n| n.min(models::catalog_live::MAX_CATALOG_BYTES));
        let mut buf = Vec::with_capacity(initial_cap);
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len().saturating_add(chunk.len())
                        > models::catalog_live::MAX_CATALOG_BYTES
                    {
                        return record_err(&mut meta, oversized_error());
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    let msg = if e.is_timeout() {
                        timeout_error()
                    } else {
                        format!("models.dev fetch failed: {e}")
                    };
                    return record_err(&mut meta, msg);
                }
            }
        }

        let body = match String::from_utf8(buf) {
            Ok(s) => s,
            Err(e) => return record_err(&mut meta, format!("models.dev invalid UTF-8: {e}")),
        };

        let providers = match models::catalog_live::trim_models_dev(&body) {
            Ok(p) => p,
            Err(e) => return record_err(&mut meta, e),
        };
        if let Err(e) = models::catalog_live::validate_fetched_catalog(&providers) {
            return record_err(&mut meta, e);
        }

        let write_res = models::catalog_live::write_fetched_catalog(&self.data_dir, &providers);
        if write_res.is_ok() {
            self.mark_self_write_fetched();
        }
        if let Err(e) = write_res {
            return record_err(&mut meta, e);
        }

        let done_ms = now_ms();
        meta.fetched_at_ms = Some(done_ms);
        meta.etag = new_etag.clone();
        meta.last_modified = new_last_modified;
        meta.last_error = None;
        meta.last_error_at_ms = None;
        models::catalog_live::write_meta(&self.data_dir, &meta)?;

        Ok(CatalogFetchOutcome::Updated {
            etag: new_etag,
            fetched_at_ms: done_ms,
        })
    }

    /// Persist `last_changed_at_ms` and `last_diff` into `<data_dir>/models.dev.meta.json`
    /// after `Agents` finishes reloading and computing the diff.
    pub fn record_diff(&self, changed_at_ms: u64, diff: Vec<ProviderCatalogDiff>) {
        let mut meta = models::catalog_live::read_meta(&self.data_dir);
        meta.last_changed_at_ms = Some(changed_at_ms);
        meta.last_diff = diff;
        if let Err(e) = models::catalog_live::write_meta(&self.data_dir, &meta) {
            tracing::warn!(error = %e, "failed to persist models.dev catalog diff");
        }
    }

    /// Spawn the periodic background refresh loop (design 256 D7).
    ///
    /// Waits [`INITIAL_REFRESH_DELAY`], then checks every [`PERIODIC_CHECK_EVERY`] whether
    /// `cfg.effective_interval()` has elapsed since `meta.fetched_at_ms` (or never fetched).
    /// When due, runs [`Self::fetch_and_persist`] and sends [`crate::ApplyPeriodicCatalogRefresh`]
    /// to `agents` on `Updated`. Exits cleanly on `shutdown`.
    pub fn spawn_periodic_refresh(
        agents: ActorRef<Agents>,
        coordinator: Arc<Self>,
        cfg: ModelCatalogConfig,
        shutdown: CancellationToken,
    ) {
        let Some(interval) = cfg.effective_interval() else {
            return;
        };
        let url = cfg.effective_url().to_owned();
        let check_every = interval.min(PERIODIC_CHECK_EVERY);
        tokio::spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(INITIAL_REFRESH_DELAY) => {}
            }
            loop {
                if is_refresh_due(coordinator.data_dir(), interval, now_ms()) {
                    match coordinator.fetch_and_persist(&url).await {
                        Ok(outcome) => {
                            tracing::info!(
                                ?outcome,
                                "periodic models.dev catalog refresh finished"
                            );
                            if shutdown.is_cancelled() {
                                return;
                            }
                            if matches!(outcome, CatalogFetchOutcome::Updated { .. })
                                && agents
                                    .tell(crate::ApplyPeriodicCatalogRefresh { outcome })
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "periodic models.dev catalog refresh failed; keeping last good catalog"
                            );
                        }
                    }
                }
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(check_every) => {}
                }
            }
        });
    }

    /// Spawn the atomic-rename-safe stat watcher over `<data_dir>/models.dev.json` and
    /// `<data_dir>/models.json` (design 256 D6).
    ///
    /// Polls every [`FILE_WATCH_POLL`]. When either file's fingerprint changes (and does not match
    /// the fingerprint recorded for a self-write), waits [`FILE_WATCH_DEBOUNCE`] for writes to
    /// settle and tells `agents` [`crate::ReloadCatalogFromDisk`]. Exits cleanly on `shutdown`.
    pub fn spawn_file_watcher(
        agents: ActorRef<Agents>,
        coordinator: Arc<Self>,
        data_dir: PathBuf,
        shutdown: CancellationToken,
    ) {
        let fetched_path = models::catalog_live::fetched_path(&data_dir);
        let user_path = data_dir.join("models.json");
        let mut last_fetched = fingerprint(&fetched_path);
        let mut last_user = fingerprint(&user_path);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(FILE_WATCH_POLL) => {}
                }
                let cur_fetched = fingerprint(&fetched_path);
                let cur_user = fingerprint(&user_path);
                if (cur_fetched, cur_user) == (last_fetched, last_user) {
                    continue;
                }
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(FILE_WATCH_DEBOUNCE) => {}
                }
                let cur_fetched = fingerprint(&fetched_path);
                let cur_user = fingerprint(&user_path);
                let fetched_external = cur_fetched != last_fetched
                    && !coordinator.is_self_written_fetched(cur_fetched);
                let user_external =
                    cur_user != last_user && !coordinator.is_self_written_user(cur_user);
                last_fetched = cur_fetched;
                last_user = cur_user;
                if !fetched_external && !user_external {
                    continue;
                }
                if agents.tell(crate::ReloadCatalogFromDisk).await.is_err() {
                    return;
                }
            }
        });
    }
}

/// RAII guard that guarantees `refreshing` resets to `false` on every return path or panic.
struct RefreshingGuard<'a>(&'a AtomicBool);

impl<'a> RefreshingGuard<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for RefreshingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn timeout_error() -> String {
    format!(
        "models.dev request timed out after {}s",
        FETCH_REQUEST_TIMEOUT.as_secs()
    )
}

fn oversized_error() -> String {
    format!(
        "models.dev response exceeds {} MiB limit",
        models::catalog_live::MAX_CATALOG_BYTES / (1024 * 1024)
    )
}

/// Whether a periodic `models.dev` refresh is due at `now_ms` for `data_dir` and `interval`.
pub(crate) fn is_refresh_due(data_dir: &std::path::Path, interval: Duration, now_ms: u64) -> bool {
    if !models::catalog_live::fetched_path(data_dir).is_file() {
        return true;
    }
    let meta = models::catalog_live::read_meta(data_dir);
    let Some(fetched_at_ms) = meta.fetched_at_ms else {
        return true;
    };
    let interval_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
    now_ms.saturating_sub(fetched_at_ms) >= interval_ms
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileFingerprint {
    exists: bool,
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

fn fingerprint(path: &std::path::Path) -> FileFingerprint {
    match std::fs::metadata(path) {
        Ok(m) => {
            #[cfg(unix)]
            let ino = {
                use std::os::unix::fs::MetadataExt;
                m.ino()
            };
            FileFingerprint {
                exists: true,
                len: m.len(),
                modified: m.modified().ok(),
                #[cfg(unix)]
                ino,
            }
        }
        Err(_) => FileFingerprint {
            exists: false,
            len: 0,
            modified: None,
            #[cfg(unix)]
            ino: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use models::catalog_live::{CatalogMeta, CatalogSource};
    use wiremock::matchers::{header, header_exists, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;

    fn undersized_models_dev_json() -> String {
        serde_json::json!({
            "anthropic": {
                "id": "anthropic",
                "name": "Anthropic",
                "npm": "@ai-sdk/anthropic",
                "env": ["ANTHROPIC_API_KEY"],
                "models": {
                    "claude-opus-5-6": {
                        "id": "claude-opus-5-6",
                        "name": "Claude Opus 5.6",
                        "limit": { "context": 200_000, "output": 32_000 },
                        "cost": { "input": 15.0, "output": 75.0 },
                        "reasoning": true,
                        "tool_call": true,
                        "modalities": { "input": ["text", "image"] }
                    }
                }
            },
            "non-routable-upstream": {
                "id": "non-routable-upstream",
                "name": "Non-Routable Upstream",
                "models": {
                    "ignored-model": {
                        "id": "ignored-model",
                        "name": "Ignored Model",
                        "limit": { "context": 8_192, "output": 4_096 }
                    }
                }
            }
        })
        .to_string()
    }

    fn sample_models_dev_json() -> String {
        full_sample_models_dev_json()
    }

    #[tokio::test]
    async fn fetch_200_persists_trimmed_catalog_etag_and_sends_user_agent() {
        let dir = crate::test_dir("modelcat-200");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(header("accept", "application/json"))
            .and(header_exists("user-agent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"v1\"")
                    .set_body_string(sample_models_dev_json()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let outcome = coord
            .fetch_and_persist(&format!("{}/api.json", server.uri()))
            .await
            .expect("200 fetch succeeds");
        assert!(!coord.is_refreshing());
        match outcome {
            CatalogFetchOutcome::Updated {
                etag,
                fetched_at_ms,
            } => {
                assert_eq!(etag.as_deref(), Some("\"v1\""));
                assert!(fetched_at_ms > 0);
            }
            other => panic!("expected Updated, got {other:?}"),
        }

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        let ua = reqs[0]
            .headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .expect("user-agent header present");
        assert!(ua.starts_with("theuth/"), "unexpected User-Agent: {ua}");
        assert_eq!(ua, CatalogRefreshCoordinator::user_agent());

        assert!(models::catalog_live::fetched_path(dir.path()).is_file());
        let catalog = Catalog::load(dir.path());
        assert!(catalog.get("anthropic/claude-opus-5-6").is_some());
        assert!(catalog.get("non-routable-upstream/ignored-model").is_none());

        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(meta.etag.as_deref(), Some("\"v1\""));
        assert!(meta.fetched_at_ms.is_some());
        assert!(meta.last_attempt_at_ms.is_some());
        assert!(meta.last_error.is_none());
        assert!(meta.last_error_at_ms.is_none());
    }

    #[tokio::test]
    async fn fetch_304_keeps_existing_catalog_and_updates_timestamp() {
        let dir = crate::test_dir("modelcat-304");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());

        let providers = models::catalog_live::trim_models_dev(&sample_models_dev_json()).unwrap();
        models::catalog_live::write_fetched_catalog(dir.path(), &providers).unwrap();
        let before_bytes = std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap();

        let seed_meta = CatalogMeta {
            fetched_at_ms: Some(1_000),
            etag: Some("\"v1\"".to_owned()),
            last_error: Some("previous transient error".to_owned()),
            last_error_at_ms: Some(900),
            ..CatalogMeta::default()
        };
        models::catalog_live::write_meta(dir.path(), &seed_meta).unwrap();

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("if-none-match", "\"v1\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        let outcome = coord
            .fetch_and_persist(&format!("{}/api.json", server.uri()))
            .await
            .expect("304 fetch succeeds");
        assert!(!coord.is_refreshing());
        match outcome {
            CatalogFetchOutcome::NotModified {
                etag,
                fetched_at_ms,
            } => {
                assert_eq!(etag.as_deref(), Some("\"v1\""));
                assert!(fetched_at_ms > 1_000);
            }
            other => panic!("expected NotModified, got {other:?}"),
        }

        let after_bytes = std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap();
        assert_eq!(after_bytes, before_bytes);

        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(meta.etag.as_deref(), Some("\"v1\""));
        assert!(meta.fetched_at_ms.is_some_and(|t| t > 1_000));
        assert!(meta.last_error.is_none());
        assert!(meta.last_error_at_ms.is_none());
    }

    #[tokio::test]
    async fn fetch_omits_etag_when_cached_file_was_deleted() {
        let dir = crate::test_dir("modelcat-no-etag");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());

        let seed_meta = CatalogMeta {
            fetched_at_ms: Some(1_000),
            etag: Some("\"v1\"".to_owned()),
            ..CatalogMeta::default()
        };
        models::catalog_live::write_meta(dir.path(), &seed_meta).unwrap();
        assert!(!models::catalog_live::fetched_path(dir.path()).exists());

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"v2\"")
                    .set_body_string(sample_models_dev_json()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let outcome = coord
            .fetch_and_persist(&format!("{}/api.json", server.uri()))
            .await
            .expect("200 fetch succeeds when cached file is missing");
        assert!(matches!(
            outcome,
            CatalogFetchOutcome::Updated { etag: Some(e), .. } if e == "\"v2\""
        ));
        assert!(models::catalog_live::fetched_path(dir.path()).is_file());

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].headers.get("if-none-match").is_none());
    }

    #[tokio::test]
    async fn fetch_403_and_500_preserve_last_good_catalog_and_record_error() {
        let dir = crate::test_dir("modelcat-http-err");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/ok"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"v1\"")
                    .set_body_string(sample_models_dev_json()),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/403"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/500"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        coord
            .fetch_and_persist(&format!("{}/ok", server.uri()))
            .await
            .expect("initial seed succeeds");
        let before_bytes = std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap();

        let err_403 = coord
            .fetch_and_persist(&format!("{}/403", server.uri()))
            .await
            .unwrap_err();
        assert_eq!(err_403, "HTTP 403 Forbidden");
        assert!(!coord.is_refreshing());
        assert_eq!(
            std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap(),
            before_bytes
        );
        assert!(
            Catalog::load(dir.path())
                .get("anthropic/claude-opus-5-6")
                .is_some()
        );
        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(meta.last_error.as_deref(), Some("HTTP 403 Forbidden"));
        assert!(meta.last_error_at_ms.is_some());
        assert!(meta.fetched_at_ms.is_some());

        let err_500 = coord
            .fetch_and_persist(&format!("{}/500", server.uri()))
            .await
            .unwrap_err();
        assert_eq!(err_500, "HTTP 500 Internal Server Error");
        assert!(!coord.is_refreshing());
        assert_eq!(
            std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap(),
            before_bytes
        );
        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(
            meta.last_error.as_deref(),
            Some("HTTP 500 Internal Server Error")
        );
        assert!(meta.last_error_at_ms.is_some());
    }

    #[tokio::test]
    async fn fetch_malformed_and_empty_json_preserve_last_good_catalog() {
        let dir = crate::test_dir("modelcat-bad-json");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());

        let providers = models::catalog_live::trim_models_dev(&sample_models_dev_json()).unwrap();
        models::catalog_live::write_fetched_catalog(dir.path(), &providers).unwrap();
        let before_bytes = std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap();

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/truncated"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"anthropic":"#))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/empty"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(1)
            .mount(&server)
            .await;

        let err_truncated = coord
            .fetch_and_persist(&format!("{}/truncated", server.uri()))
            .await
            .unwrap_err();
        assert!(!err_truncated.is_empty());
        assert!(!coord.is_refreshing());
        assert_eq!(
            std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap(),
            before_bytes
        );
        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(meta.last_error.as_deref(), Some(err_truncated.as_str()));
        assert!(meta.last_error_at_ms.is_some());

        let err_empty = coord
            .fetch_and_persist(&format!("{}/empty", server.uri()))
            .await
            .unwrap_err();
        assert_eq!(err_empty, "models.dev catalog is empty");
        assert!(!coord.is_refreshing());
        assert_eq!(
            std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap(),
            before_bytes
        );
        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(
            meta.last_error.as_deref(),
            Some("models.dev catalog is empty")
        );
        assert!(meta.last_error_at_ms.is_some());
    }

    #[test]
    fn is_refresh_due_handles_missing_stale_and_fresh() {
        let dir = crate::test_dir("modelcat-due");
        let interval = Duration::from_secs(24 * 3600);
        let now = 1_800_000_000_000u64;

        // Missing models.dev.json -> due.
        assert!(is_refresh_due(dir.path(), interval, now));

        let providers = models::catalog_live::trim_models_dev(&sample_models_dev_json()).unwrap();
        models::catalog_live::write_fetched_catalog(dir.path(), &providers).unwrap();

        // File exists, but fetched_at_ms is None -> due.
        assert!(is_refresh_due(dir.path(), interval, now));

        // 1h old vs 24h interval -> fresh (not due).
        let fresh_meta = CatalogMeta {
            fetched_at_ms: Some(now - 3600 * 1000),
            ..CatalogMeta::default()
        };
        models::catalog_live::write_meta(dir.path(), &fresh_meta).unwrap();
        assert!(!is_refresh_due(dir.path(), interval, now));

        // 25h old vs 24h interval -> stale (due).
        let stale_meta = CatalogMeta {
            fetched_at_ms: Some(now - 25 * 3600 * 1000),
            ..CatalogMeta::default()
        };
        models::catalog_live::write_meta(dir.path(), &stale_meta).unwrap();
        assert!(is_refresh_due(dir.path(), interval, now));

        // Deleted models.dev.json with fresh meta -> due.
        models::catalog_live::write_meta(dir.path(), &fresh_meta).unwrap();
        std::fs::remove_file(models::catalog_live::fetched_path(dir.path())).unwrap();
        assert!(is_refresh_due(dir.path(), interval, now));
    }

    #[tokio::test]
    async fn status_reflects_bundled_vs_fetched_and_error() {
        let dir = crate::test_dir("modelcat-status");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());
        let cfg = ModelCatalogConfig::default();

        let bundled_catalog = Catalog::load(dir.path());
        let st = coord.status(&bundled_catalog, &cfg);
        assert_eq!(st.source, CatalogSource::Bundled);
        assert!(st.fetched_at_ms.is_none());
        assert!(st.last_error.is_none());
        assert!(st.auto_refresh);
        assert_eq!(st.refresh_interval_hours, 24);
        assert!(!st.refreshing);
        assert_eq!(
            (st.provider_count, st.model_count),
            bundled_catalog.counts()
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ok"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"v1\"")
                    .set_body_string(sample_models_dev_json()),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/500"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        coord
            .fetch_and_persist(&format!("{}/ok", server.uri()))
            .await
            .expect("fetch succeeds");
        let fetched_catalog = Catalog::load(dir.path());
        let st = coord.status(&fetched_catalog, &cfg);
        assert_eq!(st.source, CatalogSource::Fetched);
        assert!(st.fetched_at_ms.is_some());
        assert_eq!(st.etag.as_deref(), Some("\"v1\""));
        assert!(st.last_error.is_none());
        assert_eq!(
            (st.provider_count, st.model_count),
            fetched_catalog.counts()
        );

        coord.record_diff(
            1_798_146_000_000,
            vec![ProviderCatalogDiff {
                provider: "anthropic".to_owned(),
                added: vec!["claude-opus-5-6".to_owned()],
                removed: Vec::new(),
            }],
        );
        let st = coord.status(&fetched_catalog, &cfg);
        assert_eq!(st.last_changed_at_ms, Some(1_798_146_000_000));
        assert_eq!(st.last_diff.len(), 1);
        assert_eq!(st.last_diff[0].provider, "anthropic");

        let _ = coord
            .fetch_and_persist(&format!("{}/500", server.uri()))
            .await
            .unwrap_err();
        let st = coord.status(&fetched_catalog, &cfg);
        assert_eq!(st.source, CatalogSource::Fetched);
        assert_eq!(
            st.last_error.as_deref(),
            Some("HTTP 500 Internal Server Error")
        );
        assert!(st.last_error_at_ms.is_some());

        let disabled_cfg = ModelCatalogConfig {
            auto_refresh: true,
            refresh_interval_hours: 0,
            url: None,
        };
        assert!(!coord.status(&fetched_catalog, &disabled_cfg).auto_refresh);
    }

    #[tokio::test]
    async fn fetch_single_flight_serializes_concurrent_calls() {
        let dir = crate::test_dir("modelcat-single-flight");
        let coord = Arc::new(CatalogRefreshCoordinator::new(dir.path().to_path_buf()));
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .respond_with(|req: &Request| {
                if req
                    .headers
                    .get("if-none-match")
                    .and_then(|v| v.to_str().ok())
                    == Some("\"v1\"")
                {
                    ResponseTemplate::new(304).insert_header("etag", "\"v1\"")
                } else {
                    ResponseTemplate::new(200)
                        .insert_header("etag", "\"v1\"")
                        .set_body_string(sample_models_dev_json())
                        .set_delay(Duration::from_millis(80))
                }
            })
            .expect(2)
            .mount(&server)
            .await;

        let url = format!("{}/api.json", server.uri());
        let (r1, r2) = tokio::join!(coord.fetch_and_persist(&url), coord.fetch_and_persist(&url));
        assert!(!coord.is_refreshing());
        assert!(
            matches!(
                (r1, r2),
                (
                    Ok(CatalogFetchOutcome::Updated { .. }),
                    Ok(CatalogFetchOutcome::NotModified { .. })
                ) | (
                    Ok(CatalogFetchOutcome::NotModified { .. }),
                    Ok(CatalogFetchOutcome::Updated { .. })
                )
            ),
            "single-flight must serialize concurrent fetches so the second observes the first's ETag"
        );
    }

    fn full_sample_models_dev_json() -> String {
        let mut root = serde_json::Map::new();
        for (pid, name, npm, env) in [
            (
                "anthropic",
                "Anthropic",
                "@ai-sdk/anthropic",
                "ANTHROPIC_API_KEY",
            ),
            ("openai", "OpenAI", "@ai-sdk/openai", "OPENAI_API_KEY"),
            ("google", "Google", "@ai-sdk/google", "GEMINI_API_KEY"),
            ("xai", "xAI", "@ai-sdk/xai", "XAI_API_KEY"),
            (
                "deepseek",
                "DeepSeek",
                "@ai-sdk/deepseek",
                "DEEPSEEK_API_KEY",
            ),
        ] {
            let mut models = serde_json::Map::new();
            for i in 1..=4 {
                let mid = if pid == "anthropic" && i == 1 {
                    "claude-opus-5-6".to_owned()
                } else {
                    format!("{pid}-model-{i}")
                };
                models.insert(
                    mid.clone(),
                    serde_json::json!({
                        "id": mid,
                        "name": format!("{name} Model {i}"),
                        "limit": { "context": 200_000, "output": 32_000 },
                        "cost": { "input": 5.0, "output": 25.0 },
                        "reasoning": true,
                        "tool_call": true,
                        "modalities": { "input": ["text", "image"] }
                    }),
                );
            }
            root.insert(
                pid.to_owned(),
                serde_json::json!({
                    "id": pid,
                    "name": name,
                    "npm": npm,
                    "env": [env],
                    "models": models
                }),
            );
        }
        root.insert(
            "non-routable-upstream".to_owned(),
            serde_json::json!({
                "id": "non-routable-upstream",
                "name": "Non-Routable Upstream",
                "models": {
                    "ignored-model": {
                        "id": "ignored-model",
                        "name": "Ignored Model",
                        "limit": { "context": 8_192, "output": 4_096 }
                    }
                }
            }),
        );
        serde_json::Value::Object(root).to_string()
    }

    #[tokio::test]
    async fn fetch_undersized_catalog_preserves_last_good_catalog() {
        let dir = crate::test_dir("modelcat-undersized");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());

        let providers =
            models::catalog_live::trim_models_dev(&full_sample_models_dev_json()).unwrap();
        models::catalog_live::write_fetched_catalog(dir.path(), &providers).unwrap();
        let before_bytes = std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap();

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(undersized_models_dev_json()))
            .expect(1)
            .mount(&server)
            .await;

        let err = coord
            .fetch_and_persist(&format!("{}/api.json", server.uri()))
            .await
            .expect_err("1-provider/1-model payload must be rejected before replacing cache");
        assert!(
            err.contains("too small"),
            "expected sane-minimum error message, got: {err}"
        );
        assert_eq!(
            std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap(),
            before_bytes,
            "last good models.dev.json must remain untouched"
        );
        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(meta.last_error.as_deref(), Some(err.as_str()));
        assert!(meta.last_error_at_ms.is_some());
    }

    #[tokio::test]
    async fn fetch_sends_if_modified_since_and_handles_304() {
        let dir = crate::test_dir("modelcat-ims-304");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());
        let last_mod = "Fri, 25 Dec 2026 00:00:00 GMT";

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(move |req: &Request| {
                if req
                    .headers
                    .get("if-modified-since")
                    .and_then(|v| v.to_str().ok())
                    == Some(last_mod)
                {
                    ResponseTemplate::new(304)
                } else {
                    ResponseTemplate::new(200)
                        .insert_header("last-modified", last_mod)
                        .set_body_string(full_sample_models_dev_json())
                }
            })
            .expect(2)
            .mount(&server)
            .await;

        let url = format!("{}/api.json", server.uri());
        let first = coord
            .fetch_and_persist(&url)
            .await
            .expect("first fetch 200");
        assert!(matches!(first, CatalogFetchOutcome::Updated { .. }));
        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(meta.last_modified.as_deref(), Some(last_mod));
        let before_bytes = std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap();

        let second = coord
            .fetch_and_persist(&url)
            .await
            .expect("second fetch 304");
        assert!(
            matches!(second, CatalogFetchOutcome::NotModified { .. }),
            "expected NotModified via If-Modified-Since, got {second:?}"
        );
        assert_eq!(
            std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap(),
            before_bytes
        );
    }

    #[tokio::test]
    async fn fetch_offline_connection_refused_preserves_last_good_catalog_and_records_error() {
        let dir = crate::test_dir("modelcat-offline");
        let coord = CatalogRefreshCoordinator::new(dir.path().to_path_buf());

        let providers =
            models::catalog_live::trim_models_dev(&full_sample_models_dev_json()).unwrap();
        models::catalog_live::write_fetched_catalog(dir.path(), &providers).unwrap();
        let before_bytes = std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let err = coord
            .fetch_and_persist(&format!("http://127.0.0.1:{port}/api.json"))
            .await
            .expect_err("offline/refused port must fail");
        assert!(err.contains("models.dev fetch failed"), "err={err}");
        assert!(!coord.is_refreshing());
        assert_eq!(
            std::fs::read(models::catalog_live::fetched_path(dir.path())).unwrap(),
            before_bytes
        );
        assert!(
            Catalog::load(dir.path())
                .get("anthropic/claude-opus-5-6")
                .is_some(),
            "last good catalog must stay readable after offline failure"
        );
        let meta = models::catalog_live::read_meta(dir.path());
        assert_eq!(meta.last_error.as_deref(), Some(err.as_str()));
        assert!(meta.last_error_at_ms.is_some());
    }
}
