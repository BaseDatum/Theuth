# `attach` lane notes

## Files written
- `rune-ui/src/composer/attach/mod.rs` — `AttachState`, `AttachKind`, `AttachRef`, marker grammar (`marker`, `parse_line`, `parse_markers`, `compose_markers`), `HeldItem`, `UploadItem`, `AttachPickerState`, `AttachState::files()`, `pick_files_native`, `attach_drop_handlers`, `decode_local_image`, `start`, `on_event`, `load_browse_sources`, `run_search`.
- `rune-ui/src/composer/attach/attach_chip.rs` — `AttachChip` pill, `kind_icon`, detail/action popover (`Open`, `Preview`, `Save`/`Download`, `Pop out`, `Attach again`, `Copy id`), inline `×` remove button.
- `rune-ui/src/composer/attach/attachments.rs` — `attachments(s, cx)` (composer `HeldStrip` + `Attachments`), `attachments_view(...)` (transcript attachments), image thumbnails with aspect ratio and size badges, file chips with size labels and underlined `View`/`View original`, pasted-text `TextCard` + edit modal, `UploadTile` (uploading/error/retry), drag-over drop banner, full-viewport media `Lightbox`.
- `rune-ui/src/composer/attach/attach_picker.rs` — `attach_picker(s, cx)`, `attach_picker_handle_key(s, ev, tx)`, tabs (`All`, `Notes`, `Knowledge`, `Artifacts`, `Chats`, `Meetings`), Space/Everywhere scope toggle, search input, grouped browse & search sections (`Recent`, `In this chat`, `Tasks & Items`, `Notes`, `Knowledge`, `Artifacts`, `Chats` with `Show archived`, `Meetings`, `Terminal`), exact `rank_task_mentions` & `is_key_like_query` ranking from `lib/task-keys.ts`, `@` trigger detection/stripping/replacement, multi-select checkboxes + selected chips footer, `Done` button, right-hand preview pane (`>= 960 pt` viewport).
- `rune-ui/src/composer/slash/mod.rs` — `SlashState`, all 52 built-in `COMMANDS` verbatim from `slash.ts`, `ALIASES`, `SHAKE_WORDS`, `HarnessMenu`, `PluginCommandDef`, `SlashItem`, `filter_slash_menu` (exact D15 + plugin precedence/dedupe), `slash_word_at`, `is_command`, `parse_always_ask`, `dictation_commands`, `handle_key(s, key, tx) -> bool`, `pick_item`, `run_command`, `start`, `on_event`.
- `rune-ui/src/composer/slash/slash_menu.rs` — `slash_menu(s, cx)` anchored above `"composer/box"` matching `SlashList` in `Composer.tsx`.

## Exported seams for the `composer` and `app` lanes

### Module declarations expected in `src/composer/mod.rs`
```rust
pub mod attach;
pub mod slash;
```

### Functions called by `composer`
- `crate::composer::attach::attachments(s, cx) -> rune::El`
  Embed inside the composer box above the text input (matches `<HeldStrip>`). Returns a hidden zero-height element when nothing is held and no modal/lightbox is open.
- `crate::composer::attach::attach_picker(s, cx) -> rune::El`
  Embed in the composer view (or at root). Anchors above `"composer/box"` via `El::anchored_fit("composer/box", Side::Top, Align::Start, 8.0)`.
- `crate::composer::slash::slash_menu(s, cx) -> rune::El`
  Embed in the composer view (or at root). Anchors above `"composer/box"` via `El::anchored_fit("composer/box", Side::Top, Align::Start, 8.0)`.
- `crate::composer::slash::handle_key(s: &mut State, key: &rune::KeyEvent, tx: &mut rune::Tx) -> bool`
  Call from the composer's `.on_key_preview(...)`! Handles `Key::Up`, `Key::Down`, `Key::Tab`, `Key::Enter` (without Shift), and `Key::Escape` while `s.slash.is_open()` and `!s.attach.picker.open`.
