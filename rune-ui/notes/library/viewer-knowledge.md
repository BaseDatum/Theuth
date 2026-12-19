# Lane Notes: `viewer-knowledge`

## Owned Files Modified
- `rune-ui/src/viewers/knowledge/mod.rs`
- `rune-ui/src/viewers/knowledge/explorer.rs`
- `rune-ui/src/viewers/knowledge/tree.rs`
- `rune-ui/src/viewers/knowledge/document.rs`
- `rune-ui/src/viewers/knowledge/editor.rs`
- `rune-ui/src/viewers/knowledge/history.rs`
- `rune-ui/src/viewers/knowledge/backlinks.rs`
- `rune-ui/src/viewers/knowledge/new_doc_dialog.rs`
- `rune-ui/src/viewers/knowledge/search_box.rs`
- `rune-ui/src/viewers/knowledge/frontmatter.rs`
- `rune-ui/src/viewers/knowledge/status.rs`

## Frozen Seam Status
All frozen `pub` fields on `KnowledgeState` and all frozen `pub fn` signatures across all 11 modules were kept verbatim:
- `KnowledgeState` preserves all 23 public fields verbatim; extra interactive state fields are `pub(crate)` with a manual `Default` impl so struct-update syntax `KnowledgeState { ..Default::default() }` works from any crate module (including `library-scenes`).
- `docs: Vec<Concept>` is preserved verbatim even though `methods::KnowledgeList` returns `Vec<Meta>`: `fetch_list` wraps each `Meta` into a lightweight `Concept` (`meta_to_concept`) so both live RPC results and scene fixtures populating `docs: Vec<Concept>` share one path.
- `history: Vec<Revision>` is preserved verbatim even though `methods::KnowledgeHistory` returns `History { changes: Vec<Change>, diff }`: `fetch_history` stores the commits in both `history_changes` and `history` (and `fetch_revision` hydrates the matching `Revision` entry). `history::view` also falls back to reading `k.history` directly when `k.history_changes` is empty so headless scene fixtures seeding `k.history` render the full timeline and unified diffs immediately.
- `editor::view` supports both live `editor_edit: TextEdit` and headless scene fixtures that seed `editor_draft: String` directly without touching `pub(crate) editor_edit`.

## Wire Schema / Brief Discrepancies (No Edits Needed Unless Extending RPC)
- The lane brief mentioned `KnowledgeStats` and `KnowledgeShare` RPCs, neither of which exist in `rune-ui/src/wire/methods.rs` or the React app (`crates/desktop/ui/src/components/knowledge/*`). The actual wire RPCs used by React and wired in this lane are:
  - `methods::KnowledgeList`
  - `methods::KnowledgeGet`
  - `methods::KnowledgeWrite`
  - `methods::KnowledgeDelete`
  - `methods::KnowledgeSearch`
  - `methods::KnowledgeHistory`
  - `methods::KnowledgeRevision`
  - `methods::KnowledgeReadRevision`
  - `methods::KnowledgeRestore`
  - `methods::KnowledgeSync`
  - `wire::Event::KnowledgeChanged`

## Parity Notes & Optional Integrator Enhancements
1. **Live CRDT BlockNote editor (`DocumentPage.tsx` / `useDocument`)**:
   - In React, `Document.tsx` opens concepts in a Yjs/BlockNote live editor (`DocumentPage`) and falls back to `ReadOnlyDocument` (`.theuth-paper` card + Markdown) when live CRDT sync is unavailable, while `"Open raw"` edits the full file (frontmatter + markdown) in CodeMirror via `knowledge_write`.
   - In this Rune port, the main reading surface renders the `.theuth-paper` Markdown reader (`rune_kit::Markdown` with full `[[wiki]]` and relative link semantics, missing-link creation, YAML frontmatter badges, and right-hand `Backlinks`/`Links` rail), and `"Open raw"` opens the `720 px` right-side `CodeEditor` sheet (`⌘S` -> `knowledge_write`), matching `Document.tsx`'s `ReadOnlyDocument` + `Editor` flow.
   - Because there is no live CRDT provider attached here yet, the `"Undo last agent edit"` toolbar button (`icons::undo_2`) renders in its disabled resting state (matching `UndoAgentAction` when `provider === null || agentEdits === 0`). If the integrator wires the `doc-sync` lane's CRDT editor (`viewers/doc/`), `document::view` can swap `paper_reader` for the live doc surface and enable `"Undo last agent edit"` via `doc_undo_agent`.
2. **Optional query-param deep-links in `rune-ui/src/library/router.rs`**:
   - Currently `LibraryRoute::Knowledge { path: Option<String> }` parses `/knowledge` and `/knowledge/<path>` (plus `?path=...`) and calls `knowledge::ensure_loaded(s, path.as_deref())`.
   - In React, URL search params also drive `?history=true`, `?change=<c>&snapshot=<s>`, `?draft=<title>`, and `?q=<query>` (used by composer slash commands like `/knowledge history <id>` and historical search hits). All four state transitions are already implemented as public functions on `viewers::knowledge`:
     - `knowledge::open_history_sheet(s, scope, initial_commit)`
     - `knowledge::open_historical_snapshot(s, id, change, snapshot)`
     - `knowledge::open_draft(s, id, title, host, tx)`
     - `knowledge::run_search(s, query)`
   - If the integrator wants URL query-param routing for those deep links, extend `LibraryRoute::Knowledge` or parse query params in `router.rs` (`on_route_enter`) and dispatch to those public functions.
3. **Attach-to-chat picker (`ChatPicker` in `Document.tsx:269`)**:
   - `"Ask theuth…"` attaches `AttachRef { kind: AttachKind::Knowledge, ... }` to `s.attach` and navigates to `Route::NewChat`.
   - `"Attach to chat…"` attaches the concept directly to `s.attach` and shows a confirmation notice (`Attached "<title>" to composer`) because the cross-lane `ChatPicker` modal is owned by the notes/composer lanes. If the integrator exposes a shared `chat_picker` modal, `attach_to_chat` in `mod.rs` can open it instead.
4. **Already wired outside this lane (verified read-only, no integrator action needed)**:
   - `rune-ui/src/viewers/mod.rs` already exports `pub mod knowledge`, stores `pub knowledge: knowledge::KnowledgeState`, and forwards `start`, `on_event`, `poll`, and `on_key`.
   - `rune-ui/src/library/router.rs` already calls `knowledge::ensure_loaded` and `knowledge::view`.
   - `rune-ui/src/bg.rs` already defines `wake_keys::KNOWLEDGE_SEARCH`.
