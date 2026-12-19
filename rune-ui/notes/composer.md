# `composer` lane notes

## Files written

| File | Lines | Ported from |
|---|---:|---|
| `rune-ui/src/composer/mod.rs` | 367 | `ComposerState`, `ComposerMode`, `start`, `on_event`, `poll`, module wiring (`pub mod attach; pub mod slash;`) |
| `rune-ui/src/composer/composer.rs` | 1035 | `components/chat/Composer.tsx` (main layout, `placeholder_for`, editor auto-grow, key preview, paste handling, banners, pill row, toolbar mounting) |
| `rune-ui/src/composer/composer_icons.rs` | 42 | `components/chat/composer-icons.ts` (`36 px` / `32 px` tight icon box, `18 px` icon size, `2.0` stroke, `300 px` / `480 px` breakpoints) |
| `rune-ui/src/composer/composer_state.rs` | 83 | `lib/composer-state.ts` (`ComposerPhase`, `SendAction`, `phase`, `press`, `interrupt`) |
| `rune-ui/src/composer/drafts.rs` | 346 | `lib/drafts.ts` (in-memory drafts, `acked` prefix preservation, `restore_failed_held`, `move_draft`, `DraftReuse`, `Suffix`/`with_suffix`, `parked_skills`, `build_create_options`) |
| `rune-ui/src/composer/outbox.rs` | 90 | `lib/outbox.ts` (`HeldWrite`, `Outbox`, reconnect FIFO drain, `connection_lost`, `discard_for`) |
| `rune-ui/src/composer/pastes.rs` | 275 | `lib/pastes.ts` (`AttachRef`, `Paste`, `Pastes`, `Shelf`, `⟦paste n⟧` tokenization, shelf undo reconciliation, `expand`, `compose_pinned`) |
| `rune-ui/src/composer/remote_start.rs` | 83 | `lib/remote-start.ts` (`YOUNG_SECS` 30 s, `LIVE_WAIT_SECS` 2 s, `RemoteStartStore`) |
| `rune-ui/src/composer/send.rs` | 1051 | `Composer.tsx` send/steer/queue/fork/cancel flows + `lib/send-parked.ts` + `lib/composer-focus.ts` (`NewChat` `CreateSession`/`NewSession` -> `SendInput` -> `navigate`, remote-start `sendFirstElsewhere` + retry reuse, `Steer`, `Withdraw`, `UseSkill`/`UseSkills`, `QueueReleaseHeld`/`QueueDiscardHeld`, `ForkStreamSend`, `Cancel`) |
| `rune-ui/src/composer/send_button.rs` | 955 | `components/chat/SendGestureButton.tsx` + `lib/send-gesture.ts` + `components/Mark.tsx` (`SendMark` Θ-moon + pen SVG, hold-to-interrupt & drag-up-to-fork gesture, floating rising affordance, right-click context menu, `hands_off`) |
| `rune-ui/src/composer/stop_button.rs` | 556 | `components/chat/StopButton.tsx`, `StopHoldMenu.tsx`, `lib/stop-gesture.ts` (Esc 0.7 s hold / triple-tap ring), `lib/hold.ts` (200 ms hold / 72 px lock / 96 px cancel) |
| `rune-ui/src/composer/queued_chips.rs` | 306 | `components/chat/QueuedChips.tsx` (live chips, held dashed chips, Send now / Discard per-item & multi-held group bar, error strip) |
| `rune-ui/src/composer/add_menu.rs` | 293 | `Composer.tsx` `+` Add popover (`Attach…`, `Attach file`, `Terminal`, `New note`, `Skills`, `Prompts`, `TerminalAttachMenu`) |
| `rune-ui/src/composer/voice_hold.rs` | 738 | `components/chat/VoiceHold.tsx`, `MicButton.tsx`, `voice/VoiceIcons.tsx` (visual states, glyphs, hold/lock/cancel gestures, dictation bar, talk controls — audio/speech backends stubbed) |

**Crate dependencies needed:** none beyond `rune` and `serde` already in `rune-ui/Cargo.toml`.

## Verified seams & assumptions about other lanes

1. **`app` lane (`src/app.rs`)**:
   - **Action needed during integration**: call `crate::composer::poll(s, now, tx)` inside `app::poll(s, now, tx)` (OR-ing its return value with `composer_meta::poll`). Currently `src/app.rs` line 130 only calls `crate::composer_meta::poll(...)`. Without `composer::poll`, keyboard Esc-hold progress ring ticks, 1.4 s `SendMark` animation expiry, voice-hold timer, remote-start expiry, and automatic outbox drain on reconnect will not run on frame ticks.
   - `app::navigate(s, to, tx)`: when navigating between `NewChat` and `Session(id)`, `s.composer.load_draft_for(draft_key)` can be called if per-session draft restoration into `s.composer.editor` is desired in surface 2.