- `crate::composer::attach::attach_picker_handle_key(s: &mut State, ev: &rune::KeyEvent, tx: &mut rune::Tx) -> bool`
  Call from the composer's `.on_key_preview(...)` (before or alongside `slash::handle_key`) so quiet `@` mode intercepts `Up`, `Down`, `Enter`, `Tab`, and `Escape` while the composer textarea retains focus.
- `s.slash.sync_from_text(&s.composer.editor.text, s.composer.editor.focus)`
  Call on composer text edits (`on_input_change`) to keep the slash trigger and filtered list in sync.
- `s.attach.on_composer_text_changed(&s.composer.editor.text, s.composer.editor.focus)`
  Call on composer text edits (`on_input_change`) to keep quiet `@` trigger in sync.
- `crate::composer::attach::attach_drop_handlers(box_el: rune::El) -> rune::El`
  Wrap the composer's outer box element (`key("composer/box")`) to enable OS file drag-and-drop (`El::on_drop_files` + `El::on_drop_hover`).
- `crate::composer::attach::pick_files_native(tx: &mut rune::Tx)`
  Call from the `+` menu's `"Attach file"` item; opens Rune's native multi-file dialog (`Tx::open_files`).
- `crate::composer::attach::attach_picker::open_menu_and_load(s: &mut State, tx: &mut rune::Tx)`
  Call from the `+` menu's `"Attach…"` item; opens the picker in Menu mode and triggers browse RPC fetches.
- `s.attach.files() -> Vec<String>`
  Returns attached file paths for `steer` / `send_input`'s `files` param (`Vec<String>` in `openrpc-v1.json`).
- `s.attach.expand_text(body: &str) -> (String, Vec<String>)`
  Prepends `[attached ...]` marker lines (pinned + held refs), expands `⟦paste n⟧` tokens, and returns `(body, files)`.

### Lifecycle hooks for `app`
- `crate::composer::attach::start(s)` / `crate::composer::attach::on_event(s, ev, tx)`
- `crate::composer::slash::start(s)` / `crate::composer::slash::on_event(s, ev, tx)`

## Assumptions about other lanes

1. **`composer` lane (`src/composer/*.rs`)**:
   - Verified against `src/composer/send.rs` and `src/composer/add_menu.rs`:
     - Composer text field is `s.composer.editor: rune::TextEdit` with element key `"composer/editor"`.
     - Composer outer box carries `.key("composer/box")` (used by `anchored_fit` and `cx.layout_size("composer/box")`).
     - `add_menu.rs` calls `s.attach.open_picker_menu(tx)` and `attach::pick_files_native(tx)`; `send.rs` calls `s.attach.has_held()`, `s.attach.is_uploading()`, `s.attach.expand_text(&line)`, `s.attach.files()`, `s.attach.clear_held()`, and `s.attach.add_file_path(...)`. All match our exact signatures.

2. **`theme` lane (`src/theme.rs`, `src/icons.rs`)**:
   - Verified against generated `src/theme.rs` and `notes/theme.md`: all `Tok` fields, `font::{SANS, MONO}`, and all Lucide icon function names exist with exact matching signatures.

