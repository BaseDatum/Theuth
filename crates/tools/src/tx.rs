//! Per-file copy-on-write action transactions and conflict-safe undo (issue #15, Phase 1).
//!
//! Every file-writing builtin tool (`edit`, `write_file`, `move_text`, `copy_text`, `indent`)
//! snapshots each target file's pre-image into `<resources>/tx/blobs/<sha256>` (using APFS
//! `clonefile` on macOS, `FICLONE` on Linux, and a private copy fallback elsewhere) before
//! replacing the file, then appends a [`TxEntry`] to `<resources>/tx/journal.jsonl`.
//!
//! Because storage lives under [`crate::SessionResources::dir`] (`"tx"`), durable sessions record
//! to `<data_dir>/tx` while private sessions stay isolated in their ephemeral scratch directory
//! and are wiped on close.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, bail};
use platform::files::{
    CloneMethod, clone_or_copy_private, file_mode, private_dir, set_private,
    write_atomic_with_mode, write_private,
};
use runtime::SessionId;
use serde::{Deserialize, Serialize};

use crate::{SessionResources, ToolCx};

/// Directory name under `<resources>` (`<data_dir>/tx` or `<private_scratch>/tx`).
pub const TX_DIR: &str = "tx";
const BLOBS_DIR: &str = "blobs";
const JOURNAL_FILE: &str = "journal.jsonl";
/// Slack above `max_entries` before a commit triggers automatic compaction/GC.
const AUTO_GC_SLACK: usize = 32;

/// Retention and toggle settings under `tools.tx` in `config.yaml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TxConfig {
    /// Snapshot pre-images before builtin file-writing tools mutate files.
    pub enabled: bool,
    /// Maximum transaction entries kept per store (oldest evicted first).
    pub max_entries: usize,
    /// Maximum total bytes of retained pre-image blobs per store.
    pub max_bytes: u64,
    /// Maximum age in days for retained entries (`0` disables age-based eviction).
    pub max_age_days: u64,
}

impl Default for TxConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_entries: 500,
            max_bytes: 256 * 1024 * 1024,
            max_age_days: 30,
        }
    }
}

static CONFIG: LazyLock<RwLock<TxConfig>> = LazyLock::new(|| RwLock::new(TxConfig::default()));
static JOURNAL_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
/// Blobs captured by a [`PreparedTx`] that is not yet in the journal: the GC sweep in
/// [`TxStore::prune`] must not delete them (refcounted by sha256).
static PINS: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static ID_SEQ: AtomicU64 = AtomicU64::new(0);
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Set the process-wide transaction configuration (called by [`crate::ToolsPlugin::start`]).
pub fn set_config(cfg: TxConfig) {
    *CONFIG.write().unwrap_or_else(|e| e.into_inner()) = cfg;
}

/// Active transaction configuration.
pub fn config() -> TxConfig {
    CONFIG.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// One file mutated within a [`TxEntry`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TxFile {
    /// Absolute path with canonicalized parent directory.
    pub path: PathBuf,
    /// `false` if this transaction created the file.
    pub existed: bool,
    /// Content hash of the pre-image blob under `blobs/<sha256>`; `None` when `!existed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_sha256: Option<String>,
    /// Unix permission bits (`mode & 0o7777`) before the write; `None` on Windows or `!existed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_mode: Option<u32>,
    /// Byte length before the write (`0` when `!existed`).
    pub pre_bytes: u64,
    /// `true` when the pre-image blob was created with an OS CoW reflink (`clonefile` / `FICLONE`).
    #[serde(default)]
    pub cow_cloned: bool,
    /// Content hash of the bytes written by the tool.
    pub post_sha256: String,
    /// Byte length written by the tool.
    pub post_bytes: u64,
}

/// One recorded tool invocation (single-file or multi-file, e.g. cross-file `move_text`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TxEntry {
    /// Sortable unique transaction identifier (`tx-<epoch_ms>-<hex>`).
    pub id: String,
    /// Session that ran the tool call.
    pub session: SessionId,
    /// Provider tool call id (may be empty in direct tests).
    #[serde(default)]
    pub call_id: String,
    /// Builtin tool name (`edit`, `write_file`, `move_text`, `copy_text`, `indent`).
    pub tool: String,
    /// Wall-clock milliseconds since UNIX epoch when committed.
    pub created_at_ms: u64,
    /// Files mutated by this tool call, in write order.
    pub files: Vec<TxFile>,
    /// Wall-clock milliseconds when undone, if already rolled back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum JournalRecord {
    Commit(TxEntry),
    Undone { id: String, undone_at_ms: u64 },
}

/// Filters for [`TxStore::list`].
#[derive(Clone, Debug, Default)]
pub struct ListFilter {
    /// Only entries from this session.
    pub session: Option<SessionId>,
    /// Only entries touching this file path (compared after parent canonicalization).
    pub path: Option<PathBuf>,
    /// Include already-undone entries (default: `false`).
    pub include_undone: bool,
    /// Maximum entries to return (`None` = all matching).
    pub limit: Option<usize>,
}

/// Filters for [`TxStore::undo_last`].
#[derive(Clone, Debug, Default)]
pub struct UndoFilter {
    /// Restrict to entries from this session.
    pub session: Option<SessionId>,
    /// Restrict to entries touching this file path.
    pub path: Option<PathBuf>,
}

/// Action taken for one file during [`TxStore::undo_id`] / [`TxStore::undo_last`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreAction {
    /// Existing file's pre-image bytes and permissions were restored.
    Restored,
    /// Newly created file was removed.
    Removed,
    /// File was already at its pre-image state (no write needed).
    AlreadyAtPreImage,
}

