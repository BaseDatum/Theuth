# Surface 3 Parallel Lane Briefs (24 File-Disjoint Lanes)

Each section below is self-contained for one parallel worker. Common rules, crate reuse, frozen seam types, decoupling invariants, and animation translations live in `rune-ui/CONTRACT.md` (`# Surface 3: panes, session view, status bar`).

---

## LANE: trellis-model

- **Source spec (~1,615 lines)**:
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/index.d.ts` (all 567 lines — 1:1 public API)
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/index.js`: sections `tree.ts`, `document.ts`, `builder.ts`, `sanitize.ts`, `spatial.ts`, `view.ts`, `lifetime.ts`
- **Owned files**:
  - `rune-ui/crates/trellis/src/model.rs`
  - `rune-ui/crates/trellis/src/tree.rs`
  - `rune-ui/crates/trellis/src/document.rs`
  - `rune-ui/crates/trellis/src/builder.rs`
  - `rune-ui/crates/trellis/src/sanitize.rs`
  - `rune-ui/crates/trellis/src/spatial.rs`
  - `rune-ui/crates/trellis/src/view.rs`
- **Seams**: `crates/trellis/src/lib.rs` public re-exports (`Axis`, `Edge`, `Rect`, `Size`, `Point`, `Params`, `LayoutNode`, `SplitNode`, `PanelNode`, `StageNode`, `FloatingPanel`, `HiddenPanel`, `LayoutDocument`, `ViewRecord`, `ViewRules`, `ViewAllow`, `ViewTypeDefinition`, `ViewRenderer<S>`, `WorkspaceOptions`, `WorkspaceEvent`, `WorkspaceSnapshot`, `PanelLocation`, `LayoutSpec`, `create_document`, `sanitize`).
- **RPCs & Events**: NONE — `crates/trellis/` MUST depend ONLY on `rune`, `serde`, and `serde_json` (zero `theuth` imports).
- **Every state / behavior to implement**:
  - Pure immutable/functional tree ops (`tree.rs`): `find_node`, `find_panel`, `find_view_panel`, `split_panel`, `insert_into_panel`, `move_view`, `remove_view`, `remove_panel`, `replace_node`, `collapse_single_child_splits`, `flatten_same_axis_splits`, `normalize_weights` (positive finite weights summing to `1.0`), `collect_panels`, `collect_views`.
  - Document queries (`document.rs`): `empty_document`, `locate_panel` (`Root` / `StagePrimary` / `StageDetail` / `Floating(idx)` / `Hidden(idx)`), `all_panel_ids`, `all_view_ids`, `find_view_location`.
  - Declarative layout builder (`builder.rs`): `spec::split`, `spec::panel`, `spec::stage`, `spec::view`, `spec::float`, `create_document` generating deterministic unique IDs when omitted.
  - Sanitizer (`sanitize.rs`): drop/keep/placeholder unknown view types (`MissingTypePolicy::Drop | Placeholder | Keep`), prune empty panels & orphan `views` records, ensure `active` points to a member of `panel.views`, repair `focused`/`maximized` if dangling, clamp weights and floating rects, collapse degenerate splits.
  - Spatial geometry (`spatial.rs`): directional neighbor search (`Left`, `Right`, `Top`, `Bottom`) using exact 2D overlap + center-distance scoring from `spatial.ts`, plus shared seam detection for aligned splits.
  - View registry & lifetime (`view.rs`): register `ViewTypeDefinition`, resolve effective `ViewRules` (`allow`, `min_size`, `max_instances`, `reuse`, `framing`, `tabbar`, `title`), enforce `ReusePolicy::Focus | Replace | New`, singleton/instance-limit checks.
- **Tricky parts**:
  - Keep `crates/trellis/` 100% generic over host app state `S` — never reference any theuth type, icon, or token name.
  - Preserve exact Trellis 0.3.0 serialization JSON shape (`#[serde(tag = "kind", rename_all = "lowercase")]`, camelCase fields) so persisted `LayoutDocument` JSON is wire-compatible with `@danfessler/trellis`.

---

## LANE: trellis-layout-resize

- **Source spec (~2,100 lines)**:
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/index.js`: sections `layout`, `resize.ts`, `navigation.ts`, `workspace.ts`
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis-react/dist/index.js` + `index.d.ts`
- **Owned files**:
  - `rune-ui/crates/trellis/src/layout.rs`
  - `rune-ui/crates/trellis/src/resize.rs`
  - `rune-ui/crates/trellis/src/navigation.rs`
  - `rune-ui/crates/trellis/src/workspace.rs`
- **Seams**: `layout_rects`, `Entry`, `LayoutMetrics`, `NavigationMode`, `Workspace`, `WorkspaceAccess<S>`, `workspace_view`, calls into `tabs`, `panel`, `menu`, `dnd`, `drop_overlay`, `persist`, `keymap`, `motion`, `style`.
- **RPCs & Events**: NONE (standalone crate; emits `WorkspaceEvent` callbacks/queue to host).
- **Every state / behavior to implement**:
  - Recursive rect solver (`layout.rs`): computes exact `Rect` (`x, y, w, h`) for every `SplitNode`, `PanelNode`, `StageNode` (primary + detail with `detail_ratio` & `detail_edge`), and divider seam rect accounting for `gap`, `padding`, `tabbar_height`, and per-view `min_size`.
  - Interactive divider resize (`resize.rs`): pointer-drag on split seams with live weight clamping against subtree `min_size`, double-click divider to equalize sibling weights, keyboard resize step (`resize.*` commands), optional seam-snap to nearby aligned seams.
  - Navigation & frame/stage (`navigation.rs`): `NavigationMode::Focus | Select | None`, `focus_panel`, `focus_view`, `cycle_panel` (next/prev), `move_focus(Edge)` via `spatial.rs`, `toggle_maximize` / `frame.toggle` (hides non-maximized panels smoothly via `LayoutTween`), Stage detail open/close/swap, `hide_panel` -> dock pill & `restore_hidden` with `RestoreTarget`.
  - `Workspace` controller & root Rune renderer (`workspace.rs`): complete 1:1 public API (`open_view`, `close_view`, `close_panel`, `split_panel`, `move_view`, `activate_view`, `set_view_title`, `update_view_params`, `float_panel`, `dock_panel`, `hide_panel`, `restore_hidden`, `load_document`, `snapshot`, `tick_motion`, `handle_key`), and `workspace_view<S, A, R>` rendering tiled tree, dividers, floating layer, hidden dock bar, drop overlay, and context menu.
- **Tricky parts**:
  - Subtree `min_size` propagation: horizontal splits sum children's `min_w` + gaps and max children's `min_h`; vertical splits do the converse. Never let a resize drag produce negative or NaN weights.
  - `workspace_view` must pass exact pixel rects from `layout_rects` (or `motion` interpolated rects when animating) and keep `.min_w(0.0).min_h(0.0).overflow_hidden()` on every panel box so content never breaks layout geometry.

---

## LANE: trellis-tabs

- **Source spec (~1,300 lines)**:
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/index.js`: sections `dom.ts` (panel/tabbar/floating/hidden rendering), `menu.ts`, pop-out hooks
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/style.css` (tabbar, tab, panel, floating, hidden-dock, menu rules)
- **Owned files**:
  - `rune-ui/crates/trellis/src/tabs.rs`
  - `rune-ui/crates/trellis/src/panel.rs`
  - `rune-ui/crates/trellis/src/menu.rs`
  - `rune-ui/crates/trellis/src/popout_hooks.rs`
- **Seams**: `tabs::view_tabbar`, `panel::view_panel`, `panel::view_floating_panel`, `panel::view_hidden_dock`, `menu::{MenuEntry, MenuItem, BuiltInMenuId, PanelMenuContext, MenuRequest, build_panel_menu, view_menu}`, `popout_hooks::{PopoutRequest, request_popout}`.
- **RPCs & Events**: NONE (standalone crate; pop-out invokes host callback / queues `PopoutRequest`).
- **Every state / behavior to implement**:
  - Tab strip (`tabs.rs`): `TabbarMode::Auto` (shown when `views.len() > 1` or panel framing requests it), `Always`, `Never`; tab min/max width (`tokens.tab_min_width`..`tokens.tab_max_width`), horizontal overflow scrolling with fade/buttons, active tab indicator, hover background (`120 ms`), tab icon slot (`renderer.render_tab_icon`), `render_tab_bar_extra` trailing slot, middle-click close, close `×` button on **inactive** tab closes ONLY that tab without activating it or changing focus!
  - Tab drag initiation: pointer-down on tab or panel drag handle forwards to `dnd::pointer_down` (respecting 6 px deadband and 350 ms click-suppress after drag).
  - Panel chrome (`panel.rs`): panel border/radius/focus ring (`tokens.focus_ring`), inactive panel subtle styling, framing modes (`Framing::Full | Minimal | None`), floating panel titlebar drag + 8-direction resize handles + z-order raise-on-press, hidden dock strip pills with click-to-restore (`DOCK_EASE`).
  - Context menus (`menu.rs`): right-click on tab or panel menu button opens anchored popover (`120 ms cubic-bezier(0.22, 1, 0.36, 1)`) with built-in items (`SplitRight`, `SplitLeft`, `SplitDown`, `SplitUp`, `Maximize`, `Float`, `Dock`, `Hide`, `Popout`, `Close`, `CloseOthers`, `ClosePanel`) filtered through `renderer.customize_panel_menu`.
  - Pop-out hooks (`popout_hooks.rs`): emits `PopoutRequest { view_id, view_type, params, panel_id, screen_rect }` on menu pop-out or tear-off beyond workspace bounds.
