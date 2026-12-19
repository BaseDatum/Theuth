//! Port of `crates/desktop/ui/src/lib/remote-start.ts`.
//!
//! Tracks sessions just created on another mesh machine until that machine is
//! heard from (its first event or session row) or `YOUNG_SECS` (30 s) elapses.

use std::collections::HashMap;

/// How long a chat created on another machine holds the composer before timing out (30 s).
pub const YOUNG_SECS: f64 = 30.0;

/// How long the first message to another machine waits for the follow stream (`LIVE_WAIT_MS`).
pub const LIVE_WAIT_SECS: f64 = 2.0;

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteStart {
    pub machine: String,
    /// Logical clock timestamp (seconds) when the remote session was created.
    pub started_at: f64,
    /// True once `FollowState { live: true }` arrived for this session.
    pub live: bool,
    pub unreachable: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RemoteStartStore {
    pub by: HashMap<String, RemoteStart>,
}

impl RemoteStartStore {
    /// Record that `session` was just created on `machine`.
    pub fn begin(&mut self, session: String, machine: String, now: f64) {
        self.by.insert(
            session,
            RemoteStart {
                machine,
                started_at: now,
                live: false,
                unreachable: false,
            },
        );
    }

    /// Mark `session`'s follow stream live.
    pub fn mark_live(&mut self, session: &str) {
        if let Some(entry) = self.by.get_mut(session) {
            entry.live = true;
        }
    }

    /// Mark `session` unreachable after retries ran out.
    pub fn mark_unreachable(&mut self, session: &str) {
        if let Some(entry) = self.by.get_mut(session) {
            entry.unreachable = true;
        }
    }

    /// Clear `session` once an event or session row arrived from its owning machine.
    pub fn forget(&mut self, session: &str) -> bool {
        self.by.remove(session).is_some()
    }

    /// Returns the machine name if `session` is currently tracked as starting on a remote machine.
    pub fn machine_for(&self, session: &str) -> Option<&str> {
        self.by.get(session).map(|e| e.machine.as_str())
    }

    /// Returns the machine name if `session` is still within `YOUNG_SECS` of creation.
    pub fn starting_machine(&self, session: &str, now: f64) -> Option<&str> {
        let entry = self.by.get(session)?;
        if now - entry.started_at < YOUNG_SECS {
            Some(entry.machine.as_str())
        } else {
            None
        }
    }

    /// Expire entries older than `YOUNG_SECS`; returns `true` if any expired.
    pub fn prune_expired(&mut self, now: f64) -> bool {
        let before = self.by.len();
        self.by.retain(|_, v| now - v.started_at < YOUNG_SECS);
        self.by.len() != before
    }
}
