//! UNF-25: WAL checkpoint results and WAL growth, watched.
//!
//! `PRAGMA wal_checkpoint(MODE)` does not fail when a reader is in the way: it
//! returns one row `(busy, log, checkpointed)`. `busy = 1` means a `RESTART` or
//! `TRUNCATE` gave up waiting for a reader; `checkpointed < log` means frames
//! after the oldest reader's snapshot stayed in the WAL. P50 (2026-12-18) ran
//! `wal_checkpoint(TRUNCATE)` every 10 min all day, discarded that row each time,
//! and its `sessions.sqlite-wal` grew to 68 GB behind one 8.7 h read statement
//! until the disk filled.
//!
//! [`WalWatch`] reads every result, logs it at `debug`, and warns (`tracing`
//! `WARN` plus a `startup.json` warning, see [`crate::startup::warning`]) when a
//! `TRUNCATE`/`RESTART` reports busy, when the WAL file is over
//! [`WAL_WARN_BYTES`], or when it grew past [`GROWTH_FLOOR_BYTES`] across
//! [`GROWTH_TICKS`] consecutive checkpoints. [`check_size`] is the same size
//! check for a database that is about to be opened.

use std::path::{Path, PathBuf};

/// A WAL file over this size draws a warning: checkpoints are not keeping up.
pub const WAL_WARN_BYTES: u64 = 1024 * 1024 * 1024;
/// Consecutive growing checkpoints (over [`GROWTH_FLOOR_BYTES`]) before a warning.
pub const GROWTH_TICKS: u32 = 3;
/// Growth below this is ordinary churn: the stores cap a reset WAL here
/// (`PRAGMA journal_size_limit = 67108864`).
pub const GROWTH_FLOOR_BYTES: u64 = 64 * 1024 * 1024;

/// A `wal_checkpoint` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Copy what no reader needs; never waits, never reports busy.
    Passive,
    /// Wait for the writer lock and copy every frame.
    Full,
    /// `Full`, then wait for readers so the next writer restarts the WAL.
    Restart,
    /// `Restart`, then truncate the WAL file to zero bytes.
    Truncate,
}

impl Mode {
    /// `PASSIVE`, `FULL`, `RESTART` or `TRUNCATE`.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Passive => "PASSIVE",
            Mode::Full => "FULL",
            Mode::Restart => "RESTART",
            Mode::Truncate => "TRUNCATE",
        }
    }

    /// The statement: `PRAGMA wal_checkpoint(<mode>)`.
    pub fn pragma(self) -> &'static str {
        match self {
            Mode::Passive => "PRAGMA wal_checkpoint(PASSIVE)",
            Mode::Full => "PRAGMA wal_checkpoint(FULL)",
            Mode::Restart => "PRAGMA wal_checkpoint(RESTART)",
            Mode::Truncate => "PRAGMA wal_checkpoint(TRUNCATE)",
        }
    }

    /// Whether this mode waits for readers (and so can report busy).
    fn waits_for_readers(self) -> bool {
        matches!(self, Mode::Restart | Mode::Truncate)
    }
}

/// The row `PRAGMA wal_checkpoint` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// The checkpoint could not finish: a reader (or writer) was in the way.
    pub busy: bool,
    /// Frames in the WAL (`-1` when the database is not in WAL mode).
    pub log: i64,
    /// Frames copied into the database file (`-1` when not in WAL mode).
    pub checkpointed: i64,
}

impl Checkpoint {
    /// From the three columns, in SQLite's order.
    pub fn from_row(busy: i64, log: i64, checkpointed: i64) -> Self {
        Checkpoint {
            busy: busy != 0,
            log,
            checkpointed,
        }
    }

    /// Every WAL frame is in the database file and nothing was busy.
    pub fn complete(&self) -> bool {
        !self.busy && self.checkpointed >= self.log
    }
}

/// `<db>-wal`.
pub fn wal_path(db: &Path) -> PathBuf {
    let mut os = db.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

/// Size of `<db>-wal`; `None` when it does not exist.
pub fn wal_bytes(db: &Path) -> Option<u64> {
    std::fs::metadata(wal_path(db)).ok().map(|m| m.len())
}

/// Something a checkpoint result or a WAL size says is wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// A `RESTART`/`TRUNCATE` checkpoint reported busy.
    Busy {
        /// The checkpoint's mode.
        mode: Mode,
        /// Frames in the WAL.
        log: i64,
        /// Frames copied into the database file.
        checkpointed: i64,
    },
    /// The WAL file is over [`WAL_WARN_BYTES`].
    Oversize {
        /// The WAL file's size.
        bytes: u64,
    },
    /// The WAL grew across `ticks` consecutive checkpoints.
    Growing {
        /// The WAL file's size.
        bytes: u64,
        /// Consecutive growing checkpoints.
        ticks: u32,
    },
}

