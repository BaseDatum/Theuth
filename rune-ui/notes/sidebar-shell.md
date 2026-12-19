# `sidebar-shell` Lane Notes

## Owned Files Implemented
- `rune-ui/src/sidebar/app_sidebar.rs`
- `rune-ui/src/sidebar/chrome.rs`
- `rune-ui/src/sidebar/engine_switcher.rs`
- `rune-ui/src/sidebar/attention_badge.rs`
- `rune-ui/src/sidebar/scenes.rs`

## Seam & Module Path Corrections vs Brief Shorthand
The frozen skeletons in `rune-ui/src/sidebar/` place three portal functions in dedicated submodules rather than the parent modules abbreviated in the lane prompt. All calls in `app_sidebar.rs` match the exact frozen skeleton paths:
- `crate::sidebar::workspace_switcher::workspace_switcher_dialog(s, cx)`
- `crate::sidebar::workspace_switcher::space_editor_dialog(s, cx)`
- `crate::sidebar::rail_popover::rail_popover_portal(s, cx)`

## Verified Rune API Choices (vs Prose Shorthand)
- **Drag phases**: `rune::Phase` has `Phase::Down`, `Phase::Move`, `Phase::Up` (not `Start`/`End`/`Cancel`). `resize_handle` records `drag.data = st.sidebar.shell.width` on `Phase::Down`, clamps `(drag.data + drag.dx)` to `SIDEBAR_WIDTH_MIN..=SIDEBAR_WIDTH_MAX` on `Phase::Move`, and clears `dragging` on `Phase::Up`.
- **Single-edge borders**: Used `El::border_sides([top, right, bottom, left], color)` (right border `[0.0, 1.0, 0.0, 0.0]`, footer top border `[1.0, 0.0, 0.0, 0.0]`).
- **Scrolling**: Used `El::scroll(ScrollSpec::default())` on the collapsed rail nav column (`El::scroll_y` / `ScrollSpec::vertical()` do not exist).
- **Opacity / hover reveal**: Used `El::group_opacity(0.0, 1.0)` on hover-revealed children inside `.hover_group()` containers (`SidebarRowActions`, `SidebarPopoutButton`, `NewChatOnMenu`, `ResizeHandle` hairline) and `El::dim(0.5)` on disabled menu items (`El::opacity` does not exist).
- **Cursor**: Used `Cursor::ResizeColumn` on `ResizeHandle` and `Cursor::Pointer` on interactive controls.
- **Vibrancy / liquid glass**: `chrome::is_glass(cx)` matches `crate::app::view` (`!rune::is_headless() && !cx.system_reduced_transparency()` + macOS or `WindowBackdrop::Blur`). In glass mode: `t.lg_base.alpha(t.lg_alpha_sidebar)` fill, `t.lg_hairline` borders, `8.0` nav row radius, `t.lg_pill` hover/active fill. In headless / reduced transparency / opaque mode: `t.sidebar` fill, `t.sidebar_border` borders, `10.0` nav row radius, `t.sidebar_accent` hover/active fill.
- **No extra crate dependencies** needed beyond existing `Cargo.toml`.

## Cross-Lane Assumptions
1. **`session_list::session_list` (`sidebar-list`)**: Mounted inside `col().key("sidebar/sessions-wrap").w_full().grow(1.0).min_h(0.0)` so `El::virtual_rows` receives a bounded remaining viewport height and scrolls independently of the top nav and bottom footer.
2. **Duplicate portal safety**: `project_menu_portal`, `bulk_delete_dialog`, `session_menu_portal`, `delete_session_dialog`, `workspace_switcher_dialog`, `space_editor_dialog`, `rail_popover_portal`, and `crate::new_chat::pickers::project_style::project_style_dialog` are mounted once at the sidebar root (`app_sidebar::view`). Sibling lanes (`session_list`, `workspaces`, `rail`, `session_item`) should NOT re-mount those same dialogs/portals inside their inline views to avoid duplicate element keys.
   - Note: `session_list.rs`'s skeleton doc comment mentions "and shared `ProjectMenu` / `BulkDelete` portals", while the `sidebar-shell` brief requires mounting `project_menu_portal` and `bulk_delete_dialog` once at sidebar root. If `sidebar-list` also mounts them inside `session_list`, the integrator should keep only one mount (preferring root level in `app_sidebar.rs` so they also stay outside any overflow/scroll clipping).