/// Per-file result within an [`UndoOutcome`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestoredFile {
    /// Target file path that was processed.
    pub path: PathBuf,
    /// Action taken on `path`.
    pub action: RestoreAction,
}

/// Result of undoing one transaction.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UndoOutcome {
    /// Identifier of the undone transaction.
    pub id: String,
    /// Builtin tool that produced the transaction.
    pub tool: String,
    /// `true` when the transaction had already been undone earlier (idempotent no-op).
    pub already_undone: bool,
    /// Per-file outcomes in restore order.
    pub restored: Vec<RestoredFile>,
}

/// One file that diverged externally after a transaction was recorded.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileConflict {
    /// File whose on-disk contents did not match the recorded post-image.
    pub path: PathBuf,
    /// Human-readable reason for the conflict.
    pub reason: String,
}

/// Returned when an undo is refused because one or more files were modified externally after the
/// transaction and `force` was `false`. No files are modified when this error is returned.
#[derive(Clone, Debug)]
pub struct ConflictError {
    /// Identifier of the transaction that could not be undone.
    pub tx_id: String,
    /// Every file in the transaction that diverged externally.
    pub conflicts: Vec<FileConflict>,
}

impl fmt::Display for ConflictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "refusing to undo {}: {} file{} changed externally since this transaction (pass --force to overwrite):",
            self.tx_id,
            self.conflicts.len(),
            if self.conflicts.len() == 1 { "" } else { "s" }
        )?;
        for c in &self.conflicts {
            write!(f, "\n  - {}: {}", c.path.display(), c.reason)?;
        }
        Ok(())
    }
}

impl std::error::Error for ConflictError {}

/// Summary returned by [`TxStore::prune`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PruneReport {
    /// Transaction entries retained in the journal.
    pub entries_kept: usize,
    /// Transaction entries removed from the journal.
    pub entries_removed: usize,
    /// Pre-image blobs retained on disk.
    pub blobs_kept: usize,
    /// Unreferenced pre-image blobs deleted from disk.
    pub blobs_removed: usize,
    /// Total bytes of retained pre-image blobs.
    pub bytes_kept: u64,
    /// Total bytes reclaimed by deleting unreferenced blobs.
    pub bytes_freed: u64,
}

/// On-disk transaction store rooted at `<data_dir>/tx` (or a private session's scratch dir).
#[derive(Clone, Debug)]
pub struct TxStore {
    root: PathBuf,
}

impl TxStore {
    /// Open a store at an explicit root directory (e.g. `<data_dir>/tx`).
    pub fn open(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Open the durable store under `<data_dir>/tx`.
    pub fn for_data_dir(data_dir: &Path) -> Self {
        Self::open(data_dir.join(TX_DIR))
    }

    /// Open the store scoped to `resources` (durable `<data_dir>/tx` or private scratch `tx`).
    pub fn for_resources(resources: &SessionResources) -> Self {
        Self::open(resources.dir(TX_DIR))
    }

    /// Root directory of this store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn blobs_dir(&self) -> PathBuf {
        self.root.join(BLOBS_DIR)
    }

    fn blob_path(&self, sha256: &str) -> PathBuf {
        self.blobs_dir().join(sha256)
    }

    fn journal_path(&self) -> PathBuf {
        self.root.join(JOURNAL_FILE)
    }

    fn ensure_dirs(&self) -> anyhow::Result<()> {
        private_dir(&self.root)
            .with_context(|| format!("creating tx dir {}", self.root.display()))?;
        private_dir(&self.blobs_dir())
            .with_context(|| format!("creating tx blobs dir {}", self.blobs_dir().display()))?;
        Ok(())
    }

