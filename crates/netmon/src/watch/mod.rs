//! Watch rules (phase 3, design 251 Part C FC4): rule evaluation every actor tick and atomic
//! `<data_dir>/netmon/watch.json` persistence read by the `net_watch.py` Monty sensor.
//!
//! Shared contract file: owned by the frozen contract; lane `L4-watch-sensor` owns the submodules
//! (`ulid`, `store`, `eval`, `tests`) and `tools/watch.rs`.

use crate::enrich::Enrich;
use crate::store::{SeenKind, Store};
use crate::types::{Finding, SocketRow};

pub mod eval;
pub mod store;
pub mod ulid;

#[cfg(test)]
mod tests;

pub use store::WatchEngine;

/// File name under `<data_dir>/netmon/` holding armed watch rules and the 500-event ring.
pub const WATCH_FILE: &str = "watch.json";
/// Maximum number of watch events retained in `watch.json` (251 C6).
pub const MAX_WATCH_EVENTS: usize = 500;
/// Maximum age of retained watch events in milliseconds (7 days, 251 C6).
pub const WATCH_EVENT_TTL_MS: i64 = 7 * 86_400_000;
/// Built-in Monty sensor filename installed by `SensorRunner::install_builtins`.
pub const SENSOR_NAME: &str = "net_watch.py";

/// One tick's inputs handed from [`crate::NetmonActor::tick_at`] to [`WatchEngine::evaluate_tick`].
pub struct WatchTick<'a> {
    /// Current tick timestamp, unix ms.
    pub now_ms: i64,
    /// Oldest stored history timestamp, unix ms (`None` if no history yet).
    pub history_since: Option<i64>,
    /// Current socket snapshot.
    pub sockets: &'a [SocketRow],
    /// DNS/traffic findings emitted during this tick.
    pub new_findings: &'a [Finding],
    /// Sightings recorded during this tick `(kind, key, ts, first_process)`.
    pub sightings: &'a [(SeenKind, String, i64, Option<String>)],
    /// Enricher for IP/domain/country/ASN/threat-list lookups.
    pub enrich: &'a dyn Enrich,
    /// Store handle when available (for `first_seen` checks in learning-window / new rules).
    pub store: Option<&'a Store>,
    /// Callback querying bytes over a rolling window: `(metric, window_ms, group_key) -> bytes`.
    /// Supported `metric` values: `"bytes_in"`, `"bytes_out"`, `"bytes_total"`.
    pub proc_bytes_window: &'a dyn Fn(&str, i64, &str) -> u64,
}