- **Tricky parts**:
  - **Inactive-tab close invariant (`PanesTabClose`)**: clicking `×` on an inactive tab MUST stop propagation so the tab's press handler never fires `activate_view` or `focus_panel`.
  - Tab titles MUST use `.truncate()` inside a `.min_w(0.0).grow(1.0)` row so long titles never push the `×` button or overflow the tab bar.

---

## LANE: trellis-dnd

- **Source spec (~1,100 lines)**:
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/index.js`: section `drag.ts` (all constants, target hit-testing, `DROP_SLOT` live reflow, tab-sort sibling slide, pickup/settle)
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/style.css` (`.trellis-drag-ghost`, `.trellis-drop-slot`, `.trellis-source-slot`, `.trellis-drop-overlay`)
- **Owned files**:
  - `rune-ui/crates/trellis/src/dnd.rs`
  - `rune-ui/crates/trellis/src/drop_overlay.rs`
- **Seams**: `DragState`, `DragOrigin`, `DropTarget`, `DROP_SLOT_ID`, `dnd::{pointer_down, pointer_move, pointer_up, cancel, is_click_suppressed, preview_document}`, `drop_overlay::view_drag_overlay`.
- **RPCs & Events**: NONE (standalone crate).
- **Every state / behavior to implement**:
  - Exact Trellis 0.3.0 drag constants: `THRESHOLD = 6.0` px, `SETTLE_MS = 150.0`, `PICKUP_MS = 280.0` (`easeOutCubic = 1 - (1 - t)^3`), `COMPACT_W = 380.0`, `COMPACT_H = 260.0`, `DESKTOP_SPLIT_MAX_PX = 64.0`, `MIN_SEAM_HIT_WIDTH = 8.0`, `OVERLAY_EDGE_BAND = 0.14`, `CLICK_SUPPRESS_MS = 350.0`.
  - Drag origins: dragging a single tab out of a multi-tab panel, dragging a whole panel by its header/tabbar, dragging a floating panel (can dock onto tiled drop target when modifier/edge hit), or tear-off outside bounds triggering `PopoutRequest`.
  - Target resolution:
    - Tab bar horizontal reorder (in-panel or cross-panel) with live sibling slide offset (`180 ms cubic-bezier(0.2, 0.8, 0.2, 1)`).
    - Panel edge bands (`Left`/`Right`/`Top`/`Bottom`, clamped to `DESKTOP_SPLIT_MAX_PX = 64.0` / `OVERLAY_EDGE_BAND = 0.14`) -> split drop target.
    - Seam hit targets (`MIN_SEAM_HIT_WIDTH = 8.0`) -> insert into existing split axis.
    - Panel center -> tab merge (or swap when `GestureKeys::swap` held).
    - Floating modifier (`GestureKeys::float`) -> float at cursor when `options.floating == true`.
  - Live reflow preview (`preview_document`): builds a transient document placing `DROP_SLOT_ID` at the hovered target without mutating the committed `LayoutDocument`, feeding `RectSpring` so neighboring panels smoothly part to preview the drop!
  - `drop_overlay.rs`: renders the translucent accent `DROP_SLOT` highlight box (`140 ms` fade), dimmed `source-slot` placeholder, edge/center indicator, and floating compact ghost (`380×260` animated over `280 ms` pickup, `150 ms` settle on drop).
- **Tricky parts**:
  - `Escape` or pointer cancel MUST abort immediately and restore the untouched committed `LayoutDocument`.
  - Never trigger click/focus on release after a drag (`CLICK_SUPPRESS_MS = 350.0` guard).

---

## LANE: trellis-persist-keys

- **Source spec (~750 lines + standalone test suite)**:
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/index.js`: sections `keymap.ts`, `gestures.ts`, persistence/storage in `workspace.ts`
- **Owned files**:
  - `rune-ui/crates/trellis/src/persist.rs`
  - `rune-ui/crates/trellis/src/keymap.rs`
  - `rune-ui/crates/trellis/src/gestures.rs`
  - `rune-ui/crates/trellis/src/tests.rs`
- **Seams**: `StorageBackend`, `MemoryStorage`, `FileStorage`, `PersistConfig`, `Command`, `Keymap`, `default_keymap`, `format_combo`, `match_key_event`, `GestureKeys`, `default_gesture_keys`.
- **RPCs & Events**: NONE (standalone crate; `FileStorage` reads/writes JSON files on disk, skipped when `rune::is_headless()`).
- **Every state / behavior to implement**:
  - Persistence (`persist.rs`): `StorageBackend` trait (`load`/`save`/`remove`), `MemoryStorage` (for tests/headless), `FileStorage` (atomic write-temp-rename), `PersistConfig` (key, debounce ms, schema version, migrate hook), round-trip `LayoutDocument` serialization + `sanitize` on load.
  - Keymap (`keymap.rs`): all 19 built-in `Command` variants (`FocusLeft/Right/Up/Down`, `FocusNext/Prev`, `NextTab/PrevTab`, `CloseView`, `ClosePanel`, `SplitRight/Down`, `FrameToggle`, `FloatToggle`, `HidePanel`, `RestoreHidden`, `ResizeLeft/Right/Up/Down`, `Equalize`), platform-aware `Mod` (`Cmd` on macOS, `Ctrl` elsewhere) + `Alt` + `Shift` parser/matcher, `format_combo` (`⌘⌥↵` on macOS), and user/host override merging (e.g. theuth's `"frame.toggle": "Mod+Alt+Enter"`).
  - Gestures (`gestures.rs`): modifier state (`float`, `swap`, `force_tab`, `force_split`, `copy`) matching `gestures.ts`.
  - Comprehensive unit & headless tests (`tests.rs`): cover every module of `crates/trellis/` — tree ops, sanitize edge cases, `layout_rects` pixel math & min-size clamping, resize drag & equalize, spatial directional nav, maximize/frame toggle, Stage & Hidden dock/restore, tab inactive-close invariant, DnD threshold/live reflow/Escape cancel/click-suppress, `MemoryStorage` persist round-trip, keymap parsing/overrides, theme token resolution, and `RectSpring`/`LayoutTween` convergence.
- **Tricky parts**:
  - `keymap::match_key_event` must NOT swallow keys when a text input/editor has focus unless the combo includes `Mod` or `Alt` (matching `keymap.ts` editable-element guard).

---

## LANE: trellis-style-motion

- **Source spec (~1,060 lines)**:
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/style.css` (all 951 lines)
  - `/Users/sky/Develop/skymoore/theuth/crates/desktop/ui/node_modules/@danfessler/trellis/dist/index.js`: section `motion.ts` (`RectSpring`, `LayoutTween`, `DOCK_EASE`, reduced-motion handling)
- **Owned files**:
  - `rune-ui/crates/trellis/src/style.rs`
  - `rune-ui/crates/trellis/src/motion.rs`
- **Seams**: `Theme` (`Dark`, `Light`, `Frost`, `Onyx`), `MotionPref` (`Full`, `Reduced`, `Off`), `ShadowSpec`, `ThemeTokens`, `tokens_for_theme`, `resolve_tokens`, `RectSpring`, `LayoutTween`, `MotionEngine`, `DOCK_EASE`, `APPEAR_MS`, `DOCK_HIDE_MS`, `DOCK_RESTORE_MS`.
- **RPCs & Events**: NONE (standalone crate).
- **Every state / behavior to implement**:
  - Style tokens (`style.rs`): exact 1:1 port of all `--trellis-*` custom properties across all 4 built-in themes (`Dark`, `Light`, `Frost`, `Onyx`) from `dist/style.css` (surfaces, borders, tabbar/tab active/hover/close colors, divider idle/hover/active, accent, focus ring, drop-slot & ghost colors, radii, gaps, `tabbar_height`, `tab_min_width`, `tab_max_width`, `divider_hit_size`, shadows, typography metrics), plus `resolve_tokens` merging host partial overrides and coarse-pointer sizing (`tabbar_height: 40.0`).
  - Motion physics (`motion.rs`):
    - `RectSpring`: exact critically/slightly-underdamped spring per rect coordinate `(x, y, w, h)` with `STIFFNESS = 210.0`, `DAMPING = 29.0`, `MAX_STEP = 0.032` s, `EPSILON = 1e-4`.
    - `LayoutTween`: `DURATION_MS = 460.0` with `ease_out_quint(t) = 1.0 - (1.0 - t).powi(5)`.
    - `DOCK_EASE`: cubic-bezier `(0.2, 0.75, 0.2, 1.0)` (`hide = 300 ms`, `restore = 380 ms`).
    - `trellis-appear`: `220 ms`, `cubic-bezier(0.22, 1, 0.36, 1)`, opacity `0->1`, scale `0.97->1`.
    - `MotionEngine`: tracks per-panel animated rects, ticks on `poll(dt)`, snaps immediately when `MotionPref::Off`, `cx.system_reduced_motion()`, or `rune::is_headless()`.
- **Tricky parts**:
  - `MotionEngine::step(dt)` MUST return `false` once all springs/tweens settle within `EPSILON` so idle workspaces request zero redraw frames.

---

## LANE: panes-adapter-core

