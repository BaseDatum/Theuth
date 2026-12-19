# Performance Pass — Parallel Lane Briefs

Each lane below owns an exclusive set of files matching `CONTRACT.md § P.4`. All frozen shared signatures are defined in `CONTRACT.md § P.3`, and `src/bg.rs` (+ `mod bg;` in `src/main.rs`) is already written and ready to import.

---

## LANE: perf-rpc-host

### Owned files
- `src/rpc/client.rs`
- `src/rpc/transport.rs`
- `src/app.rs`

### Exact sites to fix
1. `src/app.rs:76` (`first-frame`, `stall`): Remove synchronous `crate::sidebar::prefs::hydrate_state(&mut state)` from `State::default()`. Keep `crate::sidebar::sync_header_flags(&mut state)` so default flags stay consistent.
2. `src/app.rs:150` (`stall`): In `fn setup(_s: &mut State, waker: Waker)`, call `crate::bg::set_waker(waker);`.
3. `src/app.rs:155` (`idle-draw`): Update `crate::composer_meta::poll(s, crate::composer_meta::money::now_ms(), tx)` to pass `tx` (matching `perf-ui-composer`'s frozen `poll` signature).
4. `src/app.rs:467-494` (`first-frame`, `stall`):
   - Call `crate::bg::set_handle(handle.clone())` in `build_app()` before registering `on_ready`.
   - Inside `on_ready`: call `crate::bg::warm_local_tz()` and `crate::sidebar::prefs::hydrate_async()` alongside `s.rpc.start(rpc_handle)` and `start_lanes(s)`.
   - Wire optional debug observability env vars in `build_app()`: if `RUNE_PERF_WATCHDOG_MS` parses to `u64 > 0`, attach `.stall_watchdog(Duration::from_millis(ms))`; if `RUNE_COMMIT_BUDGET_MS` parses to `u64 > 0`, attach `.commit_budget(Duration::from_millis(ms))`.
5. `src/rpc/client.rs:382-389` (`stall`): Refactor `Cmd::Call` so typed JSON decoding runs on the `theuth-rpc` worker thread instead of inside `handle.update(...)` on the UI thread!
   - Store a worker-side finish closure on `PendingReq` / `Cmd::Call`: `finish: Box<dyn FnOnce(Result<Value, RpcError>) -> Box<dyn FnOnce(&mut State, &mut Tx) + Send + 'static> + Send + 'static>`.
   - `Rpc::call<M>` decodes `serde_json::from_value::<M::Result>(val)` inside `finish` (running on `theuth-rpc`), then sends the lightweight `Box<dyn FnOnce(&mut State, &mut Tx)>` to `handle.update(...)`.
   - Add the frozen `Rpc::call_map<M, R>(params, map, done)` method (`CONTRACT.md § P.3.2`) that runs both `from_value::<M::Result>` and `map(typed)` on `theuth-rpc` before handing `Result<R, RpcError>` to `handle.update`.
   - Keep `Rpc::call<M>`, `Rpc::fire<M>`, and `Rpc::call_raw` external signatures 100% unchanged.
6. `src/rpc/client.rs:1468-1481` (`stall`, `scroll-commit-poll`, `commit-over-budget`): Coalesce `SubOwner::MainFeed` notifications in `Worker::run`.
   - Buffer decoded `crate::wire::Event` items in a `Vec<crate::wire::Event>` (`event_batch`).
   - Flush `event_batch` in ONE `self.handle.update(move |s, tx| { for ev in batch { crate::app::on_event(s, &ev, tx); } })` call whenever: (a) `event_batch.len() >= 64`, (b) the socket read slice returns `WouldBlock`/`Timeout` (end of burst), or (c) right before delivering any RPC response, custom stream item, or `ConnState` transition (preserving strict FIFO ordering!).
7. `src/rpc/client.rs:328-332` & `src/rpc/transport.rs:126,152` (`first-frame`, `stall`): Confirm `LocalTransport::from_env` performs zero filesystem I/O (only stores `Option<PathBuf>` / tag) and that `LocalTransport::discover` (`read_to_string(&token_path)`, `read_engine_listen`) executes exclusively inside `Worker::run` on the `theuth-rpc` thread.

### Seams used / provided
- Uses: `crate::bg::{set_handle, set_waker, warm_local_tz}`, `crate::sidebar::prefs::hydrate_async`, `crate::composer_meta::poll(s, now_ms, tx)`.
- Provides: `Rpc::call` (off-thread decode), `Rpc::call_map` (`CONTRACT.md § P.3.2`).

### Must NOT change visually / behaviourally
- Exact JSON-RPC framing, reconnect backoff (`BACKOFF_BASE_MS`, `STARTING_BASE_MS`), discovery/capability gating, FIFO ordering between events and RPC replies, and `BlockingRpc` used by `--live-check`.
- Headless `--scene` runs must remain completely deterministic and never read `~/.config/theuth` or `~/.theuth`.

### Tricky parts
- **FIFO ordering**: Flushing `event_batch` BEFORE any pending RPC response or `ConnState` update guarantees a `ListSessions` or `SendMessage` reply never overtakes preceding stream events.
- **Pre-start queue**: `Cmd::Call` with the new worker-side finish closure must still work when queued in `pre_start_queue` before `Rpc::start` is called.
- **No `tx.instant()` loss**: Keep `tx.instant()` inside `on_ready`'s `handle.update` so initial hydration doesn't animate unexpectedly.

---

## LANE: perf-sidebar-store

### Owned files
- `src/sidebar/store.rs`
- `src/sidebar/session_tree.rs`
- `src/sidebar/prefs.rs`
- `src/sidebar/agent_tree.rs`

### Exact sites to fix
1. `src/sidebar/session_tree.rs:59-93,115-260` (`stall`, `commit-over-budget`):
   - Implement the frozen `SessionIndex` struct (`CONTRACT.md § P.3.3`) with `SessionIndex::build(sessions: &[SessionSummary]) -> Self` in a single `O(N)` pass (precomputing `by_id: HashMap<String, usize>`, `root_of: HashMap<String, String>`, `open_target: HashMap<String, String>`, `root_chats: HashSet<String>`, `subtrees: HashMap<String, Vec<String>>`).
   - Implement `active_roots_with_index` and `build_rows_with_index` (`CONTRACT.md § P.3.3`) using `index` in `O(N)` total time instead of calling `remote_mirrors` repeatedly.
   - Keep existing `root_of`, `open_target`, `is_root_chat`, `subtrees`, `active_roots`, `build_rows` functions intact (delegating to `SessionIndex::build` or `*_with_index`) so unit tests and callers never break.
2. `src/sidebar/session_tree.rs:691,726` (`stall` — **Owner Warning #5: 28 ms poll block**):
   - Replace `local_utc_offset_ms()`'s `Command::new("date").arg("+%z").output()` with `crate::bg::local_utc_offset_ms(now_ms)` (accepting `now_ms: i64`, or calling `crate::bg::local_utc_offset_ms(now_ms as i64)` directly in `day_group`).
   - Replace `local_tz_abbr()`'s `Command::new("date").arg("+%Z").output()` with `crate::bg::local_tz_abbr()`.
3. `src/sidebar/store.rs:351-425` (`stall` — **Owner Warning #4: 2,283 ms update block**):
   - Add the frozen cached fields on `StoreState`: `pub index: SessionIndex`, `pub active_roots: BTreeSet<String>`, `pub rail_rows: Vec<Row>`, `pub rail_elsewhere: usize`.
   - Fix `effective_lingering_map` (`399-413`) to look up `index.root_of(&sess.id)` in `O(1)` instead of calling `session_tree::root_of(&sess.id, sessions)` (`O(N^2 log N)`!).
   - Migrate the `ListSessions` fetch in `store.rs` to `s.rpc.call_map::<ListSessions, _>` so `SessionIndex::build(&list)` runs on the `theuth-rpc` worker thread before the UI closure swaps `s.sidebar.store.sessions` and `s.sidebar.store.index` and calls `rebuild_rows(s)`.
   - In `rebuild_rows(s)`: rebuild `s.sidebar.store.index` ONLY when `sessions` mutated since last index build (track a `sessions_gen: u64` vs `indexed_gen: u64`), compute `active_roots = active_roots_with_index(...)`, compute `(rows, running_elsewhere) = build_rows_with_index(...)`, and also compute `(rail_rows, rail_elsewhere)` (uncollapsed) once and store both on `StoreState`.
4. `src/sidebar/store.rs:327-348` (`idle-draw`): Update `store::poll` (accept `tx: &mut Tx` or return next-wake ms to `sidebar::poll`—keep `pub fn poll(s: &mut State, now_ms: u64, tx: &mut Tx) -> bool`? Note: `sidebar/mod.rs` is owned by `perf-sidebar-indicators`; keep `store::poll(s, now_ms) -> bool` signature unchanged and expose `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>` so `perf-sidebar-indicators` arms `SIDEBAR_LINGER` cleanly without cross-lane signature drift!).
5. `src/sidebar/prefs.rs:108,157,179-180` (`first-frame`, `stall`):
   - Implement `pub fn hydrate_async()` (`CONTRACT.md § P.3.3`): in headless mode no-op; otherwise compute `prefs_path()` and call `crate::bg::read_file_then(path, |s, res, tx| { ... apply_prefs(s, prefs); tx.instant(); })` so startup disk read never runs in `init`.
   - Keep `hydrate_state` / `load` for tests, and rewrite `save_state(s: &State)` to serialize `UiPrefs` to `Vec<u8>` and call `crate::bg::write_file_atomic(path, json)` (zero main-thread `std::fs` calls!).
6. `src/sidebar/agent_tree.rs:226-265` (`idle-draw`, `commit-over-budget`):
   - Keep `agent_tree::poll(s: &mut State, now_ms: u64) -> bool` signature intact and add `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>` for `sidebar::poll` to arm `bg::wake_keys::SIDEBAR_AGENT_AGO`.
   - Use `s.sidebar.store.index.subtree(root_id)` / `index.get(...)` instead of scanning all sessions in `agent_tree_row`.

### Seams used / provided
- Uses: `crate::bg::{write_file_atomic, read_file_then, local_utc_offset_ms, local_tz_abbr}`, `Rpc::call_map`.
- Provides: `SessionIndex`, `active_roots_with_index`, `build_rows_with_index`, `StoreState::{index, active_roots, rail_rows, rail_elsewhere}`, `prefs::hydrate_async`, `store::next_wake_ms`, `agent_tree::next_wake_ms`.

### Must NOT change visually / behaviourally
- Exact row ordering, remote-root mirror folding, linger window expiry, day-group buckets (`Today`/`Yesterday`/`Previous 7 days`/`Older`), headless UTC determinism (`offset == 0`, abbr `"UTC"`), and persisted prefs JSON schema.

### Tricky parts
- **Scene fixtures**: Headless scenes populate `s.sidebar.store.sessions` directly and call `store::rebuild_rows(s)`. Ensure `rebuild_rows(s)` detects when `s.sidebar.store.index` is stale (e.g., `index.len() != sessions.len()` or `sessions_gen != indexed_gen`) and rebuilds it cleanly so all headless scenes render identically!
- **Timestamp DST**: `bg::local_utc_offset_ms(now_ms as i64)` is DST-accurate and zero-cost (`localtime_r`). Pass `now_ms as i64` rather than caching one offset forever across DST transitions.

---

## LANE: perf-sidebar-indicators

### Owned files
- `src/sidebar/mod.rs`
- `src/sidebar/indicators.rs`
- `src/sidebar/session_item.rs`
- `src/sidebar/session_list.rs`

### Exact sites to fix
1. `src/sidebar/mod.rs:96-137` (`scroll-commit-poll` — **Owner Warning #2: 6 of 6 scroll frames**, `virtual-remount-fallback`, `idle-draw`):
   - Delete the `indicators::set_anim_ms(now_ms)` + `s.sidebar.store.rows_version += 1` + `anim_changed = true` loop!
   - Replace `has_visible_thinking(s)`'s O(N) scan of 4,874 sessions with an O(1) / small-set check over `s.sidebar.store.active_roots` (checking whether any active root has `LiveActivity::Thinking` or `running`).
   - When `!rune::is_headless() && has_thinking`: call `indicators::tick_thinking_live(now_ms)` (updates the shared `LiveShape` in-place) and `tx.wake_after_key(crate::bg::wake_keys::SIDEBAR_THETA, Duration::from_millis(33))`, and **DO NOT** increment `rows_version` and **DO NOT** set `anim_changed = true` (returns `false`!). When `!has_thinking`, call `tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_THETA)`.
   - Arm `bg::wake_keys::SIDEBAR_LINGER` from `store::next_wake_ms(s, now_ms)` (cancel when `None`) and `bg::wake_keys::SIDEBAR_AGENT_AGO` from `agent_tree::next_wake_ms(s, now_ms)` (cancel when `None`).
   - Pass `tx` through to `rail::poll`, `workspaces::poll`, `app_sidebar::poll`? Wait: check existing signatures in `sidebar/mod.rs`! Currently `rail::poll(s, now_ms)`, `workspaces::poll(s, now_ms)`, `app_sidebar::poll(s, now, now_ms)` don't take `tx`. Keep those signatures OR coordinate via `next_wake_ms` helpers — wait: let's freeze in this brief that `perf-sidebar-rail` keeps `rail::poll(s, now_ms)`, `workspaces::poll(s, now_ms)`, `app_sidebar::poll(s, now, now_ms)` AND exposes `pub(crate) fn next_wake_ms(...) -> Option<u64>` (just like `store` and `agent_tree`), and `sidebar/mod.rs` arms/cancels `SIDEBAR_RAIL_HOVER`, `SIDEBAR_RAIL_TIP`, `SIDEBAR_LIBRARY_HOVER`, `SIDEBAR_SPACES_HOVER`, `SIDEBAR_WIDTH` in `sidebar::poll`! That avoids ANY cross-lane signature conflict!
2. `src/sidebar/indicators.rs:20-36,199-213` (`scroll-commit-poll`, `commit-over-budget`):
   - Replace `ANIM_CLOCK_MS` + per-commit `canvas(shape)` rebuild in `thinking_indicator(size, color)` with a color-keyed cache of `rune::LiveShape` (`thread_local! RefCell<HashMap<u32, LiveShape>>`, keyed by packed RGBA8 of `color`).
   - `thinking_indicator(size, color)` returns `rune::canvas_live(&live_shape).size(size, size).a11y_hidden()` inside the `size × size` box (or `el().size(size, size).live_shape(&live_shape)` — check `canvas_live(&live_shape)` preserves `view_box(24.0, 24.0)` scaling!).
   - `pub(crate) fn tick_thinking_live(now_ms: u64)` computes `dx = theta_eclipse_dx(now_ms)` once per 33 ms tick and updates every cached `LiveShape` via `live.update(|mut shape| { ... })`. In headless mode (`rune::is_headless()`), initialize every `LiveShape` at `dx = 1.2` and never tick it.
3. `src/sidebar/session_list.rs:526-540,563-586` (`scroll-commit-handler`, `virtual-remount-fallback`):
   - Keep `tx.live_only()` on `on_scroll_offset_state` (`539`). Verify nothing inside `session_list.rs` mutates `rows_version` during scroll.
4. `src/sidebar/session_item.rs` (`commit-over-budget`, `hover-rows`):
   - Verify all row hover visuals (background fill, action buttons reveal) use `El::hover_group()` + `group_opacity` / `group_fill` / `hover_alone` with zero `on_hover*` handlers.
   - Replace any linear scan over `s.sidebar.store.sessions` (e.g. `session_tree::root_of` / `open_target` / `subtrees`) with O(1) calls on `s.sidebar.store.index`.

### Seams used / provided
- Uses: `crate::bg::wake_keys::SIDEBAR_*`, `StoreState::{index, active_roots}`, `store::next_wake_ms`, `agent_tree::next_wake_ms`, `rail::next_wake_ms`, `workspaces::next_wake_ms`, `app_sidebar::next_wake_ms`, `library_popover::next_wake_ms`.
- Provides: `indicators::tick_thinking_live(now_ms: u64)` (`thinking_indicator(size, color)` external signature unchanged).

### Must NOT change visually / behaviourally
- Exact `Moon \ Shadow` alpha cutout crescent and 55% alpha reed-pen bar on `thinking_indicator`, exact 3 s `.theta-glyph-eclipse` bezier curve, exact `+1.2` rest pose in headless mode, and smooth 60 fps scrolling in `SessionList`.

### Tricky parts
- **`LiveShape` cache size**: There are only ~4 distinct indicator colors (light/dark primary/accent/muted). Cap or clear the thread-local map if it ever exceeds 16 entries so theme toggles never leak.
- **`idle-draw` safety**: When `has_thinking` is false, `sidebar::poll` MUST call `tx.cancel_wake(wake_keys::SIDEBAR_THETA)` so zero frames wake at rest.

---

## LANE: perf-sidebar-rail

### Owned files
- `src/sidebar/rail.rs`
- `src/sidebar/rail_popover.rs`
- `src/sidebar/app_sidebar.rs`
- `src/sidebar/workspaces.rs`
- `src/sidebar/library_popover.rs`

### Exact sites to fix
1. `src/sidebar/rail.rs:535` (`hover-rows` — **Owner Warning #3: 8 elements**):
   - Add `.hover_delays(Duration::from_millis(HOVER_DWELL_MS), Duration::from_millis(CLOSE_DELAY_MS))` to every rail section button trigger so sweeping quickly across the 8+ rail buttons fires **zero** enter/leave callbacks!
   - Inside `on_hover_change(s, inside, tx)`:
     - On `inside == true` (already dwelled `HOVER_DWELL_MS`!): open the popover directly if not already open; if already open on the same section, call `tx.live_only()`!
     - On `inside == false` (already stayed out `CLOSE_DELAY_MS`!): close only if `!pointer_in_popover && !pinned_open && !nested_open`; if popover remains open (pointer moved into popover or pinned), call `tx.live_only()`!
   - Always call `tx.live_only()` whenever `s.sidebar.rail.open_popover` did not change!
2. `src/sidebar/rail.rs:125,168,202,210,362,384,614,628` (`commit-over-budget`, `first-frame`):
   - Replace EVERY `session_tree::{root_of, active_roots, build_rows, subtrees}` call in `rail.rs` with O(1) reads from `s.sidebar.store.index`, `&s.sidebar.store.active_roots`, and `&s.sidebar.store.rail_rows` / `s.sidebar.store.rail_elsewhere`! Zero `O(N)` tree walks inside `view`!
3. `src/sidebar/rail.rs:975-1020` (`idle-draw`): Keep `pub fn poll(s: &mut State, now_ms: u64) -> bool` and expose `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>` returning remaining ms only while `hover_candidate.is_some() || close_since_ms.is_some()`.
4. `src/sidebar/rail_popover.rs:102` (`hover-rows`, `scroll-commit-handler`): In `on_hover_change` on the popover surface, update `pointer_in_popover` / `close_since_ms`, arm `tx.wake_after_key(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER, Duration::from_millis(CLOSE_DELAY_MS))` on leave when not pinned, and **always call `tx.live_only()`** (it never changes `open_popover` directly!).
5. `src/sidebar/rail_popover.rs:364,455,460,570,803,845,863,1015,1033,1281` (`commit-over-budget`): Replace all 10 `session_tree::{subtrees, is_root_chat, open_target, active_roots}` calls with O(1) lookups on `s.sidebar.store.index` and `&s.sidebar.store.active_roots`.
6. `src/sidebar/app_sidebar.rs:104-161,345,433` (`hover-rows`, `scroll-commit-poll`, `idle-draw`):
   - At `345` (rail nav buttons — >= 8 buttons!) add `.hover_delays(Duration::from_millis(120), Duration::from_millis(CLOSE_DELAY_MS))` and call `tx.live_only()` whenever `rail_tip_key` does not change.
   - At `433` (`RailTip` card surface `on_hover_change`): update `rail_tip_in_card` / `rail_tip_close_ms`, arm `tx.wake_after_key(crate::bg::wake_keys::SIDEBAR_RAIL_TIP, Duration::from_millis(CLOSE_DELAY_MS))` on leave, and **always call `tx.live_only()`**!
   - Expose `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>` returning `Some(16)` while `!rune::is_headless() && !s.sidebar.shell.dragging && (s.sidebar.shell.target_width() - s.sidebar.shell.display_width).abs() >= 0.5`, else remaining `rail_tip_close_ms`, else `None`.
7. `src/sidebar/workspaces.rs:323-353,1410,1501,1623` (`hover-rows`, `idle-draw`):
   - Add `.hover_delays(Duration::from_millis(120), Duration::from_millis(150))` on the rail spaces trigger (`1410`).
   - In all three `on_hover_change` handlers (`1410, 1501, 1623`), call `tx.live_only()` whenever `s.sidebar.spaces.popover_open` did not change, and arm `tx.wake_after_key(crate::bg::wake_keys::SIDEBAR_SPACES_HOVER, ...)` on leave.
   - Expose `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>`.
8. `src/sidebar/library_popover.rs:374-410,1456,1484` (`hover-rows`, `idle-draw`):
   - Add `.hover_delays(Duration::from_millis(120), Duration::from_millis(150))` on the rail Library trigger (`1456`).
   - In both `on_hover_change` handlers (`1456, 1484`), call `tx.live_only()` whenever `s.sidebar.library.open` did not change, and arm `tx.wake_after_key(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER, ...)` on leave.
   - Expose `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>`.

### Seams used / provided
- Uses: `crate::bg::wake_keys::{SIDEBAR_RAIL_HOVER, SIDEBAR_RAIL_TIP, SIDEBAR_LIBRARY_HOVER, SIDEBAR_SPACES_HOVER, SIDEBAR_WIDTH}`, `StoreState::{index, active_roots, rail_rows, rail_elsewhere}`.
- Provides: `next_wake_ms` helpers in `rail`, `app_sidebar`, `workspaces`, `library_popover` (called by `perf-sidebar-indicators` in `sidebar/mod.rs`).

### Must NOT change visually / behaviourally
- Hovering a rail button for 120 ms still opens its popover; crossing from the trigger into the popover still keeps it open; moving away still closes it after 150 ms grace; clicking still pins it open; nested menus/rename still keep it pinned.

### Tricky parts
- **`live_only` stale-view rule**: Never call `tx.live_only()` on a branch that mutated a field read by `view()` (e.g. `open_popover`, `rail_tip_key`, `popover_open`, `library.open`). Only call `tx.live_only()` when ONLY non-rendered bookkeeping fields (`pointer_in_*`, `close_since_ms`, `close_at_ms`, `hover_candidate`) changed!

---

## LANE: perf-trellis

### Owned files
- `crates/trellis/src/workspace.rs`
- `crates/trellis/src/tabs.rs`
- `crates/trellis/src/panel.rs`
- `crates/trellis/src/menu.rs`
- `crates/trellis/src/persist.rs`

### Exact sites to fix
1. `crates/trellis/src/workspace.rs:2694-2700` (`scroll-commit-handler`):
   - Replace `.on_layout(...)` with `.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| { ... })`.
   - Check whether `ws.is_dark`, `ws.reduced_motion`, `ws.forced_colors`, or viewport `(r[2], r[3])` (within `0.5` pt deadband) actually changed; if nothing changed, call `tx.live_only()`.
2. `crates/trellis/src/workspace.rs:2711-2714` (`scroll-commit-handler`):
   - In `.on_wheel(move |s: &mut S, ev: WheelEvent, tx: &mut Tx| { ... })`: if `!ws.handle_wheel(ev)`, call `tx.live_only()` before returning `false`! (Otherwise every scroll wheel notch over any transcript inside a pane commits the entire workspace!)
3. `crates/trellis/src/tabs.rs:174,280,286,327,329` (`scroll-commit-read`):
   - At `327, 329`: replace `cx.window_layout(&accessories_key).map_or(0.0, |r| r[2])` and `cx.window_layout(&menu_btn_key).map_or(20.0, |r| r[2])` with `cx.layout_size(&accessories_key).map_or(0.0, |s| s[0])` and `cx.layout_size(&menu_btn_key).map_or(20.0, |s| s[0])`.
   - At `174, 280, 286`: only read `cx.window_layout(...)` when `ws.drag.is_some()` (or use `cx.layout_size(&tablist_key)` for steady-state tab width computation so scrolling never triggers `scroll-commit-read`).
4. `crates/trellis/src/panel.rs:566,567,1340` (`scroll-commit-read`):
   - At `566, 567`: replace `cx.window_layout(...).map_or(..., |r| r[2])` with `cx.layout_size(...).map_or(..., |s| s[0])`.
   - At `1340`: gate `cx.window_layout(&pill_key)` so it only runs when the pill's floating menu/drag is active (or read via `Cx::window_layout_with` / on-press).
5. `crates/trellis/src/menu.rs:1001,1066,1138` (`hover-rows`, `scroll-commit-read`):
   - At `1001`: paint item hover highlight with `.hover_fill(...)` instead of state; only mutate `ws.menu` state in `on_hover_change` when opening/closing a submenu (attach `.hover_delays(Duration::from_millis(80), Duration::from_millis(80))` on submenu triggers), and call `tx.live_only()` whenever menu state did not change!
   - At `1066, 1138`: ensure `cx.window_layout(root_key)` / `cx.window_layout(&sub_key)` only execute when the menu / submenu is actually open (never on closed menus).
6. `crates/trellis/src/persist.rs:118,125,133-138,146,190` (`stall`, `first-frame`):
   - Add the two frozen helper methods (`CONTRACT.md § P.3.5`):
     - `FileStorage::path_for_key(&self, key: &str) -> std::path::PathBuf`
     - `PersistDebouncer::take_due(&mut self, now_ms: f64) -> Option<LayoutDocument>`
   - Keep existing `FileStorage` `StorageBackend` impl intact for sync tests.

### Seams used / provided
- Uses: Rune core APIs only (`Cx::layout_size`, `El::on_layout_tx`, `Tx::live_only`, `El::hover_delays`, `El::hover_fill`).
- Provides: `FileStorage::path_for_key`, `PersistDebouncer::take_due` (`CONTRACT.md § P.3.5`).

### Must NOT change visually / behaviourally
- **CRITICAL**: `crates/trellis/` MUST NEVER import anything from `theuth-rune`! Keep `#![forbid(unsafe_code)]`.
- Exact Trellis 0.3.0 split/resize/drag (`DROP_SLOT`), tab close (`PanesTabClose`), keyboard navigation, and menu positioning.

### Tricky parts
- **Tabbar drag metrics**: When `ws.drag.is_some()` is true, `tabs.rs` still needs window-relative rects for drop hit-testing; gating `cx.window_layout` on `ws.drag.is_some()` preserves 100% drag fidelity while eliminating all steady-state `scroll-commit-read` warnings!

---

## LANE: perf-panes-status

### Owned files
- `src/panes/lib_panes.rs`
- `src/panes/mod.rs`
- `src/status/store.rs`
- `src/status/background_area.rs`
- `src/status/bar.rs`

### Exact sites to fix
1. `src/panes/lib_panes.rs:476,499,516-551` (`stall`, `first-frame`, `scroll-commit-poll`):
   - Implement a lightweight `BgFileStorage` implementing `trellis::StorageBackend`: holds an in-memory `HashMap<String, String>` cache; `get_item` reads strictly from memory (0 disk IO); `set_item` updates memory and dispatches `crate::bg::write_file_atomic(path, value.into_bytes())`; `remove_item` removes from memory and dispatches `crate::bg::remove_file(path)`.
   - Use `trellis::FileStorage::new(dir).path_for_key(key)` to match the exact existing on-disk filename encoding!
   - In `start(s)` (called from `on_ready`): install `BgFileStorage`, and load persisted workspace JSON asynchronously via `crate::bg::read_file_then(path, |s, res, tx| { ... hydrate_from_bytes(s, bytes); tx.instant(); })` (headless remains no-op).
   - In `poll(s, now_secs, tx)`: arm `tx.wake_after_key(bg::wake_keys::PANES_SPRING, Duration::from_millis(16))` ONLY while Trellis springs/tweens are active, `PANES_ARRIVAL` ONLY while tile arrivals are animating, and `PANES_PERSIST` ONLY while a debounced save is pending; cancel each key immediately when settled. Never return `true` when nothing visible changed.
2. `src/panes/mod.rs:290-325` (`idle-draw`): Audit `panes::poll` so it delegates cleanly to `lib_panes::poll` and returns `false` at idle.
3. `src/status/store.rs:811-965` (`scroll-commit-poll`, `idle-draw`):
   - In `status::store::poll(s, now, tx)` (rename `_tx` → `tx`):
     - Arm `tx.wake_after_key(bg::wake_keys::STATUS_NOTICE, remaining)` ONLY while `held_notice` or `current_notice.expires_ms` is active; cancel when none.
     - Arm `tx.wake_after_key(bg::wake_keys::STATUS_RECONNECT, Duration::from_secs(1))` ONLY while `is_down(eff)`; cancel when open.
     - Arm `tx.wake_after_key(bg::wake_keys::STATUS_RATE_ROLL, Duration::from_secs(1))` ONLY while any rate bucket or `open_count` is non-zero; cancel when silent.
     - For the Plucked-Cord sparkline (`904-957`): arm `tx.wake_after_key(bg::wake_keys::STATUS_SPARK, Duration::from_millis(16))` ONLY while active, cancel when settled; update the sparkline curve geometry into a shared `rune::LiveShape` (`pub(crate) fn sparkline_live_shape() -> &'static LiveShape` or thread-local) so wave oscillations never force a view commit during scroll (only return `true` when `spark_w` layout width or notice/bucket state changes, or bind width cleanly).
4. `src/status/store.rs:1080` (`stall`): Wrap `Command::new(bin)...spawn()` inside `crate::bg::spawn("theuth-relaunch", move || { ... })` so process launch never blocks the UI thread.
5. `src/status/background_area.rs:60-115` (`scroll-commit-poll`, `idle-draw`):
   - Rename `_tx` → `tx`. Arm `tx.wake_after_key(bg::wake_keys::STATUS_HORIZON, Duration::from_millis(16))` ONLY while any tray has `(target - horizon_anim).abs() > 1e-4`, cancelling on settle.
   - Arm `tx.wake_after_key(bg::wake_keys::STATUS_HELD_DEADLINE, Duration::from_secs(1))` ONLY while `held_strip::has_active_deadlines(s, now_u64)`, cancelling when false.
6. `src/status/bar.rs` (`scroll-commit-poll`, `commit-over-budget`):
   - Bind the Plucked-Cord sparkline canvas to `store::sparkline_live_shape()` via `rune::canvas_live` (static fallback in headless mode so snapshots stay deterministic).
   - Ensure closed status-bar popovers build no hidden body trees.

### Seams used / provided
- Uses: `crate::bg::{spawn, read_file_then, write_file_atomic, remove_file, wake_keys::{PANES_*, STATUS_*}}`, `trellis::FileStorage::path_for_key`.
- Provides: `BgFileStorage` (internal to `lib_panes.rs`), `status::store::sparkline_live_shape`.

### Must NOT change visually / behaviourally
- Exact 22 px `StatusBar` layout, Plucked-Cord spring feel and wave amplitude, 320 ms Folded Horizon drawer ease, workspace layout persistence file format (`~/.config/theuth/rune-panes/`), and all 4 status/panes headless scenes.

### Tricky parts
- **Async panes hydration race**: If the user opens a session before async disk load finishes, don't clobber an already-populated workspace — only apply loaded layout when the user hasn't mutated panes yet (track a `user_mutated: bool` flag).

---

## LANE: perf-ui-composer

### Owned files
- `src/ui/command.rs`
- `src/ui/tooltip.rs`
- `src/composer/mod.rs`
- `src/composer/voice_hold.rs`
- `src/composer/attach/mod.rs`
- `src/composer_meta/mod.rs`
- `src/composer_meta/composer_meta.rs`
- `src/new_chat/new_chat_pane.rs`

### Exact sites to fix
1. `src/ui/command.rs:600` (`hover-rows` — 348 models in `ModelPicker`!):
   - Remove the committing `item.on_hover(move |s| s.ui.set_highlighted(...))`!
   - Paint pointer hover with `.hover_fill(t.accent)` (and `.hover_group()` if child text color changes) so hovering across all 348 items in `ModelPicker` emits **zero** view commits while keeping keyboard arrow selection (`highlighted`) working identically!
2. `src/ui/tooltip.rs:180` (`hover-rows`):
   - In `.on_hover_change(move |st, inside, tx| { ... })`: if `st.ui.is_tooltip_open(&hover_key) == inside`, call `tx.live_only()` and return immediately (eliminates spurious leave commits on unopened triggers).
3. `src/composer/mod.rs:308-365` (`idle-draw`):
   - Replace unkeyed `tx.wake_after(...)` (`344, 354`) with `tx.wake_after_key(crate::bg::wake_keys::COMPOSER_STOP_HOLD, Duration::from_millis(50))` and `tx.wake_after_key(crate::bg::wake_keys::COMPOSER_SEND_ANIM, ...)`, calling `tx.cancel_wake(...)` once each timer finishes.
4. `src/composer/voice_hold.rs:85-113` (`idle-draw`):
   - Replace unkeyed `tx.wake_at(...)` (`97, 109`) with `tx.wake_at_key(crate::bg::wake_keys::COMPOSER_VOICE_HOLD, ...)`, calling `tx.cancel_wake(...)` when `self.stage == VoiceStage::Idle && self.exit.is_none()`.
5. `src/composer/attach/mod.rs:447,701` (`stall`):
   - In `add_file_path`: immediately push `HeldItem::File { path, name, width: 0, height: 0, size_bytes: None, pixels: None, image_failed: false }` and return without touching the filesystem.
   - If `!rune::is_headless()`, dispatch `crate::bg::spawn_then("theuth-attach-decode", move || { let size_bytes = std::fs::metadata(&path).ok().map(|m| m.len()); let img = if is_img { decode_local_image(&path, 512) } else { None }; (size_bytes, img) }, move |s, (size_bytes, img), tx| { ... patch held item k ... tx.instant(); })`.
   - Note: `add_file_path` currently takes `&mut self` (only `AttachState`). Either dispatch via `bg::spawn_then` directly from inside `add_file_path` (since `bg::spawn_then` uses the global `AppHandle<State>` and updates `s.attach.held` by key `k`!) so callers' signatures don't even need to change!
6. `src/composer_meta/mod.rs:574-582` (`idle-draw`):
   - Update `pub fn poll(s: &mut State, now_ms: u64, tx: &mut Tx) -> bool` (call site in `app.rs:155` updated by `perf-rpc-host`).
   - While `s.meta.context_clear_armed_at_ms` is `Some(armed_at)` and not expired, arm `tx.wake_after_key(crate::bg::wake_keys::COMPOSER_META_CLEAR, Duration::from_millis(remaining))`; cancel on disarm.
7. `src/composer_meta/composer_meta.rs:971` (`hover-rows`):
   - Add `.hover_delays(Duration::from_millis(80), Duration::from_millis(60))` to compact icon buttons, and inside `on_hover_change(s, hovered, tx)` call `tx.live_only()` whenever `s.meta.context_compact_hint` did not change.
8. `src/new_chat/new_chat_pane.rs` (`first-frame`, `commit-over-budget`):
   - Wrap the static `EclipseMark` + greeting hero block in `rune::memo("new-chat/hero", (cx.system_dark(), compact), || { ... })` (ensure inner root does not carry a conflicting `.key(...)` to avoid `memo-key-replaced`!).

### Seams used / provided
- Uses: `crate::bg::{spawn_then, wake_keys::{COMPOSER_STOP_HOLD, COMPOSER_SEND_ANIM, COMPOSER_VOICE_HOLD, COMPOSER_META_CLEAR}}`.
- Provides: `composer_meta::poll(s: &mut State, now_ms: u64, tx: &mut Tx) -> bool`.

### Must NOT change visually / behaviourally
- Exact `ModelPicker` hover/keyboard highlight look, tooltip delay and positioning, Esc-hold ring and voice-hold timers, instant thumbnail appearance once decoded, and `new-chat` / `new-chat-dark` headless snaps.

### Tricky parts
- **Keyboard vs pointer in `CommandItem`**: Keep `.fill(if is_highlighted { t.accent } else { Color::TRANSPARENT }).hover_fill(t.accent)` so both keyboard navigation and pointer hover show the exact same accent fill without committing on pointer motion.
- **`memo-key-replaced`**: Inside `rune::memo("new-chat/hero", ...)`, do NOT put a different `.key(...)` on the returned root element.

---

## LANE: perf-session-transcript

### Owned files
- `src/session/transcript.rs`
- `src/session/scroll.rs`
- `src/session/ruler.rs`
- `src/session/message_assistant.rs`
- `src/session/message_simple.rs`
- `src/session/mod.rs`

### Exact sites to fix
1. `src/session/transcript.rs:172,287-288` (`virtual-remount-fallback`, `commit-over-budget`):
   - Add `.virtual_rows_append_only()` right alongside `.virtual_rows_version(v_version).virtual_rows_prefix_version(slice.prefix_version)`. Verify `prefix_version` is bumped whenever rows are prepended or non-tail rows mutate (so `virtual-append-broken` never fires!).
2. `src/session/transcript.rs:425-456` (`scroll-commit-handler`):
   - **High-impact fix**: Currently `on_scroll_offset_state` mutates `sl.scroll.active_row` on EVERY scroll frame without calling `tx.live_only()`, causing a full view rebuild on every single scroll frame!
   - Maintain a per-session `rune::Live<f32>` scroll fraction (e.g. `pub(crate) fn live_scroll_frac(session_id: &str) -> Live<f32>` in `scroll.rs` or on `SessionScrollState`).
   - Inside `on_scroll_offset_state`:
     - Update the `Live<f32>` fraction (`(pos.offset[1] / pos.max[1]).clamp(0.0, 1.0)`).
     - Track `let mut needs_commit = false;`.
     - Set `needs_commit = true` ONLY if `pinned_bottom` actually changed (`true -> false`), OR if `should_load` triggered `trigger_load_earlier(...)`.
     - If `!needs_commit`, call `tx.live_only()`!
3. `src/session/ruler.rs` (`scroll-commit-handler`):
   - Bind the ruler's active indicator pill/thumb position to `scroll::live_scroll_frac(session_id)` via `El::live_offset` (or update `active_row` only on scroll-stop via `tx.wake_after_key(bg::wake_keys::SESSION_SCROLL_SETTLE, Duration::from_millis(120))` while moving the live thumb smoothly on every frame via `Live<f32>`!). Zero view commits while scrolling!
4. `src/session/scroll.rs:114-185` (`idle-draw`, `instant-scroll`):
   - Arm `tx.wake_after_key(crate::bg::wake_keys::SESSION_SCROLL_SETTLE, remaining)` ONLY while `entering_until` or `flash_until` has pending expirations; cancel when empty.
   - Verify `try_execute_jump` never loops `scroll_to_instant` across 8 consecutive committing frames (use `Tx::scroll_to_with` or single-shot jump).
5. `src/session/message_assistant.rs:280-325` (`commit-over-budget`):
   - Add `.on_link_key("theuth-href")` right next to `.on_link_tx::<State>(...)` (`304`) so `rune-kit`'s internal Markdown cache hits across commits!
   - Wrap settled (`!*streaming`) assistant message body stacks in `rune::memo(memo_id, (entry.id, raw_text.len(), content_hash, search_query, cx.system_dark()), || { ... })` (match outer key or omit conflicting `.key(...)` on root to avoid `memo-key-replaced`!).
6. `src/session/message_simple.rs:166,615` (`commit-over-budget`):
   - Add `.on_link_key(...)` to any `Markdown` with `.on_link*`, and wrap settled simple/user/system Markdown bodies in `rune::memo` keyed on `(session_id, entry.id, content_hash, search_query, cx.system_dark())`.
7. `src/session/mod.rs:603-650` (`idle-draw`):
   - Verify `session::poll` returns `false` when idle and passes `tx` to all sub-polls (`scroll::poll`, `approvals_store::poll`, `job_card::poll`, `media_player::poll`, `cells::poll`, `citations::poll`).

### Seams used / provided
- Uses: `crate::bg::wake_keys::SESSION_SCROLL_SETTLE`, `rune::Live<f32>`, `rune::memo`, `Markdown::on_link_key`, `El::virtual_rows_append_only`.
- Provides: `scroll::live_scroll_frac(session_id: &str) -> Live<f32>` (internal to `perf-session-transcript`).

### Must NOT change visually / behaviourally
- Exact stick-bottom streaming behavior, upward-scroll unpinning, Jump-to-Latest button appearance, right-edge turn `Ruler` active indicator and click-to-jump, search match highlights, and all `session-*` headless scenes.
- **Zero `trellis` imports** inside `src/session/`.

### Tricky parts
- **`virtual-append-broken`**: Double-check every place `slice.rows` is rebuilt/prepended in `session` — `slice.prefix_version` must bump whenever an existing row's key changes or older rows are prepended, while staying constant when only the tail streaming message grows.
- **`memo` key hygiene**: Never reuse the same `memo` id twice in one frame (`memo-id-reused`) and never put a different `.key(...)` on the root element returned by `memo` (`memo-key-replaced`).

---

## LANE: perf-session-tools-artifacts

### Owned files
- `src/session/code_cards.rs`
- `src/session/artifact_card.rs`
- `src/session/artifact_panel.rs`
- `src/session/typst_card.rs`
- `src/session/mermaid_card.rs`
- `src/session/model3d_card.rs`
- `src/session/diagram_frame.rs`
- `src/session/job_card.rs`
- `src/session/approvals_store.rs`

### Exact sites to fix
1. `src/session/artifact_card.rs:736`, `src/session/mermaid_card.rs:386`, `src/session/model3d_card.rs:1303`, `src/session/typst_card.rs:1603` (`text-align-ignored`):
   - All 4 call `.align(Align::Start)` on a `col()`. Replace `.align(Align::Start)` with `.items_start()`.
2. `src/session/diagram_frame.rs:359` (`scroll-commit-handler`):
   - In `.on_wheel(move |s, ev, tx| { ... })` (rename `_tx` → `tx`): when `!(ev.mods.ctrl || ev.mods.cmd)`, call `tx.live_only()` before returning `false` so ordinary transcript scrolling over diagrams does not commit the view!
3. `src/session/diagram_frame.rs:876` (`stall`):
   - In `save_bytes_dialog`: replace `let _ = std::fs::write(path, &bytes);` inside `tx.save_file` callback with `crate::bg::write_file(path, bytes);` (clone/move `bytes` once into `bg::write_file`, zero main-thread disk IO!).
4. `src/session/code_cards.rs:782,1197,1272` (`commit-over-budget`):
   - Replace per-call `Highlighter::builtin()` with a `thread_local!` cached `Highlighter` instance (use `highlight_streaming` when streaming).
   - Wrap rendered `FileViewCard`, `DiffViewCard`, and syntax-highlighted code bodies in `rune::memo` keyed on `(card_key, content_hash, lang, cx.system_dark(), expanded, diff_mode)`.
5. `src/session/artifact_card.rs:590-592`, `src/session/artifact_panel.rs:1034,1091,1639`, `src/session/mermaid_card.rs`, `src/session/typst_card.rs`, `src/session/model3d_card.rs` (`commit-over-budget`):
   - Wrap settled Markdown / Mermaid / Typst / Model3D heavy card bodies in `rune::memo` keyed on `(card_key, content_hash, cx.system_dark(), view_mode)` (omit conflicting `.key(...)` on the returned root element to avoid `memo-key-replaced`).
6. `src/session/job_card.rs:81-125` (`idle-draw`):
   - Arm `tx.wake_after_key(crate::bg::wake_keys::SESSION_JOB_TAIL, Duration::from_secs(2))` ONLY when `any_active`, and call `tx.cancel_wake(crate::bg::wake_keys::SESSION_JOB_TAIL)` when `!any_active`.
7. `src/session/approvals_store.rs:441-545` (`idle-draw`):
   - Replace unkeyed `tx.wake_after(...)` while `has_collecting || active_show` with `tx.wake_after_key(crate::bg::wake_keys::SESSION_APPROVALS, Duration::from_secs(1))`, calling `tx.cancel_wake(crate::bg::wake_keys::SESSION_APPROVALS)` when idle.

### Seams used / provided
- Uses: `crate::bg::{write_file, wake_keys::{SESSION_JOB_TAIL, SESSION_APPROVALS}}`, `rune::memo`, `Highlighter::builtin` (cached), `Highlighter::highlight_streaming`.
- Provides: None (all external signatures unchanged).

### Must NOT change visually / behaviourally
- Exact syntax highlighting palette, diff unified/split rendering, diagram zoom/pan with `Cmd/Ctrl + wheel`, save-file dialog flow, error card alignment (`.items_start()` is visually identical for `col()`), and all `session-tools-family`, `session-approvals-asks`, and `session-artifacts-media` headless scenes.

### Tricky parts
- **Stateful interactive controls inside `memo`**: Only wrap the pure/heavy *body* (Markdown/highlighted code/diagram canvas) inside `rune::memo`, or include every interactive toggle (`expanded`, `diff_mode`, `copied`, `zoom_rev`) in the `memo` version tuple so UI toggles still update immediately!

---

## LANE: perf-session-media

### Owned files
- `src/session/media_image.rs`
- `src/session/media_compare.rs`
- `src/session/media_gallery.rs`
- `src/session/media_player.rs`
- `src/session/media_annotations.rs`

### Exact sites to fix
1. `src/session/media_image.rs:1340,1343` (`stall`):
   - Inside `tx.save_file` callback: NEVER call `std::fs::read(&src_path)` or `std::fs::write(&dest, data)` on the UI thread!
   - Capture `raw_bytes: Option<Vec<u8>>` and `src_path: PathBuf` and run `crate::bg::spawn_then("theuth-save-image", move || { let data = raw_bytes.or_else(|| std::fs::read(&src_path).ok()).ok_or_else(|| "Image bytes not loaded yet".to_owned())?; std::fs::write(&dest, data).map_err(|e| format!("Save image failed: {e}")) }, move |st_app, res, tx2| { ... tx2.instant(); })`.
2. `src/session/media_image.rs:1459` (`scroll-commit-handler`):
   - In `.on_wheel`: when `!(ev.mods.ctrl || ev.mods.cmd)`, call `tx.live_only()` before returning `false` so normal transcript scrolling over images causes 0 commits!
3. `src/session/media_compare.rs:769,795` (`scroll-commit-handler`, `hover-rows`):
   - In `on_pointer_move_local` (`769`) and `on_hover_change` (`795`): only commit when a visible view-built overlay actually changes; call `tx.live_only()` when only storing pointer position or when not in loupe/hover-reveal mode, and drive loupe/cursor reticle position via `Live<[f32; 2]>` + `El::live_offset` + `tx.live_only()`.
4. `src/session/media_annotations.rs:1264,1278` (`scroll-commit-handler`, `hover-rows`):
   - In `on_pointer_move_local` (`1264`): when `tool != AnnotationToolKind::Eraser`, call `tx.live_only()` unconditionally! When `tool == AnnotationToolKind::Eraser`, drive the eraser preview circle via `Live<[f32; 2]>` / `LiveShape` + `tx.live_only()` instead of calling `tx.instant()` (0 view commits while moving the mouse!).
   - In `on_hover_change` (`1278`): update the eraser `Live` visibility/pos and call `tx.live_only()`.
5. `src/session/media_gallery.rs:987` (`scroll-commit-handler`):
   - In lightbox `on_wheel`: if zoom clamped to the exact same value (`(next - prev).abs() < 1e-4`), call `tx.live_only()`.
6. `src/session/media_player.rs:467-522,1646,1651,2381,2386` (`scroll-commit-poll`, `scroll-commit-handler`, `hover-rows`):
   - **High-impact fix**: In `media_player::poll(_s, now_secs, tx)` (rename `_tx` → `tx`):
     - Store per-player `Live<f32>` (normalized playhead `0.0..=1.0`) and `LiveText` (formatted `mm:ss` current time) on each player state.
     - During active playback, update `live_progress.set(frac)` and `live_time.set(fmt_time)` on every 50 ms tick, arm `tx.wake_after_key(crate::bg::wake_keys::SESSION_MEDIA_PLAYER, Duration::from_millis(50))`, and return **`false`**! Return `true` ONLY when `playing` transitions (`true -> false` on natural end) or `duration_ms` first resolves. Cancel `SESSION_MEDIA_PLAYER` when `!any_active`.
     - Bind the scrubber fill/thumb to `live_progress` (`El::live_offset` / `LiveShape`) and the timecode label to `live_time` (`El::live_text` on a plain `text(...)` element — avoid `live-text-ignored`!).
   - In scrub-bar `on_pointer_move_local` / `on_hover_change` (`1646, 1651, 2381, 2386`): drive hover scrub indicator / timecode via `Live` + `tx.live_only()` so moving across the timeline commits 0 times!

### Seams used / provided
- Uses: `crate::bg::{spawn_then, wake_keys::SESSION_MEDIA_PLAYER}`, `rune::Live<f32>`, `rune::LiveText`, `rune::LiveShape`, `El::live_text`, `Tx::live_only`.
- Provides: None (all external signatures unchanged).

### Must NOT change visually / behaviourally
- Exact image viewer zoom/pan/save toast, split-wipe compare drag, annotation drawing/erasing, lightbox zoom, audio waveform + video scrubber visuals, A/B loop wrapping, and `session-artifacts-media` headless scene.

### Tricky parts
- **`live-text-ignored`**: `El::live_text` ONLY works on plain `text(...)` elements (not rich/editable/links/selectable-rich). Keep the timecode readout a plain `text(initial_str).live_text(&live_time)`.
- **Headless determinism**: In `rune::is_headless()`, initialize `Live<f32>` and `LiveText` from `st.current_ms` / `st.duration_ms` and return `false` immediately from `poll`.

---

## LANE: perf-session-surface-cells

### Owned files
- `src/session/surface/parse.rs`
- `src/session/surface/openui.rs`
- `src/session/surface/registry.rs`
- `src/session/surface/widgets.rs`
- `src/session/surface/diagrams/charts.rs`
- `src/session/surface/diagrams/flow_area.rs`
- `src/session/surface/diagrams/matrix.rs`
- `src/session/surface/diagrams/graph.rs`
- `src/session/surface/diagrams/process.rs`
- `src/session/cells/outputs.rs`

### Exact sites to fix
1. `src/session/surface/diagrams/charts.rs:74,154,674,751,1079,1518,1793,2027` (`hover-rows`, `commit-over-budget`):
   - At `154, 751`: replace per-bar/point committing `.on_hover(move |st, idx| ...)` (triggers `hover-rows` on >= 8 bars!) with `.hover_fill(...)` / `.hover_group()` for bar highlight and either `El::hover_delays(Duration::from_millis(60), Duration::ZERO)` or `LiveText` tooltip readout + `tx.live_only()` so sweeping across a 20-bar chart causes **0** view commits!
   - Wrap `BarChart`, `LineChart`, `ScatterChart`, `RadarChart`, `Waterfall`, `Funnel` builders (`74, 674, 1079, 1518, 1793, 2027`) in `rune::memo` keyed on `(key, props_hash, cx.system_dark())` so `serde_json::from_value` + geometry layout run only when props or theme change.
2. `src/session/surface/diagrams/graph.rs:2020,2136,2386,2866` & `src/session/surface/diagrams/process.rs:1299` (`commit-over-budget`):
   - `layout_sugiyama(...)` currently runs inside `view` on every frame! Wrap every graph/state/entity/tree/process diagram renderer in `rune::memo` keyed on `(key, props_hash, cx.system_dark())`.
3. `src/session/surface/diagrams/flow_area.rs:169,531,930` & `src/session/surface/diagrams/matrix.rs:53,358` (`commit-over-budget`):
   - Wrap `Treemap`, `Sankey`, `Venn`, `Heatmap`, `Quadrant` builders in `rune::memo` keyed on `(key, props_hash, cx.system_dark())`.
4. `src/session/surface/parse.rs:214-275` (`commit-over-budget`):
   - Cache parsed `SurfaceDoc` / JSONL patch results in a bounded `thread_local!` LRU/map (cap 128 entries, keyed by `(content_hash, src.len()) -> Arc<ParsedSurface>`) so unchanged `json-render` fences return in O(1) without re-running `serde_json::from_str`.
5. `src/session/surface/openui.rs:708,934,967` & `src/session/surface/registry.rs:1971,2290` (`commit-over-budget`):
   - Cache `Highlighter::builtin()` in a `thread_local!` instead of constructing it per frame.
   - Wrap settled OpenUI fences (`!*streaming`) and `registry.rs` code/diff widgets in `rune::memo` keyed on `(fence_key, content_hash, cx.system_dark())`.
6. `src/session/surface/widgets.rs:183-270` (`commit-over-budget`):
   - Wrap `view_widget` in `rune::memo` keyed on `(fence_key, spec_hash, cx.system_dark())` (include any widget-local interactive state revision if mutated by button presses) so `serde_json::from_value` doesn't re-run every frame.
7. `src/session/cells/outputs.rs:312,835,851,1311` (`commit-over-budget`):
   - Wrap rendered `CellOutput` items (especially Markdown and parsed JSON trees) in `rune::memo` keyed on `(cell_key, output_idx, content_hash, expanded_state, cx.system_dark())`.

### Seams used / provided
- Uses: `rune::memo`, `El::hover_fill`, `El::hover_group`, `El::hover_delays`, `Tx::live_only`, `LiveText`, `Highlighter::builtin`.
- Provides: None (all external signatures unchanged).

### Must NOT change visually / behaviourally
- Exact chart/diagram/graph layouts, colors, labels, interactive chart hover tooltips, OpenUI rendering, cell output formatting, and `session-surface-core`, `session-surface-diagrams`, `session-cells-peers` headless scenes.

### Tricky parts
- **Hashing `serde_json::Value`**: `serde_json::Value` does not implement `Hash`; write a small recursive `fn hash_json_value(v: &Value, h: &mut impl Hasher)` helper (zero allocations — traverses `Null/Bool/Number/String/Array/Object` in-place!) rather than calling `v.to_string()` inside `view`!
- **`memo-key-replaced` & `memo-id-reused`**: Use globally unique `memo` ids incorporating `fence_key` / `node_id` / `output_idx`, and omit conflicting `.key(...)` on the immediate root returned from the `memo` closure.
