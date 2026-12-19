//! Unified library items cache aggregating all 14 sources (`useLibraryItems.ts`).
//!
//! INVARIANT: Secrets are NEVER registered in `ALL_SOURCES`, never fetched here, never counted,
//! and `Event::SecretsEvents` is intentionally ignored.
//!
//! Owned by lane `library-core`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rune::Tx;

use crate::app::{Route, State};
use crate::bg::wake_keys;
use crate::composer_meta::money::now_ms;
use crate::library::router::{LibraryRoute, parse_view_path};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySourceState, all_sources, is_row_global, source_by_id,
};
use crate::panes::TileKind;
use crate::panes::lib_panes::tile_leaf;
use crate::wire;
use crate::wire::types::{DocKind, StreamControl};

/// Relative-time refresh interval while `/library` is mounted (`WakeKey::LIBRARY_AGO`).
const AGO_TICK_INTERVAL_SECS: u64 = 60;
const AGO_TICK_INTERVAL_MS: u64 = AGO_TICK_INTERVAL_SECS * 1_000;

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
    /// Cached counts by `LibraryItemType`, kept synchronized with `revision` so `view()` never
    /// rescans all 14 `Vec<LibraryRow>` unless a source revision changed.
    cached_counts: BTreeMap<LibraryItemType, usize>,
    cached_counts_revision: u64,
    cached_counts_valid: bool,
    /// True while `wake_keys::LIBRARY_AGO` is armed (only when `/library` is mounted).
    ago_armed: bool,
    last_ago_tick_ms: u64,
}

pub fn start(s: &mut State) {
    if s.library.items.now_ms == 0 && !rune::is_headless() {
        s.library.items.now_ms = now_ms();
    }
}

/// Kick off initial `fetch()` across all 14 registered sources (idempotent; skips already-started
/// sources). Never fetches secrets.
pub fn ensure_loaded(s: &mut State) {
    if s.library.items.now_ms == 0 && !rune::is_headless() {
        s.library.items.now_ms = now_ms();
    }
    if s.library.items.started {
        sync_cached_counts(s);
        return;
    }
    s.library.items.started = true;
    for &src in all_sources() {
        let id = src.source_id();
        let should_fetch = match s.library.items.by_source.get(id) {
            Some(st) => !st.loaded && !st.loading,
            None => true,
        };
        if should_fetch {
            {
                let entry = s.library.items.by_source.entry(id).or_default();
                entry.loading = true;
            }
            src.fetch(s);
        }
    }
    sync_cached_counts(s);
}

/// Force-refetch all 14 registered sources.
pub fn refresh_all(s: &mut State) {
    s.library.items.started = true;
    if !rune::is_headless() {
        s.library.items.now_ms = now_ms();
    }
    for &src in all_sources() {
        let id = src.source_id();
        {
            let entry = s.library.items.by_source.entry(id).or_default();
            entry.loading = true;
            entry.error = None;
        }
        src.fetch(s);
    }
    sync_cached_counts(s);
}

/// Refetch a single source by `source_id` (invalidating only that source's cache).
pub fn refresh_source(s: &mut State, source_id: &'static str) {
    let Some(src) = source_by_id(source_id) else {
        return;
    };
    {
        let entry = s.library.items.by_source.entry(source_id).or_default();
        entry.loading = true;
        entry.error = None;
    }
    src.fetch(s);
    sync_cached_counts(s);
}