- **React files (~4,080 app lines + ~1,994 lines across 9 test files)**:
  - `crates/desktop/ui/src/lib/panes.ts`
  - `crates/desktop/ui/src/lib/tiles.ts`
  - `crates/desktop/ui/src/lib/tile-arrival.ts`
  - `crates/desktop/ui/src/lib/tile-shell.ts`
  - `crates/desktop/ui/src/lib/layout-agent.ts`
  - `crates/desktop/ui/src/components/chat/Panes.tsx`
  - `crates/desktop/ui/src/components/chat/pane-leaf.tsx`
  - **All 9 pinned test suites**:
    - `crates/desktop/ui/src/lib/tiles.test.ts`
    - `crates/desktop/ui/src/lib/tile-groups.test.ts`
    - `crates/desktop/ui/src/lib/chat-tabs.test.ts`
    - `crates/desktop/ui/src/lib/space-tabs.test.ts`
    - `crates/desktop/ui/src/lib/layout-agent.test.ts`
    - `crates/desktop/ui/src/lib/panes.testing.ts`
    - `crates/desktop/ui/src/components/chat/Panes.test.ts`
    - `crates/desktop/ui/src/components/chat/PanesTabClose.test.ts`
    - `crates/desktop/ui/src/components/sidebar/sidebar-tabs.test.ts`
- **Owned files**:
  - `rune-ui/src/panes/lib_panes.rs`
  - `rune-ui/src/panes/lib_tiles.rs`
  - `rune-ui/src/panes/lib_tile_arrival.rs`
  - `rune-ui/src/panes/lib_tile_shell.rs`
  - `rune-ui/src/panes/lib_layout_agent.rs`
  - `rune-ui/src/panes/panes.rs`
  - `rune-ui/src/panes/pane_leaf.rs`
  - `rune-ui/src/panes/tests.rs`
- **Seams**: `crate::panes::{PanesState, TileKind, TileRecord, DragPayload, DropEdge, DropPlacement, SidebarDragState, ClosedTile, WorkspaceSpaceRecord}`, implements `trellis::ViewRenderer<State>` & `trellis::WorkspaceAccess<State>`, calls `trellis::workspace_view`, `crate::theme_kit::trellis_tokens`, `crate::session::view_live_session` (one-way!), `crate::new_chat::new_chat_pane`, `crate::panes::tiles::registry::render_tile`, `crate::panes::web_frame::view`, `crate::panes::floating::floating_composer_dock::view`.
- **RPCs & Events**:
  - RPC: `crate::wire::methods::AnswerLayoutCommand` (`answer_layout_command`).
  - Events: `LayoutCommandRequested`, `LayoutCommandResolved` (match exact `crate::wire::Event` variants in `src/wire/event.rs`).
- **Every state to render / implement**:
  - Configure `trellis::Workspace` with theuth's exact `WorkspaceOptions`: `floating: false`, `navigation: NavigationMode::Focus`, `keymap: { "frame.toggle": "Mod+Alt+Enter" }`, `on_missing_type: MissingTypePolicy::Drop`, registering `"chat"`, `"draft"`, `"web"`, and all 24 `"tile:<kind>"` view types.
  - `lib_panes.rs`: mirror `leaves`/`first`/`focused`/`selected` from `ws` (`focused` is NEVER a frame: web/tile), `open_chat`, `open_tab_in_active_pane`, `place_view`, `group_view` (same-kind MRU panel grouping), `reveal_view`, `close_leaves`, `close_focused_view`, `reopen_closed` (`CLOSED_MAX = 10`, `Cmd+Shift+T`), per-Space layout persistence (`theuth.panes`, `theuth.workspaces`, `theuth.workspaceLayouts.v2`), `switch_space`, `prune_session_from_all_workspaces`, sidebar external `DragPayload` hit-testing (`target_at`, `zone`), `serialize_layout`, `apply_layout_op`.
  - `lib_tiles.rs`, `lib_tile_arrival.rs`, `lib_tile_shell.rs`: deterministic tile IDs, tile refresh/retarget, arrival timestamp & unseen pulse, tile shell insets.
  - `lib_layout_agent.rs`: handle agent `pane_manage` / `show_*` layout commands (`open`, `split`, `tab`, `close`, `focus`, `describe`, `reset`) and respond via `AnswerLayoutCommand`.
  - `panes.rs` & `pane_leaf.rs`: mount `trellis::workspace_view`, customize panel menu (Split right/down, Pop out, Close, Close others), render `EmptyWorkspace` (theuth mark + "New chat" CTA + full-area drop target + `FloatingComposerDock`), render `view_sidebar_drag_overlay` in overlay layer, dispatch `chat` -> `crate::session::view_live_session`, `draft` -> `crate::new_chat::new_chat_pane`, `web` -> `web_frame::view`, `tile:<kind>` -> `tiles::registry::render_tile`.
  - `tests.rs`: translate ALL 9 theuth Trellis test suites into deterministic Rust tests pinning every invariant.
- **Tricky parts**:
  - **First-pane traffic-light inset**: compute `is_first_panel` strictly for the top-leftmost leaf in `trellis::layout_rects` so only that pane reserves macOS `corner_pad_left` and shows `SidebarToggle`.
  - **`crate::session` decoupling**: `pane_leaf.rs` passes plain data (`session_id`, `pane_leaf`, `first`, `read_only`) into `crate::session::view_live_session`; never pass `trellis` types into `src/session/`.

---

## LANE: panes-adapter-tiles

- **React files (~3,620 lines)**:
  - `crates/desktop/ui/src/lib/popout.ts`
  - `crates/desktop/ui/src/components/chat/PopoutButton.tsx`
  - `crates/desktop/ui/src/components/chat/WebFrame.tsx`
  - `crates/desktop/ui/src/components/chat/web-native-frame.ts`
  - `crates/desktop/ui/src/components/chat/PoppedTerminalStub.tsx`
  - `crates/desktop/ui/src/components/tiles/{TileFrame,tile-context,registry,open,TileHost,types}.{ts,tsx}`
  - `crates/desktop/ui/src/components/tiles/kinds/*` (all 22 kind `.tsx` files)
  - `crates/desktop/ui/src/components/chat/floating/*` (all 6 files: `FloatingComposerDock`, `ReplyBubble`, `SessionChip`, `openSession`, `useCloseOnCanvas`, `useTurnReply`)
- **Owned files**:
  - `rune-ui/src/panes/lib_popout.rs`
  - `rune-ui/src/panes/popout_button.rs`
  - `rune-ui/src/panes/web_frame.rs`
  - `rune-ui/src/panes/web_native_frame.rs`
  - `rune-ui/src/panes/tiles/{mod,tile_frame,tile_context,registry,open,host,types}.rs`
  - `rune-ui/src/panes/tiles/kinds/{mod,archive,artifact,browser,codemap,context,diagram,diff,file,jobs,media,memory,new_task,note,plugin,prompt,skill,tasks_graph,terminals,view,vm,whiteboard,window}.rs`
  - `rune-ui/src/panes/floating/{mod,floating_composer_dock,reply_bubble,session_chip,open_session,use_close_on_canvas,use_turn_reply}.rs`
- **Seams**: `TileKind`, `TileRecord`, `PopoutTarget`, `WebViewEntry`, `FloatingDockState`, `lib_popout::{open_window, view_window}`, `popout_button::view`, `tiles::open::{open_view_from_card, open_surface_tile, talk_pane_to_keep}`, `tiles::registry::render_tile`, `tiles::tile_frame::view`, calls into `crate::session::{artifact_panel, code_cards, context_view, memory_panel, sheets, view_cards, media_gallery, diagram_frame}` for real Surface 3 tile bodies.
- **RPCs & Events**: `AnswerWebViewCall` (for `WebFrame` nav/reload where applicable); `Tx::open_shared_window(SharedWindowSpec::new(...))` for secondary pop-out windows.
- **Every state to render**:
  - `TileFrame`: exact 52 px header chrome (`SidebarToggle` when `first && !alone`, optional `Back` button, title + optional `subtitle` with `.truncate()`, kind-specific `controls` slot, `PopoutButton` when `!alone`, `Close ×` when `!alone`), 1 px top hairline over full-bleed flex body.
  - **Real Surface 3 tile bodies (10 kinds)**: `archive`, `artifact`, `context`, `diagram`, `diff`, `file`, `jobs`, `media`, `memory`, `prompt`.
  - **Unported placeholder tile bodies (14 kinds)**: `browser`, `codemap`, `new_task`, `note`, `plugin`, `skill`, `tasks_graph`, `terminals`, `view`, `vm`, `whiteboard`, `window` (plus `Deck` and `Settings` routed in `registry.rs`) — MUST render inside a real `TileFrame` with complete title/subtitle/pop-out/close chrome and a clean, clearly-marked themed placeholder body showing the kind, target path/id, and "Surface not yet ported" note.
  - `PopoutButton` & `lib_popout.rs`: opens native secondary window via `Tx::open_shared_window`, routes `view_window(s, cx, win_key)` for `PopoutTarget::Session`, `Tile`, and `Web`; `pop_out_and_close` closes the main-window tile only after window creation succeeds.
  - `WebFrame` & `web_native_frame.rs`: 52 px header chrome (back/forward/reload, URL bar, popout, close) over native/placeholder web frame bounds.
  - `floating/*`: `FloatingComposerDock` bottom floating pill/bar with `SessionChip`, expandable `ReplyBubble`, live turn reply state, click-outside close, and open-in-pane action.
- **Tricky parts**:
  - Secondary pop-out windows set `TileContext::alone = true` (hiding redundant pop-out/close/sidebar-toggle buttons) and NEVER overwrite main-window persisted layouts.
  - `open_surface_tile` grouping rule: if anchor is already a frame (`is_frame`), default placement is `DropEdge::Tab`; if a chat, default is `DropEdge::Right`.

---

## LANE: session-store

