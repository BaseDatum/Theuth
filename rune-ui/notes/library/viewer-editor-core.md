# Integrator Notes — Lane `viewer-editor-core`

## 1. Required Edit Outside Owned Files

### 1.1 Wire `reveal::poll` into `rune-ui/src/viewers/editor/mod.rs`
`mod.rs` is read-only to this lane. Currently `editor::poll` only ticks `find_bar::poll`:

- **File**: `rune-ui/src/viewers/editor/mod.rs`
- **Location**: `pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool` (around lines 66–68)
- **Change**:
```rust
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let find_active = find_bar::poll(s, now, tx);
    let reveal_active = reveal::poll(s, now, tx);
    find_active || reveal_active
}
```
This ensures anchor `#block-id` highlight pulses and agent-stream attribution badges automatically expire after `reveal::FLASH_MS` (1200ms).

## 2. Optional Integrator Enhancements (Not Required to Compile)

### 2.1 Native IME `rune::TextEdit` on `DocEditorInstance`
Because frozen `DocEditorInstance` in `rune-ui/src/viewers/editor/mod.rs` does not carry a `pub active_edit: rune::TextEdit` field (and Rune's `El::on_edit` requires returning `&mut TextEdit` borrowed directly from `&mut State`), `editor.rs` currently mounts a single focused live editable field driven by `.focusable(true)` + `.on_key` + `.on_paste` backed by `DocEditorInstance.focused_block_id` and `DocEditorInstance.selection_range`.
- If the integrator wants native OS IME composition / mouse caret drag selection inside the single focused block and inside `code_block.rs` (`rune_kit::CodeEditor`), add:
  - `pub active_edit: rune::TextEdit` to `DocEditorInstance` in `rune-ui/src/viewers/editor/mod.rs`.
  - Swap `view_focused_editable_block` in `editor.rs` to bind `.on_edit(|s| &mut s.viewers.editor.docs.entry(...).or_default().active_edit)` and swap `code_block.rs`'s focused `CodeView` to `rune_kit::CodeEditor::new(&edit).on_edit_opt(...)`.

### 2.2 Auto-dispatch `note_images::ensure_image` on Document Open / Sync
`image_block::view` takes `&State` (immutable), so uncached image attachments render a clickable "Load image" card until `note_images::ensure_image(s, doc_id, url)` is called.
- **Suggested hook** in `rune-ui/src/doc_sync/provider.rs` (on snapshot hydration) or `rune-ui/src/library/router.rs` (`on_route_enter` for notes/boards/artifacts/knowledge):
```rust
for b in crate::viewers::editor::blocks::flatten_blocks(
    &crate::viewers::editor::blocks::cached_blocks(s, doc_id),
) {
    if let crate::viewers::editor::blocks::DocBlockKind::Image { url, .. } = b.kind {
        if !url.is_empty() {
            crate::viewers::editor::note_images::ensure_image(s, doc_id, &url);
        }
    }
}
```

### 2.3 Auto-resolve `TASK-123` Keys on Document Open / Sync
Similarly, calling `task_key_links::ensure_task_keys_resolved(s, &keys, tx)` when a document hydrates will pre-populate task titles inside inline `TASK-123` pills immediately (currently also triggered automatically on typing/pasting and on click).

## 3. Seam Discrepancies Observed vs Lane Brief (Followed Frozen Skeleton & `wire/`)
- **Block types**: Brief named `BlockKind` / `BlockNode` / `Selection`; frozen `blocks.rs` & `mod.rs` use `DocBlockKind`, `DocBlock`, and `DocEditorInstance.selection_range: Option<(usize, usize)>`. Kept frozen signatures verbatim.
- **`doc_sync` API**: Brief named `doc_sync::apply_local_update` and `doc_session.revision`; actual `rune-ui/src/doc_sync/` exposes `doc_sync::transact_local(s, doc_id, DocOrigin::Owner, |txn| ..., tx)` and `s.doc_sync.channels.get(doc_id).revision`. Coded strictly to the real `doc_sync` API.
- **Attachment RPCs**: Brief named `DocAttach` / `DocReadAttachment`; actual `rune-ui/src/wire/methods.rs` defines `methods::PutAttachment`, `methods::DocGetAttachment`, and `methods::GetAttachment`. Coded strictly to `wire/methods.rs`.
- **External `http(s)://` image preview**: `note_images.rs` handles engine attachments (`DocGetAttachment` / `GetAttachment`) and inline `data:` URLs with off-thread rasterization (`rune::raster_rgba_contain` / `rune::svg_rgba_with_options`), and shows an "Open URL" action for external `http(s)://` images since `rune-ui` has no direct HTTP image-fetch helper wired in `note_images`.
- **Block drag-reorder**: Implemented directly on the `grip_vertical` drag handle via Rune `El::on_drag` (`Phase::Down`/`Move`/`Up`) with a live drop-target insertion line and `blocks::move_block_index`, plus keyboard/menu Move Up / Move Down — avoiding requiring an unowned `SortableState` field on frozen `DocEditorInstance`.

## Orchestrator review (parity — must fix)
`DocumentPage.tsx` header has: back, notebook back, an `In N notebook(s)` membership chip (~line 146), and the width toggle (~line 187). The port is different in three ways:
1. **Missing:** the `In N notebook(s)` chip and its menu. Add it exactly as the original.
2. **Added, remove:** a header `Find` toggle button and a `Copy link` button. Neither exists in `DocumentPage.tsx`. Find is the editor's `FindBar` (`Editor.tsx` ~line 443, `FindBar.tsx`), opened by its shortcut and the macOS menu-edit event, not by a header button. Keep `find_bar` wired that way.
3. **Remote images:** `noteImages.ts` ~line 316 does load `http(s)` image URLs. Port that fetch (off-thread) instead of showing an error card with `Open URL`.