    /// Capture pre-images for `paths` before a tool writes to them.
    pub fn prepare_sync(
        &self,
        session: SessionId,
        call_id: String,
        tool: String,
        paths: &[PathBuf],
    ) -> anyhow::Result<PreparedTx> {
        self.ensure_dirs()?;
        let mut seen = HashSet::new();
        let mut files = Vec::with_capacity(paths.len());
        let mut pins = Vec::new();
        for raw_path in paths {
            let resolved = resolve_path(raw_path);
            if !seen.insert(resolved.clone()) {
                continue;
            }
            let pre = match std::fs::metadata(&resolved) {
                Ok(meta) if meta.is_file() => {
                    let mode = file_mode(&resolved)
                        .with_context(|| format!("reading mode {}", resolved.display()))?;
                    let (sha, bytes, cow, pin) = self.store_blob(&resolved)?;
                    pins.push(pin);
                    PreparedFile {
                        path: resolved,
                        existed: true,
                        pre_sha256: Some(sha),
                        pre_mode: mode,
                        pre_bytes: bytes,
                        cow_cloned: cow,
                    }
                }
                Ok(_) => {
                    // Non-regular file; skip snapshotting.
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => PreparedFile {
                    path: resolved,
                    existed: false,
                    pre_sha256: None,
                    pre_mode: None,
                    pre_bytes: 0,
                    cow_cloned: false,
                },
                Err(e) => {
                    return Err(e).with_context(|| format!("stat {}", resolved.display()));
                }
            };
            files.push(pre);
        }
        Ok(PreparedTx {
            store: self.clone(),
            session,
            call_id,
            tool,
            files,
            _pins: pins,
        })
    }

    /// Snapshot `src` into `blobs/<sha256>`, naming the blob by the hash of the snapshot itself
    /// (not of `src`, which may change between hashing and cloning). Returns the hash, the
    /// snapshot length, whether it was newly created via an OS CoW reflink, and a pin that keeps
    /// the GC sweep off the blob until the transaction is journaled.
    fn store_blob(&self, src: &Path) -> anyhow::Result<(String, u64, bool, BlobPin)> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .blobs_dir()
            .join(format!(".snap.{}.{n}.tmp", std::process::id()));
        let method = clone_or_copy_private(src, &tmp)
            .with_context(|| format!("snapshotting {} to {}", src.display(), tmp.display()))?;
        let hashed = platform::sha256::file(&tmp)
            .and_then(|sha| Ok((sha, std::fs::metadata(&tmp)?.len())))
            .with_context(|| format!("hashing pre-image {}", tmp.display()));
        let (sha, bytes) = match hashed {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        // Pin before checking for an existing blob: a sweep either finished before the pin
        // (and the check below sees its result) or sees the pin and skips this blob.
        let pin = BlobPin::new(&sha);
        let dest = self.blob_path(&sha);
        if dest.is_file() {
            let _ = std::fs::remove_file(&tmp);
            return Ok((sha, bytes, false, pin));
        }
        if let Err(e) = std::fs::rename(&tmp, &dest) {
            let _ = std::fs::remove_file(&tmp);
            if !dest.is_file() {
                return Err(e).with_context(|| {
                    format!("committing blob {} -> {}", tmp.display(), dest.display())
                });
            }
        }
        Ok((sha, bytes, method == CloneMethod::Reflink, pin))
    }

    /// Load all entries in chronological order (oldest first), with `Undone` records merged.
    fn load_entries(&self) -> anyhow::Result<Vec<TxEntry>> {
        let path = self.journal_path();
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
        };
        let mut entries: Vec<TxEntry> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for (line_no, line) in std::io::BufReader::new(file).lines().enumerate() {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!("{}:{}: read error: {e}", path.display(), line_no + 1);
                    break;
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<JournalRecord>(trimmed) {
                Ok(JournalRecord::Commit(entry)) => {
                    if let Some(&pos) = index.get(&entry.id) {
                        entries[pos] = entry;
                    } else {
                        index.insert(entry.id.clone(), entries.len());
                        entries.push(entry);
                    }
                }
                Ok(JournalRecord::Undone { id, undone_at_ms }) => {
                    if let Some(&pos) = index.get(&id) {
                        entries[pos].undone_at_ms = Some(undone_at_ms);
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "{}:{}: ignoring malformed tx journal record: {e}",
                        path.display(),
                        line_no + 1
                    );
                }
            }
        }
        Ok(entries)
    }

    fn append_record(&self, rec: &JournalRecord) -> anyhow::Result<()> {
        self.ensure_dirs()?;
        let path = self.journal_path();
        let mut line = serde_json::to_string(rec)?;
        line.push('\n');
        let existed = path.exists();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        if !existed {
            let _ = set_private(&path);
        }
        f.write_all(line.as_bytes())
            .with_context(|| format!("appending {}", path.display()))?;
        Ok(())
    }

    /// List recorded transactions, newest first.
    pub fn list(&self, filter: &ListFilter) -> anyhow::Result<Vec<TxEntry>> {
        let _guard = JOURNAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target_path = filter.path.as_deref().map(resolve_path);
        let mut entries = self.load_entries()?;
        entries.reverse();
        entries.retain(|e| {
            if !filter.include_undone && e.undone_at_ms.is_some() {
                return false;
            }
            if let Some(s) = filter.session
                && e.session != s
            {
                return false;
            }
            if let Some(ref p) = target_path
                && !e.files.iter().any(|f| &f.path == p)
            {
                return false;
            }
            true
        });
        if let Some(limit) = filter.limit {
            entries.truncate(limit);
        }
        Ok(entries)
    }

    /// Look up one transaction by exact id or unique prefix.
    pub fn get(&self, id_or_prefix: &str) -> anyhow::Result<Option<TxEntry>> {
        let _guard = JOURNAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.load_entries()?;
        resolve_entry(&entries, id_or_prefix).map(|opt| opt.cloned())
    }

    /// Undo one transaction by exact id or unique prefix.
    ///
    /// Idempotent: undoing an already-undone transaction succeeds with `already_undone: true`
    /// without modifying any file. When `force` is `false`, refuses with [`ConflictError`] if
    /// any file in the transaction diverged on disk after the transaction committed.
    pub fn undo_id(&self, id_or_prefix: &str, force: bool) -> anyhow::Result<UndoOutcome> {
        let _guard = JOURNAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.load_entries()?;
        let entry = resolve_entry(&entries, id_or_prefix)?
            .ok_or_else(|| anyhow::anyhow!("transaction not found: {id_or_prefix}"))?
            .clone();
        self.undo_entry_locked(&entry, force)
    }

