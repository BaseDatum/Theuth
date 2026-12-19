# Lane notes: `sidebar-rail`

Owned files:
- `rune-ui/src/sidebar/rail.rs`
- `rune-ui/src/sidebar/rail_popover.rs`
- `rune-ui/notes/sidebar-rail.md`

React source ported:
- `crates/desktop/ui/src/components/sidebar/Rail.tsx` (with cross-space/desk helpers aligned to `lib/desks.ts`, `lib/lens.ts`, `lib/cross-space.ts`, and `Desks.tsx`).

---

## Assumptions about other lanes & seams

1. **Tree helper module path (`session_tree` vs `store`)**
   - The lane brief mentioned `crate::sidebar::store::{active_roots, is_session_running, open_target, subtrees}`, whereas `CONTRACT.md` and the frozen skeletons place those helpers in `crate::sidebar::session_tree`.
   - Both `rail.rs` and `rail_popover.rs` call `crate::sidebar::session_tree::{active_roots, build_rows, is_root_chat, is_session_running, open_target, root_of, row_machine_name, subtrees}`.

2. **Separate mounting of `rail_sections`, `rail_desks`, and `rail_popover_portal` (`sidebar-shell`)**
   - `rail_sections` renders only the 5 session/project sections (`Active`, `Pinned`, per-project icons + `+N` overflow/collapse toggle, `Ungrouped`, and `RunningElsewhere`).
   - `rail_desks` is returned separately (`Option<El>`, `None` when no active roster agents exist) with its own leading `32 × 1` `t.sidebar_border` divider + `36 × 36` monogram buttons.
   - Verified against `app_sidebar.rs` (`collapsed_rail`), which mounts `rail::rail_sections`, `rail::rail_desks`, and `rail_popover::rail_popover_portal` separately.

3. **`project_menu_portal` in collapsed rail (`sidebar-shell` / `sidebar-list`)**
   - Inside a named project's `RailPopover`, the header `⋯` ("Project options") button pins the popover open and sets `s.sidebar.list.project_menu_target = Some(ProjectMenuTarget { name, anchor_key })` (`anchor_key = "sidebar/rail/pop-header/proj-menu/{proj}"`).
   - Note for the integrator / `sidebar-shell`: `app_sidebar::expanded_sidebar` mounts `crate::sidebar::project_header::project_menu_portal(s, cx)` (line 627), whereas `app_sidebar::collapsed_rail` currently mounts `session_menu_portal`, `delete_session_dialog`, and `project_style_dialog` but does **not** yet mount `project_menu_portal`. Adding `.child(crate::sidebar::project_header::project_menu_portal(s, cx))` to `collapsed_rail` will activate the header `⋯` project options menu from the rail popover.

4. **Shared `SessionMenu` integration (`sidebar-menu`)**
   - `PopChat` wires both right-click (`on_secondary_press` with `pointer_rect: Some([p.x, p.y, 1.0, 1.0])`) and the hover-revealed `⋯` button (`pointer_rect: None`, anchored to `sidebar/rail/pop-menu/{prefix}/{id}`) to `session_menu::open_session_menu`.
   - `rail::poll` checks `s.sidebar.menu.open_target`, `s.sidebar.menu.delete_confirm_id`, `s.sidebar.list.project_menu_target`, and `s.sidebar.item.editing_id`, pinning the open rail popover so moving the pointer into a nested dropdown menu or confirmation dialog never triggers the 150 ms close grace timer.

5. **`build_rows` section header parsing (`sidebar-store`)**
   - `collect_rail_sections` calls `session_tree::build_rows` with empty `collapsed_projects`, `archived_open = false`, and empty `expanded_trees` (matching `railSections` in `Rail.tsx`).
   - It recognizes `"Active"` (`hdr:active`) and `"Pinned"` (`hdr:pinned`) headers, folds day headers (`"Today"`, `"Yesterday"`, `"Previous 7 days"`, `"Older"`) into the current section (or creates an ungrouped `"Chats"` section when no project headers exist), and stops at `Row::ArchivedToggle`.

