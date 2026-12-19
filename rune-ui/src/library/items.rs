//! Unified library items cache aggregating all 14 sources (`useLibraryItems.ts`).
//!
//! Owned by lane `library-core`.

use std::collections::BTreeMap;

use rune::Tx;

use crate::app::State;
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySourceState};
use crate::wire;

#[derive(Default)]
pub struct LibraryItemsState {
    /// Per-source loaded rows & status, keyed by `LibrarySource::source_id()`.
    pub by_source: BTreeMap<&'static str, LibrarySourceState>,
    /// Monotonically increasing revision bumped whenever any source's rows change.
    pub revision: u64,
    /// Last relative-time tick timestamp (ms) driven by `wake_keys::LIBRARY_AGO`.
    pub now_ms: u64,
    /// True once `ensure_loaded` has kicked off initial source fetches.
    pub started: bool,
}

pub fn start(_s: &mut State) {}

pub fn ensure_loaded(_s: &mut State) {
    todo!("lane library-core: trigger fetch() on all registered LibrarySource entries")
}

pub fn refresh_all(_s: &mut State) {
    todo!("lane library-core: force-refetch all sources")
}

pub fn refresh_source(_s: &mut State, _source_id: &'static str) {
    todo!("lane library-core: refetch one source by source_id")
}

pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}

/// Flattened slice of all loaded rows across every source (excluding secrets by construction).
pub fn all_rows(s: &State) -> Vec<&LibraryRow> {
    let mut out = Vec::new();
    for st in s.library.items.by_source.values() {
        out.extend(st.rows.iter());
    }
    out
}

/// Live count per `LibraryItemType` for the multi-select chip bar.
pub fn counts_by_type(_s: &State) -> BTreeMap<LibraryItemType, usize> {
    todo!("lane library-core: count loaded rows by LibraryItemType")
}
