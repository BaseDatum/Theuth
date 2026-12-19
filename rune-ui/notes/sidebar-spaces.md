# Lane Notes: `sidebar-spaces`

## Owned files
- `rune-ui/src/sidebar/workspaces.rs`
- `rune-ui/src/sidebar/workspace_switcher.rs`

## Crate dependencies
- None beyond existing `rune-ui/Cargo.toml` dependencies (`rune`, standard library).

## Design decisions & parity notes

### 1. Canonical Main Space ID (`"main"` / `"Main"`) vs lane brief prose (`"all"` / `"All"`)
- Both the React source (`lib/lens.ts`, `Workspaces.tsx`, `WorkspaceSwitcher.tsx`) and Surface 1 (`rune-ui/src/new_chat/pickers/defaults.rs`: `MAIN_ID = "main"`, `Lens::main_lens()`, `PickersState::default().active_lens_id = "main"`) as well as the frozen docstring in `workspaces.rs` use `"main"` / `"Main"`.
- `workspaces.rs` uses `MAIN_ID` (`"main"`) and `Lens::main_lens()` (`"Main"`) as the canonical default for exact parity with Surface 1 and the React desktop app.
- For defensive compatibility with any caller passing `"all"` or `""`, `canonical_space_id` resolves `"all"` (when no custom space has id `"all"`) and `""` to `MAIN_ID`.

### 2. Single source of truth & `pickers::refresh_workspaces` race
- All space state reads and mutates `s.pickers.lenses`, `s.pickers.active_lens_id`, and `s.pickers.last_project_by_lens` directly — no duplicate lenses vector is stored on `SpacesState`.
- Note for integrator: `crate::new_chat::pickers::mod.rs` calls `WorkspacesList((Some(false),))` (omitting archived spaces) in `pickers::start` and `pickers::on_event`, whereas `sidebar::workspaces::start` and `sidebar::workspaces::on_event` run immediately after `pickers` and call `WorkspacesList((Some(true),))` (including archived spaces).
- Because both RPCs run asynchronously over the socket, if `pickers::refresh_workspaces` ever resolves *after* `workspaces::refresh_workspaces`, archived spaces would temporarily vanish from `s.pickers.lenses` until the next event. A tiny follow-up in Surface 1's `pickers/mod.rs` (changing `WorkspacesList((Some(false),))` -> `WorkspacesList((Some(true),))`, or delegating workspace list refresh solely to `sidebar::workspaces`) would eliminate that race permanently.

### 3. Trellis pane count substitution & Space Environments omission
- React's `Workspaces.tsx` and `WorkspaceSwitcher.tsx` show per-space Trellis pane counts (`workspacePaneCount`). Split panes / Trellis layouts are out of scope for Surface 2; both the Spaces popover and `WorkspaceSwitcherDialog` display the Space's active project count / project summary (`"All projects (N)"`, `"Empty"`, or up to 3 project names `"+K"`) instead.
- `SpaceEnvironmentsSection` (`GetWorkspaceEnvironments` / `SetWorkspaceEnvironments` inside `SpaceEditorDialog.tsx`) is not ported in this lane; environment attachment per space can be added cleanly as an extra section in `editor_modal` once the environments lane lands.

### 4. Device-local persistence
- In the Tauri app, `active_lens_id` and `last_project_by_lens` are persisted to `localStorage` and hydrated on startup. In Rune (Surface 2), they live in `s.pickers` for the lifetime of the process and are mirrored to the daemon via `methods::WorkspaceFocus`.

## Cross-lane assumptions
- **`sidebar-shell` (`app_sidebar.rs` / `rail.rs`)**:
  - Mounts `workspaces::workspace_row(s, cx)` inside the expanded sidebar nav area (`s.sidebar.shell.open == true`).
  - Mounts `workspaces::workspace_rail(s, cx)` inside the 56 pt collapsed icon rail (`s.sidebar.shell.open == false`).
  - Always mounts `workspace_switcher::workspace_switcher_dialog(s, cx)` and `workspace_switcher::space_editor_dialog(s, cx)` in the sidebar tree (they return zero-size hosts when closed and portal overlays to `OVERLAY_MODALS` / `OVERLAY_POPOVERS` when open, including the floating `SpaceArchivedBanner`).
  - Calls `workspaces::switch_space_by_index(s, idx, tx)` for `⌘1`..=`⌘9` (`idx = 0..9`) and toggles `s.sidebar.spaces.switcher_open` (or resets search & opens via `switcher_open = true`) on `⌘\`` in `app_sidebar::on_key`.
- **`sidebar-store` (`store.rs`)**:
  - `store::rebuild_rows(s)` reads `workspaces::active_lens(s)` (or `s.pickers.lenses` + `s.pickers.active_lens_id`) to filter visible session rows and compute `running_elsewhere`.
- **`sidebar-list` (`session_list.rs`)**:
  - `session_list::restore_scroll_for_space(s, space_id, tx)` restores the remembered scroll offset for `space_id` via `Tx::scroll_to_y`.

## Extra `pub(crate)` fields on `SpacesState`
- All 12 frozen `pub` fields on `SpacesState` are untouched.
- Added `pub(crate)` fields (`sync_epoch`, `switcher_query`, `switcher_highlight`, `renaming_id`, `rename_edit`, `context_menu`, `editor_project_filter`, `archive_confirm_id`, `archive_sole_checked`, `delete_confirm_id`, `lifecycle_busy`, `lifecycle_error`, `remote_notice`), all deriving `Default`.
