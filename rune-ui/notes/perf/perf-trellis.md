# Performance Pass Notes — Lane `perf-trellis`

Owned files:
- `rune-ui/crates/trellis/src/workspace.rs`
- `rune-ui/crates/trellis/src/tabs.rs`
- `rune-ui/crates/trellis/src/panel.rs`
- `rune-ui/crates/trellis/src/menu.rs`
- `rune-ui/crates/trellis/src/persist.rs`

## Summary of Changes

### 1. `workspace.rs` (`scroll-commit-handler`)
- Added `pub(crate) root_origin: (f64, f64)` to `Workspace` (initialized to `(0.0, 0.0)` in `Workspace::new`).
- Replaced `.on_layout(...)` on `"trellis/root"` with `.on_layout_tx(move |s, r, tx| { ... })`:
  - Always refreshes `ws.root_origin = (f64::from(r[0]), f64::from(r[1]))` so event handlers have current window-to-workspace coordinate offsets without any view-time `cx.window_layout("trellis/root")` reads.
  - Checks whether `ws.is_dark`, `ws.reduced_motion`, `ws.forced_colors`, or viewport `(r[2], r[3])` (with `0.5` pt deadband) actually changed; calls `tx.live_only(); return;` if none changed.
- Updated `.on_wheel(...)`: calls `tx.live_only()` before returning `false` when `!ws.handle_wheel(ev)` so scroll events over pane transcripts never commit the workspace.
- **Extra sites**:
  - Updated `.on_magnify(...)`: calls `tx.live_only()` before returning `false` when `!ws.handle_magnify(ev)`.
  - Updated `.on_background_press(...)`: accepts `tx: &mut Tx` and calls `tx.live_only()` when `ws.menu.open_request.is_none()`.

### 2. `tabs.rs` (`scroll-commit-read`)
- Replaced `workspace_root_origin(cx: &Cx)` (which called `cx.window_layout("trellis/root")`) with `pub(crate) fn workspace_root_origin(ws: &Workspace) -> (f64, f64) { ws.root_origin }`.
- Replaced `cx.window_layout(&accessories_key)` and `cx.window_layout(&menu_btn_key)` with `cx.layout_size(&accessories_key)` and `cx.layout_size(&menu_btn_key)` (`s[0]` width).
- Eliminated `cx.window_layout(&tablist_key)` and per-tab `cx.window_layout(&k)` from `view_tabbar` entirely:
  - **Decision**: Gating view-time `cx.window_layout(...)` on `ws.dragger.active()` would have broken inline tab drag-to-reorder because `ws.dragger.active()` is still `false` during the `view()` build immediately preceding `Phase::Down`.
  - Instead, inside `hit_row.on_drag` `Phase::Down`, when `multi_tab` is true, we schedule `tx.read_layout(...)` for `tablist_key` and each tab key, collecting results via `Rc<RefCell<...>>` (calling `cb_tx.live_only()` in each read callback) and assigning `build_tab_sort_state(...)` onto `ws.dragger.session.tab_sort` on the final callback. Rune runs queued `read_layout` callbacks synchronously in FIFO order before commit against live post-scroll rects without subscribing `view()` to scroll commits.
- **Extra sites**:
  - Added `tx.live_only()` when `ws.dragger.suppress_clicks(ws.last_tick_ms)` short-circuits `hit_row.on_press`, `hit_row.on_double_press`, and `drag_spacer.on_double_press`.

### 3. `panel.rs` (`scroll-commit-read`)
- Replaced `cx.window_layout(&acc_key)` and `cx.window_layout(&btn_key)` (overlay tabbar inset calculation) with `cx.layout_size(...).map_or(..., |s| s[0])`.
- In `view_hidden_dock`: eliminated `cx.window_layout(&pill_key)` and view-time `workspace_root_origin(cx)`. Inside the pill's `.on_press`, uses `tx.read_layout(pill_key_press.clone(), move |s, rect, _tx| { ... })` with `ws.root_origin` to compute `pill_rect` and invoke `ws.restore(&pid, pill_rect)` on press.
- **Extra sites**:
  - Removed remaining 4 `tabs::workspace_root_origin(cx)` view-time calls across `view_panel`, `view_dividers`, `view_float_handles`, and `view_hidden_dock`; handlers read `ws.root_origin` directly.
  - Added `tx.live_only()` on `frame_tile.on_double_press` when `suppress_clicks` short-circuits, and on `surface.on_press` when neither floating z-order nor `focused_view` changed.

### 4. `menu.rs` (`hover-rows`, `scroll-commit-read`)
- Kept `.hover_fill(tokens.menu_hover)` for GPU-side hover highlight without state commits.
- Split `on_hover_change` in `render_menu_item_row`:
  - Submenu triggers (`is_root_item && has_sub`): attached `.hover_delays(Duration::from_millis(80), Duration::from_millis(80))`; calls `tx.live_only()` on `!hovered` or when `open_submenu_index == Some(entry_index)` with no keyboard focus indices set.
  - Non-submenu root items (`is_root_item && !has_sub`): calls `tx.live_only()` on `!hovered` or when `open_submenu_index`, `submenu_focused_index`, and `focused_index` are all `None`.
  - Submenu items (`!is_root_item`): calls `tx.live_only()` on `!hovered` or when `submenu_focused_index.is_none()`.
- In `view_menu`: both root and submenu measurement calls are strictly gated on open menu / open submenu, and were switched from `cx.window_layout(...)` to `cx.layout_size(...)` (`s[0]` width, `s[1]` height) since only dimensions (never scroll-dependent window coordinates) are needed.

### 5. `persist.rs` (`stall`, `first-frame`)
- Added the two frozen helper methods specified in `CONTRACT.md § P.3.5`:
  - `pub fn path_for_key(&self, key: &str) -> PathBuf` on `FileStorage` (delegates to `self.path_for(key)`).
  - `pub fn take_due(&mut self, now_ms: f64) -> Option<LayoutDocument>` on `PersistDebouncer` (`poll` now delegates to `self.take_due(now_ms)`).
- Kept existing `FileStorage` `StorageBackend` implementation intact for synchronous callers and tests.

## Frozen Seams & Invariants
- `FileStorage::path_for_key(&self, key: &str) -> std::path::PathBuf`: implemented verbatim.
- `PersistDebouncer::take_due(&mut self, now_ms: f64) -> Option<LayoutDocument>`: implemented verbatim.
- `crates/trellis/` remains `#![forbid(unsafe_code)]`-clean and has zero imports from `theuth-rune`.
- Verified via `rg` across `rune-ui/crates/trellis/src/`: zero remaining `window_layout` or `.on_layout(` calls.

## Deviations
None.

## Integrator Edits Needed Outside Owned Files
None.
