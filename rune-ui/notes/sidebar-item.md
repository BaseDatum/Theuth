# Lane Notes: `sidebar-item`

## Owned Files Written
- `rune-ui/src/sidebar/indicators.rs`
- `rune-ui/src/sidebar/session_meta_chips.rs`
- `rune-ui/src/sidebar/session_item.rs`

## Frozen Seam & API Alignments
1. **`is_session_running` and `row_machine_name` module path**:
   - The lane prompt listed `crate::sidebar::store::{is_session_running, row_machine_name}`, whereas `CONTRACT.md` (`# Surface 2: left sidebar`) and the frozen skeleton define both `is_session_running`, `row_machine_name`, and `open_target` in `crate::sidebar::session_tree`.
   - Imported all three from `crate::sidebar::session_tree` to match the frozen skeleton.
2. **Project icon inside `El::virtual_rows` (no `Cx`)**:
   - `crate::new_chat::pickers::project_style::project_icon` requires `&mut Cx<State>`, which is unavailable inside `El::virtual_rows`.
   - Reused `crate::new_chat::pickers::project_style::{color_for, render_project_glyph}` directly against `s.pickers.project_styles.get(project)` (passing `size = 10.0`, matching Tailwind `size-2.5`).
3. **Icon names in `crate::icons`**:
   - Used `icons::more_horizontal` (exact Lucide name in `icons.rs`, instead of `ellipsis`).
   - Used `icons::timer` for pending reminders (matching `SessionItem.tsx` `<Timer />` and `icons.rs`; `icons::bell` does not exist in `icons.rs`).
   - Used `icons::circle_alert` for pending approvals/asks, `icons::cog` for running background jobs, `icons::network` for subagents, `icons::pin` for pinned idle rows, `icons::brain` / `icons::pencil_line` / `icons::wrench` for reasoning / streaming / tool live activity, and `icons::check` for multi-select checkboxes.
4. **Rune API nuances**:
   - Rune elements default to `flex-shrink: 0` (`El::shrink()` takes 0 arguments and sets `flex-shrink: 1` + auto `min-w: 0`). Non-shrinking badges/icons omit `.shrink()`, while shrinking/truncating labels use `.min_w(0.0).shrink().truncate()`.
   - Used `.features([(*b"tnum", 1)])` on `TextStyle` for tabular numerals (`tabular-nums`) on relative ages and counts.
   - Used `Mods::SHIFT`, `Mods::CMD` (folded to ⌘ on macOS / Ctrl elsewhere), and `Mods::SHIFT.union(Mods::CMD)` on `.on_press_with(...)`, leaving plain `.on_press` for navigation (or toggling while already in multi-select mode) and `.on_secondary_press` for context menu at `[p.x, p.y, 1.0, 1.0]`.
   - Hover actions: outer row wrapper carries `.hover_group()`. `sidebar_popout_button` (from `chrome.rs`) and the `⋯` menu button (`24×24`, key `sidebar/menu-btn/{row_key}`) sit in a pinned top-right `row()` (`top = 6.0`, `right = 8.0`, `gap = 2.0`). `menu_btn` stays `.opacity(1.0)` when `s.sidebar.menu.open_target` matches its `anchor_key`, otherwise `.group_opacity(0.0, 1.0)`.

## Assumptions About Other Lanes
- **`sidebar-store` (`store.rs`, `session_tree.rs`, `selection.rs`)**:
  - `s.sidebar.store.sessions` contains all `SessionSummary` entries (including subagent descendants with `parent: Some(...)`).
  - `s.sidebar.store.rows` holds the flattened `Vec<Row>` whose `Row::Session { id, .. }` order matches visual order for Shift-click range selection (`next_selection`).
  - `s.sidebar.store.now_ms` is updated periodically by `store::poll`; when `0`, we fall back to `crate::composer_meta::money::now_ms()`.
  - `store::refresh_sessions(s)` re-fetches `list_sessions` and rebuilds rows after `RenameSession` succeeds.
  - `s.sidebar.store.rows_version` is bumped on optimistic title rename (and rollback on RPC error) so `El::virtual_rows_version` re-renders the row immediately.
  - `s.sidebar.store.pending` aggregates `approvals` and `asks` from `attention_list` / `list_live_counts` per session id (used both on the row and when checking subagent descendants for `waiting_approval`).