- **React files (~4,500 lines)**:
  - `crates/desktop/ui/src/store/sessions.ts`
  - `crates/desktop/ui/src/store/reduce.ts`
  - `crates/desktop/ui/src/store/approvals.ts`
  - `crates/desktop/ui/src/store/approval-groups-core.ts`
  - `crates/desktop/ui/src/store/approval-groups.ts`
  - `crates/desktop/ui/src/store/secret-batch-core.ts`
  - `crates/desktop/ui/src/store/secret-batch.ts`
  - `crates/desktop/ui/src/store/element-forms.ts`
  - `crates/desktop/ui/src/lib/injected.ts`
  - `crates/desktop/ui/src/lib/describe.ts`
  - `crates/desktop/ui/src/lib/editDiff.ts`
  - `crates/desktop/ui/src/components/chat/rows.ts`
  - `crates/desktop/ui/src/components/chat/{activity-key,artifactGroups,entrance,follow,jump,scroll-anchor,viewport-follow,lookahead}.ts`
- **Owned files**:
  - `rune-ui/src/session/store.rs`
  - `rune-ui/src/session/reduce.rs`
  - `rune-ui/src/session/rows.rs`
  - `rune-ui/src/session/approvals_store.rs`
  - `rune-ui/src/session/describe.rs`
  - `rune-ui/src/session/scroll.rs`
- **Seams**: `SessionState`, `SessionSlice`, `Entry`, `EntryKind`, `Row`, `ActivityItem`, `PromptRef`, `PendingApproval`, `PendingAsk`, `PendingSecret`, `PendingElementForm`, `TranscriptScrollState`.
- **RPCs & Events**:
  - RPCs: `LoadSession`, `SecretRequestsList`, `ResolveApproval`, `ResolveApprovalWithReason`, `ResolveApprovalBatch`, `AnswerAsk`, `AnswerElementForm`, `AnswerSecret`, `AnswerUnlock`.
  - Events: ALL session/turn/delta/tool/prompt/todo/compaction/context-removal variants in `crate::wire::Event`.
- **Every state to render / maintain**:
  - Initial `load_session` + prepend pagination (`load_earlier`) with `freshness` guard so stale pages after compaction/context-removal are dropped.
  - Exact `build_rows` folding: consecutive foldable tool calls -> `Row::Run`; consecutive non-prose rows/runs -> `Row::Activity`; >= 30 min gap -> `Row::Gap("1 h 12 min later · 15:15")`; inline prompts attached to owning tool entry vs loose/subagent prompts as `Row::Prompt`; grouped approvals -> `Row::Group`; batched secret requests -> `Row::Batch`; element forms -> `Row::Form`.
  - Increment `rows_version` on any structural change; increment `prefix_version` ONLY when prepending older pages or mutating earlier entries (NOT when appending/streaming tail deltas).
- **Tricky parts**:
  - Streaming delta merging must update the tail `EntryKind::Assistant` or `EntryKind::Reasoning` in-place without triggering a full `prefix_version` bump.
  - Keep `Entry::removed` tombstones intact so row indices stay stable and context-removal shows `Tombstone`.

---

## LANE: session-transcript-messages

- **React files (~5,800 lines; markdown rendering delegates heavily to `rune_kit::Markdown`)**:
  - `crates/desktop/ui/src/routes/c.$session.tsx`
  - `crates/desktop/ui/src/components/chat/LiveSession.tsx`
  - `crates/desktop/ui/src/components/chat/Transcript.tsx`
  - `crates/desktop/ui/src/components/chat/Message.tsx`
  - `crates/desktop/ui/src/components/chat/MessageUser.tsx`
  - `crates/desktop/ui/src/components/chat/MessageAssistant.tsx`
  - `crates/desktop/ui/src/components/chat/MessageReasoning.tsx`
  - `crates/desktop/ui/src/components/chat/{MessageCompacted,MessageInfo,MessageVision,ErrorCard,Citations,TaskKeyText,LongText,AdvisorNoteCard,StreamNoteRow,MeetingCard,Attachments,AttachChip}.tsx`
  - `crates/desktop/ui/src/components/chat/{NextSteps,PendingNote,ObservedBar,SearchSession,BroadcastDialog,Reserve,Stamp,ShakeFence}.tsx`
  - `crates/desktop/ui/src/components/chat/{disclosure.tsx,shake.ts,cell-size.ts,subscription-limit.ts,error-card.ts,knowledge-harvester.ts}`
- **Owned files**:
  - `rune-ui/src/session/live_session.rs`
  - `rune-ui/src/session/transcript.rs`
  - `rune-ui/src/session/message.rs`
  - `rune-ui/src/session/ruler.rs`
  - `rune-ui/src/session/search_session.rs`
  - `rune-ui/src/session/chrome.rs`
  - `rune-ui/src/session/message_user.rs`
  - `rune-ui/src/session/message_assistant.rs`
  - `rune-ui/src/session/message_reasoning.rs`
  - `rune-ui/src/session/message_simple.rs`
  - `rune-ui/src/session/error_card.rs`
  - `rune-ui/src/session/citations.rs`
- **Seams**: `session::view_live_session`, `CardCtx`, `Entry`, `crate::theme_kit::kit(cx)`. Dispatches all 8 `Row` variants and all 28 `EntryKind` variants to peer `session-*` lanes; dispatches custom markdown fences to `session::surface::view_json_render_fence`, `session::surface::openui::view_openui_fence`, `session::surface::widgets::view_widget`, `session::mermaid_card::view`, `session::typst_card::view`, `session::model3d_card::view`, `session::cells::view_fence`; mounts `session::header`, `session::banners`, `status::view_stream_rail`, `status::view_stream_drawer`, `status::view_background_area`, `status::view_session_composer`. **MUST NEVER import `trellis`.**
- **RPCs & Events**: `RemoveContext` (via `ShakeFence` / message actions), `SendInput` (via `NextSteps` pick), `ResolveTaskKeys`, `SessionSpeakLast`, `PutSessionAttachment`.
- **Every state to render**:
  - `LiveSession` full vertical shell: Header -> Banners -> SearchSession (when open) -> horizontal row(`Transcript` + optional `StreamRail` + optional docked `StreamDrawer` + optional `ArtifactPanel` side sheet) -> `BackgroundArea` -> `ObservedBar` (when read-only/observed) -> `ComposerRow`.
  - Virtualized `Transcript`: `El::virtual_rows` with `virtual_rows_version`, `virtual_rows_append_only(true)`, `virtual_rows_prefix_version`, `ScrollSpec::stick_bottom(true)`, `Tx::read_anchors` + `Tx::scroll_to_anchor` on prepend, centered column cap (`max_w(768.0)` normal / `max_w(1229.0)` wide), fork divider (`Forked from s0 · seq N`), `PendingNoteBubble`, `NextSteps` pills, live activity spinner line, `Ruler` right-edge ticks, floating Jump-to-Latest button (`bottom-3`, centered) when unstuck, entrance `.paper-enter` tween (`0.38 s` ease-out, skipped headless).
  - `Message` dispatcher: `Tombstone` when `entry.removed`, `AskedDuring` inline prompts, exhaustive match over all 28 `EntryKind` variants.
  - `MessageUser`: right-aligned or bordered user bubble matching `MessageUser.tsx`, attachment chips (`AttachChip`), voice note / spoken pill formatting, hover action bar (Copy, Edit/Resend, Fork, Remove from context).
  - `MessageAssistant`: split markdown text into prose runs (rendered with `rune_kit::Markdown::new(...).build(&kit(cx))`) and custom fenced blocks (`json-render`, `openui`, `mermaid`, `typst`, `model3d`, `widget`, runnable `cell` fences), trailing blinking accent caret while `streaming == true`, hover action bar (Copy markdown, Speak, Fork), footer `Stamp` (model + tokens + cost).
  - `MessageReasoning`: collapsed one-line summary (`Thought for 4.2s` or pulsing `Thinking…`) with chevron; expanded shows muted italic/mono reasoning text inside left-bordered disclosure.
  - `ErrorCard`: danger card with icon, error classification badge (rate limit, auth, context length, network), message text, `<message_file>` preview/open chip when present, Retry & Switch model buttons.
  - `MessageCompacted`, `MessageInfo`, `MessageVision`, `Interrupted`, `AdvisorNoteCard`, `StreamNoteRow`, `StreamDone`, `MeetingCard`, `Citations` (`theuth://` pill + hover popover), `TaskKeyText`.
- **Tricky parts**:
  - Outer transcript scroller MUST clip horizontal overflow and keep `.min_w(0.0).min_h(0.0).grow(1.0)` so wide tables/code blocks scroll inside their own wrappers.
  - Upward user wheel/key scroll immediately calls `Tx::release_stick_bottom` and sets `pinned_bottom = false`.
  - Parse custom fences cleanly **even while streaming an unclosed fence** (so `json-render`, `openui`, and `mermaid` render incrementally as tokens arrive, without flashing raw JSON).
  - Never allow wide GFM tables or long URLs inside `Markdown` to overflow `CardCtx::pane_width`.

---

## LANE: session-header

- **React files (~4,350 lines)**:
  - `crates/desktop/ui/src/components/chat/Header.tsx`
  - `crates/desktop/ui/src/components/chat/HeaderMenu.tsx`
  - `crates/desktop/ui/src/components/chat/SessionMenu.tsx`
  - `crates/desktop/ui/src/components/chat/MemoryPanel.tsx`
  - `crates/desktop/ui/src/components/chat/loadout/*` (`LoadoutHost`, `LoadoutPanel`, `RestartDialog`, `PhoneScreen`, `queries`, `requirements`)
  - `crates/desktop/ui/src/components/chat/{ToolsSheet,MessagingSheet,JobsSheet}.tsx` + `{tools-sheet,messaging-sheet}.ts`
  - `crates/desktop/ui/src/components/context-view/*` (`BlockCard`, `ContextViewBody`, `PromptViewBody`, `WindowBar`, `model`)
  - `crates/desktop/ui/src/components/chat/{ResumeBanner,OrphansBanner,PauseAllBanner,OwnerOfflineCard,CommunicationNotice,FallbackNotice,AgentTileBanner}.tsx`