6. **Clock synchronization (`sidebar-store` + `sidebar::poll`)**
   - `rail.rs` prefers `s.sidebar.store.now_ms` when non-zero (supporting deterministic headless scenes like `SCENE_NOW_MS` in `scenes.rs` and live updates via `store::poll`) and falls back to `crate::composer_meta::money::now_ms()` if `now_ms == 0`.
   - `rail::poll(s, now_ms)` returns `true` strictly when `s.sidebar.rail.open_popover` actually changes (auto-closing when `s.sidebar.shell.open` becomes `true`, promoting `hover_candidate` after `HOVER_DWELL_MS = 120`, or closing an unpinned hover-opened popover after `CLOSE_DELAY_MS = 150`).

7. **New chat in project from `PopHeader` (`pickers` / Surface 1)**
   - Pressing `+` in a project or ungrouped popover header calls `s.pickers.reset_draft(proj.clone())` (and sets `s.pickers.project_override = Some(None)` when `proj.is_none()` to select "No project" explicitly), closes the popover, and calls `crate::app::navigate(s, Route::NewChat, tx)`.

8. **Show all `N →` footer action (`sidebar-list` / `sidebar-store` / `sidebar-spaces`)**
   - For project/ungrouped popovers, clicking `"Show all N →"` removes the project key (`""` for ungrouped) from `s.sidebar.list.collapsed_projects`, calls `crate::sidebar::store::rebuild_rows(s)`, closes the popover, and expands the sidebar via `crate::sidebar::set_open(s, true)`.
   - For `RunningElsewhere`, clicking `"Show all N →"` closes the popover, switches to `MAIN_ID` via `workspaces::switch_space(s, MAIN_ID, tx)`, and expands the sidebar.

9. **Subagent data (`sidebar-tree` + `sidebar-store`)**
   - `running_subagents_for` merges live `AgentInfo` rows from `s.sidebar.tree.agents_by_root` (when loaded) with running descendant sessions from `session_tree::subtrees(&s.sidebar.store.sessions)`, deduplicated by session id, so subagent disclosure pills work even before `agent_tree::fetch_tree` has populated a root.

---

## Design decisions & parity notes

- **Ungrouped icon**: `icons::inbox` is not present in `rune-ui/src/icons.rs`. Matching `Rail.tsx`, ungrouped renders `icons::messages_square` when there are no named projects and `icons::folder` when named projects exist.
- **Popovers cap & project overflow cap**:
  - `POPOVER_CAP = 8` (exact match to `POPOVER_CAP = 8` in `Rail.tsx:41`).
  - `PROJECT_RAIL_CAP = 8`: when more than 8 project icons exist in the active space and `!s.sidebar.rail.show_all_projects`, the rail renders a `+N` (`36 × 36`, `radius(10.0)`) overflow button that sets `show_all_projects = true`, plus a `chevron_up` button to collapse back when expanded.
- **Hover-dwell & click-pinning**:
  - `HOVER_DWELL_MS = 120` ms hover dwell to open, `CLOSE_DELAY_MS = 150` ms leave grace so the pointer can cross from the 56 pt rail icon into the right-anchored popover (`Side::Right`, `Align::Start`, `10.0` gap).
  - Non-modal scrim uses `.hover_passes_below()`, `.press_focuses_below()`, and `.wheel_dismiss_below(true)` so hovering across adjacent rail icons switches the hover candidate cleanly without requiring an intermediate click.
  - Clicking a hover-opened trigger pins the popover open; clicking an already-pinned trigger toggles it closed; pressing `Key::Right` opens and pins it; pressing `Escape` dismisses via `EscapeBand::POPOVER` and returns focus to the trigger key.
- **`RailTip`**: implemented via Rune's built-in `.help(label).help_side(Side::Right)` and suppressed whenever `s.sidebar.rail.open_popover.is_some()` so tooltips never overlap an open popover.
- **Relative timestamps**: Pure-Rust RFC 3339 parser (`parse_rfc3339_ms` + Howard Hinnant `days_from_civil`) formatted as `3s` / `12m` / `2h` / `5d` (`format_short_ago`), requiring **no new crate dependencies**.
- **Desktop-only parity exclusions**:
  - Touch-only `pointer-coarse` 44 px enlargement and `useDragToPane` drag-to-split-pane handlers from `Rail.tsx` are omitted because Surface 2 is desktop-only and Rune split-pane DnD is out of scope for Surface 2.
  - `onRename` inline editing is not rendered inside the compact `PopChat` row (handled in expanded sidebar `session_item`); renaming from the popover's `SessionMenu` is delegated to `session_menu` / `session_item`.

---

## Crate dependencies needed

None. Uses only crates already present in `rune-ui/Cargo.toml` (`rune`, `std`).
