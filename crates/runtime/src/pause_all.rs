//! Mesh-wide master kill switch (`pause_all`): shared state, local persistence,
//! and lock-free gate carried on every [`crate::Runtime`].
//!
//! State is persisted atomically in `<data_dir>/pause_all.json` so a restart
//! while paused comes back paused before any plugin starts, and is replicated
//! across the mesh via `mesh_meta["pause_all"]` (HLC last-writer-wins).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// Persisted engine state filename under `<data_dir>`.
pub const PAUSE_ALL_FILE: &str = "pause_all.json";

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
#[derive(Clone, Debug)]
pub struct PauseAllGate {
    paused: Arc<AtomicBool>,
    tx: Arc<watch::Sender<PauseAll>>,
    path: PathBuf,
    /// Serializes concurrent `set` writers so disk and in-memory state cannot reorder.
    write_lock: Arc<Mutex<()>>,
}

impl PauseAllGate {
    /// Load persisted state from `<data_dir>/pause_all.json` (default: unpaused).
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(PAUSE_ALL_FILE);
        let initial = read_file(&path).unwrap_or_else(PauseAll::inactive);
        let paused = Arc::new(AtomicBool::new(initial.paused));
        let (tx, _) = watch::channel(initial);
        Self {
            paused,
            tx: Arc::new(tx),
            path,
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Fast lock-free check: is `pause_all` currently engaged on this engine?
    #[inline]
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Snapshot of the current [`PauseAll`] state.
    #[must_use]
    pub fn state(&self) -> PauseAll {
        self.tx.borrow().clone()
    }

    /// Watch channel notified whenever [`PauseAll`] changes.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<PauseAll> {
        self.tx.subscribe()
    }

    /// Persist `next` atomically to `<data_dir>/pause_all.json` and update the live gate.
    ///
    /// Serialized across concurrent writers so disk and in-memory state stay ordered.
    /// Returns `Ok(true)` if the state changed (or `Ok(false)` when already identical).
    pub fn set(&self, next: PauseAll) -> std::io::Result<bool> {
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let next = next.normalized();
        write_file_atomic(&self.path, &next)?;
        Ok(self.apply_in_memory(next))
    }

    /// Update the live gate in memory without touching disk (for tests or pre-persisted updates).
    ///
    /// Returns `true` if the state changed.
    pub fn apply_in_memory(&self, next: PauseAll) -> bool {
        let next = next.normalized();
        self.paused.store(next.paused, Ordering::Release);
        self.tx.send_if_modified(|cur| {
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
        &self.path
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

fn write_file_atomic(path: &Path, state: &PauseAll) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(state)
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
}