3. **`wire` and `rpc` lanes (`src/wire/`, `src/rpc/`)**:
   - Verified against generated `src/wire/methods.rs`, `src/wire/types/`, and `notes/wire.md`:
     - `SessionId = String`, `InputId = String`, `Steer::Params` `files = Vec<String>`.
     - `ListSessions`: `()` → `Vec<SessionSummary>`
     - `KnowledgeList`: `(Option<String>, Option<String>, Option<String>, Option<u32>, Option<String>)` → `Vec<Meta>` (`r#type`, `id`, `title`, `timestamp`)
     - `MeetingList`: `(Option<u32>, Option<String>)` → `Vec<MeetingSummary>` (`id`, `title`, `process_name`, `started_at`, `duration_ms`)
     - `Search`: `(String, Option<Vec<SearchCategory>>, Option<u32>, Option<SearchScope>)` → `SearchResponse`
     - `ListSkills`: `()` → `Vec<SkillMeta>` (`name`)
     - `SendInput`: `(Option<SessionId>, String, Vec<String>, Option<Delivery>, Option<InputId>)`
     - `SetModel`: `(Option<SessionId>, String, Option<bool>)`
     - `SetEffort`: `(Option<SessionId>, Option<String>, Option<bool>)`
     - `SetSessionProject`: `(SessionId, Option<String>)`
     - `Cancel`: `(SessionId, Option<CancelScope>, Option<CancelReason>, Option<bool>)`
     - `Compact`: `(SessionId, Option<CompactStyle>)`
     - `Undo`: `(SessionId,)`
     - `Redo`: `(SessionId,)`
     - `ForkSession`: `(SessionId, Option<i64>, Option<u32>)`
     - `UseSkill`: `(Option<SessionId>, String, String, Option<Vec<String>>)`

4. **`app` lane (`src/app.rs`)**:
   - Uses `crate::app::{State, Route, navigate}` as defined in `CONTRACT.md`.
   - No extra crate dependencies needed in `Cargo.toml` — local image thumbnails use Rune's built-in `rune::raster_rgba_contain` + `rune::Pixels::from_rgba`, and native file picking uses Rune's built-in `Tx::open_files` + `FileDialogOptions`. Note: verify `rune` has its default `native-file-dialog` feature enabled in `Cargo.toml` (it is on by default in `rune` on desktop targets).

## Open items / follow-ups for integration
1. **Wire `SearchResponse` mapping**: `attach::run_search` calls `wire::methods::Search` and manages sequence gating / loading / error states, but mapping the generated `SearchGroup` / `SearchHit` enum variants into `SearchGroupData` awaits the `wire` lane's exact generated enum variant names in `src/wire/NAMES.md`. Meanwhile, client-side filtering over loaded browse lists works immediately when typing.
2. **Additional browse sources**: `doc_list` (notes), `list_artifacts`, `tasks_list`, and `item_list` have collided or struct-typed input filters (`DocKind`, `TaskFilter`, `ItemFilter`, `Cursor`) in `openrpc-v1.json`; wire their RPC calls into `load_browse_sources` once `src/wire/NAMES.md` is generated, populating `s.attach.picker.{notes, artifacts, tasks_and_items}`.
3. **Slash commands targeting unported surfaces**: Surface 1 covers New Chat + Composer. Commands targeting future surfaces (`/title`, `/vision`, `/escalate`, `/subagent`, `/login`, `/provider`, `/aws`, `/knowledge`, `/autoresearch`, `/search`, `/ask`, `/sessions`, `/onboarding`, `/peers`, `/broadcast`, `/cost`, `/terminals`, `/parent`, `/take`, `/fractal`, `/log`, `/approvals`, `/always-ask`, `/communication`, `/a2a`, `/mcp`, `/tools`, `/builtins`, `/acp`, `/skills`, `/regen`, `/clear`, `/quit`) parse and validate arguments identically to `slash.ts` and record `s.slash.pending_surface` or `s.slash.last_feedback`; hook `pending_surface` to the corresponding pickers/settings routes and wire their remaining RPC mutations as those surfaces are ported.
4. **Remote engine file upload (`put_attachment`)**: Native desktop local-daemon file attach uses host paths directly (matching `hostFiles` in `Composer.tsx`). Remote-engine upload via `put_attachment` (base64 encoding + `UploadItem` tile progression) can be layered onto `s.attach.uploads` when remote engine routing is wired.
5. **PDF inline page rendering**: `Attachments.tsx` uses `<iframe src={blobUrl}>` in WKWebView; in Rune `Lightbox` offers `"Open in system viewer"` via `tx.open_path`, and can optionally render page 1 via `rune::PdfPreview` if desired.
