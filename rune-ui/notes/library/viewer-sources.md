# Lane `viewer-sources` — Integrator Notes

## 1. Frozen Seam Type Mismatch: `RpcComposeSource` vs `AgentSource`

The contract skeleton typed `SourcesState` and `source_card::view` with `crate::wire::types::RpcComposeSource`, which is actually a 5-variant provenance enum (`Harvest | Model | User | Sync | Dreaming` for knowledge concepts).

The real wire struct returned by `methods::SourceList`, `methods::SourceGet`, `methods::SourceAdd`, and `methods::SourceRefresh` is `crate::wire::types::AgentSource` (`rune-ui/src/wire/types/agent.rs:1730`).

### What this lane did (zero seam breakage)
- Preserved all 8 frozen `pub` fields on `SourcesState` (`details: BTreeMap<String, RpcComposeSource>`, `list_by_notebook: BTreeMap<String, Vec<RpcComposeSource>>`, `add_menu_open`, `url_draft`, `text_title_draft`, `text_body_draft`, `adding`, `error`) verbatim in `rune-ui/src/viewers/sources/mod.rs`.
- Added the live wire-backed fields (`sources: BTreeMap<String, AgentSource>`, `sources_by_notebook: BTreeMap<String, Vec<AgentSource>>`, `estimates`, `markdown_by_source`, etc.) alongside them.
- Preserved `source_card::view(s, cx, &RpcComposeSource) -> El` as a working compatibility shim, and implemented the real `source_card::view_source(...)`, `source_card::dial(...)`, and `source_card::bulk_row(...)` taking `&AgentSource` / `&ContextItem2`.
- Preserved `origin::view_origin_badge(t, origin: &str) -> El` verbatim alongside `origin::view_origin_glyph(t, &SourceOrigin) -> El` and all `origin.ts` helpers.

### Suggested integrator cleanup (optional after merge)
If no other lane references the unused `RpcComposeSource` fields on `SourcesState` or `source_card::view`:
1. In `rune-ui/src/viewers/sources/mod.rs`, remove `details` and `list_by_notebook` (or re-type them to `AgentSource` and consolidate with `sources`/`sources_by_notebook`).
2. In `rune-ui/src/library/scenes.rs`, seed `s.viewers.sources.sources`, `s.viewers.sources.sources_by_notebook`, `s.viewers.sources.notebook_loaded`, and `s.viewers.sources.markdown_by_source` with `AgentSource` fixtures for headless visual verification.

## 2. Optional Integrator Hookups Outside Owned Files

### A. Parse `?nb=` and `?tab=` on `/sources/:id` in `rune-ui/src/library/router.rs`
`LibraryRoute::SourceDetail { source_id }` currently drops `?nb=` and `?tab=` query parameters (`SourceCard` navigates to `/sources/{id}?nb={nb}` and already records `s.viewers.sources.return_notebook` in state before navigating, so in-app navigation works out of the box). To also support direct deep links like `/sources/abc?nb=nb1&tab=insights`:
- File: `rune-ui/src/library/router.rs`
- Extend `LibraryRoute::SourceDetail { source_id: String, notebook_id: Option<String>, tab: Option<String> }` (matching `NoteDetail`), parse `q("nb")` and `q("tab")` at `path.strip_prefix("/sources/")`, and hydrate `s.viewers.sources.return_notebook` / `s.viewers.sources.active_tab` inside `ensure_loaded_for_route`.

### B. Sync Active Notebook Chat Session Between `viewer-notebooks` and `viewer-sources`
`SourcesColumn` currently fetches `NotebookChats` on mount and tracks the newest chat in `s.viewers.sources.notebook_session` so context dials (`NotebookContextSet` / `Clear` / `SetAll`) and token estimates (`NotebookContextEstimate`) work standalone even before `viewer-notebooks` wires them together.
Once `viewer-notebooks` is merged, whenever the user switches or creates a chat thread in `ChatColumn` (`rune-ui/src/viewers/notebooks/`), update:
```rust
s.viewers.sources.notebook_session.insert(notebook_id.to_owned(), active_session_id.clone());
crate::viewers::sources::fetch_context_estimate(s, notebook_id); // make pub if called externally
```
so `SourcesColumn` immediately reflects the selected thread's context estimate and pinned dials.

### C. Wire `DocDelete` vs `SourceDelete`
There is no `methods::SourceDelete` in `rune-ui/src/wire/methods.rs`; matching React `SourcePage.tsx`, deleting a source calls `methods::DocDelete((source_id,))`, and removing a source from a notebook calls `methods::NotebookItemRemove((notebook_id, ItemKind::Source, source_id))`.

## 3. Notes on `SourcePage` Media Scrubber
Matching React `SourcePage.tsx` (wave-2 `MediaBar`), audio/video/YouTube sources render a read-only scrubber bar showing `0:00 / M:SS` above the transcript; live audio playback is not yet implemented in the React app either.
