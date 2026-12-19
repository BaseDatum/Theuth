# Lane `trellis-dnd` — Integration Notes

## Owned Files
- `rune-ui/crates/trellis/src/dnd.rs`
- `rune-ui/crates/trellis/src/drop_overlay.rs`

## Crate Dependencies Needed
- **None.** Both files depend exclusively on `std`, `rune`, and sibling `trellis` crate modules. Zero imports from `theuth` (decoupling invariant strictly preserved).

## Upstream Spec Coverage (`@danfessler/trellis` 0.3.0)
- `dist/index.js` (`src/runtime/drag.ts`):
  - Exact constants: `DROP_SLOT = "__trellis-drop-slot"` (+ `DROP_SLOT_ID` alias), `SOURCE_SLOT = "__trellis-source-slot"`, `THRESHOLD = 6.0`, `SETTLE_MS = 150.0`, `PICKUP_MS = 280.0`, `COMPACT_W = 380.0`, `COMPACT_H = 260.0`, `DESKTOP_SPLIT_MAX_PX = 64.0`, `MIN_SEAM_HIT_WIDTH = 8.0`, `OVERLAY_EDGE_BAND = 0.14`, `CLICK_SUPPRESS_MS = 350.0`.
  - Complete drag lifecycle: `begin_drag` -> 6 px deadband -> inline horizontal tab-strip sorting (`TabSortState`) -> detach to lifted panel (preserving reordered tab list) -> 7-level hit-test priority cascade (`retarget`) -> 150 ms settle hysteresis (`tick_drag` / `SETTLE_MS`) -> live reflow preview (`DROP_SLOT` / `SOURCE_SLOT` without mutating committed `ws.doc.root` during whole-panel drags) -> `end_drag` commit or Escape/cancel rollback restoring `d.origin` untouched + 350 ms click suppression (`CLICK_SUPPRESS_MS`).
  - Lifted-panel compacting: `PICKUP_MS = 280 ms` `easeOutCubic` (`1 - (1 - t)^3`) toward `380×260` (expanding back to `source_screen` when hovering back over `source` or an empty stage desktop) + desktop min-size lerp (`1 - exp(-dt / 60)`).
  - Tear-off popout: if `end_drag(ws, true, now_ms)` finishes with `target == None`, `ws.popout_hook.is_some()`, and `popout_hooks::should_tear_off(d.pointer, ws.viewport, DEFAULT_TEAR_OFF_MARGIN)` is true, restores `d.origin` and calls `popout_hooks::request_popout(ws, &lifted.selected)`. When `tabs.rs` handles tear-off itself (`end_drag(ws, false, now_ms)` followed by `request_popout`), `commit == false` prevents double-firing.
  - Additive ergonomics: `DROP_SLOT_ID`, `cancel`, `is_click_suppressed`, `lifted_rect`, `preview_document`, `tab_sort_offset`, `DropTarget::kind_str`, `DragController::drop_kind_attr`.
- `dist/style.css` + `workspace.ts` + `navigation.ts` (`drop_overlay.rs`):
  - `view_drop_slots` (+ granular `view_source_slot`, `view_drop_slot`): `source-slot` (transparent rounded placeholder visible when `r.w > 8 && r.h > 8`) and `drop-slot` (`tokens.slot`, or `70%` alpha mix + `inset 0 0 0 2px tokens.accent` + centered `550`-weight `tokens.text_muted` label when `data-kind="tab"`, `2px` border under `tokens.forced_colors`, `140 ms ease-out` opacity fade via `motion::to_rune_slot_fade_anim(ws.reduced_motion)`).
  - `view_lifted_panel`: delegates to `panel::view_panel(..., lifted = true, ...)` with `.inert()`, respecting `r.w > 2 && r.h > 2` and viewport visibility (`workspace.ts:3911`).
  - `view_marquee`: renders `marquee` (`4px` radius, `1px tokens.accent` border, `12%` alpha accent fill) and `marquee-target` (`radius + 3px`, `2px rgba(255,255,255,0.6)` border, `0 0 0 1px rgba(0,0,0,0.13)` outer shadow, top-centered `12px` frosted `rgba(40,44,40,0.75)` `backdrop_blur(8.0)` pill with `10px` white text, `0.2px` tracking, truncated to frame width).
  - `view_snap_preview`: renders `"Release to focus"` using the shared focus-target frame helper.
  - `view_drag_overlay`: composite helper rendering all overlays in upstream z-order (`5 -> 3000 -> 3100 -> 3400 -> 3500`).

## Verified Cross-Lane Seams & Assumptions
1. **`trellis-model` (`document`, `model`, `spatial`, `tree`)**:
   - Uses `document::{InsertTarget, detach_view, float_panel, insert_panel, locate_panel, panel_of_view, remove_panel, reorder_tabs, select_view, uid}`.
   - Uses `spatial::{DockSpec, SeamSpec, apply_dock_target, contains_node, drop_edge, drop_rects, frame_drop_target, leaf_ids, seam_target, tile_drop_target}`.
   - Uses `tree::{find_node, find_stage}` and `Rect::contains`.
   - `same_target` compares seam equality on `(axis, before, leaves)` matching upstream `drag.ts:1062`.
