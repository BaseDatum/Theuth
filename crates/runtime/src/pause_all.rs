//! Mesh-wide master kill switch (`pause_all`): shared state, local persistence,
//! and lock-free gate carried on every [`crate::Runtime`].
//!
//! State is persisted atomically in `<data_dir>/pause_all.json` so a restart
//! while paused comes back paused before any plugin starts, and is replicated
//! across the mesh via `mesh_meta["pause_all"]` (HLC last-writer-wins).

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::SessionId;

/// Persisted engine state filename under `<data_dir>`.
pub const PAUSE_ALL_FILE: &str = "pause_all.json";

/// Persisted owner-driven session tree map (`session -> owner_driven_tree_root`)
/// under `<data_dir>`, kept across restarts while `pause_all` is ON so interrupted
/// owner-tree turns resume on paused boot instead of being cancelled. Cleared and
/// removed whenever `pause_all` transitions ON (fresh engage) or OFF (resume).
pub const PAUSE_ALL_OWNER_TREES_FILE: &str = "pause_all_owner_trees.json";

/// Canonical error text returned by gated model/provider calls while paused.
pub const PAUSED_ERROR: &str = "engine is paused";

/// Whether an error string is a `pause_all` refusal (never retried).
pub fn is_paused_error(err: &str) -> bool {
    err.contains(PAUSED_ERROR)
}

/// Current unix epoch milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Wire and persisted state of the mesh-wide master kill switch (`pause_all`).
///
/// While `paused` is `false`, `since_ms` and `set_by` are always `None`.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PauseAll {
    /// Whether the master kill switch is active.
    pub paused: bool,
    /// Unix epoch milliseconds when `pause_all` was turned on; `None` while not paused.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub since_ms: Option<u64>,
    /// Display name of the engine where `pause_all` was flipped; `None` while not paused.
    pub set_by: Option<String>,
}

impl PauseAll {
    /// Unpaused state (`paused: false`, `since_ms: null`, `set_by: null`).
    #[must_use]
    pub fn inactive() -> Self {
        Self {
            paused: false,
            since_ms: None,
            set_by: None,
        }
    }

    /// Paused state stamped with `since_ms` and the engine's display name `set_by`.
    #[must_use]
    pub fn active(since_ms: u64, set_by: impl Into<String>) -> Self {
        Self {
            paused: true,
            since_ms: Some(since_ms),
            set_by: Some(set_by.into()),
        }
    }

    /// Enforce the wire invariant: `since_ms` and `set_by` are `None` whenever `!paused`.
    #[must_use]
    pub fn normalized(self) -> Self {
        if self.paused { self } else { Self::inactive() }
    }
}

/// Shared per-engine gate carried on [`crate::Runtime`].
///
/// Lock-free reads (`is_paused`) for hot paths (provider choke point, dispatch loops),
/// plus a `watch` channel so subsystems wake immediately on transitions.
///
/// Also tracks the per-engine set of **owner-driven session trees** while `pause_all`
/// is engaged: sessions the owner actively drives (via structured owner-origin ingress)
/// and their spawned descendants. Each entry maps `session -> owner_driven_tree_root`
/// so within-tree child results and peer messages flow while cross-tree automation
/// stays held.
///
/// The map is durably persisted to `<data_dir>/pause_all_owner_trees.json` (atomic
/// write + `sync_all` + `rename` + parent `fsync`) while `pause_all` is active so that
/// a restart while paused resumes interrupted owner-tree turns (native and ACP) instead
/// of deferring or cancelling them. It is cleared (and the file deleted) whenever
/// `pause_all` transitions `false -> true` (fresh pause-ON stops everything running at
/// that moment, including prior owner trees) or `true -> false` (resume), and preserved
/// across idempotent `true -> true` calls.
#[derive(Clone, Debug)]
pub struct PauseAllGate {
    inner: Arc<PauseAllInner>,
}

#[derive(Debug)]
struct PauseAllInner {
    paused: AtomicBool,
    tx: watch::Sender<PauseAll>,
    path: PathBuf,
    owner_trees_path: PathBuf,
    /// Serializes concurrent `set` writers so disk and in-memory state cannot reorder.
    write_lock: Mutex<()>,
    /// Serializes concurrent `pause_all_owner_trees.json` writes.
    owner_trees_write_lock: Mutex<()>,
    /// Per-engine map: `session -> owner_driven_tree_root` (persisted while paused).
    owner_driven: RwLock<HashMap<SessionId, SessionId>>,
}