/// React to live engine events by invalidating and refetching ONLY the affected source(s)
/// when the library store has been started. Secrets events are intentionally ignored.
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    if !s.library.items.started {
        return;
    }

    match ev {
        wire::Event::DocumentChanged(doc_ev) => match doc_ev.kind {
            DocKind::Note => refresh_source(s, "notes"),
            DocKind::Board => refresh_source(s, "boards"),
            DocKind::Whiteboard => refresh_source(s, "whiteboards"),
            DocKind::Deck => refresh_source(s, "decks"),
            DocKind::Notebook | DocKind::Source => refresh_source(s, "notebooks"),
            DocKind::Knowledge => refresh_source(s, "knowledge"),
            DocKind::Artifact => refresh_source(s, "artifacts"),
            DocKind::MeetingNote => refresh_source(s, "meetings"),
            DocKind::AgentCharter | DocKind::TaskThread => {}
        },
        wire::Event::DecksChanged(_) => refresh_source(s, "decks"),
        wire::Event::KnowledgeChanged(_) => refresh_source(s, "knowledge"),
        wire::Event::MeetingEvents(_) => refresh_source(s, "meetings"),
        wire::Event::MeetingBriefs(_) => refresh_source(s, "briefs"),
        wire::Event::DocumentSources(_) => refresh_source(s, "notebooks"),
        wire::Event::AgentNotebookAsk(_) => refresh_source(s, "asks"),
        wire::Event::ArtifactShown(_) => refresh_source(s, "artifacts"),
        wire::Event::ArtifactPtyViewOpened(_) | wire::Event::ToolsJobs(_) => {
            refresh_source(s, "terminals");
            refresh_source(s, "terminal-history");
        }
        wire::Event::MeshEvents(_) | wire::Event::NodesEvents(_) => {
            refresh_source(s, "terminals");
        }
        wire::Event::RpcStream(StreamControl::Lagged(_)) => {
            refresh_all(s);
        }
        // Hard invariant: `Event::SecretsEvents` and all unrelated topics are ignored.
        _ => {}
    }
}

/// True when `/library` is currently mounted either in the main window (`Route::View`) or in an
/// open Trellis `TileKind::View` leaf.
fn is_library_mounted(s: &State) -> bool {
    if let Route::View(path) = &s.route
        && matches!(parse_view_path(path), LibraryRoute::Library { .. })
    {
        return true;
    }

    s.panes.tiles.values().any(|tile| {
        if tile.kind != TileKind::View {
            return false;
        }
        let leaf = tile_leaf(&tile.id);
        if !s.panes.leaves.iter().any(|l| l == &leaf) {
            return false;
        }
        let path = tile
            .props
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(tile.key.as_str());
        matches!(parse_view_path(path), LibraryRoute::Library { .. })
    })
}

/// Synchronize cached type counts if `revision` advanced since the last snapshot.
pub fn sync_cached_counts(s: &mut State) {
    let rev = s.library.items.revision;
    if s.library.items.cached_counts_valid && s.library.items.cached_counts_revision == rev {
        return;
    }
    let counts = compute_counts_by_type(&s.library.items.by_source);
    s.library.items.cached_counts = counts;
    s.library.items.cached_counts_revision = rev;
    s.library.items.cached_counts_valid = true;
}

/// Arm or disarm the 60 s `LIBRARY_AGO` relative-time ticker strictly when `/library` is mounted.
/// Never wakes idle windows; no-op timer in headless snapshot mode.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    sync_cached_counts(s);

    if rune::is_headless() {
        return false;
    }

    if !is_library_mounted(s) {
        if s.library.items.ago_armed {
            tx.cancel_wake(wake_keys::LIBRARY_AGO);
            s.library.items.ago_armed = false;
        }
        return false;
    }

    let current_ms = now_ms();
    if !s.library.items.ago_armed {
        s.library.items.ago_armed = true;
        s.library.items.last_ago_tick_ms = current_ms;
        tx.wake_after_key(
            wake_keys::LIBRARY_AGO,
            Duration::from_secs(AGO_TICK_INTERVAL_SECS),
        );
        if s.library.items.now_ms == 0 {
            s.library.items.now_ms = current_ms;
            return true;
        }
        return false;
    }

    if current_ms.saturating_sub(s.library.items.last_ago_tick_ms) >= AGO_TICK_INTERVAL_MS {
        s.library.items.now_ms = current_ms;
        s.library.items.last_ago_tick_ms = current_ms;
        tx.wake_after_key(
            wake_keys::LIBRARY_AGO,
            Duration::from_secs(AGO_TICK_INTERVAL_SECS),
        );
        return true;
    }

    false
}

/// Flattened list of all loaded rows across every registered source in registration order
/// (excluding secrets by construction).
pub fn all_rows(s: &State) -> Vec<&LibraryRow> {
    let mut out = Vec::new();
    for &src in all_sources() {
        if let Some(st) = s.library.items.by_source.get(src.source_id()) {
            out.extend(st.rows.iter());
        }
    }
    out
}