    /// Undo the last `count` active (not yet undone) transactions matching `filter`, newest first.
    pub fn undo_last(
        &self,
        count: usize,
        filter: &UndoFilter,
        force: bool,
    ) -> anyhow::Result<Vec<UndoOutcome>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let _guard = JOURNAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target_path = filter.path.as_deref().map(resolve_path);
        let entries = self.load_entries()?;
        let targets: Vec<TxEntry> = entries
            .into_iter()
            .rev()
            .filter(|e| {
                if e.undone_at_ms.is_some() {
                    return false;
                }
                if let Some(s) = filter.session
                    && e.session != s
                {
                    return false;
                }
                if let Some(ref p) = target_path
                    && !e.files.iter().any(|f| &f.path == p)
                {
                    return false;
                }
                true
            })
            .take(count)
            .collect();
        let mut outcomes = Vec::with_capacity(targets.len());
        for entry in &targets {
            outcomes.push(self.undo_entry_locked(entry, force)?);
        }
        Ok(outcomes)
    }

    fn undo_entry_locked(&self, entry: &TxEntry, force: bool) -> anyhow::Result<UndoOutcome> {
        if entry.undone_at_ms.is_some() {
            return Ok(UndoOutcome {
                id: entry.id.clone(),
                tool: entry.tool.clone(),
                already_undone: true,
                restored: Vec::new(),
            });
        }

        // Phase 1: pre-flight every file before mutating anything (all-or-nothing conflict check).
        enum Plan {
            Restore {
                path: PathBuf,
                blob: PathBuf,
                mode: Option<u32>,
            },
            Remove {
                path: PathBuf,
            },
            AlreadyAtPreImage {
                path: PathBuf,
            },
        }

        let mut plans = Vec::with_capacity(entry.files.len());
        let mut conflicts = Vec::new();
        for f in entry.files.iter().rev() {
            if f.existed {
                let sha = f.pre_sha256.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "corrupt transaction {}: missing pre_sha256 for {}",
                        entry.id,
                        f.path.display()
                    )
                })?;
                let blob = self.blob_path(sha);
                if !blob.is_file() {
                    bail!(
                        "cannot undo {}: pre-image blob {} for {} is missing (pruned?)",
                        entry.id,
                        &sha[..sha.len().min(12)],
                        f.path.display()
                    );
                }
                match std::fs::metadata(&f.path) {
                    Ok(_) => {
                        let cur = platform::sha256::file(&f.path)
                            .with_context(|| format!("hashing {}", f.path.display()))?;
                        if cur == sha {
                            plans.push(Plan::AlreadyAtPreImage {
                                path: f.path.clone(),
                            });
                        } else if cur == f.post_sha256 || force {
                            plans.push(Plan::Restore {
                                path: f.path.clone(),
                                blob,
                                mode: f.pre_mode,
                            });
                        } else {
                            conflicts.push(FileConflict {
                                path: f.path.clone(),
                                reason: "file was modified externally after this transaction"
                                    .to_owned(),
                            });
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if force {
                            plans.push(Plan::Restore {
                                path: f.path.clone(),
                                blob,
                                mode: f.pre_mode,
                            });
                        } else {
                            conflicts.push(FileConflict {
                                path: f.path.clone(),
                                reason: "file was deleted externally after this transaction"
                                    .to_owned(),
                            });
                        }
                    }
                    Err(e) => {
                        return Err(e).with_context(|| format!("stat {}", f.path.display()));
                    }
                }
            } else {
                match std::fs::metadata(&f.path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        plans.push(Plan::AlreadyAtPreImage {
                            path: f.path.clone(),
                        });
                    }
                    Ok(_) => {
                        let cur = platform::sha256::file(&f.path)
                            .with_context(|| format!("hashing {}", f.path.display()))?;
                        if cur == f.post_sha256 || force {
                            plans.push(Plan::Remove {
                                path: f.path.clone(),
                            });
                        } else {
                            conflicts.push(FileConflict {
                                path: f.path.clone(),
                                reason:
                                    "created file was modified externally after this transaction"
                                        .to_owned(),
                            });
                        }
                    }
                    Err(e) => {
                        return Err(e).with_context(|| format!("stat {}", f.path.display()));
                    }
                }
            }
        }

        if !conflicts.is_empty() {
            return Err(ConflictError {
                tx_id: entry.id.clone(),
                conflicts,
            }
            .into());
        }

        // Phase 2: apply restorations.
        let mut restored = Vec::with_capacity(plans.len());
        for plan in plans {
            match plan {
                Plan::Restore { path, blob, mode } => {
                    let bytes = std::fs::read(&blob)
                        .with_context(|| format!("reading pre-image blob {}", blob.display()))?;
                    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        std::fs::create_dir_all(parent)
                            .with_context(|| format!("creating {}", parent.display()))?;
                    }
                    write_atomic_with_mode(&path, &bytes, mode)
                        .with_context(|| format!("restoring {}", path.display()))?;
                    restored.push(RestoredFile {
                        path,
                        action: RestoreAction::Restored,
                    });
                }
                Plan::Remove { path } => {
                    match std::fs::remove_file(&path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(e).with_context(|| format!("removing {}", path.display()));
                        }
                    }
                    restored.push(RestoredFile {
                        path,
                        action: RestoreAction::Removed,
                    });
                }
                Plan::AlreadyAtPreImage { path } => {
                    restored.push(RestoredFile {
                        path,
                        action: RestoreAction::AlreadyAtPreImage,
                    });
                }
            }
        }

        self.append_record(&JournalRecord::Undone {
            id: entry.id.clone(),
            undone_at_ms: now_ms(),
        })?;

        Ok(UndoOutcome {
            id: entry.id.clone(),
            tool: entry.tool.clone(),
            already_undone: false,
            restored,
        })
    }

    /// Compact the journal and sweep unreferenced blobs according to `cfg`.
    pub fn prune(&self, cfg: &TxConfig) -> anyhow::Result<PruneReport> {
        let _guard = JOURNAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_locked(cfg, false)
    }

    fn prune_locked(&self, cfg: &TxConfig, preserve_newest: bool) -> anyhow::Result<PruneReport> {
        if !self.root.exists() {
            return Ok(PruneReport::default());
        }
        let entries = self.load_entries()?;
        let original_count = entries.len();
        let now = now_ms();
        let cutoff_ms = if cfg.max_age_days > 0 {
            now.saturating_sub(cfg.max_age_days.saturating_mul(86_400_000))
        } else {
            0
        };

        let mut kept: Vec<TxEntry> = entries
            .into_iter()
            .filter(|e| cfg.max_age_days == 0 || e.created_at_ms >= cutoff_ms)
            .collect();

        if kept.len() > cfg.max_entries {
            let drop_n = kept.len() - cfg.max_entries;
            kept.drain(..drop_n);
        }

        // Enforce max_bytes over the deduplicated set of blobs referenced by `kept`.
        let blob_sizes = self.scan_blob_sizes();
        let min_keep = usize::from(preserve_newest && cfg.max_entries > 0);
        while kept.len() > min_keep {
            let total = referenced_bytes(&kept, &blob_sizes);
            if total <= cfg.max_bytes {
                break;
            }
            kept.remove(0);
        }

        // Rewrite compacted journal atomically.
        self.ensure_dirs()?;
        let mut buf = String::new();
        for entry in &kept {
            buf.push_str(&serde_json::to_string(&JournalRecord::Commit(
                entry.clone(),
            ))?);
            buf.push('\n');
        }
        write_private(&self.journal_path(), buf.as_bytes())
            .with_context(|| format!("compacting {}", self.journal_path().display()))?;

        // Sweep unreferenced blobs (skip in-flight `.tmp` files).
        let live: BTreeSet<&str> = kept
            .iter()
            .flat_map(|e| e.files.iter())
            .filter_map(|f| f.pre_sha256.as_deref())
            .collect();

        // The pin table stays locked for the whole sweep so a concurrent `store_blob` either
        // pins before the sweep (skipped here) or checks for its blob after it.
        let pins = PINS.lock().unwrap_or_else(|e| e.into_inner());
        let mut blobs_kept = 0usize;
        let mut blobs_removed = 0usize;
        let mut bytes_kept = 0u64;
        let mut bytes_freed = 0u64;
        for (name, size) in blob_sizes {
            if live.contains(name.as_str()) || pins.contains_key(&name) {
                blobs_kept += 1;
                bytes_kept = bytes_kept.saturating_add(size);
            } else if std::fs::remove_file(self.blob_path(&name)).is_ok() {
                blobs_removed += 1;
                bytes_freed = bytes_freed.saturating_add(size);
            }
        }
        drop(pins);

        Ok(PruneReport {
            entries_kept: kept.len(),
            entries_removed: original_count.saturating_sub(kept.len()),
            blobs_kept,
            blobs_removed,
            bytes_kept,
            bytes_freed,
        })
    }

    fn scan_blob_sizes(&self) -> Vec<(String, u64)> {
        let Ok(rd) = std::fs::read_dir(self.blobs_dir()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') {
                continue;
            }
            let size = entry.metadata().map_or(0, |m| m.len());
            out.push((name.to_owned(), size));
        }
        out
    }
}

