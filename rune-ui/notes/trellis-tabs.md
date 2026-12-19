# Lane `trellis-tabs` Notes

## Owned files implemented
- `rune-ui/crates/trellis/src/tabs.rs`
- `rune-ui/crates/trellis/src/panel.rs`
- `rune-ui/crates/trellis/src/menu.rs`
- `rune-ui/crates/trellis/src/popout_hooks.rs`

## Crate dependencies
- **None added.** Uses only `rune` (already in `rune-ui/crates/trellis/Cargo.toml`) and `std`. Zero imports from `theuth`, `wire`, `rpc`, `session`, `sidebar`, `tiles`, `theme`, or `icons`.

## Cross-lane assumptions & conventions

### 1. Workspace root layout key (`trellis-layout-resize`)
- `tabs::workspace_root_origin` reads `cx.window_layout("trellis/root")` to convert Rune window-space pointer coordinates (`Drag::window_point()`, `PointerPress { x, y }`) into workspace-local coordinates for `dnd::begin_drag`/`move_drag`/`end_drag`, divider drags, float resize drags, context menu positioning, and `view_hidden_dock` restore origin rects.
- **Assumption for `trellis-layout-resize` (`workspace_view`)**: Please give the workspace root element `.key("trellis/root")`. If absent, coordinates fall back cleanly to `(0.0, 0.0)`.

### 2. Sibling methods relied upon (all verified against frozen skeletons)
- `workspace::Workspace`: `close`, `select`, `focus`, `hide`, `restore`, `float`, `dock`, `toggle_dock`, `toggle_frame`, `title_of`, `region_of`, `placement_of`, `allowed`, `find_panel`, `view_info`, `to_screen`, `from_screen`, `panel_screen`, `commit`, `sync`, `is_moving`, `resolved_tokens`, and public fields `options`, `doc`, `entries`, `badges`, `focused_panel`, `focused_view`, `viewport`, `camera`, `tween`, `nav`, `dragger`, `menu`, `active_divider`, `active_float_resize`, `last_rects`, `collapsed_of`, `collapsed_groups`, `hidden_splits`, `pending_events`, `popout_hook`, `last_tick_ms`, `reduced_motion`, `first_panel_start_inset`.
- `dnd`: `begin_drag`, `move_drag`, `end_drag`, `DragController::{active, lifted_panel, suppress_clicks}`, `TabSortState`, `TabSortItem`, `DragSession`.
- `resize`: `drag_boundary`, `BoundaryDrag::solve_to`, `equalize_split`, `FloatResizeDir`, `FloatResizeSession`, `apply_float_resize`.
- `document`: `panel_of_view`, `raise_float`, `clamp_float`.
- `tree`: `panels_of`, `find_stage`.
- `spatial`: `leaf_ids`.
- `layout`: `layout_rects`, `Entry`, `LayoutMetrics`.
- `navigation`: `NavigationMode`, `Navigator::focus`.
- `keymap`: `merge_keymap`, `format_combo`, `Command`.
- `motion`: `to_rune_hover_anim`, `DIVIDER_HOVER_DELAY_MS`.

### 3. `BuiltInMenuId` & Pop-out menu entry
- The frozen `BuiltInMenuId` enum in `menu.rs` has 9 variants (`Maximize`, `Float`, `Dock`, `Move`, `SplitRight`, `SplitBelow`, `Hide`, `Close`, `CloseOthers`) matching upstream `@danfessler/trellis` 0.3.0.
- To support pop-out from the panel context menu without altering the frozen `BuiltInMenuId` enum, `built_in_menu` appends a `"Pop out"` item (`id: Some("popout")`, `action: Some(MenuAction::Custom(format!("trellis:popout:{view_id}")))`) whenever `ws.popout_hook.is_some()`.
- `execute_menu_action` intercepts `MenuAction::Custom("trellis:popout:<view_id>")` and `MenuAction::Custom("popout")` and dispatches to `popout_hooks::request_popout` / `popout_hooks::popout_panel`.
- Additionally, `tabs::view_tabbar` and `panel::view_panel` (frame-only drag) check `popout_hooks::should_tear_off(local, ws.viewport, DEFAULT_TEAR_OFF_MARGIN)` on drag `Phase::Up` when `ws.popout_hook.is_some()` — if torn off past the workspace viewport by > 24 pt, the drag is rolled back cleanly and `popout_hooks::request_popout` is invoked.
- Note on `PopoutRequest`: kept exact frozen struct in `model.rs` (`{ view_id, panel_id, view_type, params }`; does not carry `screen_rect`).