- **Owned files**:
  - `rune-ui/src/session/header.rs`
  - `rune-ui/src/session/header_menu.rs`
  - `rune-ui/src/session/memory_panel.rs`
  - `rune-ui/src/session/loadout.rs`
  - `rune-ui/src/session/sheets.rs`
  - `rune-ui/src/session/context_view.rs`
  - `rune-ui/src/session/banners.rs`
- **Seams**: `header::view`, `header_menu::view`, `memory_panel::view`, `loadout::view`, `sheets::view_{tools,messaging,jobs}_sheet`, `context_view::view_{context,prompt}`, `banners::view_stack`.
- **RPCs & Events**: `RenameSession`, `PinSession`, `ArchiveSession`, `DeleteSession`, `SessionMemory`, `SessionContextView`, `SessionContextBreakdown`, `SessionEffectiveTools`, `SessionLoadout`, `SessionRestartWithProfiles`, `SessionKnowledgeHarvester`, `SessionOrphans`, `SessionOwner`, `SessionMove`, `SessionTake`, `ResumeTurn`, `ResetSessionToolOverrides`, `ProfilesList`, `PauseAllSet`.
- **Every state to render**:
  - 52 px `Header`: traffic-light clearance & `SidebarToggle` when `first`, editable title (double-click or menu rename), project mineral badge, mode chip, `StreamHeaderPills`, `PresenceChip`, search button, `PopoutButton`, `HeaderMenu` trigger, Close pane button (when in multi-pane layout).
  - `HeaderMenu`: all items grouped with separators (Rename, Pin, Search, Share chat, Memory, Context view, System prompt, Loadout, Tools, Messaging, Jobs, Wide layout toggle, Archive, Delete).
  - `MemoryPanel`: Facts / Episodes / Epochs tabs, harvester status chip, item list with remove/pin controls.
  - `LoadoutPanel` + `RestartDialog`: active profiles list, extra/never tool overrides, profile toggle + confirm restart dialog.
  - `ContextViewBody`: stacked `WindowBar` token proportion bar (system/memory/tools/history/attachments/free) + filterable `BlockCard` list with token counts and remove-from-context buttons; `PromptViewBody` with syntax-highlighted system prompt.
  - `Banners`: all 10 banners with exact status tokens (`status_warning_*`, `status_danger_*`, `status_info_*`), action buttons (`Resume`, `Inspect orphans`, `Resume all`, `Take over`, `Unlock private`), and dismissible states.
- **Tricky parts**:
  - Only the empty flex-1 spacer in `Header` receives `.window_drag()` so buttons and title click targets always receive presses cleanly.

---

## LANE: session-peers-harness

- **React files (~3,750 lines)**:
  - `crates/desktop/ui/src/components/chat/{MessagePeer,PeerGroup,Peers,SendCard,SentResults,RosterCard,ContactFiles,HarnessCards,BoardCard,BoardQuoteCard,InvokeCard,SkillCard,ShareChatDialog}.tsx`
  - `crates/desktop/ui/src/components/chat/{peer-identity.ts,broadcast.ts}`
  - `crates/desktop/ui/src/components/chatshare/*` (all 7 files, incl. `GuestMessage`, `PresenceChip`)
- **Owned files**:
  - `rune-ui/src/session/message_peer.rs`
  - `rune-ui/src/session/peers.rs`
  - `rune-ui/src/session/send_card.rs`
  - `rune-ui/src/session/harness_cards.rs`
  - `rune-ui/src/session/share_chat.rs`
  - `rune-ui/src/session/misc_cards.rs`
- **Seams**: `CardCtx`, `Entry`, calls `session::scroll::request_jump` from `SendCard` "Jump to message".
- **RPCs & Events**: `PeerMessage`, `PeerDeliver`, `AnswerPeerRequest`, `ContactFile`, `ContactFileFetch`, `ContactFileExport`, `ContactFileThumbnail`, `ContactAnswer`, `ChatShareCreate`, `ChatShareList`, `ChatSharePresence`, `ChatShareRevoke`, `ChatShareRotateKey`, `ChatShareLink`.
- **Every state to render**:
  - `MessagePeer` & `GuestMessage`: deterministic mineral accent avatar/stripe per sender (`peer-identity`), sender role badge (`peer` / `guest` / `subagent`), markdown body, attached contact files, reply action.
  - `SendCard` & `SentResults`: outbound peer dispatch card with recipient chip, delivery receipt state (sending/delivered/failed), and "Jump to reply" button.
  - All 13 `HarnessCards`: `AutoresearchCard` (iteration + metric badge), `BroadcastCard`, `ChildLostCard`, `ChildStateCard` (click to open child session), `ContactInboxCard`, `ContactMessageCard`, `DeskCard`, `EngineCard`, `EngineRestartCard`, `MovedCard`, `ParentViewCard`, `ResumeCard`, `StreamStartCard`, `WakeCard`.
  - `ShareChatDialog`: mode selector (read-only/collaborate), expiry picker, risk notice, copy link, active shares list with presence count, rotate key, revoke.
  - `RosterCard`, `BoardCard`, `BoardQuoteCard`, `InvokeCard`, `SkillCard`, `ContactFiles` (thumbnail, download/export state), `PresenceChip`.
- **Tricky parts**:
  - Keep every `HarnessCards` variant visually distinct with its exact icon and mineral accent token from `Tok` (never hardcode hex).

---

## LANE: session-tools-core

- **React files (~3,300 lines)**:
  - `crates/desktop/ui/src/components/chat/MessageTool.tsx`
  - `crates/desktop/ui/src/components/chat/tool-card.ts`
  - `crates/desktop/ui/src/components/chat/ToolRunCard.tsx`
  - `crates/desktop/ui/src/components/chat/ActivityGroupCard.tsx`
  - `crates/desktop/ui/src/components/chat/{JobCard,DiffView,DiffViewCard,FileViewCard,ScrapeCard,ScreenContextCard,ShowTimeCard,ViewOpenedCard}.tsx`
  - `crates/desktop/ui/src/components/code/{DiffBody,FileView}.tsx`
- **Owned files**:
  - `rune-ui/src/session/message_tool.rs`
  - `rune-ui/src/session/tool_run_card.rs`
  - `rune-ui/src/session/activity_group_card.rs`
  - `rune-ui/src/session/code_cards.rs`
  - `rune-ui/src/session/job_card.rs`
- **Seams**: `message_tool::view`, `tool_run_card::view`, `activity_group_card::view`, `code_cards::view_{diff,file}_{card,body}`, `job_card::view_*`. Dispatches rich tool families to `session-tools-rich`, `session-artifacts`, `session-media`, `session-approvals`, `session-peers-harness`.
- **RPCs & Events**: `SessionCallTool` (for refresh/retry where applicable).
- **Every state to render**:
  - `MessageTool` dispatcher + `PlainTool` (collapsed: chevron + tool icon + `describe_tool` summary + duration + status/env chip + spinner when running + error pill when failed; expanded: formatted input JSON + output/error block + copy).
  - `ToolRunCard`: collapsed header showing chevron, count + smart verb summary (`Read 4 files · 2 searches`), env/status chips, running spinner; expanded renders the **real nested `MessageTool` cards** (never a flat text list).
  - `ActivityGroupCard`: collapsed summary across mixed reasoning/tools/runs; expanded renders every real nested item/run.
  - `DiffBody` & `DiffViewCard`: wraps `rune_kit::diff::DiffView` (unified & split toggle, +/- line counts, filename header, "Open in pane" button -> `openDiffTile`).
  - `FileView` & `FileViewCard`: wraps `rune_kit::syntax` with line numbers, optional highlighted `line..end_line` range, copy button, "Open in pane" -> `openFileTile`.
  - `JobCard`, `ScrapeCard`, `ScreenContextCard`, `ShowTimeCard`, `ViewOpenedCard`, `ReminderCard`.
- **Tricky parts**:
  - **NEVER hide affordances** on collapsed rows: chevron, summary/result line, chips, and running spinner MUST all stay visible and fit cleanly without overflowing `pane_width`.
  - Wrap `DiffView` and `FileView` inside a bounded horizontal scroll container (`w_full().min_w(0.0)` + `ScrollSpec::horizontal()`).

---

## LANE: session-tools-rich

- **React files (~3,750 lines)**:
  - `crates/desktop/ui/src/components/chat/{McpAppFrame,WebViewCard,WebArchiveCard,PtyViewCard,WindowViewCard,NoteViewCard,WhiteboardViewCard,DesktopHandoffCard,BrowserLive,BrowserTargets,TerminalViewer}.tsx`
  - `crates/desktop/ui/src/components/public-share/*` (9 files)
  - `crates/desktop/ui/src/components/chat/MessageTool.tsx` (env & profile draft branches)
- **Owned files**:
  - `rune-ui/src/session/mcp_app_card.rs`
  - `rune-ui/src/session/view_cards.rs`
  - `rune-ui/src/session/web_archive_card.rs`
  - `rune-ui/src/session/share_publish_card.rs`
  - `rune-ui/src/session/env_profile_cards.rs`
