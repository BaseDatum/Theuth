//! Shared helpers for library sources (`components/library/sources/helpers.ts`).
//! Owned by lane `library-sources-a`.

use crate::app::State;
use crate::library::sources_registry::{LibraryRow, LibrarySourceState};

/// Helper to commit fetched rows for `source_id` and bump `State::library.items.revision`.
pub fn set_source_rows(s: &mut State, source_id: &'static str, rows: Vec<LibraryRow>) {
    let entry = s.library.items.by_source.entry(source_id).or_default();
    entry.loading = false;
    entry.loaded = true;
    entry.error = None;
    entry.rows = rows;
    s.library.items.revision = s.library.items.revision.wrapping_add(1);
}

pub fn set_source_loading(s: &mut State, source_id: &'static str) {
    let entry: &mut LibrarySourceState = s.library.items.by_source.entry(source_id).or_default();
    entry.loading = true;
}

pub fn set_source_error(s: &mut State, source_id: &'static str, msg: String) {
    let entry = s.library.items.by_source.entry(source_id).or_default();
    entry.loading = false;
    entry.error = Some(msg);
    s.library.items.revision = s.library.items.revision.wrapping_add(1);
}
