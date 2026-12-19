# Lane `library-core` — Integrator Notes

Owned files edited:
- `rune-ui/src/library/router.rs`
- `rune-ui/src/library/sources_registry.rs`
- `rune-ui/src/library/filter.rs`
- `rune-ui/src/library/items.rs`
- `rune-ui/src/library/origin.rs`
- `rune-ui/src/library/grouping.rs`

## 1. Frozen Skeleton Seams Preserved Verbatim (vs. `CONTRACT.md` L.6.2 / Lane Brief Prose)

All existing skeleton type names, enum variants, struct fields, trait definitions, and function signatures were preserved verbatim so the other 31 parallel lanes compile cleanly without churn:

| Concept | Skeleton (preserved) | Lane brief / early prose | Notes |
| --- | --- | --- | --- |
| Item types enum | `LibraryItemType` (13 variants: `Artifact`, `Archive`, `Knowledge`, `Skill`, `Note`, `Board`, `Whiteboard`, `Deck`, `Terminal`, `Notebook`, `Ask`, `Meeting`, `Brief`) | 14 variants (`WebArchive`, `TerminalHistory`) | Matches React `librarySources.ts`: **14 sources** register across 13 `LibraryItemType`s (`terminals` and `terminal-history` both use `LibraryItemType::Terminal` with distinct `sub_type`s). **Secrets are strictly excluded.** |
| Host context | `ViewHost::FullWindow \| ViewHost::Tile { tile_id, host_session, is_first_panel, tiled }` | `ViewHost::Route \| ViewHost::Tile { tile_id }` | Preserved verbatim; `ViewHost::is_tiled()` and `ViewHost::host_session()` added as inherent methods. |
| Route parser | `parse_view_path(raw: &str) -> LibraryRoute` | `parse_route` | Kept `parse_view_path` verbatim and added `pub fn parse_route(raw: &str) -> LibraryRoute` forwarding alias. |
| Sort order | `LibrarySort::{UpdatedDesc, UpdatedAsc, TitleAsc, TitleDesc}` | `SortOrder` | Preserved verbatim (`UpdatedDesc` default, `?sort=oldest|name|name_desc`). |
| Updated window | `UpdatedWindow::{Today, Hours(u32), Days(u32)}` | `Today \| Days7 \| Days30` | Preserved verbatim; `<N>w` parses to `UpdatedWindow::Days(n.saturating_mul(7))`. |
| Parsed query | `ParsedFilter { tokens, free_text }` | `ParsedQuery` | Preserved verbatim; added `FilteredLibrary` + `apply_filter`. |
| Items cache | `LibraryItemsState` (`by_source`, `revision`, `now_ms`, `started`) | `LibraryItemsStore` | Preserved all `pub` fields verbatim and added private revision-synced count cache (`cached_counts`, `cached_counts_revision`, `cached_counts_valid`) + mount-gated `LIBRARY_AGO` timer flags. |
| Origin band | `LibraryOrigin` + `origin_back_band(s, cx, host)` | `OriginBack` + `view_origin_back` | Preserved verbatim; also exported `library_back_band` for unconditional Library sub-page bands (`SectionBand.tsx` `LibraryBackBand`). |

## 2. Optional Integrator Edits Outside Owned Files

None are strictly required for `library-core` itself, but check these three integration touchpoints when wiring the full surface:

### 2.1 `rune-ui/src/library/mod.rs` — Optional top-level re-exports
`rune-ui/src/library/mod.rs` currently re-exports:
```rust
pub use filter::{FilterToken, LibrarySort, OmniboxSuggestion, ParsedFilter, UpdatedWindow};
pub use origin::LibraryOrigin;
pub use router::{LibraryRoute, ViewHost, on_route_enter, parse_view_path, view_route};
pub use sources_registry::{
    LibraryItemType, LibraryRow, LibrarySource, LibrarySourceState, LibrarySubType, RowAction,
    RowStatusTone,
};
```
If any other lane imports `crate::library::{navigate_tile, tile_go_back, tile_can_go_back, set_tile_title, open_library_target, parse_route, origin_back_band, group_rows}` from the parent module rather than `crate::library::router::*` / `origin::*` / `grouping::*`, add to `rune-ui/src/library/mod.rs` (lines 48–54):
```rust
pub use grouping::{LibraryGroupBy, RowGroup, group_rows};
pub use origin::{LibraryOrigin, library_back_band, origin_back_band};
pub use router::{
    LibraryRoute, ViewHost, navigate_in_host, navigate_tile, on_route_enter, open_library_target,
    parse_route, parse_view_path, set_tile_title, tile_can_go_back, tile_go_back, view_route,
};
```