- **Seams**: `mcp_app_card::view`, `view_cards::view_{show_card,job_log}`, `web_archive_card::view`, `share_publish_card::view`, `env_profile_cards::view`.
- **RPCs & Events**: `AppCallTool`, `AppCallStatus`, `AppClose`, `ApproveEnvironment`, `RunEnvironmentLogin`, `CheckEnvironmentLogins`, `ProfileDraftDecide`, `ResolveAccessRequest`, `AddEnvAllowPattern`, `RevokeEnvAllowPattern`.
- **Every state to render**:
  - `McpAppFrame`: app header (name, status badge, refresh, close), structured tool action controls, status/result body, open-in-tile trigger.
  - Show cards (`WebViewCard`, `PtyViewCard`, `WindowViewCard`, `NoteViewCard`, `WhiteboardViewCard`, `DesktopHandoffCard`, `BrowserLive`, `BrowserTargets`): compact preview card with title, metadata chips, live/stopped badge, and "Open in pane" button wired to `panes::tile_open`.
  - `TerminalViewer` / `view_job_log`: read-only ANSI output stream rendered via `rune_kit::ansi_log::AnsiLogView` with follow-tail toggle, line wrap toggle, and copy log button.
  - `WebArchiveCard`: archived URL, snapshot timestamp selector, status pill, text/preview excerpt, "Open archive" button -> `openArchiveTile`.
  - `SharePublishCard` & `SharePublishApproval`: public URL, visibility/expiry badges, approve/deny/revoke buttons, copy URL.
  - `Env*` & `ProfileDraft` cards: environment draft diff/approval, login status probe + "Run login", profile draft accept/edit/reject controls.
- **Tricky parts**:
  - Reuse `rune_kit::ansi_log::AnsiLogView` with `theme_kit::kit(cx)` for ANSI escape sequences; never strip ANSI colours into plain text.

---

## LANE: session-approvals

- **React files (~3,500 lines)**:
  - `crates/desktop/ui/src/components/chat/{ApprovalCard,ApprovalGroupCard,BatchApprovalCard,AskCard,ElementFormCard,SecretRequestCard,SecretShowCard,TodoCard}.tsx`
  - `crates/desktop/ui/src/components/chat/{approvals-level,ask-drafts,secret-expiry}.ts`
- **Owned files**:
  - `rune-ui/src/session/approval_card.rs`
  - `rune-ui/src/session/approval_group_card.rs`
  - `rune-ui/src/session/batch_approval_card.rs`
  - `rune-ui/src/session/ask_card.rs`
  - `rune-ui/src/session/element_form_card.rs`
  - `rune-ui/src/session/secret_cards.rs`
  - `rune-ui/src/session/todo_card.rs`
- **Seams**: `approval_card::view`, `approval_group_card::view`, `batch_approval_card::view`, `ask_card::view_{pending,answered}`, `element_form_card::view`, `secret_cards::view_{request,show}`, `todo_card::view`.
- **RPCs & Events**: `ResolveApproval`, `ResolveApprovalWithReason`, `ResolveApprovalBatch`, `AnswerAsk`, `AnswerElementForm`, `AnswerSecret`, `AnswerUnlock`, `SecretShowCard`, `SecretShowReveal`.
- **Every state to render**:
  - `ApprovalCard`: risk badge (low/medium/high/critical), tool name + formatted command/args/diff preview, "Allow once", "Allow for session", "Always allow" dropdown, "Deny" + optional reason input, subagent origin badge (`from`), resolved stamp state.
  - `ApprovalGroupCard`: grouped pending approvals with "Approve all" / "Deny all", per-item toggle/override, `collapse_after` overflow fold.
  - `BatchApprovalCard`: batched secret access requests, `allow_session_remember` checkbox, seal timer countdown, per-secret toggle, Submit batch.
  - `AskCard`: pending multi-question form (single-select radio, multi-select checkboxes, free-text input, optional custom "Other", draft state persisted across re-renders, Submit / Skip); `AnsweredAskCard` compact Q&A summary.
  - `ElementFormCard`: dynamic form schema (text, textarea, number, select, checkbox, date fields, validation errors, Submit / Cancel -> `AnswerElementForm`).
  - `SecretRequestCard`: masked secret input with eye toggle, expiry preset pills (`15m`, `1h`, `24h`, `session`), destination selector, unlock password mode; `SecretShowCard`: masked value + timed Reveal (auto-re-masks) + Copy.
  - `TodoCard`: header with completed/total count + progress bar + collapse chevron; expanded list with status icons (`pending`, `in_progress` spinner, `completed` check, `cancelled` strike) and priority pill.
- **Tricky parts**:
  - Maintain keyboard accessibility (`Enter` submit where unambiguous, `Escape` cancel reason input) and never clear in-progress Ask/Form drafts when unrelated transcript streaming events arrive.

---

## LANE: session-artifacts

- **React files (~4,500 lines)**:
  - `crates/desktop/ui/src/components/chat/{ArtifactCard,ArtifactPanel,ArtifactsCard,HtmlPage,Mermaid,DiagramFrame,FenceSnapshot,TypstBlock,Model3dFence}.tsx`
  - `crates/desktop/ui/src/components/artifacts/*` (5 files)
  - `crates/desktop/ui/src/components/typst/*` (15 files)
  - `crates/desktop/ui/src/components/model3d/*` (13 files)
- **Owned files**:
  - `rune-ui/src/session/artifact_card.rs`
  - `rune-ui/src/session/artifact_panel.rs`
  - `rune-ui/src/session/mermaid_card.rs`
  - `rune-ui/src/session/typst_card.rs`
  - `rune-ui/src/session/model3d_card.rs`
  - `rune-ui/src/session/diagram_frame.rs`
- **Seams**: `artifact_card::view`, `artifact_panel::view_{panel,archive}`, `mermaid_card::view`, `typst_card::view`, `model3d_card::view`, `diagram_frame::view_frame`.
- **RPCs & Events**: `ArtifactBytes`, `AnswerFenceSnapshot`, `AnswerPagePreview` (plus `typst_render` / `model_eval` / `model_render` / `scene3d_build` where exposed via `SessionCallTool` or `methods.rs`).
- **Every state to render**:
  - `ArtifactCard` & `ArtifactPanel`: kind icon + title + version switcher + Preview/Source segmented toggle + Copy + Export + "Open in pane" (`tile_open::show_artifact`). Previews for code (`rune_kit::syntax`), markdown (`rune_kit::Markdown`), CSV (`rune_kit::Table`), Mermaid (`rune_kit::mermaid`), SVG/image (`rune` image/svg), PDF (`rune` `pdf-preview`), HTML (`HtmlPage` structured preview + source toggle).
  - `Mermaid`: native `rune_kit::mermaid` diagram inside `DiagramFrame` with source toggle, error fallback card, copy SVG, and fullscreen `openDiagramTile`.
  - `DiagramFrame`: `rune_kit::zoom_pan::ZoomPan` container with zoom -/+/reset pills, copy/export, fullscreen tile button.
  - `TypstBlock`: multi-page compiled document view with `PageStrip` thumbnails, page nav (`1 / N`), zoom controls, and `Present` mode; graceful compiling/error states.
  - `Model3dFence`: 3D stage toolbar (camera presets: Iso/Front/Top/Right, wireframe/shaded toggle, bounding dimensions, export STL/GLB, re-render via engine) over rendered preview image (and clean geometric fallback canvas in headless scenes).
- **Tricky parts**:
  - `FenceSnapshot` requests from the engine must be answered via `AnswerFenceSnapshot` so agent inspection never hangs.

---

## LANE: session-media

- **React files (~4,800 lines)**:
  - `crates/desktop/ui/src/components/media/image/*` (`ImageMediaCard`, `ImageCompareCard`, `ImageGalleryLightbox`, `AnnotationLayer`, `controlBus`, `notesAdapter`)
  - `crates/desktop/ui/src/components/media/player/*` (`MediaPlayerCard`, `VideoCard`, `AudioCard`, `captions`, `peaks`, `thumbnails`, `transport`, `AnnotationBridge`)
- **Owned files**:
  - `rune-ui/src/session/media_image.rs`
  - `rune-ui/src/session/media_compare.rs`
  - `rune-ui/src/session/media_gallery.rs`
  - `rune-ui/src/session/media_player.rs`
  - `rune-ui/src/session/media_annotations.rs`
- **Seams**: `media_image::view`, `media_compare::view`, `media_gallery::{LightboxState, view}`, `media_player::view`, `media_annotations::view_toolbar`.
- **RPCs & Events**: `ArtifactBytes` (loading local/engine media bytes), `SessionCallTool` (`media_notes` / `media_notes_add` if needed).
- **Every state to render**:
  - `ImageMediaCard`: wraps `rune_kit::media_viewer::MediaViewer` (`ViewerMode::Single`), zoom +/-/fit/1:1 toolbar, caption bar, annotation toggle, "Open in pane" -> `openMediaTile`.
  - `ImageCompareCard`: wraps `rune_kit::media_viewer::MediaViewer` (`ViewerMode::Wipe`, horizontal/vertical toggle, `hit_test_wipe_handle` drag divider, A/B labels).
  - `ImageGalleryLightbox`: responsive thumbnail grid + fullscreen lightbox modal with filmstrip, prev/next keyboard arrows, counter (`2 / 6`), zoom/pan, close.
  - `MediaPlayerCard` / `VideoCard` / `AudioCard`: native Rune `media` (`macos-media`) playback when live + deterministic poster/waveform canvas in headless scenes; full transport controls (play/pause, seek scrub bar with chapter/thumbnail preview, time `01:24 / 04:10`, playback rate `0.5x..2x`, volume slider + mute, captions toggle + subtitle overlay, audio waveform peaks bar graph).
  - `AnnotationLayer`: tool palette (`Select`, `Pen`, `Pin`, `Text`, `Eraser`) rendering `AnnotationStroke` overlays and syncing notes.
