# Lane `s3-scenes` Notes

## Owned Files Written
- `rune-ui/src/panes/scenes.rs` — 4 Part A scenes (`scene_panes_split_2x2`, `scene_panes_split_2x2_dark`, `scene_panes_drag_overlay`, `scene_panes_empty`)
- `rune-ui/src/session/scenes.rs` — 9 Part B scenes (`scene_session_kitchen_sink`, `scene_session_kitchen_sink_dark`, `scene_session_tools_family`, `scene_session_approvals_asks`, `scene_session_surface_core`, `scene_session_surface_diagrams`, `scene_session_artifacts_media`, `scene_session_cells_peers`, `scene_session_header_panels`)
- `rune-ui/src/status/scenes.rs` — 5 Part C scenes (`scene_status_bar_full`, `scene_status_bar_menus`, `scene_status_tray_expanded`, `scene_status_stream_drawer`, `scene_status_bar_dark`)

## Crate Dependencies Needed
- **None.** All three files use only `std`, `serde_json`, `trellis` (in `panes/scenes.rs` only), and existing modules in `theuth-rune`.

## Decoupling & Invariants
- `rune-ui/src/session/scenes.rs` has **zero** imports of `trellis` (and zero imports of `crate::panes`).
- Every scene executes with **zero network I/O**, sets `s.status.bar_hidden = false`, settles animations (`ws.reduced_motion = true`, `ws.settled = true`, `horizon_anim = 1.0`, `spark_snap_age_s` fixed), and uses a deterministic timestamp anchor (`SCENE_NOW_MS = 1_760_544_000_000`, `2025-10-15T16:00:00Z`).
- All 18 function signatures match the existing registrations in `rune-ui/src/scenes.rs::SCENES` verbatim.

## Assumptions About Other Lanes

### Part A (`trellis-*`, `panes-adapter-core`, `panes-adapter-tiles`)
1. **`Workspace` hydration in `panes/scenes.rs`**:
   - Calls `crate::panes::pane_leaf::register_theuth_view_types(&mut s.panes.ws.options)`, `s.panes.ws.set_viewport(w, h)`, `s.panes.ws.set_document(doc, false)`, and `s.panes.ws.focus(...)`, and mirrors `s.panes.{leaves, first, focused, selected, tiles, spaces, closed_stack}` directly.
   - Assumes `Workspace::set_document(doc, false)` populates `ws.entries`, `ws.views`, `ws.last_rects`, and `ws.focused_panel`/`ws.focused_view` without requiring a tick/animation frame.
2. **Tile view IDs & `ViewRecord.params`**:
   - Tile leaves use `tile_leaf(&tile.id)` (`"tile:<kind>:<hex>"`) as the Trellis view ID, `TileKind::trellis_type()` (`"tile:<kind>"`) as `ViewRecord.view_type`, and `params` containing `{ "tileId", "kind", "hostSession" }` while `s.panes.tiles` is keyed by `TileRecord.id` (without the `"tile:"` prefix).
   - `FileTile`, `DiffTile`, `ArtifactTile`, and placeholder `Note` tile `props` follow the exact JSON shapes from `crates/desktop/ui/src/components/tiles/kinds/{file,diff,artifact,note}.tsx`.
3. **`app.rs` routing for `scene_panes_empty`**:
   - `app.rs` routes `Route::Session(_)` into `crate::panes::view` only when `!s.panes.leaves.is_empty() || s.panes.floating_dock.open`. `scene_panes_empty` leaves `s.panes.leaves` empty and `doc.root = None` while setting `s.panes.floating_dock.open = true` so `panes::view` renders `EmptyWorkspace` alongside `FloatingComposerDock`.
4. **Sidebar drag target coordinates (`scene_panes_drag_overlay`)**:
   - `SidebarDragTarget.rect` is seeded in workspace-relative coordinates (`Rect { x: 472.0, y: 0.0, w: 472.0, h: 778.0 }` for a `944×778` workspace next to the 256 px sidebar) and `pointer_x`/`pointer_y` in window coordinates (`980.0, 340.0`). If `panes-adapter-core` expects `SidebarDragTarget.rect` in window coordinates instead of workspace-relative coordinates, offset `rect.x` by `+256.0`.

### Part B (`session-*`)
1. **Direct `slice.rows` population**:
   - Every session scene populates both `slice.entries` and `slice.rows` directly (with `loaded = true`, `rows_version = 1`, `prefix_version = 1`) rather than calling `session::rows::build_rows`, so scenes deterministically exercise all 8 `Row` variants (`Entry`, `Run`, `Activity`, `Prompt`, `Batch`, `Group`, `Form`, `Gap`).
