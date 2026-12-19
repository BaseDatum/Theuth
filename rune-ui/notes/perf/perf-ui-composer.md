# Lane `perf-ui-composer` — Notes & Integrator Edits

## Seam Adherence & Design Decisions

1. **Frozen seams used / provided (no deviations)**:
   - Used `crate::bg::spawn_then_if` and `crate::bg::wake_keys::{COMPOSER_STOP_HOLD, COMPOSER_SEND_ANIM, COMPOSER_VOICE_HOLD, COMPOSER_META_CLEAR}`.
   - Provided `composer_meta::poll(s: &mut State, now_ms: u64, tx: &mut Tx) -> bool` matching `CONTRACT.md § P.3.4` (`app.rs:155` call site is owned by `perf-rpc-host`).

2. **`src/composer/attach/mod.rs` (`add_file_path`)**:
   - Kept `add_file_path(&mut self, path: &Path)` signature unchanged so no callers outside this lane need updating.
   - Used `crate::bg::spawn_then_if` (instead of `spawn_then`) so if the held item `k` was already removed before the background decode finishes, the main-thread closure returns `false` and skips an unnecessary commit/redraw.
   - Headless mode (`rune::is_headless()`) does not spawn background threads, keeping snapshot runs deterministic.

3. **Idle `Tx::cancel_wake` gating (`*_wake_armed: bool`)**:
   - In Rune (`crates/rune-el/src/el/tx/wake.rs`), `tx.cancel_wake(key)` calls `self.cold_mut()`, which allocates `Box<TxCold>` even when no wake is armed.
   - To avoid per-frame `TxCold` allocations while idle, `ComposerState` (`stop_hold_wake_armed`, `send_anim_wake_armed`), `VoiceHoldState` (`wake_armed`), and `MetaState` (`context_clear_wake_armed`) track whether their keyed wake is armed and only call `tx.cancel_wake(...)` when transitioning out of an armed state.

4. **`src/composer/voice_hold.rs` dual-deadline coalescing**:
   - `HoldVerb::Lock` leaves `started_at = Some(...)` while also setting `exit = Some(ExitPhase { clear_at: now + 0.400, .. })`.
   - `VoiceHoldState::poll` computes `next_wake = min(clear_at, next_second_tick)` and arms a single `tx.wake_at_key(COMPOSER_VOICE_HOLD, due)` so the 400 ms `Lock` exit transition is never clobbered by the 1 s recording clock tick.
   - Also converted all 5 other unkeyed `tx.wake_after(...)` calls in `voice_hold.rs` (`delete_note` and `mic_button` `on_drag` arms) to `tx.wake_after_key(COMPOSER_VOICE_HOLD, ...)` and added `tx.cancel_wake(COMPOSER_VOICE_HOLD)` in `send_note`.

5. **`src/composer_meta/mod.rs` (`on_event`)**:
   - Replaced `serde_json::to_value(ev)` + string matching with direct typed matching on `Event::ToolsApprovalsChanged` and `Event::AgentEvents(AgentEvent::...)`, eliminating per-event JSON serialization and `String` allocations during streaming.

6. **`src/new_chat/new_chat_pane.rs` (`new-chat/hero` memo)**:
   - Memo version key is `(cx.system_dark(), compact, cx.is_reduced_motion())` (including `cx.is_reduced_motion()` because `eclipse_mark` depends on `cx.is_reduced_motion()`).
   - The returned `col()` inside `rune::memo("new-chat/hero", ...)` intentionally carries **no** `.key(...)` to avoid Rune's `memo-key-replaced` warning (which fires whenever the returned element has any key at all).

---

## Exact Integrator Edits in Non-Owned Files

The following sites live outside `perf-ui-composer`'s owned files and exhibit the same `idle-draw` / `stall` warning classes found in our lane.

### 1. `rune-ui/src/composer/composer.rs` — key & cancel Esc-hold wake (`idle-draw`)

**Location 1**: `rune-ui/src/composer/composer.rs:352-357` (editor `.on_key_up`)

Replace:
```rust
        .on_key_up(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(ev.key, Key::Escape) && s.composer.stop_gesture.is_held() {
                let _ = s.composer.stop_gesture.step(StopAct::Up { t: tx.clock() });
            }
            false
        });
```
With:
```rust
        .on_key_up(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(ev.key, Key::Escape) && s.composer.stop_gesture.is_held() {
                let _ = s.composer.stop_gesture.step(StopAct::Up { t: tx.clock() });
                if s.composer.stop_hold_wake_armed {
                    s.composer.stop_hold_wake_armed = false;
                    tx.cancel_wake(crate::bg::wake_keys::COMPOSER_STOP_HOLD);
                }
            }
            false
        });
```

**Location 2**: `rune-ui/src/composer/composer.rs:600-602` (`handle_editor_key_preview`, Esc key-down)

Replace:
```rust
                if s.composer.stop_gesture.is_held() {
                    tx.wake_after(Duration::from_millis(ESC_POLL_MS));
                }
```
With:
```rust
                if s.composer.stop_gesture.is_held() {
                    s.composer.stop_hold_wake_armed = true;
                    tx.wake_after_key(
                        crate::bg::wake_keys::COMPOSER_STOP_HOLD,
                        Duration::from_millis(ESC_POLL_MS),
                    );
                }
```

### 2. `rune-ui/src/composer/send.rs` — key send-animation wake (`idle-draw`)

**Location**: `rune-ui/src/composer/send.rs:147-148`

Replace:
```rust
    s.composer.send_playing_until = Some(tx.clock() + 1.4);
    tx.wake_after(Duration::from_millis(1400));
```
With:
```rust
    s.composer.send_playing_until = Some(tx.clock() + 1.4);
    s.composer.send_anim_wake_armed = true;
    tx.wake_after_key(
        crate::bg::wake_keys::COMPOSER_SEND_ANIM,
        Duration::from_millis(1400),
    );
```

### 3. `rune-ui/src/composer/attach/attach_picker.rs` — synchronous image decode inside `view()` (`stall`, `commit-over-budget`)

**Location**: `rune-ui/src/composer/attach/attach_picker.rs:1566-1570`

Currently calls `decode_local_image(Path::new(preview_path), 512)` synchronously on the UI thread inside `view()` on every rebuild while an artifact preview is selected:
```rust
    if let Some(preview_path) = &r.artifact_preview_path
        && let Some((_, _, px)) = decode_local_image(Path::new(preview_path), 512)
    {
        aside = aside.child(artifact_preview_thumb(&px, t));
    }
```
Recommended fix: cache decoded artifact preview `Pixels` keyed by `preview_path` in `AttachState` (or `AttachPickerState`), and populate the cache asynchronously via `crate::bg::spawn_then_if("theuth-attach-preview", ...)` when selection changes rather than calling `decode_local_image` during `view()`.

### 4. `rune-ui/src/composer/attach/attachments.rs` — synchronous 1600 px image decode on lightbox open (`stall`)

**Location**: `rune-ui/src/composer/attach/attachments.rs:102-106` (`LightboxItem::from_ref`) and `120-128` (`LightboxItem::from_attachment`)

Currently calls `decode_local_image(Path::new(...), 1600)` synchronously on the UI thread when opening the lightbox.
Recommended fix: construct `LightboxItem` with `pixels: None` (or reuse `item.pixels.clone()` when already decoded) and dispatch `crate::bg::spawn_then_if("theuth-lightbox-decode", ...)` to decode the 1600 px image off-thread and patch `s.attach.lightbox` if still viewing the same `path`.