- **Tricky parts**:
  - Headless scenes MUST render rich deterministic visuals (generated procedural/embedded RGBA texture or vector poster + waveform peaks) with zero disk/network fetches.

---

## LANE: session-surface-core

- **React files (~4,200 lines)**:
  - `crates/desktop/ui/src/components/chat/surface/{catalog,parse,streaming,bare,anchor,fence-turn,deck-context,scroll-zoom,FenceContext,diagram-hosts}.*`
  - `crates/desktop/ui/src/components/chat/surface/{JsonRenderFence,JsonRenderFenceImpl,OpenUIFence,OpenUIFenceImpl,OpenUIFenceShared,Excerpt,Tag,registry}.*`
  - `crates/desktop/ui/src/components/widgets/*` (4 files)
- **Owned files**:
  - `rune-ui/src/session/surface/mod.rs`
  - `rune-ui/src/session/surface/parse.rs`
  - `rune-ui/src/session/surface/catalog.rs`
  - `rune-ui/src/session/surface/registry.rs`
  - `rune-ui/src/session/surface/openui.rs`
  - `rune-ui/src/session/surface/widgets.rs`
- **Seams**: `SurfaceSpec`, `SurfaceElement`, `view_json_render_fence`, `openui::view_openui_fence`, `widgets::view_widget`; delegates all 25 diagram kinds to `surface::diagrams::render_diagram`.
- **RPCs & Events**: `AnswerWidgetRender`, `DeckInteract` (for `ActionButton` / `StreamControls`).
- **Every state to render**:
  - Streaming incremental parser supporting both whole-JSON objects, JSONL patch lines (`{op, path, value}`), and bare root elements without crashing on partial trailing lines.
  - **ALL 39 core & deck UI components**: `Card`, `Stack`, `Grid`, `Separator`, `Heading`, `Text`, `Badge`, `Alert`, `Table` (`rune_kit::Table`), `KeyValueList`, `Metric`, `MetricGrid`, `Progress`, `Bars`, `Timeline` (`rune_kit::timeline::Timeline`), `Checklist`, `Tabs`, `Accordion`, `Steps`, `Callout`, `Code` (`rune_kit::syntax`), `Diff` (`rune_kit::diff::DiffView`), `Excerpt`, `Tree`, `Glossary`, `Quote`, `Image`, `LinkList`, `Tags`, `Gauge`, `Sparkline`, `Person`, `FileList`, `Calendar`, `Model3D` (delegates to `model3d_card`), `Scene3D` (delegates to `model3d_card`), `ActionButton`, `StreamControls`, `ResultBanner`, plus `Tag`.
  - `OpenUIFence`: streaming OpenUI component tree parser & renderer.
  - `WidgetRenderer`: interactive widget container + `AnswerWidgetRender` response.
- **Tricky parts**:
  - Guard against cycles in `SurfaceSpec::elements` (track visited node IDs during recursion).
  - Every `Grid` / `Stack` / `Card` child MUST enforce `.min_w(0.0)` so dense multi-column `MetricGrid` or `Table` surfaces never overflow.

---

## LANE: session-surface-diagrams-charts

- **React files (~3,300 lines)**:
  - `crates/desktop/ui/src/components/chat/surface/diagrams/{BarChart,LineChart,ScatterChart,RadarChart,Waterfall,Funnel,Treemap,Sankey,Venn,Heatmap,Quadrant}.tsx`
  - `crates/desktop/ui/src/lib/diagram/*` (shared palette/layout helpers)
- **Owned files**:
  - `rune-ui/src/session/surface/diagrams/mod.rs`
  - `rune-ui/src/session/surface/diagrams/charts.rs`
  - `rune-ui/src/session/surface/diagrams/flow_area.rs`
  - `rune-ui/src/session/surface/diagrams/matrix.rs`
- **Seams**: `diagrams::render_diagram` (dispatches all 25 diagram kinds: 11 owned here + 14 in `graph`, `sequence`, `process`, `schedule` owned by `session-surface-diagrams-graphs`). Uses `crate::theme_kit::chart_palette(t)` and wraps large diagrams in `session::diagram_frame::view_frame`.
- **RPCs & Events**: None.
- **Every state to render**:
  - `BarChart` (vertical/horizontal, grouped/stacked, value labels, legend) & `LineChart` (multi-series, area fill, dots, axis ticks) — use `rune_kit::chart::{BarChart, LineChart}` styled with `kit(cx)` and `chart_palette(t)`.
  - `ScatterChart` (x/y axes, bubble radius, series colours), `RadarChart` (polygonal grid + filled series), `Waterfall` (positive/negative/total connectors), `Funnel` (tapered stages + conversion percentages).
  - `Treemap` (squarified rectangles + clipped labels), `Sankey` (column nodes + cubic-Bezier weighted ribbons), `Venn` (2- and 3-set translucent overlapping circles + intersection counts).
  - `Heatmap` (row/col matrix with semantic intensity ramp) & `Quadrant` (2×2 labelled plane with plotted items).
  - Empty-data graceful state and interactive hover tooltips on every chart.
- **Tricky parts**:
  - Use `rune::Canvas` / vector primitives + `chart_palette(tok(cx))` (zero hardcoded hexes); ensure axis tick labels truncate/rotate cleanly so 0 text nodes overflow the chart box.

---

## LANE: session-surface-diagrams-graphs

- **React files (~3,300 lines)**:
  - `crates/desktop/ui/src/components/chat/surface/Graph.tsx`
  - `crates/desktop/ui/src/components/chat/surface/Sequence.tsx`
  - `crates/desktop/ui/src/components/chat/surface/diagrams/{Gantt,Loop,Layers,Journey,Fishbone,StateMachine,Entities,Swimlane,GraphDelta,Kanban,TimelineAxis,TreeDiagram}.tsx`
- **Owned files**:
  - `rune-ui/src/session/surface/diagrams/graph.rs`
  - `rune-ui/src/session/surface/diagrams/sequence.rs`
  - `rune-ui/src/session/surface/diagrams/process.rs`
  - `rune-ui/src/session/surface/diagrams/schedule.rs`
- **Seams**: `graph::view`, `sequence::view`, `process::view`, `schedule::view` called by `surface::diagrams::render_diagram`; wrapped in `session::diagram_frame::view_frame` (`rune_kit::zoom_pan`).
- **RPCs & Events**: None.
- **Every state to render**:
  - `Graph` (Sugiyama layered DAG layout, node shapes/groups, edge labels/arrows, click-to-highlight neighborhood), `GraphDelta` (added/removed/modified green/red/amber diff overlay), `StateMachine` (initial/terminal states, self-loops, transition labels), `Entities` (ER tables with PK/FK badges and cardinality connectors), `TreeDiagram` (hierarchical top-down or left-right tree).
  - `Sequence`: actor headers, vertical dashed lifelines, activation boxes, solid/dashed/self arrows, `alt`/`loop`/`opt` fragment boxes.
  - `Loop` (causal/feedback ring with +/- polarity), `Layers` (stacked architectural strata), `Journey` (user journey stages with emotion curve & pain points), `Fishbone` (Ishikawa spine + angled category ribs), `Swimlane` (horizontal/vertical lanes with cross-lane connectors).
  - `Gantt` (task bars, milestones, dependency arrows, today marker), `Kanban` (columns + cards + WIP badges), `TimelineAxis` (`rune_kit::timeline::Timeline` horizontal/vertical milestone axis).
- **Tricky parts**:
  - Deterministic layout (no `rand` or HashMap iteration nondeterminism—always use `BTreeMap` / slice order) so headless snapshots are 100% reproducible.

---

## LANE: session-cells

- **React files (~4,800 lines)**:
  - `crates/desktop/ui/src/components/cells/*` (all 46 files including `Cell`, `CellFence`, `CellEditor`, `CodeTokens`, `GuestCell`, `KernelStrip`, `LineConfirm`, `Outputs`, `ResultCard`, `RunbookBar`, `store`, `fences`, `grammar`, `line-run`, `units`, and `vendor/nteract/*`)
- **Owned files**:
  - `rune-ui/src/session/cells/mod.rs`
  - `rune-ui/src/session/cells/store.rs`
  - `rune-ui/src/session/cells/cell_fence.rs`
  - `rune-ui/src/session/cells/outputs.rs`
  - `rune-ui/src/session/cells/kernel_strip.rs`
  - `rune-ui/src/session/cells/runbook.rs`
- **Seams**: `CellsState`, `CellRunState`, `cells::start`, `cells::on_event`, `cells::poll`, `cells::view_fence`, `cells::outputs::view_result_card`.
- **RPCs & Events**: `CellRun`, `CellRunAll`, `CellRunGet`, `CellRuns`, `CellState`, `CellStop`, `CellInput`, `CellOutput`, `CellOutputFile`, `CellAttach`, `CellDetach`, `CellResize`, `CellInterpreters`, `CellKernelRestart`, `CellKernelClose`, `CellPromote`, `CellReplyNoteGet`, `CellReplyNoteSet`, `CellLive`, `CellLatest`, `CellAsk`.
- **Every state to render**:
  - `CellFence` / `Cell`: language pill, `KernelStrip` (interpreter selector, status dot, restart/close), editable code body (`rune_kit::CodeEditor` with `syntax`), Run / Stop / Line-run buttons, `LineConfirm` inline confirmation strip for destructive shell lines, `GuestCell` read-only view, live execution timer & exit code badge.
  - `Outputs` & `ResultCard`: MIME output router supporting ANSI stdout/stderr (`rune_kit::ansi_log::AnsiLogView`), inline PNG/JPEG/SVG images, collapsible JSON tree (`json-output`), formatted Python/JS tracebacks (`traceback-output`), and plain text; output truncation with "Load more" pagination (`CellOutput`).
  - `RunbookBar`: multi-cell Runbook header ("Run all", progress count, "Promote to note" via `CellPromote`).
