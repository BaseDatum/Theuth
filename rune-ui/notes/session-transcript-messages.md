# Lane Notes: `session-transcript-messages`

## Scope & Owned Files
Implemented all 12 owned files under `rune-ui/src/session/`:
- `live_session.rs`
- `transcript.rs`
- `message.rs`
- `ruler.rs`
- `search_session.rs`
- `chrome.rs`
- `message_user.rs`
- `message_assistant.rs`
- `message_reasoning.rs`
- `message_simple.rs`
- `error_card.rs`
- `citations.rs`

Zero other files and zero `Cargo.toml` files were modified.

## Crate Dependencies Needed
None. All features compile against existing workspace dependencies (`rune`, `rune-kit`, `serde_json`).

## Decoupling & Parity Invariants Verified
- **No `trellis` imports** anywhere in our 12 files (`rune-ui/src/session/` remains strictly decoupled from `trellis`).
- **No raw hex/RGB colour literals**: all colours come from `crate::theme::tok(cx)` and `crate::theme_kit::kit(cx)`.
- **Icons only from `crate::icons`**: zero Unicode icon glyphs.
- **Headless determinism**: every `LoopSpec` animation (blinking streaming caret, pulsing `Thinking…` label, `ObservedBar` live dot, loading spinners) and the `.paper-enter` `0.38 s` ease-out entrance transition are skipped when `rune::is_headless()`.
- **Overflow discipline**: outer transcript scroller uses `ScrollSpec::stick_bottom()` (which clips `overflow_x` and scrolls `overflow_y`) with `.min_w(0.0).min_h(0.0).grow(1.0)`; `rune_kit::Markdown` enables `.scroll_wide(true)` and `.wrap_anywhere(true)` so wide tables, code fences, and long unbroken URLs never overflow `CardCtx::pane_width`.
- **Keyboard accessibility**: interactive controls carry `.role("button")`, `.label(...)`, `.focusable(true)`, and `.press_on_return()`.

## Key Architecture & Implementation Decisions

1. **`El::virtual_rows` + `&mut Cx<State>` bridge (`transcript.rs`)**:
   - `El::virtual_rows`'s row builder receives `(&State, usize)` without `&mut Cx<State>`, whereas every frozen peer card signature requires `&mut Cx<State>`.
   - Captured `let base_cx = cx.retype::<State>();` before `.virtual_rows::<State>(...)` and re-typed `let mut row_cx = base_cx.retype::<State>();` inside each row builder call so every peer card receives a valid `&mut Cx<State>` with current theme/viewport context.
2. **Scroll stickiness & load-earlier anchor capture (`transcript.rs`)**:
   - Uses `ScrollSpec::stick_bottom()` + `on_at_bottom` to maintain `slice.scroll.pinned_bottom`.
   - Uses `on_scroll_offset_state` to immediately call `tx.release_stick_bottom(&scroll_key)` when `pos.source == ScrollSource::Direct` and the user scrolls upward away from the bottom, and to capture `tx.read_anchors` into `slice.scroll.saved_anchor` before calling `store::load_earlier(s, session_id)` when `pos.offset[1] < 200.0`.
   - Peer lane `session-store` (`scroll::poll` / `store::load_earlier`) is expected to restore `slice.scroll.saved_anchor` via `tx.scroll_to_anchor` once the prepended page lands and increments `slice.prefix_version`.
3. **Streaming-safe custom fence parsing (`message_assistant.rs`)**:
   - `split_assistant_segments` partitions assistant markdown into prose runs and custom fenced blocks (`json-render`, `openui`, `mermaid`, `typst`, `model3d`, `widget`, and runnable `cell` fences) **even when the closing fence has not yet arrived during streaming**, forwarding `streaming = true` to `surface::view_json_render_fence` and `surface::openui::view_openui_fence` so surfaces render incrementally without flashing raw JSON.
4. **Transient disclosure & dialog state on frozen `SessionSlice`**:
   - Because `SessionSlice` in `session/mod.rs` is frozen, all collapsible disclosure state (`reasoning/*`, `compacted/*`, `info/*`, `vision/*`, `advisory/*`, `error-raw/*`, `tombstone/*`, `long-text/*`, `meeting/*`, `fence-removed/*`, `removed-fence-open/*`) and `BroadcastDialog` toggle selections (`broadcast/target-roots`, `broadcast/delivery-next-turn`, `broadcast/sending`) are stored as namespaced keys in `SessionSlice::expanded_keys`.
   - `SearchSession` (`search_session.rs`) operates directly on `SessionSlice::{search_open, search_query, search_match_idx}` via focusable `.on_key` handling (`Key::Text`, `Key::Backspace`, `Key::Enter`, `Shift+Enter`, `Key::Escape`) since a `TextEdit` field is not present on `SessionSlice`.
