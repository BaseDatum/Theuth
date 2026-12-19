# Performance Pass Notes — `perf-sidebar-indicators`

## Summary of Changes

### Owned Files Modified
1. `rune-ui/src/sidebar/mod.rs`
2. `rune-ui/src/sidebar/indicators.rs`
3. `rune-ui/src/sidebar/session_item.rs`
4. `rune-ui/src/sidebar/session_list.rs`

## Audit Sites & Extra Sites Fixed

1. **`src/sidebar/mod.rs` (`scroll-commit-poll`, `virtual-remount-fallback`, `idle-draw`)**:
   - Removed the `indicators::set_anim_ms(now_ms)` + `s.sidebar.store.rows_version += 1` + `anim_changed = true` 30 fps rebuild loop from `poll`.
   - Replaced `has_visible_thinking(s)`'s O(N) scan over all 4,874 `s.sidebar.store.sessions` with an O(1) idle fast path (`s.sidebar.store.active_roots.is_empty()`) and small-set inspection of `active_roots` + their `s.sidebar.store.index.subtree(...)` via O(1) `s.sidebar.store.index.get(...)`. In collapsed icon-rail mode (`!open && rail_enabled`), returns `true` whenever `!active_roots.is_empty()` so the rail `Active` button's `thinking_indicator` animates smoothly.
   - When `!rune::is_headless() && has_visible_thinking(s)`, `poll` calls `indicators::tick_thinking_live(now_ms)` (updating cached `LiveShape`s in place without bumping `rows_version` and without returning `true`) and arms `crate::bg::wake_keys::SIDEBAR_THETA` for `indicators::next_thinking_tick_ms(now_ms)` (`1..=33 ms`). Otherwise cancels `SIDEBAR_THETA`.
   - Added `sync_sidebar_wakes(s, now_ms, tx)` (called from `poll`, `on_event`, and `toggle`) to arm/cancel all sidebar keyed wakes using the frozen `next_wake_ms` seams:
     - `SIDEBAR_LINGER` ← `store::next_wake_ms(s, now_ms)`
     - `SIDEBAR_AGENT_AGO` ← `agent_tree::next_wake_ms(s, now_ms)`
     - `SIDEBAR_RAIL_HOVER` ← `rail::next_wake_ms(s, now_ms)`
     - `SIDEBAR_LIBRARY_HOVER` ← `library_popover::next_wake_ms(s, now_ms)`
     - `SIDEBAR_SPACES_HOVER` ← `workspaces::next_wake_ms(s, now_ms)`
     - `SIDEBAR_WIDTH` ← `app_sidebar::next_wake_ms(s, now_ms)` (and cancels `SIDEBAR_RAIL_TIP` whenever `app_sidebar::next_wake_ms` is `None`)
     - `SIDEBAR_THETA` ← `has_visible_thinking(s)`

2. **`src/sidebar/indicators.rs` (`scroll-commit-poll`, `commit-over-budget`)**:
   - Deleted `ANIM_CLOCK_MS`, `set_anim_ms`, and `anim_ms`.
   - Added a thread-local color-keyed `LiveShape` cache (`HashMap<u32, ThinkingShapeEntry>` keyed by packed RGBA8 of `color`, preserving the exact `Color` for zero quantization drift) capped at 16 entries with LRU eviction so theme toggles never leak and active entries in the current frame are never evicted.
   - `thinking_indicator(size, color)` (external signature unchanged) returns `canvas_live(&live).size(size, size).a11y_hidden()` inside the `size × size` box (`view_box(24.0, 24.0)` scaling preserved identically).
   - Added `pub(crate) fn tick_thinking_live(now_ms: u64)` (throttled to 33 ms, computes `theta_eclipse_dx` + `theta_eclipse_moon_path` once per tick and updates all cached `LiveShape`s via `LiveShape::update`, no-op in headless mode where all `LiveShape`s initialize at `dx = 1.2`) and `pub(crate) fn next_thinking_tick_ms(now_ms: u64) -> u64`.

