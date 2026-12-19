# Lane `panes-adapter-core` Notes

## Owned Files Written
- `rune-ui/src/panes/lib_tile_shell.rs`
- `rune-ui/src/panes/lib_tile_arrival.rs`
- `rune-ui/src/panes/lib_tiles.rs`
- `rune-ui/src/panes/lib_layout_agent.rs`
- `rune-ui/src/panes/lib_panes.rs`
- `rune-ui/src/panes/pane_leaf.rs`
- `rune-ui/src/panes/panes.rs`
- `rune-ui/src/panes/tests.rs`

## Crate Dependencies Needed
- **None.** All 8 files use only crates already present in `rune-ui/Cargo.toml` (`rune`, `trellis`, `serde`, `serde_json`).

## Assumptions About Other Lanes & Frozen Seams
1. **`trellis` crate (`trellis-*` lanes)**:
   - Assumes `trellis::Workspace::new`, `Workspace::open`, `Workspace::close`, `Workspace::focus`, `Workspace::select`, `Workspace::dock`, `Workspace::set_title`, `Workspace::set_params`, `Workspace::get_document`, `Workspace::set_document`, `Workspace::drain_events`, `Workspace::handle_key`, `Workspace::poll`, `Workspace::view_info`, `Workspace::set_viewport`, and `Workspace::first_panel_start_inset` behave per the frozen `crates/trellis/src/workspace.rs` contract.
   - Assumes `trellis::workspace_view(s, cx, access, renderer)` drives `ViewRenderer<State>::render_view`, `render_tab_icon`, `customize_panel_menu`, and `render_empty`, and honors `Workspace::first_panel_start_inset` for top-left macOS traffic-light padding.
   - Assumes `trellis::document::{detach_view, update_panel, insert_panel, close_view, uid}` and `trellis::persist::prepare_document` preserve document invariants (`schema = 1`, `MissingTypePolicy::Drop`).
   - Assumes `trellis::layout_rects(doc.root.as_ref(), None)` returns docked panel entries in viewport space so `first_panel_id_of_doc` strictly identifies the top-leftmost panel (`(y, x)` tie-break).
2. **`panes-adapter-tiles` lane**:
   - `pane_leaf::render_pane_leaf` dispatches `web:<id>` to `crate::panes::web_frame::view(s, cx, wid, is_first)` and `tile:<id>` to `crate::panes::tiles::registry::view_tile_leaf(s, cx, &tile_id, is_first, ctx.visible)`.
   - `panes::view` and `panes::view_empty_workspace` overlay `crate::panes::floating::floating_composer_dock::view(s, cx)`.
   - Panel menu "Pop out" dispatches `PopoutTarget::{Session, Tile, Web}` to `crate::panes::lib_popout::open_popout(s, target, tx)` (gated on `lib_popout::can_popout()`).
3. **`session-*` lanes (one-way decoupling)**:
   - `pane_leaf::render_pane_leaf` calls `crate::session::view_live_session(s, cx, session_id, pane_leaf, is_first, false)` passing strictly plain data (`&str`, `bool`). Zero `trellis` types cross into `crate::session`.
   - `lib_panes` calls `crate::session::ensure_loaded(s, session_id)` and `crate::composer_meta::fetch_for_session(s, session_id)` when focusing/opening a chat leaf.
4. **`new_chat`, `sidebar`, `theme_kit`, `rpc`, `wire` (Surfaces 1 & 2)**:
   - `pane_leaf` dispatches `draft:<id>` to `crate::new_chat::new_chat_pane(s, cx)`.
   - `lib_tile_shell` reads `s.sidebar.shell.open`, `s.sidebar.shell.rail_enabled`, `s.panes.is_mobile`, and `s.new_chat.is_popout` for macOS traffic-light `corner_tab_inset` (`80.0` hidden/mobile, `24.0` collapsed rail, `0.0` expanded/popout/non-macOS) and `needs_sidebar_toggle`.
   - `lib_tile_shell::end_shell` fires `crate::wire::methods::ShellClose` via `s.rpc.fire::<ShellClose>((id, None))`.
   - `lib_layout_agent::on_event` handles `wire::Event::ArtifactLayoutCommandRequested` and `ArtifactLayoutCommandResolved` and replies via `s.rpc.fire::<AnswerLayoutCommand>((call_id, answer, Some(session)))`.
   - `panes::sync_theme_tokens` keeps `s.panes.ws.options.tokens` synchronized with `crate::theme_kit::trellis_tokens(tok_for(dark), dark)` when dark/light mode flips.

