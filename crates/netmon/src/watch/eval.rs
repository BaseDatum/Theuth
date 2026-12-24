//! Watch rule evaluator for all 8 [`crate::types::WatchKind`] variants
//! (design 251 Part B §3.5, Part C FC4, lane `L4-watch-sensor`).
//!
//! Frozen contract: lane `L4-watch-sensor` owns this file.

use crate::types::{WatchEvent, WatchRule};

use super::WatchTick;

/// Evaluate one armed `rule` against `tick` and return any fired [`WatchEvent`]s
/// (already filtered by `rule.min_severity` and `rule.muted_until`).
pub fn evaluate_rule(_rule: &WatchRule, _tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    todo!("lane L4-watch-sensor")
}

/// Parse a human byte threshold like `"500MB"`, `"10GB"`, `"1024KB"`, `"512B"` into bytes.
pub fn parse_byte_threshold(_s: &str) -> anyhow::Result<u64> {
    todo!("lane L4-watch-sensor")
}