3. **`src/sidebar/session_item.rs` (`commit-over-budget`, `hover-rows`)**:
   - Verified zero `on_hover` / `on_hover_change` handlers; all row hover styling uses `.hover_group()`, `.hover_fill(...)`, `.press_fill(...)`, `.group_opacity(0.0, 1.0)`, and `.group_color(...)`.
   - Replaced O(N) `s.sidebar.store.sessions.iter().find(|x| x.id == session_id)` in `session_item_row` with O(1) `s.sidebar.store.index.get(session_id, &s.sidebar.store.sessions)`.
   - **Extra site fixed**: Replaced O(N × depth) BFS scan over all 4,874 `sessions` in `subagent_counts(s, root_id)` (called on EVERY rendered virtual row!) with zero-allocation O(k) iteration over `s.sidebar.store.index.subtree(root_id)` + O(1) `s.sidebar.store.index.get(...)`.
   - Replaced O(N log N) `session_tree::open_target(&sid_press, &s.sidebar.store.sessions)` on row press with O(1) `s.sidebar.store.index.open_target(&sid_press)`.

4. **`src/sidebar/session_list.rs` (`scroll-commit-handler`, `virtual-remount-fallback`, `commit-over-budget`)**:
   - Retained `tx.live_only()` unconditionally on `on_scroll_offset_state`; verified nothing in `session_list.rs` mutates `rows_version` during scroll.
   - **Extra site fixed**: Eliminated per-scroll-frame `String` allocation in `on_scroll_offset_state` by updating existing `scroll_by_space` entries in place via disjoint borrow of `s.pickers.active_lens_id`.
   - **Extra site fixed**: Deferred `running_elsewhere_sessions(s)` in `running_elsewhere_banner` so closed popovers (`!open`) and single-session banners (`count == 1`) incur zero session scanning during `view()` (resolving lazily on click when `count == 1` or when `open == true`).

## Decisions & Notes for Integrator

- **Exact frozen seams used**:
  - `crate::bg::wake_keys::SIDEBAR_{LINGER, AGENT_AGO, THETA, WIDTH, RAIL_HOVER, RAIL_TIP, LIBRARY_HOVER, SPACES_HOVER}`
  - `StoreState::{index, active_roots}` and `SessionIndex::{get, open_target, subtree}` (`perf-sidebar-store`)
  - `store::next_wake_ms`, `agent_tree::next_wake_ms`, `rail::next_wake_ms`, `app_sidebar::next_wake_ms`, `workspaces::next_wake_ms`, `library_popover::next_wake_ms` (`perf-sidebar-store`, `perf-sidebar-rail`)
- **`SIDEBAR_WIDTH` / `SIDEBAR_RAIL_TIP` coordination**: `CONTRACT.md` § P.3.4 freezes a single `app_sidebar::next_wake_ms(s, now_ms) -> Option<u64>` seam. `sidebar/mod.rs` arms/cancels `SIDEBAR_WIDTH` from it and also cancels `SIDEBAR_RAIL_TIP` whenever `app_sidebar::next_wake_ms` returns `None`, so even if `app_sidebar.rs` arms `SIDEBAR_RAIL_TIP` directly in hover handlers, both keys are guaranteed disarmed at rest.
- **No external edits required**: Zero edits needed outside owned files.
- **Optional follow-up note**: `indicators::thinking_indicator` is also used by `src/session/chrome.rs:938` and `src/session/message_reasoning.rs:103`. When the sidebar is visible (expanded or icon rail), `sidebar::poll` drives all cached `LiveShape` colors automatically (including `t.fg_accent` used by session panes). If a user ever completely hides both the sidebar and the rail (`!open && !rail_enabled`) while viewing a streaming session, `has_visible_thinking` currently returns `false` (matching pre-pass behavior and keeping Surface 1 scenes idle). If animating `thinking_indicator` with sidebar fully hidden is desired later, `has_visible_thinking` can allow ticking when `matches!(s.route, crate::app::Route::Session(_))` and `!s.sidebar.store.active_roots.is_empty()`.