- **Tricky parts**:
  - `CodeEditor` and `AnsiLogView` MUST stay bounded inside the transcript column (`w_full().min_w(0.0)`) with horizontal scroll rather than stretching the transcript.

---

## LANE: status-bar

- **React files (~2,600 lines)**:
  - `crates/desktop/ui/src/components/status/{StatusBar,WorkspaceChip,PauseAll,NoticeHistory,parts,PhoneStatusLine}.tsx`
  - `crates/desktop/ui/src/components/status/model.ts`
  - `crates/desktop/ui/src/store/{notices,event-rate,pause-all,events-status,desktop-viewing,public-shares}.ts`
- **Owned files**:
  - `rune-ui/src/status/store.rs`
  - `rune-ui/src/status/model.rs`
  - `rune-ui/src/status/parts.rs`
  - `rune-ui/src/status/bar.rs`
  - `rune-ui/src/status/workspace_chip.rs`
  - `rune-ui/src/status/pause_all.rs`
  - `rune-ui/src/status/notice_history.rs`
- **Seams**: `StatusState`, `NoticeItem`, `NoticeKind`, `StatusPopover`, `DesktopViewingInfo`, `status::start`, `status::on_event`, `status::poll`, `status::view_status_bar`.
- **RPCs & Events**: `PauseAllGet`, `PauseAllSet`, `SessionsStatus`; listens to all incoming events to bump `buckets` & `last_rx_ms`.
- **Every state to render**:
  - Exact 22 px bottom `StatusBar` (`border_t` 1 px `border_subtle`, `bg_layer_1`):
    - **Left**: `WorkspaceChip` (mineral colour dot + active space name + slide animation on switch + switcher popover), `StatusDot` (5/7 px with 2.4 s pulse) + engine name (or Reconnecting countdown + Relaunch after 10 s down), `PauseAll` chip (amber/danger active state + confirmation popover), `QueuedChip` (`N queued`), `NeedsYou` badge (click navigates/focuses next approval/ask).
    - **Center**: animated Notice slot (`KindTag` pill + text + optional sticky action & `×` cancel buttons, 350 ms enter / 200 ms exit hold) clicking opens `NoticeHistory` popover.
    - **Right**: `DesktopViewingPill` (when active), `PublicSharePill` (with breathing pulse when shares active), `EventsChip` (with 1.8 s blip ring on burst), **Plucked-Cord sparkline** (`184×14` full / `46×14` compact cubic-Bezier path + gradient fill with exact damped wave math from `status/model.ts:80-122`), and `ev/s` mono readout.
  - `NoticeHistory` popover: filter chips, timestamped history list, sticky actions, "Clear all".
- **Tricky parts**:
  - Implement the exact 5 s `live_state` grace rule (`now - last_rx_ms < 5_000` reads `Open`) and `spark_points` Plucked-Cord damped transverse wave (`exp(-age*5.8)` / `sin(age*46 - u*7.5)`).
  - Return `false` from `poll()` when idle (no active notice countdown, no reconnect timer, spark energy `<= 0.008`, and whole second hasn't rolled) so idle windows consume 0% CPU.

---

## LANE: status-composer

- **React files (~4,800 lines)**:
  - `crates/desktop/ui/src/components/chat/{BackgroundArea,BackgroundCard,TrayItems,SubagentStrip,DocsTray,LinksTray,HeldStrip,AdvisorPill,WebPill,DoubleChip,ToolEnvChips,ContactAllowStrip,Pulse,CategoryMark,StopHoldMenu,StreamRail,StreamHeaderPills,StreamDrawer}.tsx`
  - `crates/desktop/ui/src/components/chat/{background,tray-drag,tray-fit,advisor}.ts`
  - `crates/desktop/ui/src/lib/streams.ts`
  - `crates/desktop/ui/src/components/chat/Composer.tsx` (session-mode integration)
- **Owned files**:
  - `rune-ui/src/status/background_area.rs`
  - `rune-ui/src/status/tray_items.rs`
  - `rune-ui/src/status/subagent_strip.rs`
  - `rune-ui/src/status/composer_pills.rs`
  - `rune-ui/src/status/held_strip.rs`
  - `rune-ui/src/status/session_composer.rs`
  - `rune-ui/src/status/streams_store.rs`
  - `rune-ui/src/status/stream_rail.rs`
  - `rune-ui/src/status/stream_header_pills.rs`
  - `rune-ui/src/status/stream_drawer.rs`
- **Seams**: `SessionTrayState`, `TrayPillItem`, `SubagentPill`, `HeldMessage`, `SessionStreamsState`, `StreamSummary`, `status::view_background_area`, `status::view_session_composer`, `status::view_stream_rail`, `status::view_stream_header_pills`, `status::view_stream_drawer`. Reuses `crate::composer::composer` (Surface 1) and `crate::composer_meta::{context_meter, cost_pill, model_menu, context_picker}`!
- **RPCs & Events**: `QueueReleaseHeld`, `QueueDiscardHeld`, `ArchiveFinishedSubagents`, `AdvisorOn`, `AdvisorStatus`, `ContactAnswer`, `SendInput`, `Cancel`, `LoadSession` (for inspecting a sub-stream transcript read-only), `StreamStart` / `StreamDone` / `SiblingNote` events.
- **Every state to render**:
  - `BackgroundArea`: compact horizontal tic-tac pill bar above the composer (`TrayItems` fitted to width with `+N` overflow button + `DocsTray` + `LinksTray` + `SubagentStrip`), expanding smoothly (`320 ms` Folded Horizon tween) into the multi-card `BackgroundCard` drawer (Jobs, Terminals, Subagents, Todos, Artifacts, Docs, Links) with drag-to-split on every pill (`panes::begin_drag`).
  - `HeldStrip`: held-message queue above composer showing each held draft preview, live countdown deadline, "Release now" (`QueueReleaseHeld`), and "Discard" (`QueueDiscardHeld`).
  - `ContactAllowStrip`: inline one-click Allow/Deny contact request banner above composer.
  - Composer small pills: `AdvisorPill` (active dot + model popover), `WebPill` (search toggle + provider popover), `DoubleChip` (double-check toggle), `ToolEnvChips` (attached env pills + env menu), `Pulse` indicator, `StopHoldMenu` (Stop vs Hold-and-queue split button).
  - `SessionComposer`: wraps Surface 1 `crate::composer::composer` in session mode (`wide` width toggle button, queued sends strip, live `ContextMeter` + `CostPill`).
  - `StreamHeaderPills`: compact pill strip in the session Header showing active/completed parallel streams with status dot & unread badge; click toggles `StreamDrawer`.
  - `StreamRail`: vertical slim rail along the right side of the transcript placing stream marker nodes aligned to `row_y_offsets` with connector hairlines and hover tooltips.
  - `StreamDrawer`: docked (beside transcript when wide) or overlay (when narrow) read-only transcript viewer for the selected parallel stream, with Dock/Undock toggle, "Open in split pane" button (`panes::open_chat`), and Close button.
- **Tricky parts**:
  - Do NOT duplicate Surface 1's `Composer` text input or `ModelMenu` — compose `crate::composer` and `crate::composer_meta` directly, passing session-mode flags and mounting Surface 3 strips cleanly around it.
  - All tray pills MUST support click-to-open-tile AND drag-to-split via `panes::begin_drag`.
  - Keep `StreamDrawer` strictly read-only (`read_only: true` passed to `session::transcript::view`) and ensure docked mode never shrinks the main transcript below `320 pt` without automatically switching to overlay mode.

---

## LANE: s3-scenes

- **React files**: Reference screenshots / states across all Surface 3 lanes.
- **Owned files**:
  - `rune-ui/src/panes/scenes.rs`
  - `rune-ui/src/session/scenes.rs`
  - `rune-ui/src/status/scenes.rs`
- **Seams**: All 18 scene functions already registered in `rune-ui/src/scenes.rs`:
  - Panes (4): `scene_panes_split_2x2`, `scene_panes_split_2x2_dark`, `scene_panes_drag_overlay`, `scene_panes_empty`.
  - Session (9): `scene_session_kitchen_sink`, `scene_session_kitchen_sink_dark`, `scene_session_tools_family`, `scene_session_approvals_asks`, `scene_session_surface_core`, `scene_session_surface_diagrams`, `scene_session_artifacts_media`, `scene_session_cells_peers`, `scene_session_header_panels`.
  - Status (5): `scene_status_bar_full`, `scene_status_bar_menus`, `scene_status_tray_expanded`, `scene_status_stream_drawer`, `scene_status_bar_dark`.
- **RPCs & Events**: ZERO network I/O — every scene populates rich, deterministic in-memory `State` directly (and sets `s.status.bar_hidden = false`).
- **Every state to render**:
  - Every card kind, tool family, approval/ask/secret/form/todo state, `json-render` component, diagram kind, mermaid/typst/model3d/media/cell card, banner, sheet, 2×2 split + tab group + placeholder tile, drag overlay, empty workspace, full status bar + open menus, expanded Folded Horizon tray, and docked stream drawer, in both light and dark polarity.
- **Tricky parts**:
  - Every single scene MUST render cleanly at `1200×800` (and narrow widths where relevant) with **0 overflows** under `rune-ui/tools/overflow.py` and deterministic timestamps/counters so goldens never flake.
