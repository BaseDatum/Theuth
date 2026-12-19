//! Port of `crates/desktop/ui/src/lib/tile-arrival.ts`: brief accent arrival pulse when a
//! tile is newly opened or revealed in an existing panel.
//! Owned by lane `panes-adapter-core`.

use crate::app::State;

pub const ARRIVAL_MS: f64 = 900.0;

pub fn mark_arrived(s: &mut State, tile_id: &str, now_ms: f64) {
    todo!("panes-adapter-core: lib_tile_arrival::mark_arrived")
}

pub fn arrival_progress(s: &State, tile_id: &str, now_ms: f64) -> Option<f32> {
    todo!("panes-adapter-core: lib_tile_arrival::arrival_progress")
}
