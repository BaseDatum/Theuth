# Lane notes: `perf-session-transcript`

## Summary of owned files modified
- `rune-ui/src/session/transcript.rs`
- `rune-ui/src/session/scroll.rs`
- `rune-ui/src/session/ruler.rs`
- `rune-ui/src/session/message_assistant.rs`
- `rune-ui/src/session/message_simple.rs`
- `rune-ui/src/session/mod.rs`

## Key design decisions & invariants

### 1. Preventing `virtual-append-broken` with `.virtual_rows_append_only()`
Two subtle sources of `virtual-append-broken` existed in the transcript pipeline:
1. **Tail row inside `virtual_rows` (`transcript.rs`)**: Previously `total_rows = row_count + 1` appended a synthetic `"transcript/tail"` row at index `row_count`. Whenever a new message arrived (`row_count` grew by 1), index `prev_len - 1` changed key from `"transcript/tail"` to the new row's key, which would immediately violate Rune's append-only prefix invariant (`VirtualList::mismatch_before_append`).
   - **Fix**: Passed `row_count` directly to `El::virtual_rows` and mounted the existing sibling `tail` column immediately after `virtual_list` inside `scroller` (with `.pt(if row_count > 0 { 6.0 } else { 0.0 })` to preserve the exact `6.0` pt gap below the final row). Also removed tail-only fields (`held_len`, `slice.activity`, `slice.status_text`, `slice.next_steps.len()`) from `v_version` so activity/next-step tail updates don't invalidate virtualized transcript rows.
