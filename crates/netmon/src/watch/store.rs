//! [`WatchEngine`]: atomic `<data_dir>/netmon/watch.json` persistence, rule CRUD, and tick evaluation
//! coordinator (design 251 C6, Part C FC4, lane `L4-watch-sensor`).
//!
//! Frozen contract: lane `L4-watch-sensor` owns this file.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::types::{WatchEvent, WatchFile, WatchRule};

use super::WatchTick;

/// Cooldown suppressing identical `(rule, signature)` re-fires across consecutive 1 s ticks.
pub const DEDUP_COOLDOWN_MS: i64 = 60_000;

/// Owns `<data_dir>/netmon/watch.json` and coordinates per-tick watch rule evaluation.
pub struct WatchEngine {
    path: PathBuf,
    guard: Mutex<()>,
    dedup: Mutex<HashMap<(String, String), i64>>,
}

impl WatchEngine {
    /// Create a watch engine storing rules and events at `<data_dir>/netmon/watch.json`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: crate::netmon_dir(data_dir).join(super::WATCH_FILE),
            guard: Mutex::new(()),
            dedup: Mutex::new(HashMap::new()),
        }
    }

    /// Path to `watch.json`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load `watch.json`, returning [`WatchFile::default`] when the file does not exist yet.
    pub fn load(&self) -> anyhow::Result<WatchFile> {
        let _lock = lock(&self.guard);
        self.load_unlocked()
    }

    /// Validate and upsert `rule` by `rule.name`, persisting atomically. Returns the updated [`WatchFile`].
    pub fn arm(&self, rule: WatchRule) -> anyhow::Result<WatchFile> {
        validate_rule_name(&rule.name)?;
        let _lock = lock(&self.guard);
        let mut file = self.load_unlocked()?;
        if let Some(existing) = file.rules.iter_mut().find(|r| r.name == rule.name) {
            *existing = rule.clone();
        } else {
            file.rules.push(rule.clone());
        }
        lock(&self.dedup).retain(|(r, _), _| r != &rule.name);
        self.save_unlocked(&file)?;
        Ok(file)
    }

    /// Remove the rule named `name`, persisting atomically. Returns `(was_present, updated_file)`.
    pub fn disarm(&self, name: &str) -> anyhow::Result<(bool, WatchFile)> {
        let _lock = lock(&self.guard);
        let mut file = self.load_unlocked()?;
        let before = file.rules.len();
        file.rules.retain(|r| r.name != name);
        let removed = file.rules.len() < before;
        if removed {
            lock(&self.dedup).retain(|(r, _), _| r != name);
            self.save_unlocked(&file)?;
        }
        Ok((removed, file))
    }

    /// Recent events (newest first, optional `rule` filter, capped at `limit`).
    pub fn events(&self, rule: Option<&str>, limit: usize) -> anyhow::Result<Vec<WatchEvent>> {
        let file = self.load()?;
        let out = file
            .events
            .iter()
            .rev()
            .filter(|e| rule.is_none_or(|want| e.rule == want))
            .take(limit)
            .cloned()
            .collect();
        Ok(out)
    }

    /// Evaluate all armed, unmuted rules against `tick`, append any new events (pruning `> MAX_WATCH_EVENTS`
    /// and older than `WATCH_EVENT_TTL_MS`), persist atomically when changed, and return newly fired events.
    pub fn evaluate_tick(&self, tick: &WatchTick<'_>) -> anyhow::Result<Vec<WatchEvent>> {
        let _lock = lock(&self.guard);
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let mut file = self.load_unlocked()?;
        if file.rules.is_empty() {
            return Ok(Vec::new());
        }

        let mut added = Vec::new();
        {
            let mut dedup = lock(&self.dedup);
            dedup.retain(|_, last_ts| {
                let age = tick.now_ms.saturating_sub(*last_ts);
                (0..DEDUP_COOLDOWN_MS).contains(&age)
            });

            for rule in &file.rules {
                for mut ev in super::eval::evaluate_rule(rule, tick) {
                    let sig = dedup_signature(&ev);
                    let key = (ev.rule.clone(), sig);
                    if let Some(&last_ts) = dedup.get(&key) {
                        let age = tick.now_ms.saturating_sub(last_ts);
                        if (0..DEDUP_COOLDOWN_MS).contains(&age) {
                            continue;
                        }
                    }
                    dedup.insert(key, tick.now_ms);
                    ev.id = super::ulid::generate(tick.now_ms);
                    ev.ts = tick.now_ms;
                    added.push(ev);
                }
            }
        }

        if added.is_empty() {
            return Ok(Vec::new());
        }

        file.events.extend(added.iter().cloned());
        let cutoff = tick.now_ms.saturating_sub(super::WATCH_EVENT_TTL_MS);
        file.events.retain(|e| e.ts >= cutoff);
        if file.events.len() > super::MAX_WATCH_EVENTS {
            let drop_n = file.events.len() - super::MAX_WATCH_EVENTS;
            file.events.drain(..drop_n);
        }
        self.save_unlocked(&file)?;
        Ok(added)
    }

    fn load_unlocked(&self) -> anyhow::Result<WatchFile> {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(WatchFile::default()),
            Err(e) => return Err(e.into()),
        };
        if raw.trim().is_empty() {
            return Ok(WatchFile::default());
        }
        let mut file: WatchFile = serde_json::from_str(&raw)?;
        if file.version == 0 {
            file.version = 1;
        }
        Ok(file)
    }

    fn save_unlocked(&self, file: &WatchFile) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = format_watch_file(file)?;
        let tmp = self
            .path
            .with_file_name(format!("{}.tmp.{}", super::WATCH_FILE, std::process::id()));
        let write_res = (|| -> anyhow::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, &self.path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }
}

/// Validate a rule name: non-empty, `<= 64` chars, `[a-z0-9][a-z0-9_-]*`.
pub fn validate_rule_name(name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(!name.is_empty(), "watch rule name must not be empty");
    anyhow::ensure!(
        name.len() <= 64,
        "watch rule name `{name}` exceeds 64 bytes"
    );
    let bytes = name.as_bytes();
    anyhow::ensure!(
        bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit(),
        "watch rule name `{name}` must start with a lowercase letter or digit [a-z0-9]"
    );
    anyhow::ensure!(
        bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-'),
        "watch rule name `{name}` must contain only [a-z0-9_-]"
    );
    Ok(())
}

fn dedup_signature(ev: &WatchEvent) -> String {
    format!(
        "{}|{}|{}",
        ev.title,
        ev.host.as_deref().unwrap_or(""),
        ev.process.as_deref().unwrap_or("")
    )
}

/// Format `watch.json` with one rule/event per line so it stays human-readable, compact, and
/// well within `read_file`'s line-length and line-count bounds.
fn format_watch_file(file: &WatchFile) -> anyhow::Result<String> {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"version\": {},\n", file.version));
    out.push_str("  \"rules\": [");
    if !file.rules.is_empty() {
        out.push('\n');
        for (i, r) in file.rules.iter().enumerate() {
            out.push_str("    ");
            out.push_str(&serde_json::to_string(r)?);
            if i + 1 < file.rules.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ");
    }
    out.push_str("],\n");
    out.push_str("  \"events\": [");
    if !file.events.is_empty() {
        out.push('\n');
        for (i, e) in file.events.iter().enumerate() {
            out.push_str("    ");
            out.push_str(&serde_json::to_string(e)?);
            if i + 1 < file.events.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ");
    }
    out.push_str("]\n}\n");
    Ok(out)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
