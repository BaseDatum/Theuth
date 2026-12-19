# Lane `perf-panes-status` Notes

## Design decisions

1. **Async panes persistence & hydration (`src/panes/lib_panes.rs`)**
   - `BgFileStorage` wraps `trellis::FileStorage` (`path_for_key`) with an `Arc<Mutex<HashMap<String, String>>>` cache. `get_item` is strictly in-memory (0 disk IO), `set_item` updates memory immediately and dispatches `crate::bg::write_file_atomic`, and `remove_item` removes from memory and dispatches `crate::bg::remove_file`.
   - `start(s)` preserves synchronous hydration whenever a caller/test pre-attaches a custom `StorageBackend` (e.g. `SharedMemoryStorage` in `panes/tests.rs`), stays a no-op in headless mode, and otherwise installs `BgFileStorage` and chains `crate::bg::read_file_then` over `WORKSPACE_LAYOUTS_V2_KEY` → `WORKSPACES_STORAGE_KEY` → `STORAGE_KEY` off the UI thread.
   - Hydration race protection: `RuntimeBookkeeping` tracks both `user_mutated: bool` (set by `open_chat`, `switch_space`, `persist_all_spaces`, and mutating `WorkspaceEvent`s) and `hydration_gen: u64`. Async load callbacks abort via `hydration_superseded(s, generation)` if the user opened/mutated panes or restarted before disk reads finish. On success, `tx.instant()` snaps the restored layout into place.
   - `lib_panes::poll` arms `PANES_SPRING` (16 ms) only while `s.panes.ws.is_moving() || !s.panes.ws.settled`, `PANES_PERSIST` (120 ms) only while `ws_tick_active && !ws_moving`, and `PANES_ARRIVAL` (16 ms) only while `lib_tile_arrival::tick_arrivals` is active, cancelling each key immediately on settle and returning `false` at idle.

2. **Zero-commit Plucked-Cord sparkline (`src/status/store.rs`, `src/status/bar.rs`)**
   - Exposed `pub(crate) fn sparkline_live_shape() -> &'static LiveShape` and `pub(crate) fn sparkline_live_width() -> &'static Live<f32>` (backed by `OnceLock`).
   - In live mode (`!rune::is_headless()`), `bar::render_sparkline_and_rate` binds `canvas_live(store::sparkline_live_shape()).live_width(store::sparkline_live_width())` and calls `store::sync_sparkline_live(s, w, spark_color)` (which caches the last `(color, w_bits, snap_dir, snap_age_bits, buckets)` signature to avoid rebuilding SVG path strings on unrelated commits). Headless mode keeps static `canvas(store::build_sparkline_shape(s, w, spark_color))` for deterministic snapshots.
   - In `status::store::poll`, Plucked-Cord spring physics update both `Live<f32>` width and `LiveShape` curve directly and arm `STATUS_SPARK` (16 ms) only while active, cancelling on settle without setting `dirty = true` (preventing `scroll-commit-poll` during notice recoil/stretch oscillations).
   - `STATUS_NOTICE`, `STATUS_RECONNECT`, and `STATUS_RATE_ROLL` are armed strictly while their respective deadlines/down-state/non-zero buckets are active and cancelled immediately when settled/silent. Notice/spark mutations without `&mut Tx` call `crate::bg::waker()` (`w()`) once so `poll` wakes to register the keyed timers.
   - `request_relaunch` moves `std::env::current_exe()` + `is_file()` + `Command::new(bin).spawn()` into `crate::bg::spawn("theuth-relaunch", ...)`.

3. **Folded Horizon & held deadlines (`src/status/background_area.rs`)**
   - `poll` arms `STATUS_HORIZON` (16 ms) only while any tray has `(target - tray.horizon_anim).abs() > 1e-4` and resets `LAST_POLL_SECS` on settle so subsequent opens start cleanly; arms `STATUS_HELD_DEADLINE` (1 s) only while `held_strip::has_active_deadlines(s, now_u64)`; cancels both when inactive.
   - `build_drawer_cards` skips building card body trees for categories in `s.status.collapsed_tray_cards`.
   - Grabber `on_drag` calls `tx.live_only()` on frames that do not toggle `horizon_open`.

4. **Closed status-bar popovers (`src/status/bar.rs`)**
   - Gated popover body tree construction on `if open { ... } else { el() }` in `render_desktop_viewing_pill`, `render_public_share_pill`, and `render_events_chip`.

## Edits outside owned files (for integrator)

The following unowned sibling files in `rune-ui/src/status/` eagerly build full popover body trees on every `StatusBar::view` frame even when closed (`commit-over-budget`):

### 1. `rune-ui/src/status/notice_history.rs` (lines 28–39)
Guard `build_popover_body` when `!open` (return `el()` early when closed):
```rust
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let open = s.status.active_popover == Some(StatusPopover::NoticeHistory);
    if !open {
        return el();
    }
    let (_, win_h) = cx.window_size();
    let max_h = (win_h * 0.7).min(420.0).max(160.0);

    let content = build_popover_body(s, cx, max_h);
    ...
```

### 2. `rune-ui/src/status/workspace_chip.rs` (lines 110–136)
1. Gate `build_switcher_content` on `open`:
```rust
    let content = if open {
        build_switcher_content(s, cx, &active, &active_list, &archived_list)
    } else {
        el()
    };
```
2. In the grabber/chip `on_drag` handler (lines 110–126), call `tx.live_only()` on `Phase::Down` / `Phase::Move` frames where `step == 0` so pointer drags below the 30 px swipe threshold do not trigger `view()` commits.

### 3. `rune-ui/src/status/pause_all.rs` (lines 139, 255, 379)
In all three `popover_with` branches (`render_paused`, `render_unknown`, `render_unpaused`), wrap the `body_children` / `col()` body construction in `let content = if open { ... } else { el() };` before passing `content` to `popover_with`.

## Seam notes
- Uses frozen seam `trellis::FileStorage::path_for_key(&self, key: &str) -> PathBuf` (CONTRACT.md §P.3.5, added by lane `perf-trellis`).
- No deviations from frozen shared signatures.