2. **Disclosure key format (`slice.expanded_keys`)**:
   - `scene_session_tools_family` inserts `run:<first_entry_id>`, `entry:<entry_id>`, and `call_id` (`call-tf-plain`) into `slice.expanded_keys`. If `session-tools` uses a different key convention (e.g., bare `entry.id` or `tool:<call_id>`), align either `expanded_keys` or key lookup during integration.
3. **Tool card receipt & `meta` conventions**:
   - Receipt-based cards (`FileViewCard`, `DiffViewCard`, `ViewOpenedCard`, `PtyViewCard`, `SharePublishCard`, `ReminderCard`, `WebArchiveCard`) include exact Tauri/React receipt strings in `output` (matching `FileViewCard.tsx`, `DiffViewCard.tsx`, `ViewOpenedCard.tsx`, `PtyViewCard.tsx`, `SharePublishCard.tsx`, `WebArchiveCard.tsx`) **plus** structured preview fields (`patch`, `content`, `tileId`, `preview`, `mode`, `url`) in `meta` so both string-parsing and metadata-reading implementations render rich content.
   - Media cards (`ImageMediaCard`, `ImageCompareCard`, `ImageGalleryLightbox`, `MediaPlayerCard`) use `name: "show"` with `kind` in `input`/`output` and `media_kind` in `meta`, plus pre-populated `LightboxState` in `s.session.media_lightboxes["am-gallery"]`. If `session-media` dispatches on a different tool name (e.g., `show_media` / `render_visual`) or image placeholder path, update the fixture entry `name`/`meta` accordingly.
   - `TodoCard` in `scene_session_approvals_asks` populates both `slice.todos` (all 5 statuses) and a `todo_write` `EntryKind::Tool` entry so both rendering paths are covered.
4. **Strict `json-render` catalog & `.scene3d` v1**:
   - All 60+ `json-render` specs in `scene_session_surface_core` and `scene_session_surface_diagrams` strictly follow `crates/desktop/ui/src/components/chat/surface/catalog.ts` (`z.strictObject`, only the 5 slot containers have `children`, exact enum literals for `dayState` vs `unitState`).
   - The `model3d` fence in `scene_session_artifacts_media` follows the `.scene3d` v1 schema (`v: 1`, `camera`, `axes`, `layers` with `points` and `lines`, `legend`).
5. **Single active sheet slot (`scene_session_header_panels`)**:
   - `SessionState::open_sheet` holds `Option<(String, OpenSheet)>` (one sheet open at a time). `scene_session_header_panels` opens `OpenSheet::ContextView` while hydrating full `SessionMemory` (with `ViewLine`s and `EndlessStats`) and `SessionCost` in `s.meta.sessions`, plus all 5 header banners and open `SearchSession`. `HeaderMenu`, `Memory`, and `Loadout` can be inspected interactively or by toggling `open_sheet`.

### Part C (`status-bar`, `status-tray`, `status-streams`)
1. **Single active popover slot (`scene_status_bar_menus`)**:
   - `StatusState::active_popover` holds `Option<StatusPopover>` (one popover open at a time). `scene_status_bar_menus` opens `StatusPopover::NoticeHistory` with 5 notices covering all 5 `NoticeKind` variants (`Progress`, `Done`, `Info`, `Warn`, `Error`), while also seeding 3 `WorkspaceSpaceRecord`s for `WorkspaceChip`.
2. **Docked `StreamDrawer` width budget (`scene_status_stream_drawer`)**:
   - Uses collapsed 56 px sidebar rail (`scene_sidebar_rail`) so the session pane has `1144 px >= STREAM_DRAWER_DOCK_PX (960 px)`, rendering `StreamDrawer` docked side-by-side with `"stream-01"`'s seeded `SessionSlice` and zero horizontal overflow at `1200×800`.
3. **Composer draft & queued steers (`scene_status_tray_expanded`, `scene_status_bar_full`)**:
   - Populates `s.composer.queued`, `s.composer.editor.replace_text(...)`, and `s.composer.drafts.by` so both `QueuedChip` in `StatusBar` and `QueuedChips` / draft editor in `SessionComposer` have deterministic content.

## Open Items for Integrator Verification
- Run headless renders for all 18 Surface 3 scenes at `1200×800` and execute `rune-ui/tools/overflow.py` to confirm 0 overflows once all 24 lanes merge.
- Verify `SidebarDragTarget.rect` coordinate frame (workspace-relative vs window-relative) against `panes-adapter-core`.
- Verify `expanded_keys` lookup convention against `session-tools`, and media tool dispatch names (`show` vs `show_media`) against `session-media`.
- Check `SceneSlice` scroll position on multi-card scenes (`tools_family`, `approvals_asks`, `surface_core`, `surface_diagrams`, `artifacts_media`, `cells_peers`) — currently `pinned_bottom: false, active_row: 0` so the top of each gallery is framed cleanly at `1200×800`.
