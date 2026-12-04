//! Content-addressed mesh blob transfers over `iroh-blobs`.
//!
//! Each engine runs one persistent [`FsStore`] under `<data_dir>/blobs/` and serves it to paired
//! mesh peers over [`iroh_blobs::ALPN`] (gated by `mesh::net::BlobsGate`, which refuses contacts
//! and strangers). Files under `artifacts/`, `attachments/`, and `spill/` keep their existing
//! path-based naming in transcripts: a peer answers `Req::Locate { path }` by importing the local
//! file on demand in reference mode (`ImportMode::TryReference`, avoiding copies) and caching the
//! path-to-hash mapping, and the fetcher pulls the BLAKE3 hash through [`Downloader`] (trying the
//! preferred peer first and other connected peers as additional providers) before atomically
//! exporting and verifying the bytes at the target path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use futures::StreamExt as _;
use iroh::EndpointId;
use iroh_blobs::api::blobs::{AddPathOptions, BlobStatus, ExportMode, ExportOptions, ImportMode};
use iroh_blobs::api::downloader::{DownloadProgressItem, Downloader};
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::{InlineOptions, Options as FsOptions};
use iroh_blobs::{BlobFormat, BlobsProtocol, Hash, HashAndFormat};
use parking_lot::Mutex;
use replica::PeerId;
use sha2::{Digest as _, Sha256};

/// Directory under `<data_dir>` holding this engine's persistent `iroh-blobs` store.
pub const BLOBS_DIR: &str = "blobs";

/// Prefix for persistent `iroh-blobs` tags created by [`BlobService::import_file`].
const TAG_PREFIX: &str = "theuth:";
/// Interval between automatic `FsStore` garbage collection passes.
const DEFAULT_GC_INTERVAL: Duration = Duration::from_secs(300);

/// Connection-pool dial timeout for `iroh-blobs` transfers (default 1 s is too tight over relays).
const POOL_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long an idle `iroh-blobs` peer connection stays pooled.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Monotonic counter for unique atomic-export staging filenames.
static EXPORT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Process-global blobs service wired once the mesh transport comes up.
static GLOBAL: OnceLock<Arc<BlobService>> = OnceLock::new();

/// Process-global blobs service, if initialized.
pub fn global() -> Option<Arc<BlobService>> {
    GLOBAL.get().cloned()
}

/// Install the process-global blobs service (idempotent; first wins).
pub fn install_global(service: Arc<BlobService>) {
    let _ = GLOBAL.set(service);
}

#[derive(Clone, Debug)]
struct CachedHash {
    hash: Hash,
    size: u64,
    modified: Option<SystemTime>,
    /// Whether `"theuth:<rel_path>"` has been persisted for this path.
    /// Downloads leave this `false` so unrequested blobs remain GC-able.
    tagged: bool,
}

/// Counts of stale entries cleaned up by [`BlobService::prune_stale`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneStats {
    /// Persistent `"theuth:<rel_path>"` tags deleted because their target file is gone.
    pub tags_removed: usize,
    /// In-memory path-to-hash cache entries evicted because their target file or blob is gone.
    pub cache_removed: usize,
}

