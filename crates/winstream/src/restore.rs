//! Crash-recovery journal (`<data_dir>/window-pane-restore.json`) persisting
//! pre-stream window positions, minimized state, and Windows VDD activation
//! atomically with mode `0600` (design 240 §2.1, §2.3).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// Canonical filename of the crash-recovery restore journal inside `data_dir`.
pub const RESTORE_JOURNAL_FILE: &str = "window-pane-restore.json";

/// Schema version for [`RestoreJournalData`].
pub const RESTORE_JOURNAL_VERSION: u32 = 1;

/// Pre-stream native window state saved before moving, resizing, or un-minimizing (§2.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowFrame {
    /// OS native window handle (`CGWindowID`, `HWND as u64`, or X11 `XID`).
    pub native_wid: u64,
    /// Owning process ID (on Windows, verified via `GetWindowThreadProcessId` before restoring).
    pub pid: u32,
    /// Original left coordinate in logical display points.
    pub x: f64,
    /// Original top coordinate in logical display points.
    pub y: f64,
    /// Original logical width.
    pub width: f64,
    /// Original logical height.
    pub height: f64,
    /// Original native display identifier.
    pub display_id: u64,
    /// Whether the window was minimized/iconified before streaming began.
    #[serde(default)]
    pub was_minimized: bool,
    /// Windows only: whether this host activated Virtual-Display-Driver (`SETDISPLAYCOUNT 1`).
    #[serde(default)]
    pub vdd_activated: bool,
}

/// On-disk JSON payload of `<data_dir>/window-pane-restore.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RestoreJournalData {
    /// Schema version (currently [`RESTORE_JOURNAL_VERSION`] = `1`).
    pub version: u32,
    /// PID of the host process that wrote this journal (checked on boot/watchdog sweep).
    pub host_pid: u32,
    /// Surviving window entries that must be restored if `host_pid` exits uncleanly.
    pub windows: Vec<SavedWindowFrame>,
}

