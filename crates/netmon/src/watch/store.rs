//! [`WatchEngine`]: atomic `<data_dir>/netmon/watch.json` persistence, rule CRUD, and tick evaluation
//! coordinator (design 251 C6, Part C FC4, lane `L4-watch-sensor`).
//!
//! Frozen contract: lane `L4-watch-sensor` owns this file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::types::{WatchEvent, WatchFile, WatchRule};

use super::WatchTick;

/// Owns `<data_dir>/netmon/watch.json` and coordinates per-tick watch rule evaluation.
pub struct WatchEngine {
    path: PathBuf,
    _guard: Mutex<()>,
}

impl WatchEngine {
    /// Create a watch engine storing rules and events at `<data_dir>/netmon/watch.json`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: crate::netmon_dir(data_dir).join(super::WATCH_FILE),
            _guard: Mutex::new(()),
        }
    }

    /// Path to `watch.json`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load `watch.json`, returning [`WatchFile::default`] when the file does not exist yet.
    pub fn load(&self) -> anyhow::Result<WatchFile> {
        todo!("lane L4-watch-sensor")
    }

    /// Validate and upsert `rule` by `rule.name`, persisting atomically. Returns the updated [`WatchFile`].
    pub fn arm(&self, _rule: WatchRule) -> anyhow::Result<WatchFile> {
        todo!("lane L4-watch-sensor")
    }

    /// Remove the rule named `name`, persisting atomically. Returns `(was_present, updated_file)`.
    pub fn disarm(&self, _name: &str) -> anyhow::Result<(bool, WatchFile)> {
        todo!("lane L4-watch-sensor")
    }

    /// Recent events (newest first, optional `rule` filter, capped at `limit`).
    pub fn events(&self, _rule: Option<&str>, _limit: usize) -> anyhow::Result<Vec<WatchEvent>> {
        todo!("lane L4-watch-sensor")
    }

    /// Evaluate all armed, unmuted rules against `tick`, append any new events (pruning `> MAX_WATCH_EVENTS`
    /// and older than `WATCH_EVENT_TTL_MS`), persist atomically when changed, and return newly fired events.
    pub fn evaluate_tick(&self, _tick: &WatchTick<'_>) -> anyhow::Result<Vec<WatchEvent>> {
        todo!("lane L4-watch-sensor")
    }
}

/// Validate a rule name: non-empty, `<= 64` chars, `[a-z0-9][a-z0-9_-]*`.
pub fn validate_rule_name(_name: &str) -> anyhow::Result<()> {
    todo!("lane L4-watch-sensor")
}