2. **`attach` and `slash` lanes (`src/composer/attach/**`, `src/composer/slash/**`) — verified on disk**:
   - `src/composer/mod.rs` declares `pub mod attach;` and `pub mod slash;`.
   - `ComposerState::editor: rune::TextEdit` and element keys `"composer/box"` and `"composer/editor"` match `attach/attach_picker.rs` and `slash/mod.rs`.
   - `composer.rs` mounts `attach::attachments(s, cx)` inside `"composer/box"`, wraps `"composer/box"` with `attach::attach_drop_handlers(...)`, mounts `slash::slash_menu(s, cx)` and `attach::attach_picker(s, cx)` anchored to `"composer/box"`, delegates `.on_key_preview` to `attach::attach_picker::attach_picker_handle_key` and `slash::handle_key`, and calls `s.attach.{reconcile_text, on_composer_text_changed, tokenize_paste, add_file_paths, expand_text, files, clear_held, has_held, is_uploading}` and `s.slash.{sync_from_text, line_is_command, run_command, reset}`.
   - `add_menu.rs` calls `attach::attach_picker::open_menu_and_load(s, tx)` and `attach::pick_files_native(tx)`.

3. **`composer_meta` lane (`src/composer_meta/**`) — verified on disk**:
   - Calls `composer_meta::composer_meta(s, cx)` (Row 0), `composer_meta::context_button(s, cx)` and `composer_meta::approval_shield(s, cx)` (Row 2, left of spacer), and `composer_meta::composer_model(s, cx, ComposerModelProps { session, room: None })` inside `row().key("composer-meta/model-slot")` (Row 2 `flex-1` right-aligned slot).
   - Reads `s.meta.selected_model()` and `s.meta.selected_effort()` during NewChat submit, calls `s.meta.seed_session_model(id, model, effort)` right before `navigate`, and calls `s.meta.spend_draft_pick()` only after `navigate` finishes (`Composer.new-chat-model.test.ts`).
   - Keeps `s.meta.voice_recording` in sync in `composer::poll`.

4. **`pickers` and `new-chat` lanes (`src/new_chat/pickers/mod.rs`, `src/new_chat/mod.rs`) — verified on disk**:
   - Reads `s.pickers.selection()` (`NewChatSelection` fields verified: `private`, `view`, `project`, `memory`, `effective_mode`, `harness`, `environments`, `profiles`, `engine`, `cwd`, `waiting_reason`).
   - Toggles both `s.new_chat.opening` and `s.pickers.opening` while NewChat session creation / first send is in flight.
   - Reads `s.pickers.mesh` (fallback `s.new_chat.mesh`) to resolve remote peer display names for `"Message — runs on <machine>"` placeholders.

5. **`wire` and `rpc` lanes (`src/wire/**`, `src/rpc/**`) — verified on disk**:
   - Uses typed `crate::wire::methods::{Cancel, CreateSession, ForkStreamSend, NewSession, QueueDiscardHeld, QueueReleaseHeld, SendInput, Steer, UseSkill, UseSkills, Withdraw}`.
   - Handles `Event::AgentEvents(TurnStarted | TurnFinished | InputQueued | InputInjected | InputWithdrawn | QueueHeld | QueueReleased)` and `Event::SessionsyncFollowState`.

6. **`theme` and `icons` lanes (`src/theme.rs`, `src/icons.rs`) — verified on disk**:
   - Zero hardcoded color literals anywhere in `src/composer/*.rs`; all colors read from `crate::theme::tok(cx)` and `crate::theme::mark_pen()`.
   - All Lucide icons come from `crate::icons::*`; `SendMark`, `MicGlyph`, and `TalkGlyph` use Rune vector `Shape`/`canvas` matching `Mark.tsx` and `VoiceIcons.tsx`.

## Out-of-scope / stubbed items

1. **Voice backends (out of scope per brief)**: Dictation (`dictation-buffer.ts` / `HeardMirror` / live STT), Talk (`talk.ts` / `TalkColumn` / `TalkCollapsedBar` / `TalkLiveGlyph`), and Voice Note audio recording (`voice-note.ts` / `VoiceWave` live audio levels) keep all buttons, icons, hold/lock/cancel gestures, timer UI, and visual states in `voice_hold.rs`, with backend triggers showing a non-blocking `status_notice`.
2. **Secondary `+` menu panels**: `EnvironmentsPanel` / `EnvironmentsDialogs`, `SkillPicker` RPC list, `PromptPicker` saved suffixes CRUD, `TerminalAttachMenu` live terminal list, `McpMenu` toolbar button, and `PathList` (`./` / `~/` path autocomplete) are surfaced as menu entries / empty states and noted for future surfaces.
3. **Browser `localStorage` draft persistence**: Draft persistence is in-memory across route changes and remounts (`DraftStore` in `drafts.rs`), matching the lane brief.
4. **Paste of raw clipboard images**: `on_input_paste` handles OS file paths (`content.files()`) and large text pastes (`s.attach.tokenize_paste`); raw bitmap clipboard images (`content.image()`) can be written to a temp file and passed to `s.attach.add_file_path` when image paste upload is added.