struct PreparedFile {
    path: PathBuf,
    existed: bool,
    pre_sha256: Option<String>,
    pre_mode: Option<u32>,
    pre_bytes: u64,
    cow_cloned: bool,
}

/// Pre-images captured before a tool write; call [`PreparedTx::commit_sync`] only after the write
/// succeeds. Dropping without committing leaves the journal untouched.
pub struct PreparedTx {
    store: TxStore,
    session: SessionId,
    call_id: String,
    tool: String,
    files: Vec<PreparedFile>,
    /// Released after the journal append in [`PreparedTx::commit_sync`] (or on drop).
    _pins: Vec<BlobPin>,
}

/// Refcounted entry in [`PINS`]; removed when the last holder drops.
struct BlobPin(String);

impl BlobPin {
    fn new(sha: &str) -> Self {
        *PINS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(sha.to_owned())
            .or_insert(0) += 1;
        Self(sha.to_owned())
    }
}

impl Drop for BlobPin {
    fn drop(&mut self) {
        let mut pins = PINS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = pins.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                pins.remove(&self.0);
            }
        }
    }
}

impl PreparedTx {
    /// Finalize the transaction after `written` (`(path, after_bytes)`) landed on disk.
    pub fn commit_sync(self, written: &[(PathBuf, Vec<u8>)]) -> anyhow::Result<Option<String>> {
        if self.files.is_empty() || written.is_empty() {
            return Ok(None);
        }
        let post_by_path: HashMap<PathBuf, &[u8]> = written
            .iter()
            .map(|(p, b)| (resolve_path(p), b.as_slice()))
            .collect();

        let mut committed_files = Vec::with_capacity(self.files.len());
        for pre in self.files {
            let Some(&after) = post_by_path.get(&pre.path) else {
                continue;
            };
            committed_files.push(TxFile {
                path: pre.path,
                existed: pre.existed,
                pre_sha256: pre.pre_sha256,
                pre_mode: pre.pre_mode,
                pre_bytes: pre.pre_bytes,
                cow_cloned: pre.cow_cloned,
                post_sha256: platform::sha256::hex(after),
                post_bytes: after.len() as u64,
            });
        }
        if committed_files.is_empty() {
            return Ok(None);
        }

        let created_at_ms = now_ms();
        let id = next_id(created_at_ms);
        let entry = TxEntry {
            id: id.clone(),
            session: self.session,
            call_id: self.call_id,
            tool: self.tool,
            created_at_ms,
            files: committed_files,
            undone_at_ms: None,
        };

        let cfg = config();
        let _guard = JOURNAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.store.append_record(&JournalRecord::Commit(entry))?;
        // Lazy retention GC once the journal grows noticeably beyond `max_entries`.
        if let Ok(entries) = self.store.load_entries()
            && entries.len() > cfg.max_entries.saturating_add(AUTO_GC_SLACK)
        {
            let _ = self.store.prune_locked(&cfg, true);
        }
        Ok(Some(id))
    }
}

