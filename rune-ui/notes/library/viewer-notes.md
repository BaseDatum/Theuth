# Lane Notes: `viewer-notes`

Owned files (13):
`rune-ui/src/viewers/notes/{mod,notes_list,note_page,note_outline,note_chat,chat_picker,export_menu,move_note,server_chip,wide_layout,stats,groups,create}.rs`

## 1. Frozen-Seam & Wire Deviations (Brief vs. Actual Skeleton / Wire)

All frozen signatures in the skeleton and `CONTRACT.md` were preserved verbatim. Where the lane brief diverged from the frozen skeleton or actual wire definitions in `rune-ui/src/wire/`, the frozen skeleton and wire types won:

1. **`doc_sync::ensure_open` arity**: The lane brief mentioned `doc_sync::ensure_open(s, doc_id, "note", tx)`, while the frozen signature in `rune-ui/src/doc_sync/mod.rs` is `ensure_open(s: &mut State, doc_id: &str, tx: &mut Tx)` (3 args). Called with 3 args.
2. **Snapshots RPCs**: `rune-ui/src/wire/methods.rs` has `DocSnapshots`, `DocSnapshotMarkdown`, and `DocRestore` (no `DocSnapshotCreate` or `DocSnapshotRead` RPC exists on the engine — snapshots are auto-captured by the engine before restores/major edits). The Snapshots History modal uses `DocSnapshots`, `DocSnapshotMarkdown`, and `DocRestore` with a Refresh button, day grouping (`Today` / `Yesterday` / date), rendered `rune_kit::Markdown` preview, and inline two-step Restore confirmation.
3. **Wire events**: `rune-ui/src/wire/event.rs` has `Event::DocumentChanged(DocumentChanged)` and `Event::DocumentSharing(DocumentSharing)` (no `Event::DocEvent`). Both are handled in `notes::on_event`.
4. **React routes**: `crates/desktop/ui/src/routes/notes.$id.tsx` and `crates/desktop/ui/src/routes/boards.tsx` do not exist in the React tree; the real routes are `routes/notes.tsx` and `routes/notes_.$id.tsx`, and boards live inside `NotesList` + `NotePage` (`DocKind::Board` with Read/Edit toggle delegating Read mode to `crate::viewers::board::view_reader`). Both notes and boards are supported in `notes_list::view` (All / Notes / Boards filter) and `note_page::view`.
5. **Editor body delegation (`editor::view_editor` vs `document_page::view`)**: The lane brief mentioned delegating the editor body to `crate::viewers::editor::document_page::view`, but `viewers/editor/document_page.rs` renders its own full `origin_back_band` + header bar (Back, editable title, `server_chip`, Find, Wide, Copy link), which would duplicate `NotePage`'s sticky header. `NotePage` therefore renders `crate::viewers::editor::view_editor(s, cx, doc_id, true)` (the frozen body seam documented in `viewers/editor/mod.rs:74`) inside its own loading/error/scrollable `680px`/`1040px` paper container. `editor::view` already mounts `find_bar::view` and `image_lightbox::view`.
6. **`NoteStats` frozen 3-field struct**: Kept `pub struct NoteStats { pub words: usize, pub chars: usize, pub read_minutes: usize }` verbatim and added `DetailedNoteStats` alongside it in `stats.rs` for `chars_no_spaces` and `paragraphs` (matching `stats.ts`). Note that `methods::DocStats` on the wire returns mesh replication counters (`merged`, `unchanged`, `resnapshots`, `noop_applies_avoided`), whereas document word/char/reading-time stats are computed locally from the live `yrs::Doc` (falling back to `s.viewers.editor.docs[doc_id].blocks`).
7. **`NoteOutline` scroll anchor alignment**: `note_outline::jump_to_heading` uses key `editor-block-{doc_id}-{block_id}` (matching `viewers/editor/reveal.rs:114`), invokes `crate::viewers::editor::reveal::reveal_block(s, doc_id, block_id, tx)` for the 1.2s pulse + focus, and also calls `tx.scroll_to_anchor(ScrollAnchor::new(key, 0.0))`.

## 2. Optional Integrator Follow-Ups (Files Outside This Lane)

No edits to other files are strictly required for `viewer-notes` to compile or work, provided the sibling lanes compile cleanly. Optional improvements the integrator may want to wire:

1. **Avoid extra `doc_open` RPC for mesh placement (`rune-ui/src/doc_sync/provider.rs` & `doc_sync/mod.rs`)**:
   - Currently `DocSnapshotMeta` does not store `home`, `server`, or `dual` from `methods::DocOpen`'s result, so `notes::ensure_loaded` issues a lightweight `methods::DocOpen` lookup only when `s.pickers.mesh` has peers in order to populate `NoteViewUi::{home_engine, server_engine, dual_engine}` for `ServerChip` / `ServerBanner` / mesh `MoveNote`.
   - If the integrator adds `pub home: Option<String>`, `pub server: Option<String>`, `pub dual: Option<String>` to `DocSnapshotMeta` in `rune-ui/src/doc_sync/mod.rs` and populates them in `doc_sync::provider`, the secondary `DocOpen` call in `notes/mod.rs` can be removed.
2. **Global key dispatch (`rune-ui/src/app/` or `rune-ui/src/library/router.rs`)**:
   - Ensure `crate::viewers::notes::on_key(s, k, tx)` is invoked when the active route is `LibraryRoute::NoteDetail` (or a focused note tile) so `⇧⌘U` (Wide layout toggle) and `⇧⌘O` (Outline rail toggle) fire globally even when focus is inside the editor.
   - Ensure `crate::viewers::notes::on_event(s, ev, tx)` is invoked from the main WS event dispatcher so `Event::DocumentChanged` and `Event::DocumentSharing` keep `s.viewers.notes.docs` and tile titles live.
   - Ensure `crate::viewers::notes::poll(s, now, tx)` is invoked on the frame tick to expire `NoteOutline`'s 1.2s highlight pulse cleanly.
3. **Standalone `/boards` route alias (if added later)**:
   - `LibraryRoute` currently routes notes and boards through `LibraryRoute::NotesList` and `LibraryRoute::NoteDetail`. If a `/boards` route is added in `library/router.rs`, set `s.viewers.notes.list_kind_filter = NotesKindFilter::Boards` on entry and delegate rendering to `crate::viewers::notes::view_list(s, cx, host)`.
4. **Export HTML option**:
   - `ArtifactExportFormat` in `rune-ui/src/wire/types` supports `Markdown`, `Pdf`, `Docx`, `Pptx`, and `Bundle` (there is no `Html` variant in the wire enum). `ExportMenu` mirrors the actual React `ExportMenu.tsx` options (`Markdown`, `PDF`, `Word`, `PowerPoint`, `Bundle`, plus `Copy Markdown`).