### 4. `ViewRenderer::customize_panel_menu` integration
- Because `menu::panel_menu_entries(ws, panel)` has a frozen signature without `state`/`renderer`, `menu::customize_panel_menu_entries(state, ws, renderer, panel)` is provided and invoked by `tabs::view_tabbar` when opening the menu via right-click or the `⋯` panel menu button.
- Note: keyboard-triggered `Shift+F10` / `ContextMenu` inside `tabs::tab_keydown(ws, panel_id, ev)` has no access to `&R` (frozen signature), so it uses `menu::panel_menu_entries(ws, panel)` directly.

### 5. Additive public helpers (all frozen signatures preserved intact)
- `menu::build_panel_menu` (alias for `panel_menu_entries` matching lane brief seam name)
- `menu::customize_panel_menu_entries`, `menu::open_menu_with_entries`, `menu::close_menu`
- `panel::view_floating_panel` (convenience wrapper combining `view_panel(..., floating: true, ...)` + `view_float_handles`)
- `panel::view_hidden_dock` (hidden panel pill strip restoring panels via `ws.restore` with `DOCK_EASE`)
- `popout_hooks::popout_panel`, `popout_hooks::should_tear_off`, `popout_hooks::DEFAULT_TEAR_OFF_MARGIN`

### 6. Key parity details implemented
- **`PanesTabClose` invariant**: Each tab splits its clickable/draggable body (`hit_row`: left padding + icon + truncated title + pill badge) from its trailing 20×20 dot/close slot as siblings inside the outer `hover_group()` tab container. Clicking `×` or middle-clicking a tab calls `ws.close(&view_id, false)` ONLY — never `ws.select` or `ws.focus`, and never starts a drag.
- **Tab title truncation**: Uses `text(title).truncate().grow(1.0).min_w(0.0)` inside `hit_row.grow(1.0).min_w(0.0)` so long titles truncate cleanly without pushing `×` out or overflowing the tab bar.
- **Selected tab flared corners**: Rendered via exact 16×16 concave quarter-circle SVG `rune::Icon`s (`ICON_TAB_FLARE_LEFT` / `ICON_TAB_FLARE_RIGHT`) pinned at `±tokens.tab_radius` along the bottom corners, matching `style.css` `radial-gradient` flares.
- **Dot badge yielding to `×`**: Uses `.hover_group()` + `.group_opacity(1.0, 0.0)` on the 8×8 dot and `.group_opacity(rest, 0.55)` on `×`, matching `style.css:388-415`.
- **Tab overflow**: Horizontal `scroll_x()` with 12 pt `scroll_edge_fade`, plus `reveal_tab` exact 8 px reveal-margin helper.
- **Split divider hover delay**: 3 px accent bar uses `Anim { delay: 0.15, ..hover_anim }` on enter and 0 ms delay on exit (`DIVIDER_HOVER_DELAY_MS = 150`, `DIVIDER_HOVER_MS = 120`).
- **Reduced motion & forced colors**: All hover/menu transitions check `ws.reduced_motion || cx.system_reduced_motion() || rune::is_headless()`, and `tokens.forced_colors` switches borders/outlines to high-contrast `tokens.text` / `tokens.accent`.
