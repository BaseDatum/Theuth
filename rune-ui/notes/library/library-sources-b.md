# Lane `library-sources-b` — Integrator Notes

## Summary

Implemented all 8 owned library source modules in `rune-ui/src/library/sources/`:
- `whiteboards.rs` (`WhiteboardsSource`)
- `decks.rs` (`DecksSource`)
- `terminals.rs` (`TerminalsSource`)
- `terminal_history.rs` (`TerminalHistorySource`)
- `notebooks.rs` (`NotebooksSource`)
- `asks.rs` (`AsksSource`)
- `meetings.rs` (`MeetingsSource`)
- `briefs.rs` (`BriefsSource`)

All 8 sources strictly exclude Secrets.

## Frozen Seam & Contract Reconciliations

1. **`LibrarySource` trait (skeleton vs `CONTRACT.md` L.6.2 prose)**:
   - `CONTRACT.md` L.6.2 described an older draft trait (`kind`, `load`, `rows`, `open_row`, `delete_row`), whereas the actual frozen skeleton in `rune-ui/src/library/sources_registry.rs` and `rune-ui/src/library/sources/*.rs` uses:
     `source_id`, `item_type`, `aliases`, `sub_types`, `is_global`, `fetch`, `execute_action`.
   - Followed the frozen skeleton verbatim.

2. **`is_global()` overrides**:
   - Enabled `fn is_global(&self) -> bool { true }` on `TerminalsSource` (`terminals.rs`) and `BriefsSource` (`briefs.rs`), matching React's `global: true` so Space-lens filtering retains live/node terminals and briefs unless an explicit `project:` token is active.

3. **RPC method names verified against `rune-ui/src/wire/methods.rs`**:
   - **Decks delete**: No `methods::DeckDelete` exists on the wire; decks are backed by documents and deleted via `methods::DocDelete((deck_id,))` (matching React `decks.ts`).
   - **Live terminal close**: No `methods::TerminalClose` exists on the wire; live shells are closed via `methods::ShellClose((shell, engine_opt))` (matching `lib/liveTerminals.ts::endLiveTerminal`), treating `"not found"` / `"closed"` errors as already-gone success.

4. **Asks route (`/ask/<session>` vs `/notebooks/:nb/asks/:id`)**:
   - Both React (`asks.ts`: `to: '/ask/$session'`) and `rune-ui/src/library/router.rs` (`LibraryRoute::AskSession { session_id }` matching `/ask/<id>`) route asks to `/ask/<session>`.
   - `asks.rs` sets `route_path` to `/ask/<session>` so clicking or dragging an ask row opens the real viewer route, sets `tile_props["notebookId"]` to the first scope notebook, resolves parent notebook titles from `s.viewers.notebooks.list` for `subtitle`, and exposes a `"Open parent notebook"` custom action (`/notebooks/<nb>`) when the ask is scoped to a single notebook.

5. **`DeckSummary` wire fields vs React TypeScript `DeckSummary`**:
   - `rune-ui/src/wire/types/decks.rs::DeckSummary` does not carry `interval_secs`, `cron`, or `last_frame_at` (optional fields present in React's TS type).
   - `decks.rs` derives `status_label` and `status_tone` cleanly from `pending_rev`/`active_rev`, `DecksRuntimeState`, and `stale` (`Live`, `Paused`, `Stopped`, `Error`, `Awaiting your approval`, `Idle`, with ` · stale` suffix when `d.stale` is true), and maps `pinned: d.pin.is_some()`.

6. **`BriefList` wire type vs `s.viewers.meetings.briefs`**:
   - `methods::BriefList` returns `Vec<types::CachedBrief>`, whereas `s.viewers.meetings.briefs` is typed `Vec<types::Brief>`.
   - `briefs.rs` therefore does **not** write into `s.viewers.meetings.briefs` (it commits directly to `s.library.items.by_source["briefs"]`). If `viewers-meetings` wants cached briefs shared, unify `BriefsState` or keep `CachedBrief` alongside `Brief`.

7. **Meeting status labels**:
   - Mapped every `MeetingState` variant (`Recording`, `Paused`, `Starting`, `Processing` / `Processing · Transcribing|Diarizing|Aligning|Summarizing`, `Review`, `Ready` for `Done`, `Failed` for `Failed`, `None` for `Idle`). Note: React's `meetings.ts` omitted the badge when `state === 'Done'`; here `Done` maps to `status_label: Some("Ready")`, `status_tone: Some(RowStatusTone::Ok)` to satisfy the lane requirement (`"Recording"`, `"Processing"`, `"Ready"`). Adjust to `(None, None)` if integrator prefers hiding `"Ready"` pills on completed meetings.

8. **Notebooks delete**:
   - React `notebooks.ts` omitted `onDelete`, while our lane spec explicitly listed `methods::NotebookDelete`. `notebooks.rs` sets `can_delete: true` and wires `RowAction::Delete` to `methods::NotebookDelete((id, false))` (archive=false) with optimistic removal and refresh.

9. **Non-frozen helper independence**:
   - Each of our 8 files depends only on the 3 frozen helpers in `crate::library::sources::helpers` (`set_source_rows`, `set_source_loading`, `set_source_error`), plus existing frozen crate seams (`library::origin::set_origin`, `library::router`, `panes::tiles::open`, `panes::popout`, `composer::attach`, `status::store::push_notice`, `sidebar::create_terminal`).
   - During integration, the integrator may optionally deduplicate our per-file `open_route` / `open_in_pane` / `popout_row` / `push_toast` helpers against the newly added helpers in `crate::library::sources::helpers` (owned by `library-sources-a`), keeping our in-tile `ViewHost::Tile` navigation support and `Route::Session` switch when opening a pane from `Route::View`.

## Optional Cross-Lane Follow-Ups for Integrator

- **Tile kind `Deck` viewer**: `rune-ui/src/panes/tiles/kinds/` currently has `whiteboard.rs`, `terminals.rs`, and `view.rs`, but no `deck.rs` tile kind module yet (check `panes/tiles/registry.rs` routing for `TileKind::Deck`). `decks.rs` populates `tile_props` with `"deckId"`, `"deck_id"`, `"id"`, and `"path"` so both `TileKind::Deck` and `View`-style handlers work seamlessly.
- **Event-driven invalidation (`library/items.rs`)**: Ensure `items.rs::on_event` refreshes:
  - `"whiteboards"` on `DocumentChanged` (`DocKind::Whiteboard`)
  - `"decks"` on `DecksChanged` / `DocumentChanged`
  - `"terminals"` and `"terminal-history"` on terminal/pty lifecycle events
  - `"notebooks"` on `DocumentChanged` (`DocKind::Notebook`) / `SourceEvent`
  - `"asks"` on `NotebookAsk`
  - `"meetings"` on `MeetingEvent`
  - `"briefs"` on `BriefEvent` / `MeetingEvent`
