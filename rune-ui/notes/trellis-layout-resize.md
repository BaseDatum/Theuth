# Lane Notes: `trellis-layout-resize`

## Scope & Owned Files
Implemented the 4 owned modules in `rune-ui/crates/trellis/src/` mirroring `@danfessler/trellis` 0.3.0 (`dist/index.js` + `dist/index.d.ts`) and `@danfessler/trellis-react` 0.3.0 1:1:
- `rune-ui/crates/trellis/src/layout.rs`
- `rune-ui/crates/trellis/src/resize.rs`
- `rune-ui/crates/trellis/src/navigation.rs`
- `rune-ui/crates/trellis/src/workspace.rs`

## Crate Dependencies Needed
**None.** All 4 modules depend exclusively on the existing `rune-ui/crates/trellis/Cargo.toml` dependencies (`rune`, `serde`, `serde_json`). Zero imports from `theuth` (`wire`, `rpc`, `session`, `sidebar`, `tiles`).

## Cross-Lane Seam Assumptions
Every cross-module call matches the frozen skeleton signatures in `rune-ui/crates/trellis/src/`:

- **`trellis-model` (`model.rs`, `tree.rs`, `document.rs`, `spatial.rs`, `view.rs`)**:
  - `tree::{slice, sum, find_node, find_stage, panels_of, replace_node}`.
  - `document::{uid, empty_document, all_panels, locate_panel, panel_of_view, remove_panel, detach_view, close_view, select_view, insert_panel, clamp_float, float_panel, raise_float, hide_panel, restore_panel, view_ids, PanelLocation, InsertTarget}`.
  - `spatial::{Visit, MaximizeSession, HierarchyDirection, leaf_ids, focus_layout, nav_parent, nav_node, same_rect, contains_node, best_fit, hierarchy_step, frame_leaves, rectangle_camera, record_visit, saved_frame_destination, maximize_transition}`.
  - `view::ViewController::{new, can_close, update, set_badge}`.
  - Assumes `LayoutNode`, `SplitNode`, `PanelNode`, `StageNode`, `LayoutDocument`, `Rect`, `FloatingPanel`, `HiddenPanel` keep their `PartialEq` derives (used by `reweigh`, `Workspace::select_and_focus`, `Workspace::raise_if_floating`, `Workspace::reveal_view`).

- **`trellis-tabs` (`panel.rs`, `tabs.rs`, `menu.rs`, `popout_hooks.rs`)**:
  - `panel::{compute_collapsed, view_panel, view_dividers, view_float_handles, view_collapsed_groups}`.
  - `tabs::bar_height(&Workspace, &PanelNode, &ThemeTokens) -> f64`.
  - `menu::{MenuAlign, MenuRequest, MenuState, menu_keydown, panel_menu_entries, view_menu}`.
  - Added public helper methods on `Workspace` so `panel.rs` / `tabs.rs` / `menu.rs` can wire divider drags, divider keyboard resize, double-click equalize, 8-dir float resize, panel focus, and context menus without duplicating solver logic:
    - `begin_divider_drag`, `move_divider_drag`, `end_divider_drag`, `equalize_divider`, `divider_keydown`
    - `begin_float_resize`, `move_float_resize`, `end_float_resize`
    - `open_panel_menu`, `close_menu`, `focus_view`, `select_and_focus`, `raise_if_floating`
    - `layout_metrics`, `pad`, `inset_rect`, `stage_world`, `stage_screen`, `float_container`, `float_container_for`, `float_screen`, `screen_to_float`, `target_rect`, `rest_rect`, `first_panel_id`, `animated_panel_rect`, `type_of`, `min_size_of`, `usable_at`, `is_reduced_motion`

- **`trellis-dnd` (`dnd.rs`, `drop_overlay.rs`)**:
  - `dnd::{DragController, tick_drag, end_drag}`.
  - `drop_overlay::{view_drop_slots, view_lifted_panel, view_marquee, view_snap_preview}`.

- **`trellis-persist-keys` (`keymap.rs`, `gestures.rs`, `persist.rs`)**:
  - `keymap::{Command, merge_keymap, matches_key}`.
  - `gestures::{ModifierFlags, matches_chord, is_notched_wheel}`.
  - `persist::{StorageBackend, load_persisted, save_persisted, prepare_document, stable_json}`.

- **`trellis-style-motion` (`motion.rs`, `style.rs`)**:
  - `motion::{RectSpring, LayoutTween, LeavingPanel, EnteringPanel, LAYOUT_MS, DOCK_HIDE_MS, DOCK_RESTORE_MS, dock_ease, lerp_rect}`.
  - `style::{MotionPref, ThemeTokens, resolve_tokens}`.

