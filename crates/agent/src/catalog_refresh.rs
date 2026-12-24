//! Live `models.dev` HTTP fetcher, single-flight coordinator, periodic refresh task,
//! and atomic-rename-safe disk watcher (design 255).
//!
//! **FROZEN CONTRACT (L2 owns implementation of `todo!()` bodies and unit tests).**

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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
    last_self_write: parking_lot::Mutex<Option<Instant>>,
}

impl CatalogRefreshCoordinator {
    /// Create a coordinator scoped to `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            refresh_lock: tokio::sync::Mutex::new(()),
            refreshing: AtomicBool::new(false),
            last_self_write: parking_lot::Mutex::new(None),
        }
    }

    /// Data directory containing `models.dev.json`, `models.dev.meta.json`, and `models.json`.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// House User-Agent string sent to `models.dev` (design 255 D5).
    pub fn user_agent() -> String {
        format!(
            "theuth/{} (+https://github.com/skymoore/theuth)",
            platform::version::get()
        )
    }

    /// Whether a `models.dev` HTTP fetch is currently in flight.
    pub fn is_refreshing(&self) -> bool {
        self.refreshing.load(Ordering::Acquire)
    }

    /// Record that theuth just wrote `models.dev.json` or `models.json` so the file watcher
    /// does not fire a redundant reload.
    pub fn mark_self_write(&self) {
        *self.last_self_write.lock() = Some(Instant::now());
    }

    /// Whether [`Self::mark_self_write`] was called within `window`.
    pub fn is_recent_self_write(&self, window: Duration) -> bool {
        self.last_self_write
            .lock()
            .is_some_and(|t| t.elapsed() < window)
    }

    /// Build a [`ModelCatalogStatus`] snapshot from disk metadata, `catalog`, and `cfg`.
    /// Read-only; never performs network I/O.
    pub fn status(&self, catalog: &Catalog, cfg: &ModelCatalogConfig) -> ModelCatalogStatus {
        todo!("L2: implement CatalogRefreshCoordinator::status")
    }

    /// Fetch `url` with a conditional GET (`If-None-Match` when ETag exists AND `models.dev.json`
    /// is present on disk), validate/trim via [`models::catalog_live::trim_models_dev`], persist
    /// `models.dev.json` + `models.dev.meta.json` atomically, and return the outcome.
    ///
    /// On any error (offline, timeout, HTTP non-2xx, oversized body, malformed/empty JSON):
    /// - never modifies or deletes `<data_dir>/models.dev.json`;
    /// - records `last_attempt_at_ms`, `last_error`, and `last_error_at_ms` in `models.dev.meta.json`;
    /// - returns `Err(message)` using the frozen error string formats in design 255 §5.4.
    pub async fn fetch_and_persist(&self, url: &str) -> Result<CatalogFetchOutcome, String> {
        todo!("L2: implement CatalogRefreshCoordinator::fetch_and_persist")
    }

    /// Persist `last_changed_at_ms` and `last_diff` into `<data_dir>/models.dev.meta.json`
    /// after `Agents` finishes reloading and computing the diff.
    pub fn record_diff(&self, changed_at_ms: u64, diff: Vec<ProviderCatalogDiff>) {
        todo!("L2: implement CatalogRefreshCoordinator::record_diff")
    }

    /// Spawn the periodic background refresh loop (design 255 D7).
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
        todo!("L2: implement CatalogRefreshCoordinator::spawn_periodic_refresh")
    }

    /// Spawn the atomic-rename-safe stat watcher over `<data_dir>/models.dev.json` and
    /// `<data_dir>/models.json` (design 255 D6).
    ///
    /// Polls every [`FILE_WATCH_POLL`]. When either file's `(exists, len, modified)` fingerprint
    /// changes (and is not suppressed by [`Self::is_recent_self_write`]), waits
    /// [`FILE_WATCH_DEBOUNCE`] for writes to settle and tells `agents`
    /// [`crate::ReloadCatalogFromDisk`]. Exits cleanly on `shutdown`.
    pub fn spawn_file_watcher(
        agents: ActorRef<Agents>,
        coordinator: Arc<Self>,
        data_dir: PathBuf,
        shutdown: CancellationToken,
    ) {
        todo!("L2: implement CatalogRefreshCoordinator::spawn_file_watcher")
    }
}