impl Finding {
    /// Stable key of this kind of finding for `label` (dedups `startup.json`).
    pub fn key(&self, label: &str) -> String {
        let kind = match self {
            Finding::Busy { .. } => "busy",
            Finding::Oversize { .. } => "oversize",
            Finding::Growing { .. } => "growing",
        };
        format!("wal:{label}:{kind}")
    }

    /// One line for the log and `startup.json`.
    pub fn message(&self, label: &str, wal: Option<u64>) -> String {
        let size = wal.map_or_else(|| "absent".to_owned(), crate::fmt::bytes);
        match self {
            Finding::Busy {
                mode,
                log,
                checkpointed,
            } => format!(
                "{label}: wal_checkpoint({}) reported busy ({checkpointed} of {log} frames copied, \
                 WAL {size}); a long read transaction is keeping the WAL from being reset",
                mode.as_str()
            ),
            Finding::Oversize { bytes } => format!(
                "{label}-wal is {} (warning limit {}): checkpoints are not keeping up; \
                 a long read transaction is likely pinning it",
                crate::fmt::bytes(*bytes),
                crate::fmt::bytes(WAL_WARN_BYTES)
            ),
            Finding::Growing { bytes, ticks } => format!(
                "{label}-wal grew across {ticks} consecutive checkpoints to {}; \
                 a long read transaction is likely keeping it from being reset",
                crate::fmt::bytes(*bytes)
            ),
        }
    }
}

/// Watches one database's checkpoints. Not thread-safe: one per maintenance loop.
#[derive(Debug)]
pub struct WalWatch {
    label: String,
    db: PathBuf,
    last_bytes: Option<u64>,
    grew: u32,
}

impl WalWatch {
    /// `label` names the database in messages (`sessions.sqlite`); `db` is its path.
    pub fn new(label: impl Into<String>, db: impl Into<PathBuf>) -> Self {
        WalWatch {
            label: label.into(),
            db: db.into(),
            last_bytes: None,
            grew: 0,
        }
    }

    /// Record one checkpoint result: log it at `debug`, then warn (log and
    /// `startup.json`) on every finding. Returns the findings.
    pub fn observe(&mut self, mode: Mode, cp: Checkpoint) -> Vec<Finding> {
        let bytes = wal_bytes(&self.db);
        tracing::debug!(
            db = %self.label,
            mode = mode.as_str(),
            busy = cp.busy,
            log = cp.log,
            checkpointed = cp.checkpointed,
            wal_bytes = bytes,
            "wal checkpoint"
        );
        let findings = self.assess(mode, cp, bytes);
        for f in &findings {
            let msg = f.message(&self.label, bytes);
            tracing::warn!(db = %self.label, "{msg}");
            crate::startup::warning(&f.key(&self.label), &msg);
        }
        findings
    }

    /// The findings for one result and WAL size, updating the growth streak.
    pub fn assess(&mut self, mode: Mode, cp: Checkpoint, bytes: Option<u64>) -> Vec<Finding> {
        let mut out = Vec::new();
        if cp.busy && mode.waits_for_readers() {
            out.push(Finding::Busy {
                mode,
                log: cp.log,
                checkpointed: cp.checkpointed,
            });
        }
        let now = bytes.unwrap_or(0);
        let last = self.last_bytes.replace(now);
        let grew = last.is_some_and(|l| now > l);
        // A flat reading (the TRUNCATE right after a PASSIVE in one maintenance
        // tick) neither extends nor ends the streak; only a shrink ends it.
        if grew && now > GROWTH_FLOOR_BYTES {
            self.grew += 1;
        } else if last.is_some_and(|l| now < l) {
            self.grew = 0;
        }
        if now > WAL_WARN_BYTES {
            out.push(Finding::Oversize { bytes: now });
        }
        if grew && self.grew >= GROWTH_TICKS {
            out.push(Finding::Growing {
                bytes: now,
                ticks: self.grew,
            });
        }
        out
    }
}

