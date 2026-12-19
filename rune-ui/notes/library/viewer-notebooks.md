# Lane Notes: `viewer-notebooks`

## Scope & Ownership
All edits are strictly inside:
- `rune-ui/src/viewers/notebooks/{mod,store,notebooks_list,notebook_page,notes_column,chat_column,overviews_section,ask_dialog,ask_view,note_pane,notebook_guest,header_actions}.rs`

No files outside this lane were modified.

## Integrator Notes & Cross-Lane Hooks

### 1. Route lifecycle hooks (`library/router.rs` / `viewers/mod.rs`)
Verify that entering the three notebook routes triggers our loaders (these entry points are already exported from `crate::viewers::notebooks`):
- `/notebooks` (`LibraryRoute::NotebooksList`): call `crate::viewers::notebooks::ensure_list_loaded(s)`.
- `/notebooks/$id` (`LibraryRoute::NotebookDetail { notebook_id }`): call `crate::viewers::notebooks::ensure_loaded(s, &notebook_id)`.
- `/ask/$session` (`LibraryRoute::AskSession { session_id }`): call `crate::viewers::notebooks::ensure_ask_loaded(s, &session_id)`.
- Route note: the live React app routes cross-notebook ask runs at `/ask/$session` (`routes/ask_.$session.tsx`), matching `LibraryRoute::AskSession` in `rune-ui/src/library/router.rs`. If any legacy deep link hits `/notebooks/:id/asks/:askId`, routing it to `LibraryRoute::AskSession { session_id: ask_id }` will render `ask_view::view` directly.

### 2. Delegated cross-lane viewers
- Left column of `NotebookPage`: calls `crate::viewers::sources::sources_column::view(s, cx, notebook_id, host)` (`viewer-sources`).
- Inline `NotePane` body & `NotebookGuest` opened note: calls `crate::viewers::editor::document_page::view(s, cx, doc_id, host)` (`viewer-editor-core`).
- `OriginBack` band on `NotebookPage` and `AskView`: calls `crate::library::origin::origin_back_band(s, cx, host)`.

### 3. Parity notes where Rune differs from web/HTML
- **Audio overview inline player (`overviews_section.rs`)**: React renders an HTML `<audio controls src={artifactUrl} />` bar inline on `OverviewKind::Audio` cards. Because Rune does not provide an inline `<audio>` DOM control, `overviews_section.rs` renders an interactive audio artifact card showing artifact filename + size (`KB`) that navigates to `/artifacts/{call_id}` (the artifact viewer handles media playback), plus `o.note` and the `overview-script.md` link row underneath.
- **Notebook `Share` button (`header_actions.rs`)**: React mounts `<ShareAction>` (the shared-channels sheet/popover from another surface). Until a shared Rune `ShareAction` primitive is exposed, clicking `Share` in `header_actions.rs` posts an informational toast via `store::notify_info`. Replace its `.on_press` handler with the shared popover/sheet trigger once wired.
- **Note AI provenance (`notes_column.rs`, `notebook_guest.rs`)**: `DocSummary` carries no inline markdown body; provenance (`store::provenance_of`) and citation count (`store::citation_count`) read from `NotebooksState::descriptions` when fetched for a note doc. If eager per-note provenance badges are desired before a note is opened, call `store::fetch_description_if_needed(s, &doc_id)` for `ItemKind::Note` items inside `store::fetch_items` on arrival.

### 4. Keyboard & polling integration
- `crate::viewers::notebooks::on_key(s, k, tx)` handles `Escape` dismissal for `AskDialog`, the delete preview confirmation dialog, inline list row rename, header title edit, and `NotePane` title edit.
- `crate::viewers::notebooks::poll(s, now, tx)` runs a 5-second conditional poll ONLY while at least one overview is `OverviewStatus::Running` or an ask run has not settled, doing zero work when idle.

## Orchestrator review
- `NotesColumn.tsx` imports `Dial` from `components/sources/SourceCard`. Use the sources lane's Rust `Dial` too, so the notes and sources dials stay identical; don't keep a second 4-segment dial.
- Otherwise the lane matches the original (chat mode picker, Overviews menu, Share, shared chip, Archived toggle).