### 2.2 `rune-ui/src/app.rs` — Direct `app::navigate_view(s, "/library?sort=...", tx)` calls
In `rune-ui/src/app.rs` (`fn navigate`, lines 138–143), `on_route_enter` runs **before** `s.route = to`.
- All navigation through `router::navigate_in_host`, `router::navigate_tile`, `router::tile_go_back`, and `router::open_library_target` calls `apply_library_sort_param(s, &norm)` directly, so `?sort=` is restored cleanly.
- If a caller calls `crate::app::navigate_view(s, "/library?q=...&sort=name", tx)` directly (bypassing `router::*`), `LibraryRoute::Library { query }` carries `?q=` / `?type=` but not `?sort=`. If you want direct `app::navigate_view` callers to also apply `?sort=`, either:
  - add a `pub fn on_route_enter_raw` or call `crate::library::router::apply_library_sort_param` (making it `pub`) inside `app::navigate` when `to` is `Route::View(ref path)`, or
  - include `sort: Option<LibrarySort>` on `LibraryRoute::Library` (note: updating pattern matches across callers).

### 2.3 `rune-ui/src/library/omnibox.rs` — Keeping `OmniboxState::edit` synced on `/library?q=...` route entry
`router::apply_library_query_on_enter` updates only frozen `pub` fields (`s.library.ui.tokens`, `s.library.ui.free_text`, `s.library.omnibox.draft`, `s.library.ui.selected_index = None`). Because `omnibox.rs` added a private `pub(crate) edit: TextEdit` and `pub fn set_draft(s, value)`, the integrator may either:
- replace the `draft`/`free_text` assignments in `router::apply_library_query_on_enter` (lines 378–386) with `crate::library::omnibox::set_draft(s, parsed.free_text)` (and `set_draft(s, String::new())` on `None`), OR
- have `omnibox::view` reconcile `edit.text` when `edit.text != draft`.

### 2.4 `rune-ui/src/library/items.rs` — Source ID alignment verified
Checked every `const SOURCE_ID` across all 14 `rune-ui/src/library/sources/*.rs`:
`artifacts`, `web_archives`, `knowledge`, `skills`, `notes`, `boards`, `whiteboards`, `decks`, `terminals`, `terminal-history` (hyphenated — matched in `items::on_event`), `notebooks`, `asks`, `meetings`, `briefs`.

### 2.5 `rune-ui/src/library/origin.rs` — `origin_back_band` key uniqueness
When `ViewHost::FullWindow` and `header_toggle(...) == true`, `origin_back_band` renders `search_trigger(s, cx)` and `sidebar_toggle(s, cx)` (same pattern as `new_chat::header`, mutually exclusive with `Route::NewChat`). Inside `ViewHost::Tile`, `show_sidebar_lead` is always `false` and keys are scoped by `tile_id` (`library/origin-back/tile/{tile_id}/...`), so multiple simultaneous `TileKind::View` tiles never collide on keys.

## 3. Secrets Isolation Verification
- `LibraryItemType` contains strictly the 13 non-secret types across the 14 non-secret sources.
- `sources_registry::FORBIDDEN_TYPES` (`["secret", "secrets"]`) is rejected in `resolve_type_alias`, `resolve_sub_type`, `sub_types_for_type`, and `parse_view_path` (`/library?type=secret`).
- `items::on_event` explicitly ignores `Event::SecretsEvents`.
- `router::on_route_enter` clears `s.library.origin` on `LibraryRoute::Secrets`, and `navigate_in_host` / `open_library_target` never stamp or record Library return origin for `LibraryRoute::Secrets`.