2. **Unowned `store.rs` / `reduce.rs` prefix-key mutations**: Live events can occasionally mutate an existing row key in `0..prev_len` while `store::rebuild_rows(s, session, false)` does not bump `slice.prefix_version` — for example:
   - `TurnStarted` renames an optimistic user entry id `opt-*` to `seq-{turn_seq}`.
   - `rows.rs` folds a standalone `entry:tool-1` row with a second consecutive tool entry into `run:tool-1`.
   - **Fix**: Added `scroll::effective_prefix_version(session_id, &slice.rows, slice.rows_version, slice.prefix_version) -> (u64, u64)` backed by a per-session `PrefixGuard` in `scroll.rs`. It is O(1) whenever `(rows_version, store_prefix_version, rows.len())` is unchanged, stays constant across pure tail appends (enabling Rune's O(new_rows) append path), and bumps `effective_bump` whenever any existing key hash in `0..prev_len` mutates or the list shrinks. `effective_prefix` is passed to BOTH `.virtual_rows_prefix_version(effective_prefix)` and `v_version`.

### 2. Zero-commit scrolling (`transcript.rs` + `scroll.rs` + `ruler.rs`)
- Provided `pub(crate) fn live_scroll_frac(session_id: &str) -> Live<f32>` in `scroll.rs`, alongside `sync_ruler_metrics`, `note_scroll_progress`, `set_ruler_active`, and `note_pinned_bottom`.
- Inside `transcript.rs`'s `on_scroll_offset_state`:
  - Removed the per-frame mutation of `sl.scroll.active_row`.
  - Calls `scroll::note_scroll_progress(&sid_off, frac, tx)` to update both `Live<f32>` and the ruler's `Live<[f32; 2]>` thumb offset at display rate and debounce `active_row` synchronization by `120ms` via `tx.wake_after_key(SESSION_SCROLL_SETTLE, ...)`.
  - Sets `needs_commit = true` ONLY when `pinned_bottom` actually transitions `true -> false` or `should_load` invokes `trigger_load_earlier(...)`. Otherwise calls `tx.live_only()`.
- Switched `.on_at_bottom::<State>` to `.on_at_bottom_if::<State>` so redundant at-bottom reports do not trigger view commits.
- Bound `ruler.rs`'s active `16×2` pt indicator pill to `Live<[f32; 2]>` via `.inert().live_offset(&live_offset)` overlaid on the `ticks_col` rail (pitch `14.0` pt = `10.0` pt tick height + `4.0` pt gap, pinned at `(3.0, 4.0)` so offset `[0.0, pos * 14.0]` lands pixel-for-pixel on tick `pos`). When not mid-scroll (`scroll_settle_at_ms == 0`), `sync_ruler_metrics` snaps the pill to `active_tick_pos * 14.0`, preserving exact headless scene layout and click-to-jump alignment.

### 3. Canonical `transcript_scroll_key` & single-shot jumps (`scroll.rs` + `ruler.rs`)
- Reconciled `scroll::transcript_scroll_key(session_id)` from `"transcript:{session_id}"` to `"session/{session_id}/transcript/scroll"`, matching `transcript.rs`, `ruler.rs`, and `search_session.rs`.
- `try_execute_jump` now calls `tx.release_stick_bottom(&scroll_key)` + single-shot smooth `tx.scroll_center_in(scroll_key, hit.row_key)` and arms `SESSION_SCROLL_SETTLE` for `JUMP_FLASH_MS` (`1600ms`). Removed the redundant instant `tx.scroll_key_to(row_key, 24.0)` from `ruler.rs::jump_to_turn`.

### 4. Markdown link-key caching & `rune::memo` hygiene (`message_assistant.rs` + `message_simple.rs`)
- Added `.on_link_key("theuth-href")` next to every `.on_link_tx::<State>(...)` in `message_assistant.rs` and `message_simple.rs` so `rune-kit`'s internal Markdown cache hits across commits.
- Wrapped settled Markdown bodies in `rune::memo` with `ctx.pane_leaf` included in every `memo_id` (preventing `memo-id-reused` across split panes or `StreamDrawer`) and NO `.key(...)` on the root element returned by `rune::memo` (preventing `memo-key-replaced`).
- In `message_assistant.rs`:
  - Settled replies without custom fences or `](theuth://` citations memoize the entire `assistant-body` `col()` in O(1), skipping `split_assistant_segments`, `collect_citations`, and `kit(cx)` on memo hits.
  - Replies containing custom fences (`json-render`, `openui`, `mermaid`, `typst`, `model3d`, `widget`, `cell`) or `theuth://` citations keep fences and `References` footer live outside `memo` (so async cell outputs, diagram frames, and citation resolution updates never go stale), while memoizing each settled `Segment::Prose` individually.

### 5. Keyed wakes & idle-draw discipline (`scroll.rs` + `session/mod.rs`)
- `scroll::poll` tracks the soonest pending deadline across `flash_until_ms`, `entering_until`, and `scroll_settle_at_ms`, arming `tx.wake_after_key(SESSION_SCROLL_SETTLE, rem)` only while expirations exist and calling `tx.cancel_wake(SESSION_SCROLL_SETTLE)` when idle.
- `session::on_event` calls `scroll::sync_wake(s, tx)` right after `reduce::on_event` so newly appended live rows arm their `240ms` entrance expiry wake immediately.
- `poll_copy_resets` in `session/mod.rs` switched from unkeyed `tx.wake_at(now + wait)` to keyed `tx.wake_at_key(SESSION_COPY_RESET_WAKE, now + wait)` / `tx.cancel_wake(SESSION_COPY_RESET_WAKE)` using private `const SESSION_COPY_RESET_WAKE: rune::WakeKey = rune::WakeKey::new(1001);` (disjoint from `bg::wake_keys` `1..=26`).

## Optional integrator notes (no required unowned edits)
- No edits to unowned files are required for correctness or compilation: `scroll::effective_prefix_version` already covers unowned `store.rs` / `reduce.rs` prefix-key renames/foldings, and `SESSION_COPY_RESET_WAKE` is kept private in `session/mod.rs` rather than touching `src/bg.rs`.
- Optional cleanup if the integrator later consolidates wake keys in `src/bg.rs`: `SESSION_COPY_RESET_WAKE` (`WakeKey::new(1001)`) in `src/session/mod.rs:532` can optionally be moved into `bg::wake_keys` (e.g. `WakeKey::new(27)`).
- Verification note: `transcript.rs:108-119` uses the frozen seam `s.sidebar.store.index.get(session_id, &s.sidebar.store.sessions)` (from `perf-sidebar-store`, `CONTRACT.md § P.3.3`) gated on `if fork_at.is_some()` with an iterator fallback.