impl PauseAllGate {
    /// Load persisted state from `<data_dir>/pause_all.json` (default: unpaused).
    /// When booted paused, reloads persisted owner-driven session trees from
    /// `<data_dir>/pause_all_owner_trees.json`; when booted unpaused, removes any stale file.
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(PAUSE_ALL_FILE);
        let owner_trees_path = data_dir.join(PAUSE_ALL_OWNER_TREES_FILE);
        let initial = read_file(&path).unwrap_or_else(PauseAll::inactive);
        let owner_driven = if initial.paused {
            read_owner_trees(&owner_trees_path)
        } else {
            remove_file_if_exists(&owner_trees_path);
            HashMap::new()
        };
        let paused = AtomicBool::new(initial.paused);
        let (tx, _) = watch::channel(initial);
        Self {
            inner: Arc::new(PauseAllInner {
                paused,
                tx,
                path,
                owner_trees_path,
                write_lock: Mutex::new(()),
                owner_trees_write_lock: Mutex::new(()),
                owner_driven: RwLock::new(owner_driven),
            }),
        }
    }

    /// Fast lock-free check: is `pause_all` currently engaged on this engine?
    #[inline]
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::Acquire)
    }

    /// Mark `session` as belonging to the owner-driven tree rooted at `tree_root`
    /// and persist the map while paused.
    pub fn mark_owner_driven(&self, session: SessionId, tree_root: SessionId) {
        let _guard = self
            .inner
            .owner_trees_write_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let snapshot = {
            let mut map = self.inner.owner_driven.write();
            if map.get(&session) == Some(&tree_root) {
                return;
            }
            map.insert(session, tree_root);
            map.clone()
        };
        self.persist_owner_trees_locked(&snapshot);
    }

    /// If `parent` is owner-driven, mark `child` with the same owner-driven tree root,
    /// persist the map, and return `true`; otherwise return `false`.
    pub fn inherit_owner_driven(&self, parent: SessionId, child: SessionId) -> bool {
        let _guard = self
            .inner
            .owner_trees_write_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let snapshot = {
            let mut map = self.inner.owner_driven.write();
            let Some(&root) = map.get(&parent) else {
                return false;
            };
            if map.get(&child) == Some(&root) {
                return true;
            }
            map.insert(child, root);
            map.clone()
        };
        self.persist_owner_trees_locked(&snapshot);
        true
    }

    /// Return the owner-driven tree root for `session`, if `session` is currently owner-driven.
    #[inline]
    #[must_use]
    pub fn owner_driven_tree(&self, session: SessionId) -> Option<SessionId> {
        self.inner.owner_driven.read().get(&session).copied()
    }

    /// Whether `session` is currently in an owner-driven tree.
    #[inline]
    #[must_use]
    pub fn is_owner_driven(&self, session: SessionId) -> bool {
        self.inner.owner_driven.read().contains_key(&session)
    }

    /// Snapshot of all session ids currently marked owner-driven.
    #[must_use]
    pub fn owner_driven_sessions(&self) -> HashSet<SessionId> {
        self.inner.owner_driven.read().keys().copied().collect()
    }

    /// Whether `a` and `b` are both owner-driven and belong to the SAME owner-driven tree.
    #[inline]
    #[must_use]
    pub fn same_owner_driven_tree(&self, a: SessionId, b: SessionId) -> bool {
        let map = self.inner.owner_driven.read();
        map.get(&a).is_some_and(|ra| map.get(&b) == Some(ra))
    }

    /// Clear all owner-driven session marks and delete `<data_dir>/pause_all_owner_trees.json`.
    pub fn clear_owner_driven(&self) {
        let _guard = self
            .inner
            .owner_trees_write_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        self.inner.owner_driven.write().clear();
        remove_file_if_exists(&self.inner.owner_trees_path);
    }

    fn persist_owner_trees_locked(&self, map: &HashMap<SessionId, SessionId>) {
        if map.is_empty() {
            remove_file_if_exists(&self.inner.owner_trees_path);
            return;
        }
        if let Err(e) = write_json_atomic(&self.inner.owner_trees_path, map) {
            tracing::warn!(
                path = %self.inner.owner_trees_path.display(),
                "pause_all: persist owner-driven trees: {e}"
            );
        }
    }

    /// Snapshot of the current [`PauseAll`] state.
    #[must_use]
    pub fn state(&self) -> PauseAll {
        self.inner.tx.borrow().clone()
    }

    /// Watch channel notified whenever [`PauseAll`] changes.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<PauseAll> {
        self.inner.tx.subscribe()
    }

    /// Persist `next` atomically to `<data_dir>/pause_all.json` and update the live gate.
    ///
    /// Serialized across concurrent writers so disk and in-memory state stay ordered.
    /// Returns `Ok(true)` if the state changed (or `Ok(false)` when already identical).
    pub fn set(&self, next: PauseAll) -> std::io::Result<bool> {
        let _guard = self
            .inner
            .write_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let next = next.normalized();
        write_json_atomic(&self.inner.path, &next)?;
        Ok(self.apply_in_memory(next))
    }

    /// Update the live gate in memory without touching disk (for tests or pre-persisted updates).
    ///
    /// Returns `true` if the state changed.
    pub fn apply_in_memory(&self, next: PauseAll) -> bool {
        let next = next.normalized();
        let was_paused = self.inner.paused.swap(next.paused, Ordering::AcqRel);
        if was_paused != next.paused {
            self.clear_owner_driven();
        }
        self.inner.tx.send_if_modified(|cur| {
            if *cur == next {
                false
            } else {
                *cur = next;
                true
            }
        })
    }

    /// File path backing this gate (`<data_dir>/pause_all.json`).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }
}

