# Lane notes: `trellis-persist-keys`

## Owned files written
- `rune-ui/crates/trellis/src/persist.rs`
- `rune-ui/crates/trellis/src/keymap.rs`
- `rune-ui/crates/trellis/src/gestures.rs`
- `rune-ui/crates/trellis/src/tests.rs`

## Crate dependencies needed
- **None.** All code uses only `std`, `rune`, `serde`, and `serde_json` (preserving the standalone `crates/trellis/` zero-theuth-dependency invariant).

## Decisions & frozen-seam reconciliation
1. **Frozen skeleton signatures kept verbatim**:
   - The frozen skeletons in `crates/trellis/src/{lib,persist,keymap,gestures}.rs` match `@danfessler/trellis` 0.3.0 (`dist/index.js` + `dist/index.d.ts`) 1:1, whereas the high-level lane brief summarized slightly different names (e.g., 19 commands, `load`/`save`/`remove` on `StorageBackend`, `float`/`swap`/`force_tab` on `GestureKeys`).
   - Per `CONTRACT.md`, all frozen signatures were preserved verbatim:
     - `persist.rs`: `PersistConfig { key, version }`, `StorageBackend { get_item, set_item, remove_item }`, `MemoryStorage`, `FileStorage`, `load_persisted`, `save_persisted`, `prepare_document`, `stable_json`.
     - `keymap.rs`: exact 12 `Command` variants from `DEFAULT_KEYMAP` in `src/runtime/keymap.ts` (`FrameToggle`, `NavigationBack`, `NavigationForward`, `NavigationOverview`, `NavigationStepOut`, `PanelNext`, `PanelPrevious`, `TabNext`, `TabPrevious`, `ViewClose`, `PanelFloat`, `PanelHide`), `Keymap`, `ParsedCombo`, `default_keymap`, `merge_keymap`, `parse_combo`, `matches_key`, `format_combo`.
     - `gestures.rs`: exact `GestureKeys { pan, scale, rect, step }`, `ParsedChord`, `ModifierFlags`, `default_gesture_keys`, `parse_chord`, `matches_chord`, `is_notched_wheel` from `src/runtime/gestures.ts`.
2. **Additive helpers provided (zero breaking changes)**:
   - `persist.rs`: `PERSIST_DEBOUNCE_MS = 120.0`, `PersistDebouncer` (`schedule`/`cancel`/`poll`/`flush_now`), `load_persisted_with_migrate`, `clear_persisted`, `PersistConfig::new`/`with_version`, `MemoryStorage::new`, `FileStorage::path_for`.
   - `keymap.rs`: `Command::from_str_id`, `match_key_event` (implements the editable-element guard: ignores combos without `Ctrl`/`Meta`/`Alt` when `in_text_input == true`), `match_key_event_with_context` (adds the `navigation.stepOut` `!framed || in_content` guard from `workspace.ts:4729`).
   - `gestures.rs`: `ModifierFlags::from_rune_mods(mods, is_mac)`.
3. **`FileStorage` safety & headless guard**:
   - All `FileStorage` operations (`get_item`, `set_item`, `remove_item`) are no-ops (`None` / return) when `rune::is_headless()` is true.
   - `set_item` writes to a unique `.{encoded_key}.{pid}.{seq}.tmp` file in `self.dir` and atomically renames it onto `{encoded_key}.json`.
   - Keys are percent-encoded injectively (`encode_key_filename`) so keys containing `/`, `..`, `:`, or leading `.` can never traverse outside `self.dir` or collide.
4. **Rune `Mods` / `Key` mapping in `keymap.rs`**:
   - Verified directly against `/Users/sky/Develop/misc/rune/crates/rune-core/src/keys.rs`:
     - On macOS (`is_mac = true`): `ctrl = mods.ctrl`, `meta = mods.logo || mods.cmd`.
     - Off macOS (`is_mac = false`): `ctrl = mods.ctrl || mods.cmd`, `meta = mods.logo`.
     - Supports `Key::Command(char)`, `Key::Text(String)`, `Key::Function(u8)`, arrow keys (`ArrowLeft`/`Left`, etc.), `Enter`, `Escape`/`Esc`, `Tab`, `Backspace`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, `Insert`, `ContextMenu`, and US-layout shifted punctuation normalization when `shift == true`.
5. **Version & JSON parity in `persist.rs`**:
   - `load_persisted` treats `None` and `Some(Value::Null)` identically (matching JS `?? void 0`) and compares numeric JSON versions via `f64` equality (matching JS `===`).
   - `stable_json` explicitly sorts object keys lexicographically so output remains deterministic even if another workspace crate enables `serde_json/preserve_order`.

## Assumptions about sibling `trellis-*` lanes (used in `tests.rs`)
All tests in `crates/trellis/src/tests.rs` call ONLY frozen public signatures verified in the sibling skeleton files and assert exact `@danfessler/trellis` 0.3.0 semantics from `dist/index.js`:
- `trellis-model`:
  - `tree::normalize`, `tree::remove_node`, `tree::insert_beside`, `tree::panels_of`, `tree::find_stage`
  - `builder::create_document` returning `Err` on duplicate view IDs, multiple stages, or nested stages
  - `sanitize::sanitize` pruning unknown types (when predicate returns `false`), orphan `views` entries, duplicate view references across panels, and fixing invalid `selected`
  - `document::close_view`, `document::hide_panel`, `document::restore_panel`, `document::locate_panel`
  - `spatial::{leaf_ids, focus_layout, maximize_transition, drop_edge, drop_rects, frame_drop_target, tile_drop_target, same_rect}`
  - `view::ViewController::{new, add_close_guard, remove_close_guard, can_close}`
- `trellis-layout-resize`:
  - `layout::{layout_rects, distribute, LayoutMetrics}`
  - `resize::{drag_boundary, BoundaryDrag::solve_to, equalize_split, apply_float_resize}`
  - `navigation::Navigator::{default, sync, toggle, back, forward, save_framing, go_framing, remove_framing, can_go_back, can_go_forward, serialize, restore}`
  - `workspace::Workspace::{new, set_viewport, focus, close, find_panel, get_document, drain_events}` (and `ws.popout_hook`, `ws.dragger`, `ws.focused_view`, `ws.doc`)
- `trellis-tabs`:
  - `tabs::{bar_mode, reveal_tab, BarMode}`
  - `menu::tidy_menu`
  - `popout_hooks::request_popout` (invoking `ws.popout_hook` and pushing `WorkspaceEvent::PopoutRequested`)
- `trellis-dnd`:
  - `dnd::{begin_drag, move_drag, end_drag, DragController::{active, suppress_clicks}}` (6 px threshold, non-mutating live reflow for whole-panel drag, Escape cancel setting `suppress_clicks_until_ms = now_ms + CLICK_SUPPRESS_MS`)
- `trellis-style-motion`:
  - `style::{tokens_for_theme, resolve_tokens}` (`Theme::System` matches `Light`/`Dark` by `system_dark`; `light.tabbar_height == 34.0`)
  - `motion::{RectSpring, LayoutTween, ease_out_quint, cubic_bezier, dock_ease}`

## Open items for integrator
- Verify `cargo test -p trellis` passes once all 6 `trellis-*` lanes are merged (none of the sibling lanes' `todo!()` bodies have been compiled/run in this lane).
- Note that `workspace.rs` (`trellis-layout-resize`) can call `keymap::match_key_event_with_context` (or `keymap::match_key_event`) from `Workspace::handle_key` and `persist::{load_persisted, save_persisted, prepare_document, PersistDebouncer}` for persistence wiring.