/// Outcome of [`BlobService::download_to_path`]: distinguishes post-transfer verification
/// failures (tampered content — do not fall back to the same peer) from transport/protocol
/// failures (eligible for mixed-version fallback).
#[derive(Debug)]
pub enum DownloadError {
    /// Transport, ALPN, timeout, or store error; partial data is retained in the store.
    Transfer(anyhow::Error),
    /// Downloaded bytes did not match the expected size or SHA-256 prefix.
    Verification(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transfer(e) => write!(f, "{e:#}"),
            Self::Verification(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for DownloadError {}

type InFlightKey = (PathBuf, u64, Option<SystemTime>);
type ImportResult = Result<(Hash, u64), String>;
type InFlightMap = HashMap<InFlightKey, tokio::sync::watch::Receiver<Option<ImportResult>>>;

struct InFlightGuard {
    in_flight: Arc<Mutex<InFlightMap>>,
    key: Option<InFlightKey>,
}

impl InFlightGuard {
    fn remove_now(&mut self) {
        if let Some(key) = self.key.take() {
            self.in_flight.lock().remove(&key);
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.remove_now();
    }
}

/// Per-engine persistent `iroh-blobs` store, multi-provider downloader, and path-to-hash cache.
pub struct BlobService {
    store: FsStore,
    downloader: Downloader,
    net: Arc<::mesh::net::Net>,
    cache: Arc<Mutex<HashMap<PathBuf, CachedHash>>>,
    in_flight: Arc<Mutex<InFlightMap>>,
    #[cfg(test)]
    import_executions: Arc<AtomicU64>,
}

impl BlobService {
    /// Open (or create) the persistent [`FsStore`] at `dir` with periodic GC enabled and wire a
    /// [`Downloader`] to `net`.
    pub async fn open(dir: &Path, net: Arc<::mesh::net::Net>) -> anyhow::Result<Arc<Self>> {
        Self::open_with_gc(dir, net, Some(DEFAULT_GC_INTERVAL)).await
    }

    /// Open (or create) the persistent [`FsStore`] at `dir` with an explicit GC interval.
    pub(crate) async fn open_with_gc(
        dir: &Path,
        net: Arc<::mesh::net::Net>,
        gc_interval: Option<Duration>,
    ) -> anyhow::Result<Arc<Self>> {
        tokio::fs::create_dir_all(dir).await?;
        let mut opts = FsOptions::new(dir);
        opts.gc = gc_interval.map(|interval| GcConfig {
            interval,
            add_protected: None,
        });
        let store = FsStore::load_with_opts(dir.join("blobs.db"), opts)
            .await
            .map_err(|e| anyhow::anyhow!("load iroh-blobs store at {}: {e}", dir.display()))?;
        let mut pool_opts = iroh_blobs::util::connection_pool::Options::default();
        pool_opts.connect_timeout = POOL_CONNECT_TIMEOUT;
        pool_opts.idle_timeout = POOL_IDLE_TIMEOUT;
        let downloader = Downloader::builder(&store, &net.endpoint)
            .pool_options(pool_opts)
            .build();
        Ok(Arc::new(Self {
            store,
            downloader,
            net,
            cache: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            import_executions: Arc::new(AtomicU64::new(0)),
        }))
    }

    #[cfg(test)]
    pub(crate) fn import_executions(&self) -> u64 {
        self.import_executions.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn cache_len(&self) -> usize {
        self.cache.lock().len()
    }

    /// Protocol handler to register on `mesh::net::Net` via `Net::set_blobs`.
    pub fn protocol(&self) -> BlobsProtocol {
        BlobsProtocol::new(&self.store, None)
    }

    /// Underlying persistent blob store.
    pub fn store(&self) -> &FsStore {
        &self.store
    }

    /// Cleanly flush and close the underlying store.
    pub async fn shutdown(&self) {
        let _ = self.store.shutdown().await;
    }

    /// Import `local_path` (associated with logical mesh path `rel_path`) into the store on
    /// demand using [`ImportMode::TryReference`], reusing the cached `(hash, size)` whenever the
    /// file's size and mtime are unchanged and the store still holds the complete blob.
    ///
    /// Concurrent imports for the same `(path, size, mtime)` share a single in-flight store
    /// import task (which runs off the caller's runtime inside [`FsStore`]'s dedicated runtime)
    /// so duplicate `Req::Locate` calls do not hash the file multiple times and cancelling one
    /// caller does not abort another's wait.
    pub async fn import_file(
        &self,
        rel_path: &str,
        local_path: &Path,
    ) -> anyhow::Result<(Hash, u64)> {
        let abs_path = absolute_canonical(local_path).await?;
        let meta = tokio::fs::metadata(&abs_path).await?;
        anyhow::ensure!(meta.is_file(), "{}: not a regular file", abs_path.display());
        let size = meta.len();
        let modified = meta.modified().ok();

        let cached = self.cache.lock().get(&abs_path).cloned();
        if let Some(hit) = cached
            && hit.size == size
            && hit.modified == modified
            && self.store.blobs().has(hit.hash).await.unwrap_or(false)
        {
            if !hit.tagged {
                let tag_name = format!("{TAG_PREFIX}{rel_path}");
                self.store
                    .tags()
                    .set(tag_name, HashAndFormat::raw(hit.hash))
                    .await
                    .map_err(|e| anyhow::anyhow!("tag {}: {e}", abs_path.display()))?;
                if let Some(entry) = self.cache.lock().get_mut(&abs_path)
                    && entry.hash == hit.hash
                {
                    entry.tagged = true;
                }
            }
            return Ok((hit.hash, hit.size));
        }

        let key: InFlightKey = (abs_path.clone(), size, modified);
        let mut rx = {
            let mut guard = self.in_flight.lock();
            if let Some(existing) = guard.get(&key) {
                existing.clone()
            } else {
                let (tx, rx) = tokio::sync::watch::channel(None);
                guard.insert(key.clone(), rx.clone());
                let store = self.store.clone();
                let cache = self.cache.clone();
                let in_flight = self.in_flight.clone();
                let tag_name = format!("{TAG_PREFIX}{rel_path}");
                let path = abs_path.clone();
                #[cfg(test)]
                let executions = self.import_executions.clone();
                tokio::spawn(async move {
                    let mut remove_guard = InFlightGuard {
                        in_flight,
                        key: Some(key),
                    };
                    #[cfg(test)]
                    executions.fetch_add(1, Ordering::SeqCst);
                    let res = store
                        .blobs()
                        .add_path_with_opts(AddPathOptions {
                            path: path.clone(),
                            format: BlobFormat::Raw,
                            mode: ImportMode::TryReference,
                        })
                        .with_named_tag(tag_name)
                        .await;
                    let outcome = match res {
                        Ok(haf) => {
                            cache.lock().insert(
                                path,
                                CachedHash {
                                    hash: haf.hash,
                                    size,
                                    modified,
                                    tagged: true,
                                },
                            );
                            Ok((haf.hash, size))
                        }
                        Err(e) => Err(format!("import {}: {e}", path.display())),
                    };
                    remove_guard.remove_now();
                    let _ = tx.send(Some(outcome));
                });
                rx
            }
        };

        let waited = rx
            .wait_for(|v| v.is_some())
            .await
            .map_err(|_| anyhow::anyhow!("import {} aborted", abs_path.display()))?;
        match waited.as_ref().expect("wait_for guarantees Some") {
            Ok((hash, sz)) => Ok((*hash, *sz)),
            Err(msg) => Err(anyhow::anyhow!("{msg}")),
        }
    }

    /// Record an already-present local file in the path-to-hash cache so subsequent `Locate`
    /// requests can answer without re-hashing. Leaves `tagged: false` so unrequested downloads
    /// stay eligible for `FsStore` GC until explicitly located by a peer.
    pub fn record_cached(&self, local_path: &Path, hash: Hash, size: u64) {
        let Ok(abs_path) = std::fs::canonicalize(local_path) else {
            return;
        };
        let modified = std::fs::metadata(&abs_path)
            .ok()
            .and_then(|m| m.modified().ok());
        self.cache.lock().insert(
            abs_path,
            CachedHash {
                hash,
                size,
                modified,
                tagged: false,
            },
        );
    }

    /// Drop persistent `"theuth:<rel_path>"` tags and in-memory cache entries whose target file
    /// under `data_dir` no longer exists (or whose blob has been swept), allowing `FsStore` GC
    /// to reclaim orphaned metadata and outboards.
    pub async fn prune_stale(&self, data_dir: &Path) -> anyhow::Result<PruneStats> {
        let mut stats = PruneStats::default();
        let mut stale_tags = Vec::new();
        {
            let mut tags = self
                .store
                .tags()
                .list_prefix(TAG_PREFIX)
                .await
                .map_err(|e| anyhow::anyhow!("list blob tags: {e}"))?;
            while let Some(item) = tags.next().await {
                let info = item.map_err(|e| anyhow::anyhow!("read blob tag: {e}"))?;
                let rel = std::str::from_utf8(info.name.as_ref())
                    .ok()
                    .and_then(|s| s.strip_prefix(TAG_PREFIX))
                    .filter(|r| is_safe_rel_path(r));
                let keep = match rel {
                    Some(r) => tokio::fs::metadata(data_dir.join(r))
                        .await
                        .is_ok_and(|m| m.is_file()),
                    None => false,
                };
                if !keep {
                    stale_tags.push(info.name);
                }
            }
        }
        for tag in stale_tags {
            match self.store.tags().delete(tag).await {
                Ok(n) if n > 0 => stats.tags_removed += 1,
                Ok(_) => {}
                Err(e) => tracing::debug!("delete stale blob tag failed: {e}"),
            }
        }

        let snapshot: Vec<(PathBuf, Hash)> = self
            .cache
            .lock()
            .iter()
            .map(|(path, entry)| (path.clone(), entry.hash))
            .collect();
        let mut stale_cache = Vec::new();
        for (path, hash) in snapshot {
            let exists = tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file());
            let keep = exists && self.store.blobs().has(hash).await.unwrap_or(false);
            if !keep {
                stale_cache.push((path, hash));
            }
        }
        if !stale_cache.is_empty() {
            let mut cache = self.cache.lock();
            for (path, hash) in stale_cache {
                if cache.get(&path).is_some_and(|e| e.hash == hash) {
                    cache.remove(&path);
                    stats.cache_removed += 1;
                }
            }
        }
        Ok(stats)
    }

    /// Download `hash` into the local store from `providers` (in priority order, resuming any
    /// partial data already in the store), verify size and optional SHA-256 hex prefix in-store,
    /// then export to `dest` using [`ExportMode::TryReference`] for non-inlined blobs (avoiding
    /// a second copy on disk) and atomic staging copy for small inline blobs.
    ///
    /// Partial data in the `FsStore` is never deleted on error so the next attempt resumes from
    /// where the interrupted transfer stopped. No persistent tag is created, so unrequested
    /// entries remain eligible for `FsStore` GC without touching `dest`.
    pub async fn download_to_path(
        &self,
        hash: Hash,
        expected_size: u64,
        providers: &[PeerId],
        dest: &Path,
        expect_sha: Option<&str>,
        idle_timeout: Duration,
    ) -> Result<(), DownloadError> {
        let mut endpoint_ids = Vec::with_capacity(providers.len());
        for peer in providers {
            if let Ok(id) = EndpointId::from_str(&peer.0)
                && self.net.is_paired(&id)
                && !self.net.is_dropped(&id)
                && !endpoint_ids.contains(&id)
            {
                endpoint_ids.push(id);
            }
        }
        if endpoint_ids.is_empty() {
            return Err(DownloadError::Transfer(anyhow::anyhow!(
                "no paired blob providers"
            )));
        }

        // Refresh address hints so direct/loopback endpoints are reachable without discovery.
        for &id in &endpoint_ids {
            self.net.refresh_peer_addr(id).await;
        }

        // Pin the hash for the duration of download + verification + export so periodic GC
        // cannot collect partial or complete data mid-flight; dropped automatically on return.
        let _temp_tag = self
            .store
            .tags()
            .temp_tag(hash)
            .await
            .map_err(|e| DownloadError::Transfer(anyhow::anyhow!("pin blob {hash}: {e}")))?;

        // Download into FsStore; iroh-blobs automatically skips chunks already present locally
        // and tries each provider in order until the blob is complete.
        let mut progress = self
            .downloader
            .download(hash, endpoint_ids)
            .stream()
            .await
            .map_err(|e| DownloadError::Transfer(anyhow::anyhow!("start blob download: {e}")))?;

        loop {
            let next = tokio::time::timeout(idle_timeout, progress.next())
                .await
                .map_err(|_| {
                    DownloadError::Transfer(anyhow::anyhow!(
                        "blob download stalled for {} s",
                        idle_timeout.as_secs()
                    ))
                })?;
            match next {
                Some(DownloadProgressItem::Error(e)) => {
                    return Err(DownloadError::Transfer(anyhow::anyhow!(
                        "blob download error: {e}"
                    )));
                }
                Some(DownloadProgressItem::DownloadError) => {
                    return Err(DownloadError::Transfer(anyhow::anyhow!(
                        "blob download failed across all providers"
                    )));
                }
                Some(_) => {}
                None => break,
            }
        }

        // Verify completeness, size, and optional SHA-256 directly from the store before
        // publishing anything at `dest`.
        let actual_size = match self
            .store
            .blobs()
            .status(hash)
            .await
            .map_err(|e| DownloadError::Transfer(anyhow::anyhow!("check blob status: {e}")))?
        {
            BlobStatus::Complete { size } => size,
            _ => {
                return Err(DownloadError::Transfer(anyhow::anyhow!(
                    "blob {hash} incomplete after download"
                )));
            }
        };
        if actual_size != expected_size {
            return Err(DownloadError::Verification(format!(
                "size {actual_size} does not match located size {expected_size}"
            )));
        }
        if let Some(want) = expect_sha {
            let got = sha256_blob(&self.store, hash)
                .await
                .map_err(DownloadError::Transfer)?;
            if !got.starts_with(want) {
                return Err(DownloadError::Verification(format!(
                    "sha256 {got} does not match the name {want}"
                )));
            }
        }

        let abs_dest = absolute_target(dest).map_err(DownloadError::Transfer)?;
        if let Some(parent) = abs_dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| DownloadError::Transfer(e.into()))?;
        }

        // For non-inlined blobs, move the owned `.data` file directly into `abs_dest` and keep
        // it referenced externally (zero-copy on same filesystem, no 2x disk). Fall back to
        // atomic staging copy for small inline blobs or platforms where renaming an open store
        // handle is refused.
        if actual_size > InlineOptions::default().max_data_inlined {
            let moved = self
                .store
                .blobs()
                .export_with_opts(ExportOptions {
                    hash,
                    mode: ExportMode::TryReference,
                    target: abs_dest.clone(),
                })
                .await;
            if let Err(e) = moved {
                tracing::debug!(
                    %hash,
                    error = %e,
                    "TryReference export failed; falling back to atomic staging copy"
                );
                export_atomic_copy(&self.store, hash, &abs_dest).await?;
            }
        } else {
            export_atomic_copy(&self.store, hash, &abs_dest).await?;
        }

        self.record_cached(&abs_dest, hash, expected_size);
        Ok(())
    }
}

async fn export_atomic_copy(
    store: &FsStore,
    hash: Hash,
    abs_dest: &Path,
) -> Result<(), DownloadError> {
    let tmp = staging_path(abs_dest);
    let export_res = store
        .blobs()
        .export_with_opts(ExportOptions {
            hash,
            mode: ExportMode::Copy,
            target: tmp.clone(),
        })
        .await
        .map_err(|e| DownloadError::Transfer(anyhow::anyhow!("export blob {hash}: {e}")));
    if let Err(e) = export_res {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    if let Err(e) = tokio::fs::rename(&tmp, abs_dest).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(DownloadError::Transfer(e.into()));
    }
    Ok(())
}

fn is_safe_rel_path(rel: &str) -> bool {
    use std::path::Component;
    if rel.is_empty() {
        return false;
    }
    let mut has_normal = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            _ => return false,
        }
    }
    has_normal
}

async fn absolute_canonical(path: &Path) -> anyhow::Result<PathBuf> {
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || std::fs::canonicalize(&p))
        .await?
        .map_err(Into::into)
}

fn absolute_target(dest: &Path) -> anyhow::Result<PathBuf> {
    if dest.is_absolute() {
        Ok(dest.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(dest))
    }
}

fn staging_path(abs_dest: &Path) -> PathBuf {
    let name = abs_dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("blob");
    let seq = EXPORT_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{name}.part-{}-{seq}", std::process::id());
    match abs_dest.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

async fn sha256_blob(store: &FsStore, hash: Hash) -> anyhow::Result<String> {
    use tokio::io::AsyncReadExt as _;
    let mut reader = store.blobs().reader(hash);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
