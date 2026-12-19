# Lane Notes: `library-ui`

Owned files implemented (zero `todo!()`, zero color literals, zero edits outside owned files):
- `rune-ui/src/library/page.rs`
- `rune-ui/src/library/overview.rs`
- `rune-ui/src/library/unified_library.rs`
- `rune-ui/src/library/omnibox.rs`
- `rune-ui/src/library/scrollable_chip_row.rs`
- `rune-ui/src/library/web_archive_grid.rs`

## Integrator Edits / Cross-Lane Handoffs

### 1. `WakeKey::LIBRARY_AGO` arming in `rune-ui/src/library/items.rs`
`rune-ui/src/library/mod.rs::poll` calls `items::poll | tools::poll | skills::poll` (it does not call a `unified_library::poll` hook). Ensure `library/items.rs::poll` arms `WakeKey::LIBRARY_AGO` at 60 s **only while `/library` is mounted** (either `Route::View(p)` with `p == "/library" || p.starts_with("/library?")` or an open `TileKind::View` tile pointing to `/library`) and refreshes `s.library.items.now_ms` so relative timestamps in `unified_library.rs` and `web_archive_grid.rs` stay live with zero off-route wakeups.

### 2. Hydrating `?q=` query & initial load in `rune-ui/src/library/router.rs::on_route_enter`
When `on_route_enter` handles `LibraryRoute::Library { query }`:
1. Call `crate::library::items::ensure_loaded(s)`.
2. If `let Some(q) = query`, parse with `crate::library::filter::parse_filter_input(q)`, assign `s.library.ui.tokens = parsed.tokens`, and call `crate::library::omnibox::set_draft(s, parsed.free_text)` so `s.library.omnibox.edit`, `s.library.omnibox.draft`, and `s.library.ui.free_text` remain in sync.

### 3. `omnibox::on_key` wiring
`rune-ui/src/library/mod.rs::on_key` calls `unified_library::on_key(s, k, tx)`, which delegates to `omnibox::on_key(s, k, tx)` first (handling global `/` focus and omnibox keyboard controls), and `omnibox::view` also binds `.on_input_key` directly on the `text_input`. No change to `mod.rs` is required.

### 4. `WebArchiveGrid` thumbnails (`rune-ui/src/library/sources/web_archives.rs`)
`web_archive_grid.rs` decodes `LibraryRow::thumbnail_b64` off-thread via `crate::bg::spawn_then` + `rune::raster_rgba_contain` and renders the wireframe document preview placeholder when `None` or decoding. `sources/web_archives.rs` currently initializes `thumbnail_b64: None` and stores `"thumbBlob"` in `tile_props`; populating `thumbnail_b64` (or wiring a lazy thumb blob fetch in `sources/web_archives.rs`) will immediately light up live card screenshots.

### 5. `LibrarySort` variants
`rune-ui/src/library/filter.rs` defines four `LibrarySort` variants: `UpdatedDesc`, `UpdatedAsc`, `TitleAsc`, `TitleDesc` (no `Type` sort variant). `unified_library.rs` keeps `LibrarySort` verbatim and exposes all four in the Sort `Select`. If a 5th `Type` sort option is desired, add `LibrarySort::TypeAsc` to `filter.rs` and a matching `SelectOption` to `unified_library.rs::render_filter_sort_bar`.

### 6. `UnifiedLibraryUiState` & `OmniboxState` private fields
All frozen `pub` fields and function signatures in `page.rs`, `overview.rs`, `unified_library.rs`, `omnibox.rs`, `scrollable_chip_row.rs`, and `web_archive_grid.rs` are preserved verbatim. Additional `pub(crate)` fields (all `Default`) were added for internal Rune `TextEdit` state, grouping toggle (`LibraryGrouping`), and in-flight create/delete guards.

### 7. Secrets / Vault isolation
Verified across all 6 files: `LibraryItemType::ALL` (13 types) excludes secrets, `omnibox::view` passes only `LibraryItemType::ALL` to `filter::get_omnibox_suggestions`, `overview::view` excludes Vault/Secrets, and `page::page_shell` mounts the isolated `VaultBand` with no back link to `/library` when on `/secrets` or `/vault`.

## Orchestrator review (parity — must fix)
1. **Sort** must be exactly the original's three options, `Sort: Updated` / `Sort: Name` / `Sort: Type` (`UnifiedLibrary.tsx` ~line 869–877). The port's `filter::LibrarySort` has four (`UpdatedDesc`, `UpdatedAsc`, `TitleAsc`, `TitleDesc`) and no Type. Change it to `Updated | Name | Type` and make the matching sort logic follow the original `filter` code.
2. **Grouping toggle** (`Flat` / `Date` / `Project`, `UnifiedLibraryUiState.grouping`, 28px group headers): the original has no grouping control (no `Flat` and no grouping in `UnifiedLibrary.tsx`). Remove it and render the flat list, as the original does.