## Key Design Decisions
1. **Frame focus invariant (`focused` is NEVER a frame)**:
   - `mirror_from_workspace`, `focus_leaf`, `select_leaf`, `place_view`, `group_view`, `open_chat`, `close_leaves`, and `apply_layout_op` enforce that `s.panes.focused` only ever points to a chat or draft leaf; frames (`tile:*`, `web:*`) are `selected`-only.
2. **Same-kind MRU tile grouping & tile kind aliases**:
   - `group_view` tracks per-kind most-recently-used panels via a module-level `Mutex<RuntimeBookkeeping>` atomic clock updated on open, pick, dock, and reuse.
   - `register_theuth_view_types` registers `"chat"`, `"draft"`, `"web"`, all 24 canonical `"tile:<kind>"` camelCase view types, plus 4 React kebab-case aliases (`"tile:tasks-graph"`, `"tile:new-task"`, `"tile:job-terminal"`, `"tile:job-log"`) so layouts persisted from either Rust or JS round-trip without dropping views.
3. **Closed-tile undo stack (`CLOSED_MAX = 10`, `Cmd+Shift+T`)**:
   - Both `close_leaves` (when `remember && !by_layout && !gone_for_good`) and `replace_view_in_place` push replaced/closed tiles onto `s.panes.closed_stack` with original `panel_id` and tab `index`; `reopen_closed` restores into that panel at the saved index when still docked, or splits right of owner/focused/first pane otherwise.
4. **Per-Space layout persistence**:
   - `hydrate_workspaces` / `save_active_workspace_layout` / `switch_space` persist `theuth.workspaceLayouts.v2`, `theuth.workspaces`, and `theuth.panes` via `s.panes.ws.storage` (`FileStorage` on desktop when `!rune::is_headless()`, or any pre-attached `StorageBackend` such as `MemoryStorage` in tests).
   - Corrupt `theuth.panes` JSON or invalid `schema != 1` is safely rejected by `parse_stored_document`/`prepare_stored` without clobbering `theuth.workspaces`.
5. **Test isolation**:
   - `tests.rs` serializes tests touching module-level bookkeeping statics via `TEST_LOCK`, attaches an in-memory `SharedMemoryStorage` before `configure_workspace` so tests never touch disk, and uses `rune::Runtime::new` + `Runtime::update` to drive `&mut Tx` paths deterministically.

## Minor Gaps / Open Items for Integrator
- `EmptyWorkspace` (`panes.rs`) renders the standard Space heading, subtitle, `+ New chat` (or `+ New chat in <project>`), and `Switch space` CTAs; the full interactive `ProjectMultiSelect` widget for 0-project custom spaces (`Panes.test.ts` lines 300-305) is deferred to the spaces/settings lane and currently shows the explanatory subtitle + `Switch space` CTA.
- Cross-space Peek (`usePeek` / `openViewFromCard` from whiteboard view cards in `layout-agent.test.ts` lines 355-366, 478-593) depends on the Space Peek overlay store not yet ported in Rune; `apply_wire_layout_op` currently enforces active-Space boundaries and fails out-of-Space mutations with `not_in_active_space`.
- Interaction trace telemetry (`window.__theuthTrace` in `PanesTabClose.test.ts` lines 82-99) is JS/DOM-specific and not ported; the core inactive-tab close regression is pinned directly in `panes_tab_close_clicking_inactive_tab_close_closes_without_reordering_or_stranding_focus`.
- Integrator should run `cargo check` and `cargo test --lib panes::tests` once all lanes land to verify end-to-end compilation and test pass.