fn read_file(path: &Path) -> Option<PauseAll> {
    let raw = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<PauseAll>(&raw) {
        Ok(state) => Some(state.normalized()),
        Err(e) => {
            tracing::warn!(path = %path.display(), "pause_all: ignoring corrupt state file: {e}");
            None
        }
    }
}

fn read_owner_trees(path: &Path) -> HashMap<SessionId, SessionId> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    match serde_json::from_str::<HashMap<SessionId, SessionId>>(&raw) {
        Ok(map) => map,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                "pause_all: ignoring corrupt owner-trees file: {e}"
            );
            HashMap::new()
        }
    }
}

fn remove_file_if_exists(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {
            #[cfg(unix)]
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
                && let Ok(dir) = std::fs::File::open(parent)
            {
                let _ = dir.sync_all();
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(path = %path.display(), "pause_all: remove file: {e}");
        }
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension(format!("json.tmp.{}", uuid::Uuid::new_v4()));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(json.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_all_persists_and_normalizes_inactive_fields() {
        let dir = std::env::temp_dir().join(format!("theuth-pause-all-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let gate = PauseAllGate::load(&dir);
        assert!(!gate.is_paused());
        assert_eq!(gate.state(), PauseAll::inactive());

        let active = PauseAll::active(1_700_000_000_000, "macbook");
        assert!(gate.set(active.clone()).unwrap());
        assert!(!gate.set(active.clone()).unwrap());
        assert!(gate.is_paused());
        assert_eq!(gate.state(), active);

        // Reload from disk: comes back paused with the same metadata.
        let reloaded = PauseAllGate::load(&dir);
        assert!(reloaded.is_paused());
        assert_eq!(reloaded.state(), active);

        // Turning off clears since_ms and set_by even if caller supplied them.
        assert!(
            reloaded
                .set(PauseAll {
                    paused: false,
                    since_ms: Some(123),
                    set_by: Some("stale".into()),
                })
                .unwrap()
        );
        assert!(!reloaded.is_paused());
        assert_eq!(reloaded.state(), PauseAll::inactive());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn owner_driven_trees_inherit_isolate_and_clear_on_transitions() {
        let dir = std::env::temp_dir().join(format!("theuth-pause-od-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let gate = PauseAllGate::load(&dir);
        let root_a = SessionId::new();
        let child_a = SessionId::new();
        let grandchild_a = SessionId::new();
        let root_b = SessionId::new();
        let held = SessionId::new();

        gate.set(PauseAll::active(100, "mac")).unwrap();
        gate.mark_owner_driven(root_a, root_a);
        assert!(gate.is_owner_driven(root_a));
        assert!(gate.inherit_owner_driven(root_a, child_a));
        assert!(gate.inherit_owner_driven(child_a, grandchild_a));
        assert!(!gate.inherit_owner_driven(held, SessionId::new()));

        gate.mark_owner_driven(root_b, root_b);
        assert!(gate.same_owner_driven_tree(root_a, child_a));
        assert!(gate.same_owner_driven_tree(grandchild_a, root_a));
        assert!(!gate.same_owner_driven_tree(root_a, root_b));
        assert!(!gate.same_owner_driven_tree(held, root_a));

        // Idempotent active set does NOT clear marks (even with updated metadata).
        assert!(gate.set(PauseAll::active(150, "mac2")).unwrap());
        assert!(gate.is_owner_driven(root_a));
        assert!(dir.join(PAUSE_ALL_OWNER_TREES_FILE).exists());

        // Reload while paused DOES persist owner-driven marks and tree roots.
        let reloaded = PauseAllGate::load(&dir);
        assert!(reloaded.is_paused());
        assert!(reloaded.is_owner_driven(root_a));
        assert!(reloaded.same_owner_driven_tree(root_a, grandchild_a));
        assert!(!reloaded.same_owner_driven_tree(root_a, root_b));
        assert!(!reloaded.is_owner_driven(held));

        // Resume clears marks and deletes the persisted file.
        assert!(gate.set(PauseAll::inactive()).unwrap());
        assert!(!gate.is_owner_driven(root_a));
        assert!(!gate.is_owner_driven(child_a));
        assert!(!dir.join(PAUSE_ALL_OWNER_TREES_FILE).exists());

        // Fresh pause-on (false -> true) also clears any pre-existing marks.
        gate.mark_owner_driven(root_a, root_a);
        assert!(gate.set(PauseAll::active(200, "mac")).unwrap());
        assert!(!gate.is_owner_driven(root_a));
        assert!(!dir.join(PAUSE_ALL_OWNER_TREES_FILE).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