/// Async helper for builtin tools: snapshot pre-images before writing. Best-effort — logs a
/// warning and returns `None` if disabled or if the tx store cannot be prepared.
pub(crate) async fn prepare(
    cx: &ToolCx,
    tool: &'static str,
    paths: Vec<PathBuf>,
) -> Option<PreparedTx> {
    if !config().enabled || paths.is_empty() {
        return None;
    }
    let store = TxStore::for_resources(&cx.resources);
    let session = cx.session;
    let call_id = cx.call_id.clone();
    match tokio::task::spawn_blocking(move || {
        store.prepare_sync(session, call_id, tool.to_owned(), &paths)
    })
    .await
    {
        Ok(Ok(prepared)) => Some(prepared),
        Ok(Err(e)) => {
            tracing::warn!("tx prepare ({tool}): {e:#}");
            None
        }
        Err(e) => {
            tracing::warn!("tx prepare ({tool}) task failed: {e}");
            None
        }
    }
}

/// Async helper for builtin tools: commit a [`PreparedTx`] after writes succeed.
pub(crate) async fn commit(
    prepared: Option<PreparedTx>,
    written: Vec<(PathBuf, Vec<u8>)>,
) -> Option<String> {
    let prepared = prepared?;
    match tokio::task::spawn_blocking(move || prepared.commit_sync(&written)).await {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => {
            tracing::warn!("tx commit failed: {e:#}");
            None
        }
        Err(e) => {
            tracing::warn!("tx commit task failed: {e}");
            None
        }
    }
}

fn resolve_entry<'a>(
    entries: &'a [TxEntry],
    id_or_prefix: &str,
) -> anyhow::Result<Option<&'a TxEntry>> {
    if let Some(exact) = entries.iter().find(|e| e.id == id_or_prefix) {
        return Ok(Some(exact));
    }
    let matches: Vec<&TxEntry> = entries
        .iter()
        .filter(|e| e.id.starts_with(id_or_prefix))
        .collect();
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches[0])),
        n => bail!("ambiguous transaction prefix `{id_or_prefix}` matches {n} transactions"),
    }
}

fn referenced_bytes(entries: &[TxEntry], blob_sizes: &[(String, u64)]) -> u64 {
    let live: HashSet<&str> = entries
        .iter()
        .flat_map(|e| e.files.iter())
        .filter_map(|f| f.pre_sha256.as_deref())
        .collect();
    blob_sizes
        .iter()
        .filter(|(name, _)| live.contains(name.as_str()))
        .map(|(_, sz)| *sz)
        .fold(0u64, u64::saturating_add)
}