- **`sidebar-menu` (`session_menu.rs`)**:
  - `session_menu_portal` anchors to `SessionMenuTarget.anchor_key` (`sidebar/menu-btn/{row_key}`) when `pointer_rect` is `None`, or to `pointer_rect` (`Some([p.x, p.y, 1.0, 1.0])`) when opened via right-click.
  - `session_menu` invokes `session_item::start_rename(s, &id, &shown, tx)` when the user selects **Rename**; `start_rename` closes the menu, seeds `edit_title` with full selection, and requests focus via `tx.focus_when_shown("sidebar/rename/{id}", true)`.
- **`sidebar-tree` (`agent_tree.rs`)**:
  - Clicking the `SessionSubagents` pill calls `agent_tree::toggle_tree(s, &root_id)` and checks `s.sidebar.tree.expanded_roots.contains(session_id)` for active pill styling.
- **`sidebar-shell` (`chrome.rs`)**:
  - `sidebar_popout_button(t, key, session_id)` renders a `24×24` button with its own `.group_opacity(0.0, 1.0)` and is only shown when `s.new_chat.can_popout` is `true`.
- **`sidebar-list` (`session_list.rs`)**:
  - Calls `session_item_row(s, t, dark, &id, in_active, lingering)` inside `El::virtual_rows`.
  - Section-scoped keys (`active:{id}` vs `sess:{id}`) ensure that a session listed in both `Active` and its project/date bucket never collides under `.strict_keys(true)`.
  - `hide_project` for `session_meta_chips` is computed as `!in_active && !sess.pinned && !sess.archived && sess.project.is_some()` (hidden when nested under a project header; shown in Active, Pinned, Archived, and Ungrouped/flat views).

## Design Decisions & Scope Notes
- **Inline rename blur behavior**: Follows the lane specification (`Enter` -> `commit_rename`, `Escape` -> `cancel_rename`, blur -> `commit_rename`). Because `commit_rename` takes `editing_id` out of `ItemState` and `cancel_rename` clears `editing_id`, a blur event immediately following `Enter` or `Escape` is an idempotent no-op.
- **Static vs animated indicator glyphs**: `thinking_indicator`, `harvest_indicator`, `pty_icon`, and `pulse_dot` are rendered without `&mut Cx` inside `El::virtual_rows` (where `Cx` is unavailable). They render the crisp vector geometry (`ThetaGlyph`, `Eclipse` crescent + orbital halo, Lucide `SquareTerminal` with live prompt nudge + cursor contrast, circular `pulse_dot`); keyframe animation can be layered later if Rune exposes stateless or row-level animation outside `Cx`.
- **Not ported (not applicable or deferred in Surface 2 desktop)**:
  - `SessionMenu`, `ProjectItems`, `SpaceItems`, `Delete` `AlertDialog`, and `useSessionActions` (`pin`, `archive`, `delete`, `move`, `take`, `archive_finished_subagents`): owned by the `sidebar-menu` lane (`session_menu.rs`).
  - `Ticks` broadcast-picker checkbox mode (`tick`/`ticked` props on `SessionItem.tsx`): used only by the mobile/notes broadcast picker, not the desktop left sidebar.
  - Touch row-swipe gestures (`useRowSwipe`), session drag-to-split-pane (`useSessionDrag`), and multi-pane `openInPane` (`usePanes`): desktop split-pane/touch systems are not part of Surface 2.
  - `MeshChip` (Shape A mobile multi-engine badge) and `EngineChip` (chat header variant): Surface 2 desktop has no multi-engine store (`useEngines`); `MachineChip` is ported via `session_tree::row_machine_name`.
  - `ActivityIndicator`, `ToolSpinner`, `BrowserIndicator`, `ArtifactWriting` from `Indicators.tsx`: chat transcript / artifact components outside the left sidebar scope.

## Crate Dependencies
- No new crate dependencies required (RFC-3339 date parsing and calendar math for `SessionMetaChips` are implemented in pure Rust with zero external crates).
