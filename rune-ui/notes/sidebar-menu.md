# `sidebar-menu` Lane Notes

Owned files:
- `rune-ui/src/sidebar/session_menu.rs`
- `rune-ui/src/sidebar/open_in_cli.rs`

React sources ported:
- `crates/desktop/ui/src/components/sidebar/SessionItem.tsx` (`SessionMenu`, `ProjectItems`, `SpaceItems`, `Delete chat?` `AlertDialog`, and `useSessionActions`)
- `crates/desktop/ui/src/components/sidebar/OpenInCli.ts` (plus `formatTerminalError` from `CreateTerminal.tsx` and `freshShellId` from `store/terminals.ts`)

---

## Frozen Contract Verification

All frozen `pub` structs, fields, and functions in `rune-ui/CONTRACT.md` (`# sidebar-menu`) are implemented verbatim without changing any signatures:
- `session_menu.rs`: `SessionMenuTarget`, `MenuState`, `open_session_menu`, `close_session_menu`, `session_menu_portal`, `delete_session_dialog`, `toggle_pin_session`, `toggle_archive_session`, `delete_session_now`, `move_session_to_project`, `archive_finished_subagents`, `take_session`.
- `open_in_cli.rs`: `can_open_in_cli`, `cli_command`, `open_in_cli` (plus `SHELL_READY_MS`, `TILE_READY_MS`).

---

## Assumptions About Other Lanes

1. **`sidebar-shell` (`app_sidebar.rs`)**:
   - Mounts both `session_menu::session_menu_portal(s, cx)` and `session_menu::delete_session_dialog(s, cx)` once at sidebar root, outside `El::virtual_rows`.
2. **`sidebar-item` (`session_item.rs`) & `sidebar-rail` (`rail_popover.rs`)**:
   - Opens the shared menu by calling `session_menu::open_session_menu(s, SessionMenuTarget { session_id, anchor_key, pointer_rect })` — passing `pointer_rect = Some([x, y, 1.0, 1.0])` on right-click (`on_secondary_press`) and `pointer_rect = None` on `⋯` button click.
   - `session_item::start_rename(s, &sid, &title_now, tx)` initializes `s.sidebar.item.editing_id` / `edit_title` and focuses the inline rename input.
3. **`sidebar-store` (`store.rs`, `session_tree.rs`)**:
   - `store::rebuild_rows(s)` recomputes `s.sidebar.store.rows` and bumps `s.sidebar.store.rows_version` immediately after optimistic mutations (`toggle_pin_session`, `toggle_archive_session`, `delete_session_now`, `move_session_to_project`, `archive_finished_subagents`, `take_session`).
   - `store::refresh_sessions(s)` refetches `list_sessions` to reconcile server state (both on error rollback and post-mutation consistency).
   - `session_tree::finished_subagent_count(root_id, sessions, activities, pending)` returns the count of non-archived, non-pinned, non-live subagent descendants eligible for `Archive finished subagents (N)`.
4. **`sidebar-list` (`session_list.rs`)**:
   - `Select` / `Deselect` toggles membership in `s.sidebar.list.selected_ids` and updates `s.sidebar.list.anchor_id`.
   - `delete_session_now` removes deleted IDs (and any subagent descendants) from `s.sidebar.list.selected_ids` and clears `anchor_id` if deleted.
5. **`sidebar-tree` (`agent_tree.rs`)**:
   - `delete_session_now` removes deleted IDs from `expanded_roots`, `show_all_roots`, `agents_by_root`, `costs_by_root`, and `loading_roots`.
   - `archive_finished_subagents` prunes archived child IDs from `s.sidebar.tree.agents_by_root[root_id]` when the RPC succeeds.
6. **`sidebar-library` (`library_popover.rs`)**:
   - `open_in_cli` records newly spawned shells into `s.sidebar.library.user_terminals` (`UserTerminalItem { shell, engine, name, created_ms }`, deduplicated by `(engine, shell)`), matching `store/terminals.ts` `recordUserTerminal`.
7. **Surface 1 (`new_chat/pickers`)**:
   - `Move to project` → `New project…` calls `s.pickers.open_new_project_dialog()`.
   - **Integration caveat**: Surface 1 mounts `project_create_dialog` inside `NewChatPane`. When the user is on `Route::Session(_)`, `NewChatPane` is not mounted, so clicking `New project…` from the sidebar context menu while viewing a chat will set `s.pickers.new_project_open = true` without a visible dialog until `project_create_dialog` is hoisted to app/sidebar root.
8. **`session_menu_portal` purity (`&State`)**:
   - `session_menu_portal(s: &State, cx: &mut Cx<State>) -> El` receives `&State` (not `&mut State`), so if `open_target` references a session that disappeared from `s.sidebar.store.sessions`, it renders an empty zero-size host (`el().key("sidebar/session-menu/host").size(0.0, 0.0)`) rather than mutating `s` during `view`. `delete_session_now` and `close_session_menu` clear `open_target` eagerly on mutation.