5. **User message inline edit (`message_user.rs`)**:
   - Clicking the Edit/Resend action button on a user bubble loads the message text into the session composer via `s.composer.clear_editor_to(session_id, &edit_text)` (avoiding an unowned per-message `TextEdit` state slot).

## Assumptions About Peer Lanes

- **`session-store`** (`store.rs`, `scroll.rs`, `describe.rs`, `reduce.rs`, `rows.rs`):
  - `store::slice_mut`, `store::toggle_expanded`, `store::load_earlier` keep `slice.rows_version` and `slice.prefix_version` bumped on mutations and restore `slice.scroll.saved_anchor` via `tx.scroll_to_anchor` after prepend.
  - `scroll::request_jump(s, session_id, entry_id, tx)` sets `slice.scroll.jump_target` / `flash_key` so jumped-to rows highlight cleanly.
  - `describe::entry_preview(entry)` returns a concise single-line preview string used by `Ruler` tooltips and `Tombstone` headers.
- **`session-tools-core`**:
  - `message_tool::view(s, cx, ctx, entry, prompts)` renders inline `prompts` attached to tool calls itself, so `message::view_entry` does not duplicate trailing prompts for `EntryKind::Tool`.
  - `tool_run_card::view` and `activity_group_card::view` accept the exact frozen signatures in `transcript.rs`.
- **`session-peers-harness`**:
  - `send_card::view` handles `EntryKind::Tool` where `name == "send_message" || name == "peer_message"`.
  - `message_peer::view` handles `EntryKind::Peer`.
  - `harness_cards::view` handles `Desk`, `Wake`, `StreamStart`, `Resume`, `Lost`, `Child`, `Autoresearch`, `Moved`, `EngineRestart`, `ContactInbox`, `ContactMessage`, and `ParentView`.
  - `peers::view_contact_file` handles `EntryKind::File`.
- **`session-approvals`**:
  - `approval_card::view`, `ask_card::view_pending`, `secret_cards::view_request`, `approval_group_card::view`, `batch_approval_card::view`, and `element_form_card::view` accept the exact frozen signatures and look up records in `s.session.{approvals, asks, secrets, forms}`.
- **`session-artifacts` / `session-surface-core` / `session-cells`**:
  - `artifact_panel::view_panel`, `mermaid_card::view`, `typst_card::view`, `model3d_card::view`, `surface::view_json_render_fence`, `surface::openui::view_openui_fence`, `surface::widgets::view_widget`, `cells::view_fence`, and `cells::outputs::view_result_card` accept the exact frozen signatures.
- **`session-header` & `status-composer`**:
  - `header::view`, `banners::view_stack`, `header_menu::view`, `memory_panel::view`, `loadout::view`, `context_view::view_context`, `sheets::{view_tools_sheet, view_messaging_sheet, view_jobs_sheet}`, `share_chat::view_dialog`, `status::{view_stream_rail, view_stream_drawer, view_background_area, view_session_composer}` match their frozen signatures in `session/mod.rs` and `status/mod.rs`.
  - `s.status.trays.get(session_id)` holds queued `HeldMessage { preview, .. }` items rendered by `PendingNote` in `transcript.rs`.

## Open Items / Follow-Ups for Integrator
1. **Rich search input caret/selection**: `search_session.rs` implements full typing, backspace, Enter/Shift+Enter navigation, clear, and Escape on `slice.search_query`; if full `TextEdit` cursor/clipboard editing is desired inside the find bar, add a `search_edit: TextEdit` field to `SessionSlice` (or a small map on `SessionState`) in a post-integration pass.
2. **Inline user-bubble editing**: Currently "Edit & resend" loads the message text into the composer (`s.composer.clear_editor_to`); if in-place bubble editing is needed later, add an optional `editing_entry: Option<(String, TextEdit)>` field on `SessionSlice`.
3. **Citation resolution enrichment**: `citations.rs` parses all 11 `theuth://` kinds, renders numbered `References` rows, and routes `theuth://sessions/<id>` in-app and other schemes via `tx.open_url`. If an engine-backed `cite_resolve` cache is added later, `view_citation_chip` and `view_references_footer` can display resolved document titles in place of IDs.
4. **Live subscription-limit / knowledge-harvester hooks**: `subscription-limit.ts` and `knowledge-harvester.ts` are consumed primarily by the composer/status-bar and loadout/header lanes (`composer_meta` and `session-header`); no transcript row renders them directly.
5. **Attachment upload helper (`PutSessionAttachment`)**: Wire method is verified in `wire/methods.rs`; attachment upload originates in the composer/dropzone (`composer::attach`), while transcript `MessageUser` renders already-attached `AttachmentRef` chips.
