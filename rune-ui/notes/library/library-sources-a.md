# Lane `library-sources-a` Notes for Integrator

## Summary
Implemented all 7 owned files under `rune-ui/src/library/sources/`:
- `helpers.rs`
- `artifacts.rs`
- `web_archives.rs`
- `knowledge.rs`
- `skills.rs`
- `notes.rs`
- `boards.rs`

Zero files outside lane ownership were edited. No `todo!()`, `unimplemented!()`, or `unsafe` blocks remain.

## Required Integrator Edits Outside Owned Files
**None required for compilation or seam matching.** All imports, wire RPC method/type names, `LibrarySource` trait methods, `LibraryRow` fields, viewer state fields, and `helpers` frozen signatures (`set_source_rows`, `set_source_loading`, `set_source_error`) were verified against the live tree.

Optional polish the integrator may want to verify during integration testing:
1. **`WebArchiveGrid` thumbnail loading**: `WebArchiveListItem` on the wire carries `thumb_blob: Option<String>` (a blob filename, not base64 bytes). `web_archives.rs` leaves `LibraryRow.thumbnail_b64 = None` and stores `"thumbBlob"`, `"url"`, `"site"`, `"status"`, `"tags"`, `"later"`, `"credentialed"`, `"offlineHere"`, `"offlinePin"`, `"engine"`, `"why"`, `"excerpt"`, and `"formats"` in `row.tile_props`. Verify `library/web_archive_grid.rs` either reads `tile_props["thumbBlob"]` (via `WebArchiveReadFormat` / `GetAttachment`) or falls back cleanly when `thumbnail_b64` is `None`.
2. **Delete confirmation UX**: In `UnifiedLibraryUiState`, `delete_confirm_key` is owned by `library-ui`. When `RowAction::Delete` is dispatched to `execute_action`, each source performs optimistic removal + RPC delete (`WebArchiveDelete`, `DocDelete`, `KnowledgeDelete`, `RemoveSkill`) with toast feedback and refresh on error/completion. Confirm `library-ui` gates `RowAction::Delete` behind `delete_confirm_key` confirmation before invoking `execute_row_action`.
3. **Cold-start capability discovery**: `helpers::source_capability_allowed` allows RPC calls to enqueue during `DiscoveryPhase::Connecting | DiscoveryPhase::Discovering` when no discovery document is cached yet, and `helpers::handle_fetch_error` maps `METHOD_NOT_FOUND_CODE` to `set_source_unavailable` (no error banner on older engines). If `items::on_event` or reconnect logic later triggers `items::refresh_all`, sources automatically re-evaluate against the settled `DiscoveryDocument`.

## Design Decisions & Deviations from Skeleton Defaults
1. **Frozen `LibrarySource` trait vs CONTRACT.md prose**: Implemented the exact frozen skeleton `LibrarySource` trait (`source_id`, `item_type`, `aliases`, `sub_types`, `is_global`, `fetch`, `execute_action`) and `LibraryRow` struct in `src/library/sources_registry.rs`, keeping `set_source_rows`, `set_source_loading`, and `set_source_error` verbatim in `helpers.rs`.
2. **`artifacts.rs` `sub_types()` expanded to all 16 wire kinds**: The skeleton listed 8 ad-hoc values (`html, svg, mermaid, markdown, code, image, 3d, typst`), which did not match wire `RpcComposeKind` strings (`text`, `csv`, `video`, `audio`, `pdf`, `app`, `archive`, `model`, `scene`, `file`). Updated `sub_types()` to the exact 16 kinds from `sources/artifacts.ts` so `sub:` tokens and omnibox autocomplete match `row.sub_type` 1-to-1.
3. **`web_archives.rs` aliases & `sub_types()`**: Kept all skeleton aliases plus React's `"webarchives"` and `"saved"`, and aligned `sub_types()` labels/order with `sources/webArchives.ts` (`later`, `unread`, `read`, `partial`, `failed`, `credentialed`).
4. **`knowledge.rs` `is_global()`**: Overrode `is_global(&self) -> bool { true }` to match `knowledge.ts:19` (`global: true`) so Space-lens project filtering does not hide global knowledge docs unless an explicit `project:` token is active.
5. **`skills.rs` `sub_type` vs `subtitle`**: Preserved the skeleton's `sub_types()` (`local`, `repo`, `always`) and mapped `row.sub_type` into that vocabulary (`"always"` if `sk.always`, else `"repo"` if `sk.repo` is non-empty, else `"local"`) so sub-type chips/counts work, while preserving the exact repo name (or `"local"`) in `row.subtitle` and `"always"` badge in `row.status_label` (matching `skills.ts`).
6. **`can_delete` parity**: Matching React (`artifacts.ts`, `knowledge.ts`, `skills.ts` omit `onDelete`; `webArchives.ts`, `notes.ts`, `boards.ts` provide `onDelete`):
   - `can_delete = true`: `web_archives`, `notes`, `boards`
   - `can_delete = false`: `artifacts` (no `DeleteArtifact` RPC exists in `wire/methods.rs`), `knowledge`, `skills`
   - Even with `can_delete = false`, `knowledge.rs` and `skills.rs` handle `RowAction::Delete` via `KnowledgeDelete` and `RemoveSkill` if explicitly invoked.
7. **Notes & Boards clean split**: `notes.rs` calls `DocList((Some(DocKind::Note), Some(500)))` and filters `d.kind != DocKind::Board`; `boards.rs` calls `DocList((Some(DocKind::Board), Some(500)))` and filters `d.kind == DocKind::Board`. Both merge cleanly into shared `s.viewers.notes.docs` without clobbering the other kind.