/// Per-path in-process lock registry so concurrent [`RestoreJournal`] handles targeting
/// the same file serialize read-modify-write and clear operations cleanly.
static JOURNAL_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn lock_for_path(path: &Path) -> Arc<Mutex<()>> {
    let map = JOURNAL_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        guard
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

/// Atomic owner-only manager for `<data_dir>/window-pane-restore.json`.
#[derive(Clone, Debug)]
pub struct RestoreJournal {
    path: PathBuf,
    host_pid: u32,
}

impl RestoreJournal {
    /// Open a restore journal at `<data_dir>/window-pane-restore.json` owned by the current PID.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(RESTORE_JOURNAL_FILE),
            host_pid: std::process::id(),
        }
    }

    /// Open a restore journal at an explicit path with a custom `host_pid` (for tests or watchdogs).
    #[must_use]
    pub fn at_path(path: PathBuf, host_pid: u32) -> Self {
        Self { path, host_pid }
    }

    /// Full filesystem path to the journal file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_locked(&self) -> io::Result<Option<RestoreJournalData>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let data: RestoreJournalData = serde_json::from_slice(&bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Some(data))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn save_locked(&self, windows: &[SavedWindowFrame]) -> io::Result<()> {
        if windows.is_empty() {
            return self.clear_locked();
        }
        if let Some(parent) = self.path.parent() {
            platform::files::private_dir(parent)?;
        }
        let payload = RestoreJournalData {
            version: RESTORE_JOURNAL_VERSION,
            host_pid: self.host_pid,
            windows: windows.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        platform::files::write_private(&self.path, &bytes)
    }

    fn clear_locked(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Load the current journal from disk, returning `Ok(None)` if no journal exists.
    pub fn load(&self) -> io::Result<Option<RestoreJournalData>> {
        let lock = lock_for_path(&self.path);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_locked()
    }

    /// Atomically replace the journal file with `windows` (mode `0600` on Unix / owner DACL on Windows).
    ///
    /// If `windows` is empty, removes the journal file cleanly.
    pub fn save(&self, windows: &[SavedWindowFrame]) -> io::Result<()> {
        let lock = lock_for_path(&self.path);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.save_locked(windows)
    }

    /// Insert or update a single [`SavedWindowFrame`] keyed by `(native_wid, pid)` and persist atomically.
    pub fn upsert(&self, frame: SavedWindowFrame) -> io::Result<()> {
        let lock = lock_for_path(&self.path);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut windows = match self.load_locked()? {
            Some(data) if data.host_pid == self.host_pid => data.windows,
            _ => Vec::new(),
        };
        if let Some(existing) = windows
            .iter_mut()
            .find(|w| w.native_wid == frame.native_wid && w.pid == frame.pid)
        {
            *existing = frame;
        } else {
            windows.push(frame);
        }
        self.save_locked(&windows)
    }

    /// Remove the saved frame for `(native_wid, pid)`, deleting the file if no entries remain.
    pub fn remove(&self, native_wid: u64, pid: u32) -> io::Result<Option<SavedWindowFrame>> {
        let lock = lock_for_path(&self.path);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(mut data) = self.load_locked()? else {
            return Ok(None);
        };
        if data.host_pid != self.host_pid {
            return Ok(None);
        }
        let Some(idx) = data
            .windows
            .iter()
            .position(|w| w.native_wid == native_wid && w.pid == pid)
        else {
            return Ok(None);
        };
        let removed = data.windows.remove(idx);
        self.save_locked(&data.windows)?;
        Ok(Some(removed))
    }

    /// Delete the restore journal file if it exists.
    pub fn clear(&self) -> io::Result<()> {
        let lock = lock_for_path(&self.path);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.clear_locked()
    }

    /// Delete the restore journal file ONLY if its on-disk `host_pid` matches `expected_host_pid`.
    ///
    /// Returns `Ok(true)` if a matching journal was deleted, or `Ok(false)` if the file
    /// was absent or already owned by a different host process (preventing a slow startup
    /// sweep from deleting a newly started live host's journal).
    pub fn clear_if_host_pid(&self, expected_host_pid: u32) -> io::Result<bool> {
        let lock = lock_for_path(&self.path);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(data) = self.load_locked()? else {
            return Ok(false);
        };
        if data.host_pid != expected_host_pid {
            return Ok(false);
        }
        self.clear_locked()?;
        Ok(true)
    }

    /// Inspect the journal for orphaned entries left by a dead host process.
    ///
    /// Returns `Ok(Some(data))` only when a journal exists, its `host_pid` differs from
    /// the current process, and `platform::process::pid_alive(data.host_pid)` is `false`.
    /// Call [`Self::clear_if_host_pid`] after successfully restoring those windows.
    pub fn read_stale(&self) -> io::Result<Option<RestoreJournalData>> {
        self.read_stale_with(platform::process::pid_alive)
    }

    /// Testable variant of [`Self::read_stale`] accepting a custom PID-liveness predicate.
    pub fn read_stale_with(
        &self,
        is_alive: impl Fn(u32) -> bool,
    ) -> io::Result<Option<RestoreJournalData>> {
        let lock = lock_for_path(&self.path);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(data) = self.load_locked()? else {
            return Ok(None);
        };
        if data.host_pid == self.host_pid || is_alive(data.host_pid) {
            return Ok(None);
        }
        Ok(Some(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_frame(wid: u64, pid: u32) -> SavedWindowFrame {
        SavedWindowFrame {
            native_wid: wid,
            pid,
            x: 120.0,
            y: 140.0,
            width: 640.0,
            height: 480.0,
            display_id: 1,
            was_minimized: true,
            vdd_activated: true,
        }
    }

    #[test]
    fn atomic_write_load_upsert_remove_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let journal = RestoreJournal::new(dir.path());
        assert_eq!(journal.load().unwrap(), None);

        let f1 = sample_frame(42, 1001);
        let f2 = SavedWindowFrame {
            native_wid: 99,
            pid: 1002,
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            display_id: 2,
            was_minimized: false,
            vdd_activated: false,
        };

        journal.upsert(f1.clone()).unwrap();
        journal.upsert(f2.clone()).unwrap();

        #[cfg(unix)]
        {
            let mode = platform::files::file_mode(journal.path()).unwrap();
            assert_eq!(mode, Some(0o600));
        }

        let loaded = journal.load().unwrap().expect("journal should exist");
        assert_eq!(loaded.version, RESTORE_JOURNAL_VERSION);
        assert_eq!(loaded.host_pid, std::process::id());
        assert_eq!(loaded.windows, vec![f1.clone(), f2.clone()]);

        // Upsert existing updates in place.
        let mut f1_updated = f1.clone();
        f1_updated.width = 700.0;
        journal.upsert(f1_updated.clone()).unwrap();
        assert_eq!(
            journal.load().unwrap().unwrap().windows,
            vec![f1_updated.clone(), f2.clone()]
        );

        // Removing both deletes the file.
        assert_eq!(journal.remove(42, 1001).unwrap(), Some(f1_updated));
        assert_eq!(journal.remove(99, 1002).unwrap(), Some(f2));
        assert!(!journal.path().exists());
        assert_eq!(journal.load().unwrap(), None);
    }

    #[test]
    fn stale_pid_sweep_detects_dead_host_and_ignores_live() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RESTORE_JOURNAL_FILE);

        let dead_writer = RestoreJournal::at_path(path.clone(), 999_001);
        dead_writer.upsert(sample_frame(42, 2000)).unwrap();

        let boot_reader = RestoreJournal::at_path(path, 999_002);
        // Live host -> ignored
        assert!(boot_reader.read_stale_with(|_| true).unwrap().is_none());
        // Dead host -> returned for restore sweep
        let stale = boot_reader
            .read_stale_with(|_| false)
            .unwrap()
            .expect("dead host journal should be surfaced");
        assert_eq!(stale.host_pid, 999_001);
        assert_eq!(stale.windows.len(), 1);
        assert!(stale.windows[0].was_minimized);
        assert!(stale.windows[0].vdd_activated);

        // Mismatched host_pid must NOT clear the journal.
        assert!(!boot_reader.clear_if_host_pid(999_999).unwrap());
        assert!(boot_reader.load().unwrap().is_some());

        // Matching host_pid clears it cleanly.
        assert!(boot_reader.clear_if_host_pid(999_001).unwrap());
        assert!(boot_reader.load().unwrap().is_none());
        assert!(!boot_reader.clear_if_host_pid(999_001).unwrap());
    }

    #[test]
    fn concurrent_upserts_are_serialized_without_lost_updates() {
        let dir = tempfile::tempdir().unwrap();
        let handles: Vec<_> = (0..8u64)
            .map(|i| {
                let d = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    let j = RestoreJournal::new(&d);
                    for k in 0..4u64 {
                        j.upsert(sample_frame(i * 100 + k, 5000 + i as u32))
                            .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let loaded = RestoreJournal::new(dir.path())
            .load()
            .unwrap()
            .expect("journal should exist");
        assert_eq!(loaded.windows.len(), 32);
    }
}