/// Warn (log and `startup.json`) when `<db>-wal` is over [`WAL_WARN_BYTES`]
/// before the database is opened: replaying a huge WAL is what makes a start
/// time out (P50: "pool timed out while waiting for an open connection").
pub fn check_size(label: &str, db: &Path) -> Option<Finding> {
    let bytes = wal_bytes(db)?;
    if bytes <= WAL_WARN_BYTES {
        return None;
    }
    let f = Finding::Oversize { bytes };
    let msg = format!(
        "{} — opening {label} must first read the whole WAL, which can take minutes",
        f.message(label, Some(bytes))
    );
    tracing::warn!(db = %label, "{msg}");
    crate::startup::warning(&f.key(label), &msg);
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn complete_means_not_busy_and_every_frame_copied() {
        assert!(Checkpoint::from_row(0, 0, 0).complete());
        assert!(Checkpoint::from_row(0, 10, 10).complete());
        assert!(
            Checkpoint::from_row(0, -1, -1).complete(),
            "not in WAL mode"
        );
        assert!(!Checkpoint::from_row(1, 10, 10).complete());
        assert!(!Checkpoint::from_row(0, 10, 4).complete());
    }

    #[test]
    fn busy_counts_only_for_modes_that_wait_for_readers() {
        let mut w = WalWatch::new("t.sqlite", "/nonexistent/t.sqlite");
        let busy = Checkpoint::from_row(1, 10, 3);
        assert!(w.assess(Mode::Passive, busy, None).is_empty());
        assert_eq!(
            w.assess(Mode::Truncate, busy, None),
            vec![Finding::Busy {
                mode: Mode::Truncate,
                log: 10,
                checkpointed: 3
            }]
        );
    }

    #[test]
    fn growth_warns_after_consecutive_ticks_over_the_floor_and_resets() {
        let mut w = WalWatch::new("t.sqlite", "/nonexistent/t.sqlite");
        let ok = Checkpoint::from_row(0, 0, 0);
        // Growth under the floor is churn.
        assert!(w.assess(Mode::Passive, ok, Some(MIB)).is_empty());
        assert!(w.assess(Mode::Passive, ok, Some(10 * MIB)).is_empty());
        assert!(w.assess(Mode::Passive, ok, Some(100 * MIB)).is_empty());
        assert!(w.assess(Mode::Passive, ok, Some(200 * MIB)).is_empty());
        let f = w.assess(Mode::Passive, ok, Some(300 * MIB));
        assert_eq!(
            f,
            vec![Finding::Growing {
                bytes: 300 * MIB,
                ticks: 3
            }]
        );
        // A flat reading (TRUNCATE after PASSIVE in one tick) keeps the streak quietly.
        assert!(w.assess(Mode::Truncate, ok, Some(300 * MIB)).is_empty());
        assert_eq!(
            w.assess(Mode::Passive, ok, Some(400 * MIB)),
            vec![Finding::Growing {
                bytes: 400 * MIB,
                ticks: 4
            }]
        );
        // A shrink ends it.
        assert!(w.assess(Mode::Truncate, ok, Some(0)).is_empty());
        assert!(w.assess(Mode::Passive, ok, Some(100 * MIB)).is_empty());
    }

    #[test]
    fn oversize_warns_with_a_readable_message() {
        let mut w = WalWatch::new("sessions.sqlite", "/nonexistent/sessions.sqlite");
        let f = w.assess(
            Mode::Truncate,
            Checkpoint::from_row(1, 5, 0),
            Some(68 * 1024 * MIB),
        );
        assert_eq!(f.len(), 2);
        assert!(matches!(f[0], Finding::Busy { .. }));
        assert_eq!(
            f[1],
            Finding::Oversize {
                bytes: 68 * 1024 * MIB
            }
        );
        let msg = f[1].message("sessions.sqlite", Some(68 * 1024 * MIB));
        assert!(msg.starts_with("sessions.sqlite-wal is "), "{msg}");
        assert_eq!(f[1].key("sessions.sqlite"), "wal:sessions.sqlite:oversize");
    }

    #[test]
    fn check_size_reads_the_wal_file() {
        let d = std::env::temp_dir().join(format!("platform-wal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let db = d.join("x.sqlite");
        assert_eq!(check_size("x.sqlite", &db), None, "no WAL");
        let f = std::fs::File::create(wal_path(&db)).unwrap();
        f.set_len(WAL_WARN_BYTES + 1).unwrap(); // sparse
        drop(f);
        assert_eq!(
            check_size("x.sqlite", &db),
            Some(Finding::Oversize {
                bytes: WAL_WARN_BYTES + 1
            })
        );
        let _ = std::fs::remove_dir_all(d);
    }
}