2. **`trellis-layout-resize` (`layout`, `navigation`, `workspace`)**:
   - Uses `layout::{Entry, LayoutMetrics, layout_rects}` and `Workspace` methods `resolved_tokens`, `to_screen`, `from_screen`, `panel_screen`, `from_screen_rect`, `allowed`, `find_panel`, `sync`, `commit`, `focus`.
   - Uses `Navigator::{entries, framed, mode, marquee, snap_preview, include, ensure_visible}` and `FreeDragMode::Rect`.
   - Verified `workspace.rs` calls `dnd::tick_drag` / `dnd::end_drag` (on Escape) and `drop_overlay::{view_drop_slots, view_lifted_panel, view_marquee, view_snap_preview}`.
   - Note on `drop-slot` fade-out: `workspace.rs:2532` currently guards `view_drop_slots` with `if ws.dragger.active()`. During an active drag, moving on and off drop targets smoothly fades `drop-slot` in/out over 140 ms. If the integrator also wants the 140 ms fade-out after `end_drag` clears `dragger.active()`, `workspace.rs` can call `view_drop_slots` unconditionally (our `view_drop_slot` returns `None` whenever `!ws.dragger.active() && !ws.last_rects.contains_key(DROP_SLOT)`).
3. **`trellis-tabs` (`tabs`, `panel`, `popout_hooks`)**:
   - Uses `tabs::bar_height`, `panel::view_panel`, and `popout_hooks::{DEFAULT_TEAR_OFF_MARGIN, request_popout, should_tear_off}`.
   - Verified `tabs.rs` passes `TabSortState` (built from measured `tab_layouts`) into `dnd::begin_drag`.
   - Note on live sibling slide during inline tab sort: `dnd::tab_sort_offset(ws, panel_id, view_id)` returns the exact horizontal pixel translation (`f32`) for each tab in the active inline sort strip; `tabs.rs` can optionally apply `.translate_x(offset)` with `motion::to_rune_tab_sort_anim(ws.reduced_motion)` (`180 ms cubic-bezier(0.2, 0.8, 0.2, 1)`) for live sibling sliding while dragging inside a multi-tab strip.
   - Note on `panel::view_panel(..., lifted = true, ...)`: `view_lifted_panel` assumes `panel::view_panel` positions the panel at `rect`, applies `tokens.shadow_lifted`, skips `frame_only` collapse, and skips stage `clip_path` when `lifted == true`.
4. **`trellis-style-motion` (`style`, `motion`)**:
   - Uses `ThemeTokens` fields (`gap`, `radius`, `tabbar_height`, `font_size`, `text_muted`, `accent`, `slot`, `forced_colors`).
   - Uses `LayoutTween::{begin, apply}` and `motion::to_rune_slot_fade_anim(ws.reduced_motion)`.
   - `Color::alpha` in Rune replaces the alpha channel rather than multiplying; all CSS `color-mix(..., N%, transparent)` rules multiply `color.a * (N / 100.0)` explicitly.

## Design Decisions (DOM -> Rune Porting)
- **Tab insertion hit-testing (`tab_target`)**: Upstream `drag.ts` queries live DOM `getBoundingClientRect()` on `[data-trellis-part="tab"]`. In Rune, when `session.tab_sort` carries measured `TabSortItem` bounds for the same panel, `tab_target` uses them; for cross-panel tab drops without DOM queries, `tab_target` computes deterministic equal-share slot midpoints clamped to `[72px, tokens.tab_max_width]` matching `style.css` tab sizing (`min-width: 72px; max-width: var(--trellis-tab-max-width); gap: 2px`).
- **Backdrop blur conversion**: CSS `backdrop-filter: blur(16px)` on `marquee-target` / `snap-preview` pills is mapped to Rune `.backdrop_blur(8.0)` (`radius ≈ 2σ`, matching `CONTRACT.md` Rune translation rules).
- **Non-mutating preview during panel drags**: Whole-panel drags keep `ws.doc.root` untouched while updating `session.layout_targets` and `ws.tween`, matching `tests.rs:474` and guaranteeing clean rollback on Escape/cancel. (Single-tab detach from a multi-tab panel detaches into `ws.doc` on drag activation and restores `d.origin` on cancel, matching upstream `drag.ts:1221-1244`.)

## Open Items for Integrator
1. Run `cargo test -p trellis` (including `tests.rs` DnD tests) once all lanes merge.
2. Optional visual polish: wire `dnd::tab_sort_offset` in `tabs::view_tabbar` if sibling tab sliding during inline reorder isn't already applied there.
3. Optional fade-out polish: in `workspace_view`, consider calling `drop_overlay::view_drop_slots` whenever `ws.dragger.active() || ws.last_rects.contains_key(dnd::DROP_SLOT)` if post-drop fade-out is desired alongside mid-drag fade in/out.
