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
use iroh_blobs::api::blobs::{AddPathOptions, ExportMode, ExportOptions, ImportMode};
use iroh_blobs::api::downloader::{DownloadProgressItem, Downloader};
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::{BlobFormat, BlobsProtocol, Hash};
use parking_lot::Mutex;
use replica::PeerId;
use sha2::{Digest as _, Sha256};

/// Directory under `<data_dir>` holding this engine's persistent `iroh-blobs` store.
pub const BLOBS_DIR: &str = "blobs";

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
    /// Open (or create) the persistent [`FsStore`] at `dir` and wire a [`Downloader`] to `net`.
    pub async fn open(dir: &Path, net: Arc<::mesh::net::Net>) -> anyhow::Result<Arc<Self>> {
        tokio::fs::create_dir_all(dir).await?;
        let store = FsStore::load(dir)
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
                let tag_name = format!("theuth:{rel_path}");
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
    /// requests can answer without re-hashing.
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
            },
        );
    }

    /// Download `hash` into the local store from `providers` (in priority order, resuming any
    /// partial data already in the store), then export atomically to `dest` and verify size and
    /// optional SHA-256 hex prefix.
    ///
    /// Partial data in the `FsStore` is never deleted on error so the next attempt resumes from
    /// where the interrupted transfer stopped.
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

        let complete = self
            .store
            .blobs()
            .has(hash)
            .await
            .map_err(|e| DownloadError::Transfer(anyhow::anyhow!("check blob status: {e}")))?;
        if !complete {
            return Err(DownloadError::Transfer(anyhow::anyhow!(
                "blob {hash} incomplete after download"
            )));
        }

        // Atomic export: write to a unique staging file beside `dest`, verify, then rename.
        let abs_dest = absolute_target(dest).map_err(DownloadError::Transfer)?;
        if let Some(parent) = abs_dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| DownloadError::Transfer(e.into()))?;
        }
        let tmp = staging_path(&abs_dest);
        let export_res = self
            .store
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

        if let Err(e) = verify_exported(&tmp, expected_size, expect_sha).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }

        if let Err(e) = tokio::fs::rename(&tmp, &abs_dest).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(DownloadError::Transfer(e.into()));
        }

        self.record_cached(&abs_dest, hash, expected_size);
        Ok(())
    }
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

async fn verify_exported(
    path: &Path,
    expected_size: u64,
    expect_sha: Option<&str>,
) -> Result<(), DownloadError> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| DownloadError::Transfer(e.into()))?;
    if meta.len() != expected_size {
        return Err(DownloadError::Verification(format!(
            "size {} does not match located size {}",
            meta.len(),
            expected_size
        )));
    }
    if let Some(want) = expect_sha {
        let p = path.to_path_buf();
        let want = want.to_owned();
        let got = tokio::task::spawn_blocking(move || sha256_file(&p))
            .await
            .map_err(|e| DownloadError::Transfer(e.into()))?
            .map_err(DownloadError::Transfer)?;
        if !got.starts_with(&want) {
            return Err(DownloadError::Verification(format!(
                "sha256 {got} does not match the name {want}"
            )));
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