## Key Decisions & Parity Notes
1. **`WorkspaceAccess<S>` manual `Clone`/`Copy` impls**: Replaced `#[derive(Clone, Copy)]` on `WorkspaceAccess<S: 'static>` with manual `impl<S: 'static> Clone` and `impl<S: 'static> Copy` because `#[derive(Copy)]` adds a `where S: Copy` bound that fails when `S = app::State` (which is non-`Copy`). The public type and fields are unchanged.
2. **`BoundaryDrag` frozen fields preserved**: Kept `BoundaryDrag`'s exact frozen public struct fields without adding private fields. `BoundaryDrag::solve_to` builds the constraint DAG on `current_root` (falling back to `origin_root`), which preserves struct literal compatibility and directly supports both `keep_pushed == true` (passes live `doc.root`) and `keep_pushed == false` (passes `origin_root`) as in `workspace.ts:4831`.
3. **NaN / zero-extent guards**: Both `layout.rs` (`layout_by_weights`, `layout_with_minimums`, `distribute`) and `resize.rs` (`ConstraintSolver`, `equalize_split`, `apply_float_resize`) guard against non-finite inputs, zero viewport dimensions, and zero weight sums so layout and resize never produce `NaN` or negative weights.
4. **Rune API fidelity**:
   - Used `.clip_soft(0.0)` instead of non-existent `.overflow_hidden()`, paired with `.min_w(0.0).min_h(0.0)`.
   - Used `.on_layout` on `trellis/root` to push exact laid-out pixel bounds into `Workspace::set_viewport` and sync `is_dark` / `reduced_motion` / `forced_colors`, while reading `cx.layout_size("trellis/root")` / `cx.window_size()` as first-frame fallback so frame 0 renders at the right size.
   - Stacking order is strictly Rune tree order matching upstream DOM layers: backdrop → stage-empty → empty → docked panels → collapsed LOD groups → dividers → drop slots → stage floats (z-sorted) → overlay floats (z-sorted) → settling panels → leaving panels → lifted drag panel → marquee & snap preview → context menu → chrome.
5. **First-panel calculation (`first_panel_id`)**: Computes the top-leftmost visible docked panel in screen space (falling back to the first docked panel in pre-order) so `is_first_panel` accurately identifies the corner panel for macOS traffic-light `CornerTabs` inset both in normal layout and when another panel is framed/maximized.
6. **Free-navigation gestures**:
   - `handle_wheel` and `handle_magnify` port wheel step-in/step-out (`STEP_WHEEL_RESET_MS = 260`, `STEP_WHEEL_COOLDOWN_MS = 140`, `STEP_WHEEL_THRESHOLD = 12`), smooth Ctrl+wheel zoom + `180 ms` snap settle timer, and trackpad pinch zoom (`MagnifyEvent`).
   - `Navigator` also exposes `begin_free_drag` / `move_free_drag` / `finish_free_drag` / `cancel_gestures` for `FreeDragMode::{Pan, Scale, Rect}` marquee gestures.
7. **Synchronous `close()`**: In upstream JS, `close()` is `async` only because JS close guards may return a `Promise<boolean>`. In Rust (`view.rs`), `CloseGuard` is synchronous (`Fn() -> bool + Send + Sync`), so `Workspace::close(&mut self, view_id, force) -> bool` matches the frozen Rust signature cleanly.
8. **DOM-only behaviors adapted cleanly**:
   - `appear()` CSS keyframe retrigger, `window.blur` iframe focus detection, and `aria-live` announcements are DOM-specific; Rune panel appearance animation is handled via `motion::to_rune_appear_anim` in `panel.rs`.
   - `hideToward` / `restore(from)` accept explicit `Option<Rect>` in workspace-local coordinates (matching the frozen signature) instead of DOM `HTMLElement.getBoundingClientRect()`.

## Open Items for Integrator
- Verify compilation across all `trellis` lanes together (especially `trellis-tabs` calling `Workspace` divider/float-resize/menu helpers and `trellis-dnd` reading `Workspace::last_rects` / `Workspace::entries` / `Workspace::target_rect`).
- If `panes-adapter-core` or a host app tracks modifier-chord pointer drags on empty workspace background for `FreeDragMode::{Pan, Scale, Rect}`, wire pointer drag on `trellis/root` into `ws.nav.begin_free_drag` / `move_free_drag` / `finish_free_drag` (theuth itself uses `NavigationMode::Focus`, not `Free`).
- Confirm `Workspace::tick(now_ms)` is called from the host's `poll` loop (`lib_panes::poll`) so camera springs, 460 ms layout tweens, 300 ms/380 ms hide/restore transitions, 150 ms drag settle hysteresis, and 120 ms debounced persistence advance cleanly.
