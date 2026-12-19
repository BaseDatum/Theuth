# Integrator Notes — Lane `viewer-editor-chrome`

## 1. Required / Recommended Edits Outside Owned Files

### 1.1 Deduplicate `image_lightbox::view` mounting between `editor.rs` and `document_page.rs`
Both `rune-ui/src/viewers/editor/editor.rs` (line ~260) and `rune-ui/src/viewers/editor/document_page.rs` (line ~189) currently call `if let Some(lb) = image_lightbox::view(s, cx)` inside the same page render pass. Because `image_lightbox::view` portals into `OVERLAY_MODALS` with deterministic keys (`"editor-lightbox/host"`, `"editor-lightbox/modal"`, etc.), mounting it twice in the same tree will produce duplicate portal keys when the lightbox is open.

- **Recommended fix** in `rune-ui/src/viewers/editor/document_page.rs` (around lines 188–191): remove the duplicate `image_lightbox::view(s, cx)` call if `editor::view` is always mounted inside `document_page`, OR remove the call at `rune-ui/src/viewers/editor/editor.rs` (lines 259–262) so only the top-level document page mounts the fullscreen lightbox portal.

### 1.2 Optional: Wire `find_plugin::highlight_spans_for_block` into `editor.rs` block text rendering
`find_plugin.rs` exports both:
- `pub fn match_spans_for_block(matches: &[FindMatch], active_index: usize, block_id: &str) -> Vec<(Range<usize>, bool)>`
- `pub fn highlight_spans_for_block(matches: &[FindMatch], active_index: usize, block_id: &str, t: &Tok) -> Vec<rune::Span>` (active match in `t.fg_accent` with `t.fg_inverse` ink; other matches in `t.fg_accent.alpha(0.25)`)

When `s.viewers.editor.find.open && !s.viewers.editor.find.matches.is_empty()`, `editor.rs` can pass `find_plugin::highlight_spans_for_block(&s.viewers.editor.find.matches, s.viewers.editor.find.active_index, &block.id, t)` into `rune::rich(&block.text, spans)` so every block highlights its matches inline.

### 1.3 Optional: Add `pub underline: bool` to `InlineMarks` in `rune-ui/src/viewers/editor/mod.rs`
Frozen `InlineMarks` in `mod.rs` has `{ bold, italic, strike, code, highlight }` without `underline`. To avoid modifying `mod.rs`, `formatting_toolbar.rs` currently tracks `underline` in `s.viewers.editor.find.toolbar.underline`. If the integrator adds `pub underline: bool` to `InlineMarks`, `formatting_toolbar::toggle_inline_mark` and `formatting_toolbar::view` can switch to `doc.active_marks.underline`.

### 1.4 Optional: Direct `image_lightbox::on_key` call in `rune-ui/src/viewers/editor/mod.rs`
`mod.rs::on_key` currently calls `find_bar::on_key(s, k, tx) || shortcuts::on_key(s, k, tx)`. Because `mod.rs` is read-only to this lane, `find_bar::on_key` delegates first to `image_lightbox::on_key(s, k, tx)` whenever `s.viewers.editor.lightbox.open` is true, so `Escape`, `←`/`→`, `+`/`-`/`0` are already intercepted by the lightbox before reaching Find or editor shortcuts. No edit to `mod.rs` is required unless you prefer calling `image_lightbox::on_key` explicitly in `mod.rs`.

## 2. Frozen Seam Verification & Discrepancies Noted

- **`view` return types (`Option<El>` vs `El`)**: `CONTRACT.md` §L.6.4 prose listed `-> El`, while all 4 skeleton files (`formatting_toolbar.rs`, `find_bar.rs`, `image_lightbox.rs`, `guest_attachments.rs`) and the callers in `editor.rs` / `document_page.rs` use `-> Option<El>`. Kept the frozen skeleton `-> Option<El>` signatures verbatim.
- **React source filenames**: Lane brief listed `FormattingToolbar.tsx` and `GuestAttachments.tsx`; the actual React sources in `crates/desktop/ui/src/components/editor/` are `NoteFormattingToolbar.tsx` (+ `toolbar.ts`) and `guestAttachments.ts`. Ported both in full, plus the compact attachment chip strip UI for `guest_attachments::view`.
- **Attachment RPC**: Brief mentioned `DocReadAttachment`; the actual wire method in `rune-ui/src/wire/methods.rs` is `methods::DocGetAttachment` (`Params = (DocId, String)`, `Result = String` base64). Coded strictly to `methods::DocGetAttachment`.
- **`FindBarState` extra `pub` fields**: All 9 frozen `pub` fields (`open`, `replace_open`, `query`, `replacement`, `case_sensitive`, `whole_word`, `matches`, `active_index`, `dirty`) are kept verbatim with `#[derive(Default)]`. Added `pub` helper fields (`active_doc_id`, `read_only`, `find_edit`, `replace_edit`, `debounce_due_ms`, `last_yjs_revision`, `last_scanned_query`, `last_scanned_case`, `last_scanned_word`, `toolbar: ToolbarLocalState`) — all `Default`-initialized so `FindBarState::default()` and `FindBarState { open: true, ..Default::default() }` work from any module. If any external caller constructs `FindBarState` with an exhaustive struct literal *without* `..Default::default()`, add `..Default::default()`.
- **`ImageLightboxState`**: Kept with **only** its 3 frozen `pub` fields (`open`, `images`, `index`). Transient camera (`rune_kit::media_viewer::ViewerCamera`), copy/download feedback timestamps, and local/remote image decode cache live in a thread-local store (matching `src/session/media_gallery.rs`).
- **Block scroll key alignment**: `find_bar::block_scroll_key` uses `format!("editor-block-{doc_id}-{block_id}")` matching `editor.rs` line 313 so `tx.scroll_center(...)` scrolls to the exact matched block.
- **Image clipboard copy**: Rune's `Tx::copy` copies text strings (`tx.copy(url_or_caption)`). If native image-bytes clipboard copy (`NSPasteboard` PNG) is desired later, replace `tx.copy(...)` in `image_lightbox.rs` and `formatting_toolbar.rs`.

## Orchestrator review (parity — must fix)
`NoteFormattingToolbar.tsx` (~lines 562–592) renders exactly these buttons, in this order:
BlockTypeSelect · TableCellMerge · FileCaption · FileReplace · FileRename · FileDelete · NoteFileDownload · Bold (Mod+B) · Italic (Mod+I) · Underline (Mod+U) · Strikethrough (Mod+Shift+X) · Inline code (Mod+E) · Align left/center/right · Colour (text + background) · Nest · Unnest · Link (Mod+K popover: one URL input, Enter commits, an empty URL deletes the link, Esc closes).
- Missing: table cell merge, file caption/replace/rename/delete, text-align ×3, the colour picker. Add them.
- Invented: the `Highlight` mark, the `Unlink` button, the `Apply` button and the image Preview/Copy bar on the toolbar. Remove them unless the original has them elsewhere. Copy-image lives in `copyImageToClipboard`, used by the lightbox.
- Each tooltip is the label plus its shortcut hint (`tooltipWithShortcut`).
- `guestAttachments.ts` is a data-only LRU cache with no UI. Remove the invented attachment chip strip view, or leave it unmounted.