/// Canonicalize the deepest existing ancestor of `path` while keeping the final path component
/// untouched (so replacing a symlink records the symlink's own path, matching `write_atomic`).
fn resolve_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let Some(file_name) = abs.file_name() else {
        return abs.canonicalize().unwrap_or(abs);
    };
    let mut cur = abs.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut tail = vec![file_name.to_os_string()];
    loop {
        if cur.as_os_str().is_empty() {
            return abs;
        }
        if let Ok(canon) = cur.canonicalize() {
            let mut out = canon;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(p), Some(name)) => {
                tail.push(name.to_os_string());
                cur = p.to_path_buf();
            }
            _ => return abs,
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn next_id(created_at_ms: u64) -> String {
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed) & 0xffff;
    let rand_tail = u32::from_be_bytes(uuid::Uuid::new_v4().as_bytes()[..4].try_into().unwrap());
    format!("tx-{created_at_ms:013}-{seq:04x}{:04x}", rand_tail & 0xffff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Tool as _, edit, fs, text};

    fn test_cx(resources: std::sync::Arc<SessionResources>) -> ToolCx {
        ToolCx {
            session: SessionId::new(),
            call_id: "call-1".to_owned(),
            quiet: false,
            resources,
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    #[tokio::test]
    async fn edit_and_write_file_record_and_undo_cleanly() {
        let dir = crate::test_dir("tx-basic");
        let data_dir = dir.path().join("data");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let res = SessionResources::durable_arc(&data_dir);
        let cx = test_cx(res.clone());

        // 1. write_file creates a brand-new file; undo removes it.
        let created = work_dir.join("new.conf");
        fs::WriteFile
            .call(
                fs::WriteFileArgs {
                    path: created.clone(),
                    content: "port = 8080\n".to_owned(),
                },
                cx.clone(),
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&created).unwrap(), "port = 8080\n");

        // 2. edit modifies the file; undo restores previous content.
        edit::Edit
            .call(
                serde_json::from_value(serde_json::json!({
                    "path": created,
                    "old": "port = 8080",
                    "new": "port = 9090"
                }))
                .unwrap(),
                cx.clone(),
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&created).unwrap(), "port = 9090\n");

        let store = TxStore::for_resources(&res);
        let list = store.list(&ListFilter::default()).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].tool, "edit");
        assert_eq!(list[1].tool, "write_file");
        assert!(!list[1].files[0].existed);

        // Undo the edit -> back to 8080.
        let u1 = store.undo_id(&list[0].id, false).unwrap();
        assert!(!u1.already_undone);
        assert_eq!(u1.restored[0].action, RestoreAction::Restored);
        assert_eq!(std::fs::read_to_string(&created).unwrap(), "port = 8080\n");

        // Re-undoing the same id is idempotent.
        let u1_again = store.undo_id(&list[0].id, false).unwrap();
        assert!(u1_again.already_undone);

        // Undo the write_file creation -> file removed.
        let u2 = store.undo_id(&list[1].id, false).unwrap();
        assert_eq!(u2.restored[0].action, RestoreAction::Removed);
        assert!(!created.exists());
    }

    #[tokio::test]
    async fn cross_file_move_text_undoes_both_files_as_one_transaction() {
        let dir = crate::test_dir("tx-move");
        let data_dir = dir.path().join("data");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let res = SessionResources::durable_arc(&data_dir);
        let cx = test_cx(res.clone());

        let src = work_dir.join("a.txt");
        let dst = work_dir.join("b.txt");
        std::fs::write(&src, "alpha\nbeta\ngamma\n").unwrap();
        std::fs::write(&dst, "one\ntwo\n").unwrap();

        let snap = crate::textref::record_bytes(cx.session, &src, b"alpha\nbeta\ngamma\n").unwrap();
        text::MoveText
            .call(
                text::MoveTextArgs {
                    src: format!("{}#L2-L2@{snap}", src.display()),
                    before: None,
                    after: None,
                    at: Some(format!("{}#end", dst.display())),
                    indent: "keep".to_owned(),
                },
                cx.clone(),
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "alpha\ngamma\n");
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "one\ntwo\nbeta\n");

        let store = TxStore::for_resources(&res);
        let entries = store.list(&ListFilter::default()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tool, "move_text");
        assert_eq!(entries[0].files.len(), 2);

        store.undo_id(&entries[0].id, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&src).unwrap(),
            "alpha\nbeta\ngamma\n"
        );
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "one\ntwo\n");
    }

    #[tokio::test]
    async fn conflict_refuses_undo_without_force_and_preserves_all_files() {
        let dir = crate::test_dir("tx-conflict");
        let data_dir = dir.path().join("data");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let res = SessionResources::durable_arc(&data_dir);
        let cx = test_cx(res.clone());

        let p = work_dir.join("hosts");
        std::fs::write(&p, "127.0.0.1 localhost\n").unwrap();

        edit::Edit
            .call(
                serde_json::from_value(serde_json::json!({
                    "path": p,
                    "old": "localhost",
                    "new": "localhost dev.local"
                }))
                .unwrap(),
                cx.clone(),
            )
            .await
            .unwrap();

        // User edits the file externally after the tool call.
        std::fs::write(&p, "127.0.0.1 localhost dev.local human.edit\n").unwrap();

        let store = TxStore::for_resources(&res);
        let id = store.list(&ListFilter::default()).unwrap()[0].id.clone();

        // Without force: conflict error and file stays untouched.
        let err = store.undo_id(&id, false).unwrap_err();
        assert!(err.downcast_ref::<ConflictError>().is_some(), "{err:#}");
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "127.0.0.1 localhost dev.local human.edit\n"
        );

        // With force: restores pre-image.
        store.undo_id(&id, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "127.0.0.1 localhost\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn undo_restores_unix_permissions_and_keeps_blobs_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = crate::test_dir("tx-mode");
        let data_dir = dir.path().join("data");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let res = SessionResources::durable_arc(&data_dir);
        let cx = test_cx(res.clone());

        let ssh_cfg = work_dir.join("ssh_config");
        std::fs::write(&ssh_cfg, "Host prod\n  User alice\n").unwrap();
        std::fs::set_permissions(&ssh_cfg, std::fs::Permissions::from_mode(0o600)).unwrap();

        edit::Edit
            .call(
                serde_json::from_value(serde_json::json!({
                    "path": ssh_cfg,
                    "old": "User alice",
                    "new": "User bob"
                }))
                .unwrap(),
                cx.clone(),
            )
            .await
            .unwrap();

        let store = TxStore::for_resources(&res);
        let entry = store.list(&ListFilter::default()).unwrap().remove(0);
        assert_eq!(entry.files[0].pre_mode, Some(0o600));
        let blob = store.blob_path(entry.files[0].pre_sha256.as_deref().unwrap());
        assert_eq!(file_mode(&blob).unwrap(), Some(0o600));

        // Even if permissions drifted on disk (e.g. force undo after chmod), undo restores 0600.
        std::fs::set_permissions(&ssh_cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
        store.undo_id(&entry.id, false).unwrap();
        assert_eq!(file_mode(&ssh_cfg).unwrap(), Some(0o600));
        assert_eq!(
            std::fs::read_to_string(&ssh_cfg).unwrap(),
            "Host prod\n  User alice\n"
        );
    }

    #[tokio::test]
    async fn undo_last_unwinds_chain_in_reverse_order_and_private_resources_isolate() {
        let dir = crate::test_dir("tx-chain");
        let data_dir = dir.path().join("data");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();

        // Private session writes into its own scratch dir, never touching data_dir/tx.
        let private_scratch = dir.path().join("private-scratch");
        let private_res = std::sync::Arc::new(SessionResources {
            root: private_scratch,
            retention: crate::resources::Retention::Private,
            generation: 1,
        });
        let cx = test_cx(private_res.clone());

        let f = work_dir.join("chain.txt");
        std::fs::write(&f, "v0\n").unwrap();
        for (old, new) in [("v0", "v1"), ("v1", "v2"), ("v2", "v3")] {
            edit::Edit
                .call(
                    serde_json::from_value(serde_json::json!({
                        "path": f,
                        "old": old,
                        "new": new
                    }))
                    .unwrap(),
                    cx.clone(),
                )
                .await
                .unwrap();
        }
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "v3\n");
        assert!(!data_dir.join(TX_DIR).exists());

        let store = TxStore::for_resources(&private_res);
        let undone = store.undo_last(2, &UndoFilter::default(), false).unwrap();
        assert_eq!(undone.len(), 2);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "v1\n");

        // Prune to 1 entry sweeps orphaned blobs cleanly.
        let report = store
            .prune(&TxConfig {
                enabled: true,
                max_entries: 1,
                max_bytes: 1024 * 1024,
                max_age_days: 30,
            })
            .unwrap();
        assert_eq!(report.entries_kept, 1);
        assert_eq!(report.entries_removed, 2);
        assert!(report.blobs_removed >= 1);
    }

    #[tokio::test]
    async fn copy_text_indent_and_range_edit_record_and_undo() {
        let dir = crate::test_dir("tx-text-tools");
        let data_dir = dir.path().join("data");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let res = SessionResources::durable_arc(&data_dir);
        let cx = test_cx(res.clone());

        let f = work_dir.join("code.py");
        std::fs::write(&f, "def f():\n    x = 1\n    return x\n").unwrap();

        // 1. copy_text into same file
        let snap1 =
            crate::textref::record_bytes(cx.session, &f, b"def f():\n    x = 1\n    return x\n")
                .unwrap();
        text::CopyText
            .call(
                text::CopyTextArgs {
                    src: format!("{}#L2-L2@{snap1}", f.display()),
                    before: None,
                    after: Some(format!("{}#L2@{snap1}", f.display())),
                    at: None,
                    indent: "keep".to_owned(),
                },
                cx.clone(),
            )
            .await
            .unwrap();

        // 2. indent a line
        let cur = std::fs::read(&f).unwrap();
        let snap2 = crate::textref::record_bytes(cx.session, &f, &cur).unwrap();
        text::Indent
            .call(
                text::IndentArgs {
                    path: f.clone(),
                    range: format!("L2-L2@{snap2}"),
                    by: Some(1),
                    r#match: None,
                },
                cx.clone(),
            )
            .await
            .unwrap();

        // 3. range-mode edit
        let cur = std::fs::read(&f).unwrap();
        let snap3 = crate::textref::record_bytes(cx.session, &f, &cur).unwrap();
        edit::Edit
            .call(
                serde_json::from_value(serde_json::json!({
                    "path": f,
                    "range": format!("L1-L1@{snap3}"),
                    "new": "def g():\n"
                }))
                .unwrap(),
                cx.clone(),
            )
            .await
            .unwrap();

        let store = TxStore::for_resources(&res);
        let list = store.list(&ListFilter::default()).unwrap();
        let tools: Vec<&str> = list.iter().map(|e| e.tool.as_str()).collect();
        assert_eq!(tools, vec!["edit", "indent", "copy_text"]);

        // Undo all three in reverse order -> original content restored exactly.
        let undone = store.undo_last(3, &UndoFilter::default(), false).unwrap();
        assert_eq!(undone.len(), 3);
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "def f():\n    x = 1\n    return x\n"
        );
    }

    #[tokio::test]
    async fn multi_file_conflict_is_all_or_nothing_and_deleted_file_requires_force() {
        let dir = crate::test_dir("tx-atomic-conflict");
        let data_dir = dir.path().join("data");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        let res = SessionResources::durable_arc(&data_dir);
        let cx = test_cx(res.clone());

        let src = work_dir.join("src.txt");
        let dst = work_dir.join("dst.txt");
        std::fs::write(&src, "one\ntwo\n").unwrap();
        std::fs::write(&dst, "dest\n").unwrap();

        let snap = crate::textref::record_bytes(cx.session, &src, b"one\ntwo\n").unwrap();
        text::MoveText
            .call(
                text::MoveTextArgs {
                    src: format!("{}#L2-L2@{snap}", src.display()),
                    before: None,
                    after: None,
                    at: Some(format!("{}#end", dst.display())),
                    indent: "keep".to_owned(),
                },
                cx.clone(),
            )
            .await
            .unwrap();

        // Delete dst externally while src is still at post-image.
        std::fs::remove_file(&dst).unwrap();

        let store = TxStore::for_resources(&res);
        let id = store.list(&ListFilter::default()).unwrap()[0].id.clone();

        // Unique prefix lookup works.
        assert_eq!(store.get(&id[..16]).unwrap().unwrap().id, id);

        // Without force: refused AND src must NOT have been partially restored.
        let err = store.undo_id(&id[..16], false).unwrap_err();
        assert!(err.downcast_ref::<ConflictError>().is_some(), "{err:#}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "one\n");
        assert!(!dst.exists());

        // With force: both files restored to their pre-images.
        store.undo_id(&id[..16], true).unwrap();
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "dest\n");
    }

    #[test]
    fn prune_spares_blobs_of_uncommitted_prepared_tx() {
        let dir = crate::test_dir("tx-pin");
        let store = TxStore::open(dir.path().join("tx"));
        let f = dir.path().join("a.txt");
        std::fs::write(&f, "before\n").unwrap();

        let prepared = store
            .prepare_sync(
                SessionId::new(),
                String::new(),
                "edit".to_owned(),
                std::slice::from_ref(&f),
            )
            .unwrap();
        // A concurrent GC between capture and journal append must not sweep the pre-image.
        let report = store
            .prune(&TxConfig {
                max_entries: 0,
                ..TxConfig::default()
            })
            .unwrap();
        assert_eq!(report.blobs_removed, 0);

        std::fs::write(&f, "after\n").unwrap();
        let id = prepared
            .commit_sync(&[(f.clone(), b"after\n".to_vec())])
            .unwrap()
            .unwrap();
        store.undo_id(&id, false).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "before\n");
    }
}
