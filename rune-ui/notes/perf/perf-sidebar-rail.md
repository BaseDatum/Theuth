# `perf-sidebar-rail` Lane Notes

## Scope
Owned files modified:
- `rune-ui/src/sidebar/rail.rs` (1111 lines)
- `rune-ui/src/sidebar/rail_popover.rs` (1555 lines)
- `rune-ui/src/sidebar/app_sidebar.rs` (1271 lines)
- `rune-ui/src/sidebar/workspaces.rs` (2004 lines)
- `rune-ui/src/sidebar/library_popover.rs` (1569 lines)

## Seam verification (against live sibling lanes)
- Verified `crate::sidebar::store::StoreState` exposes `pub index: SessionIndex`, `pub active_roots: BTreeSet<String>`, `pub rail_rows: Vec<Row>`, `pub rail_elsewhere: usize`.
- Verified `SessionIndex` exposes `get`, `root_of`, `open_target`, `is_root_chat`, `subtree` with exact signatures matching `CONTRACT.md § P.3.3`.
- Verified `crate::sidebar::mod.rs` calls `rail::next_wake_ms(s, now_ms)`, `app_sidebar::next_wake_ms(s, now_ms)`, `workspaces::next_wake_ms(s, now_ms)`, and `library_popover::next_wake_ms(s, now_ms)`.
- Verified `crate::bg::wake_keys::{SIDEBAR_RAIL_HOVER, SIDEBAR_RAIL_TIP, SIDEBAR_LIBRARY_HOVER, SIDEBAR_SPACES_HOVER, SIDEBAR_WIDTH}` match `src/bg.rs`.

## Design decisions
1. **Delayed triggers + direct open/close**:
   - Every rail trigger (`rail_icon_button`, `rail_nav_button`, `workspace_row`, `workspace_rail`, `library_rail`) attaches `.hover_delays(Duration::from_millis(120), Duration::from_millis(150))` (using `HOVER_DWELL_MS` / `CLOSE_DELAY_MS` where applicable).
   - Sweeping rapidly across the collapsed rail fires zero `on_hover_change` callbacks and zero commits.
   - Because `enter (120 ms) < leave (150 ms)`:
     - Moving from a popover surface back onto its trigger cancels the surface's 150 ms close wake at 120 ms with `tx.live_only()` (zero flicker, zero commit).
     - Moving from button A to button B fires B's enter at 120 ms before A's leave at 150 ms; A's leave checks that `open_popover` / `rail_tip_key` still matches A before clearing `pointer_in_trigger` or closing, and calls `tx.live_only()` otherwise.
2. **`live_only()` stale-view invariant**:
   - Never called when any rendered field (`open_popover`, `rail_tip_key`, `spaces.popover_open`, `library.open`) changed.
   - Popover/card surface `on_hover_change` handlers (`rail_popover.rs`, `app_sidebar.rs` `RailTip`, `workspaces.rs` `spaces_popover_body`, `library_popover.rs` `rail-hover-surface`) only mutate bookkeeping fields (`pointer_in_*`, `close_since_ms`, `close_at_ms`), arm/cancel keyed wakes, and unconditionally call `tx.live_only()`.
3. **Interactive wall-clock time for rail hover timers**:
   - `rail.rs` uses `hover_now_ms(s)` (matching `sidebar/mod.rs`'s `current_sidebar_now_ms(s)`) so idle periods cannot leave stale `store.now_ms` timestamps on `close_since_ms` while headless snapshots stay deterministic.
4. **Closed-popover view gating & O(1) lookups (extra sites)**:
   - Gated `spaces_popover_body(s, cx)` behind `if open` in both `workspace_row` and `workspace_rail` (matching `library_popover.rs`), avoiding building the entire spaces list on every frame when closed.
   - Replaced all linear `s.sidebar.store.sessions.iter().find(...)` / `.any(...)` lookups in `rail.rs` and `rail_popover.rs` with O(1) `s.sidebar.store.index.get(...)`.
   - Rewrote `running_elsewhere_sessions` in `rail_popover.rs` (also called from `session_list.rs`) to iterate `&s.sidebar.store.active_roots` instead of scanning all sessions with an O(N) `is_root_chat` filter (O(N²) -> O(|active_roots|)).
   - Made `ShellState::display_width` and `ShellState::target_width(&self)` `pub(crate)` so `rail_popover.rs` can arm `SIDEBAR_WIDTH` after calling `crate::sidebar::set_open(s, true)`.
   - In `app_sidebar.rs::resize_handle`, `Phase::Move` calls `tx.live_only()` when clamped width is unchanged, and width-snapping actions cancel `SIDEBAR_WIDTH`.

## Deviations
- None.

## Required integrator edits outside owned files
- None.