---

## Substitutions & Parity Decisions

1. **Missing icons in `rune-ui/src/icons.rs`** (skeleton-owned, not editable by this lane):
   - `icons::folder_input` is not generated in `icons.rs` → substituted `icons::folder(16.0, t.muted_foreground)` for `"Move to project"`.
   - `icons::archive_restore` is not generated in `icons.rs` → substituted `icons::rotate_ccw(16.0, t.muted_foreground)` for `"Unarchive"` (`icons::archive` is used for `"Archive"`).
   - Integrator can add `folder_input` and `archive_restore` to `icons.rs` and swap these two calls if exact Lucide glyphs are desired.
2. **Missing `crate::ui::alert_dialog` primitive**:
   - `rune-ui/src/ui/` provides `dialog.rs` (`dialog_with`, `dialog_title`, `dialog_description`, `dialog_footer`), not `alert_dialog.rs`.
   - `delete_session_dialog` uses `dialog_with` configured to match `components/ui/alert-dialog.tsx` exactly: `show_close_button(false)`, `close_on_outside_click(false)`, `max_width(512.0)` (`sm:max-w-lg`), `padding(24.0)` (`p-6`), `gap(16.0)` (`gap-4`), header `gap(6.0)` (`gap-1.5`), `Cancel` (`ButtonVariant::Outline`), and `Delete` (`ButtonVariant::Default` with `.default_button(true)`, matching `SessionItem.tsx:533` where `<AlertDialogAction>` uses the default variant rather than destructive).
3. **`SpaceItems` submenu parity**:
   - Exact port of `SpaceItems` in `SessionItem.tsx`: only shown when at least one active custom Space exists (`id != MAIN_ID && !archived`).
   - Single-project Space moves straight to that project (disabled `"already here"` if already in that project).
   - Multi-project Space opens a nested submenu (`space_nested_sub`) listing its projects with `project_icon` and disabled `"current"` hint on the current project, supporting click, `Right`/`Left` arrow, and `Escape`.
   - Empty Space renders as a disabled item with `"no projects"`.
4. **`Open in CLI` (`open_in_cli.rs`)**:
   - `can_open_in_cli(s)` checks `matches!(s.conn, ConnState::Open)` because `rune-ui` is desktop-only and currently has only `LocalTransport` (no remote engine switcher active yet). When multi-engine remote switching lands, extend this predicate to also require active engine == `LOCAL`.
   - `cli_command(session_id)` validates `^[A-Za-z0-9_-]+$` via `is_safe_session_id` and returns `Some("t")` / `Some("t --resume <id>")` or `None` on invalid IDs. Helper `cli_command_with_bin` preserves the POSIX single-quote escaping from `OpenInCli.ts` for when bundled CLI binary resolution is wired.
   - `open_in_cli` spawns `methods::EngineShell` with `(None, Some(fresh_shell_id()), None, None)`, records the shell in `s.sidebar.library.user_terminals`, sends `<command>\r` via `methods::ShellInput`, and writes a status notice to `s.new_chat.status_notice` (since the Terminal pane / tile workspace is not yet ported).

---

## Crate Dependencies

None added. Both files compile using only existing workspace dependencies (`rune`, `std`, and existing `crate::*` modules).

---

## Open Items / Not Yet Ported (Dependent on Later Surfaces)

- **`Open in split` / `Open in new window`**: Menu items are present in exact order and show `TODO:` status notices until tile split layout and multi-window support are ported.
- **`Open meeting` & `Attach to chat…` (`ChatPicker`)**: Omitted because meeting transcripts (`useSessionMeeting`) and the document/chat attachment picker (`ChatPicker`) belong to a later surface.
- **Remote owner `routed()` forwarding**: `SessionItem.tsx` routes mutations via `routed(s, ...)` when `!s.here` on a mesh peer; once `engine_call` routing is wired for sidebar mutations, wrap `PinSession`, `ArchiveSession`, `DeleteSession`, and `SetSessionProject` if remote-owned forwarding is required.
- **Bundled `cli_path` Tauri invoke & `subscribe_shell` first-output wait (`SHELL_READY_MS`)**: `open_in_cli` currently runs `t` on `PATH` and sends `ShellInput` immediately after `EngineShell` resolves without waiting on `subscribe_shell` first output or mounting a terminal tile (`TILE_READY_MS`).
- **Hoisting `project_create_dialog`**: Mount `project_create_dialog` at app/sidebar root so `"Move to project" -> "New project…"` works from `Route::Session(_)` as well as `Route::NewChat`.