/// Flattened rows filtered by the active Space lens (keeping global sources such as `skills` and
/// live/node `terminals`), mirroring `useLibraryItems.ts`.
pub fn lens_rows<'a>(s: &'a State, space_projects: Option<&[String]>) -> Vec<&'a LibraryRow> {
    let Some(allowed) = space_projects else {
        return all_rows(s);
    };

    let mut out = Vec::new();
    for &src in all_sources() {
        let Some(st) = s.library.items.by_source.get(src.source_id()) else {
            continue;
        };
        let skip_lens = src.is_global();
        for row in &st.rows {
            if skip_lens || is_row_global(row) {
                out.push(row);
                continue;
            }
            if let Some(proj) = row
                .project
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                && allowed.iter().any(|a| a.trim() == proj)
            {
                out.push(row);
            }
        }
    }
    out
}

fn compute_counts_by_type(
    by_source: &BTreeMap<&'static str, LibrarySourceState>,
) -> BTreeMap<LibraryItemType, usize> {
    let mut counts = BTreeMap::new();
    for &ty in LibraryItemType::ALL {
        counts.insert(ty, 0usize);
    }
    for &src in all_sources() {
        if let Some(st) = by_source.get(src.source_id()) {
            for row in &st.rows {
                *counts.entry(row.item_type).or_insert(0) += 1;
            }
        }
    }
    counts
}

/// Live count per [`LibraryItemType`] for the multi-select chip bar (strictly non-secret types).
/// Returns the revision-cached counts when up to date so `view()` avoids rescanning all sources.
pub fn counts_by_type(s: &State) -> BTreeMap<LibraryItemType, usize> {
    if s.library.items.cached_counts_valid
        && s.library.items.cached_counts_revision == s.library.items.revision
    {
        return s.library.items.cached_counts.clone();
    }
    compute_counts_by_type(&s.library.items.by_source)
}

/// True while initial load is in progress (at least one source loading and zero rows loaded yet).
pub fn is_initial_loading(s: &State) -> bool {
    let mut any_loading = false;
    let mut any_rows = false;
    for st in s.library.items.by_source.values() {
        if st.loading {
            any_loading = true;
        }
        if !st.rows.is_empty() {
            any_rows = true;
        }
    }
    any_loading && !any_rows
}

/// True when any source is currently loading or refreshing in the background.
pub fn is_any_fetching(s: &State) -> bool {
    s.library.items.by_source.values().any(|st| st.loading)
}

/// Return `(source_id, error_message)` pairs for every source that reported a fetch error,
/// allowing inline per-source error indicators without blocking the other 13 sources.
pub fn source_errors(s: &State) -> Vec<(&'static str, &str)> {
    let mut out = Vec::new();
    for &src in all_sources() {
        let id = src.source_id();
        if let Some(st) = s.library.items.by_source.get(id)
            && let Some(err) = st.error.as_deref()
        {
            out.push((id, err));
        }
    }
    out
}

/// Session ID → trimmed project name map from `s.sidebar.store.sessions`, matching
/// `projectsBySession` in `useLibraryItems.ts`.
pub fn projects_by_session(s: &State) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for sess in &s.sidebar.store.sessions {
        if let Some(proj) = sess.project.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            map.insert(sess.id.clone(), proj.to_string());
        }
    }
    map
}

/// Known project choices (union of workspace projects, styled projects, and projects seen on
/// loaded library rows, filtered by `space_projects` when active, sorted case-insensitively).
pub fn known_projects(s: &State, space_projects: Option<&[String]>) -> Vec<String> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let mut insert = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(allowed) = space_projects
            && !allowed.iter().any(|a| a.trim() == trimmed)
        {
            return;
        }
        seen.entry(trimmed.to_lowercase())
            .or_insert_with(|| trimmed.to_string());
    };

    for proj in &s.pickers.projects {
        if proj.status != "archived" {
            insert(&proj.name);
        }
    }
    for key in s.pickers.project_styles.keys() {
        insert(key);
    }
    for st in s.library.items.by_source.values() {
        for row in &st.rows {
            if let Some(p) = row.project.as_deref() {
                insert(p);
            }
        }
    }

    let mut out: Vec<String> = seen.into_values().collect();
    out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    out
}

/// Deduplicated list of available [`LibraryItemType`]s in canonical registration order.
pub fn available_types(_s: &State) -> Vec<LibraryItemType> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for &src in all_sources() {
        let ty = src.item_type();
        if seen.insert(ty) {
            out.push(ty);
        }
    }
    out
}
