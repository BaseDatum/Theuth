//! Port of `crates/desktop/ui/src/lib/tile-arrival.ts`: brief accent arrival pulse when a
//! tile is newly opened or revealed in an existing panel, plus per-surface arrival tracking
//! for agent-opened PTY, note, whiteboard, file, diff, and window views.
//! Owned by lane `panes-adapter-core`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::app::State;

/// Total duration (ms) of the brief accent arrival highlight pulse (`ARRIVAL_MS`).
pub const ARRIVAL_MS: f64 = 900.0;

/// Pending arrival timestamps for tile IDs that have been signaled before (or alongside)
/// their `TileRecord` insertion in `State::panes.tiles`.
fn pending_arrivals() -> &'static Mutex<HashMap<String, f64>> {
    static MAP: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record that `tile_id` just arrived (opened or revealed) at `now_ms`.
/// Updates `State::panes.tiles[tile_id].arrived_at_ms` when present and also caches the
/// timestamp in the pending arrival map so early signals are never lost.
pub fn mark_arrived(s: &mut State, tile_id: &str, now_ms: f64) {
    let ts = if now_ms > 0.0 {
        now_ms
    } else {
        crate::composer_meta::money::now_ms() as f64
    };
    if let Some(tile) = s.panes.tiles.get_mut(tile_id) {
        tile.arrived_at_ms = ts;
    }
    if let Ok(mut map) = pending_arrivals().lock() {
        map.insert(tile_id.to_owned(), ts);
    }
}

/// Returns the normalized arrival pulse progress in `0.0..1.0` while `tile_id` is within
/// [`ARRIVAL_MS`] of its arrival timestamp, or `None` once the pulse has elapsed.
pub fn arrival_progress(s: &State, tile_id: &str, now_ms: f64) -> Option<f32> {
    let arrived_at = s
        .panes
        .tiles
        .get(tile_id)
        .map(|t| t.arrived_at_ms)
        .filter(|&ts| ts > 0.0)
        .or_else(|| {
            pending_arrivals()
                .lock()
                .ok()
                .and_then(|map| map.get(tile_id).copied())
        })?;

    let elapsed = now_ms - arrived_at;
    if elapsed < 0.0 || elapsed >= ARRIVAL_MS {
        return None;
    }
    Some((elapsed / ARRIVAL_MS).clamp(0.0, 1.0) as f32)
}

/// Returns `true` if any tile currently has an active arrival pulse at `now_ms`, and prunes
/// expired pending arrival entries so `poll()` stays idle once animations settle.
pub fn tick_arrivals(s: &State, now_ms: f64) -> bool {
    let mut active = false;
    for tile in s.panes.tiles.values() {
        if tile.arrived_at_ms > 0.0 {
            let elapsed = now_ms - tile.arrived_at_ms;
            if (0.0..ARRIVAL_MS).contains(&elapsed) {
                active = true;
            }
        }
    }
    if let Ok(mut map) = pending_arrivals().lock() {
        map.retain(|_, &mut ts| {
            let elapsed = now_ms - ts;
            let alive = (0.0..ARRIVAL_MS).contains(&elapsed);
            if alive {
                active = true;
            }
            alive
        });
    }
    active
}

/// Consume and apply any pending arrival timestamp when a `TileRecord` is first materialized.
pub fn take_pending_arrival(tile_id: &str) -> Option<f64> {
    pending_arrivals()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(tile_id))
}

/// Mark arrival by tile leaf id (`tile:<id>` or bare `<id>`).
pub fn mark_leaf_arrived(s: &mut State, leaf_or_id: &str, now_ms: f64) {
    let id = leaf_or_id.strip_prefix("tile:").unwrap_or(leaf_or_id);
    mark_arrived(s, id, now_ms);
}

/// Clear cached pending arrivals (used by headless tests for determinism).
#[cfg(test)]
pub fn reset_arrivals() {
    if let Ok(mut map) = pending_arrivals().lock() {
        map.clear();
    }
}