3. **`project_style_dialog`**: Verified it is NOT currently mounted in `new_chat` (`new_chat_pane.rs` only mounts `project_create_dialog`), so mounting `project_style_dialog(s, cx)` once in `app_sidebar::view` handles both expanded and rail modes with zero key collision.
4. **Surface 1 full-window scenes**: When `!s.sidebar.shell.open && !s.sidebar.shell.rail_enabled` (set by `crate::scenes::seed_connected_new_chat`), `app_sidebar::view` returns a zero-width inert element (`sidebar/closed`) so Surface 1 scenes (`new-chat`, `new-chat-dark`, etc.) render full-window unchanged.
5. **`sidebar_nav_row` & `sidebar_row_actions`**: `sidebar_nav_row` calls `.hover_group()` directly so callers from other lanes (`workspaces`, `library_popover`, `pinned_decks`) get hover-group semantics automatically. In `app_sidebar.rs`, nav rows with `SidebarRowActions` (and Chat's `NewChatOnMenu`) are wrapped by `sidebar_nav_item` so the primary row button and secondary action buttons are siblings under a shared `.hover_group()`, preventing clicks on split/window/new-chat-on from triggering row navigation.
6. **`scenes.rs` (`sidebar-store` dependency)**: `seed_sidebar_fixtures` seeds `s.sidebar.store.now_ms = 1_760_544_000_000` (`2025-10-15T16:00:00Z`), `s.pickers.projects`, `s.pickers.project_styles`, `s.pickers.lenses`, `s.sidebar.store.{sessions, activities, pending, unread, attention}`, `s.sidebar.tree.{expanded_roots, agents_by_root, costs_by_root}`, and `s.sidebar.desks.{agents, decks}`, then calls `crate::sidebar::store::rebuild_rows(s)`. It assumes `rebuild_rows` populates `s.sidebar.store.rows` and bumps `rows_version` purely from in-memory `State` with zero RPC calls.

## Parity & Open Items
- **Secondary surfaces stubbed**: Clicking Inbox, Task, Agents, Projects, Vault, Settings, Broadcast, Search (`⌘K`), Open in split, Open in new window, Session pop-out, Engine switching to remote peer, Pair with a mesh, and Manage engines sets `s.new_chat.status_notice = Some("TODO: ... not yet ported")` (and updates `s.sidebar.shell.active_nav_stub` for nav routes) without panicking.
- **Rail hover tips**: Collapsed rail nav buttons use Rune's zero-commit `tooltip_with(..., Side::Right)` (`El::help`). The React `RailTip` rich hover card with inline split/new-window mini-buttons on nav icons is deferred until split/window routes are ported (or can be upgraded via `ui::tooltip_rich` if desired).
- **Resize width persistence**: `s.sidebar.shell.width` is held in `State` for the session; persisting width and open/collapsed preference to disk (`localStorage` equivalent) is left for the app persistence layer.
- **Animated sidebar width transition**: Switching expanded <-> rail updates immediately without an animated width spring (avoids layout thrashing virtualized rows during collapse).
- **EngineSwitcher multi-engine status**: In desktop Rune there is one local RPC connection (`s.conn`) plus mesh peers (`s.pickers.mesh`). Remote engine switching / link-store profiles (`useEngines`) are not yet ported, so peer entries show live reachability/path (`LAN`/`relay`/`offline`) and emit a stub notice on select.
