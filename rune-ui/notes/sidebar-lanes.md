# Surface 2: Left Sidebar — Lane Briefs

Each section below is the lane-specific brief for one parallel writer implementing Surface 2.
All frozen types, signatures, RPC methods, parity dimensions, and layout traps are specified in `rune-ui/CONTRACT.md` under `# Surface 2: left sidebar`.

---

## LANE: sidebar-store

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/store/sessions.ts`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/store/reduce.ts` (sidebar activity, pending counts, and unread slices)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/lib/session-tree.ts`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/lib/remote-roots.ts`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/lib/session-location.ts`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/lib/selection.ts`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/lib/sidebar-linger.ts`

### Owned files
- `rune-ui/src/sidebar/store.rs`
- `rune-ui/src/sidebar/session_tree.rs`
- `rune-ui/src/sidebar/selection.rs`
- `rune-ui/src/sidebar/linger.rs`

### Seams to implement & call
- Implement all frozen symbols in `store.rs` (`start`, `refresh_sessions`, `refresh_live_counts`, `refresh_attention`, `on_event`, `poll`, `rebuild_rows`), `session_tree.rs` (`is_root_chat`, `open_target`, `root_of`, `subtrees`, `active_roots`, `is_session_running`, `finished_subagent_count`, `row_machine_name`, `build_rows`), `selection.rs` (`next_selection`), and `linger.rs` (`LINGER_MS`, `prune_lingering`).
- Keep `StoreState` frozen `pub` fields untouched; add private fields (e.g. `last_tick_ms`) as needed. Use `s.rpc.call::<M>(params, |s, res, tx| { ... })` (callback-driven via `s.rpc.poll`, matching `src/new_chat/pickers/mod.rs`) for all RPCs — no manual `Pending<T>` polling is needed.
- Read projects from `s.pickers.projects`, active lens via `crate::sidebar::workspaces::active_lens(s)`, collapsed projects & `archived_open` from `s.sidebar.list`, expanded agent trees from `s.sidebar.tree.expanded_roots`, and mesh status from `s.pickers.mesh.as_ref()`.
- When mutating `s.sidebar.store.rows`, ALWAYS increment `s.sidebar.store.rows_version = s.sidebar.store.rows_version.wrapping_add(1)` so `El::virtual_rows_version` invalidates cleanly.

### RPCs & Events
- `crate::wire::methods::ListSessions` (`()` -> `Vec<SessionSummary>`)
- `crate::wire::methods::ListLiveCounts` (`()` -> `Vec<LiveCountsRow>`)
- `crate::wire::methods::AttentionList` (`()` -> `Vec<AttentionItem>`)
- Events in `on_event`:
  - `Event::AgentEvents(ev)`: `TurnStarted`/`TurnResumed` -> `LiveActivity::Thinking`, remove from `lingering`, set `running = true`; `ReasoningDelta` -> `Reasoning`; `TextDelta` -> `Streaming`; `ToolCallPending`/`ToolCallStarted` -> `Tool`; `Harvesting` -> `Harvesting`; `Harvested` -> clear if `Harvesting`; `TurnFinished`/`TurnSuspended`/`Error` -> `Idle`, `running = false`, insert root into `lingering` (`now_ms + LINGER_MS`), insert into `unread` unless `s.route == Route::Session(id)`; `TitleChanged` -> patch `title` + `tags`; `SessionMetadataChanged` -> patch `project`; `SessionOwnerChanged` -> patch `owner`/`here`/`epoch`; `SessionActivityChanged` -> map `SessionActivityState::{Running, Waiting, Idle}`; `SessionDeleted` -> remove from `sessions`, `s.sidebar.list.selected_ids`, `lingering`, `unread`; `SubagentSpawned`/`ObservedChildChanged`/`StreamForked` -> `refresh_sessions(s)`.
  - `Event::ToolsJobs(_)` / `Event::ToolsReminders(_)` / `Event::ToolsApprovalRequested(_)` / `Event::ToolsApprovalResolved(_)` / `Event::ToolsAskRequested(_)` / `Event::ToolsAskResolved(_)` -> update `pending` map (or trigger `refresh_live_counts`) and `refresh_attention`.
  - `Event::RosterAttention(_)` -> `refresh_attention(s)`.
  - `Event::AgentProjects(_)` / `Event::AgentWorkspaces(_)` -> `rebuild_rows(s)`.
  - `Event::RpcStream(StreamControl::Lagged { .. })` -> full resync (`refresh_sessions`, `refresh_live_counts`, `refresh_attention`).

### States & tricky details
- Handle initial `loading: true` until first `ListSessions` resolves, `error: Some(msg)` on RPC failure, and empty `sessions`.
- **Root-chat classification (`is_root_chat`)**: Exclude subagents (`parent_id.is_some()`), non-chat kinds (desk/meeting/task/etc. per `session-tree.ts`), and remote-mirrored children per `remote-roots.ts`. Match `open_target` and `root_of` cycle guards (`visited` set) so malformed parent chains never infinite-loop.
- **Space filtering & `running_elsewhere`**: When active lens is a Space (not All), filter sessions to projects included in the lens, and compute `running_elsewhere` = count of running root chats belonging to projects outside the active lens.
- **Row ordering & unique keys (`strict_keys`)**: Build rows in exact React order: `Active` header + active/lingering sessions (with optional `AgentTree` row right after expanded roots), `Pinned` header + pinned root sessions, then grouped projects (in project list order + `Ungrouped` bucket, each with `Project` header and child `Session` + `AgentTree` rows when not collapsed) OR time buckets if ungrouped, then `ArchivedToggle` + archived rows when `archived_open`. Every `Row::key` MUST include its section prefix (`"hdr:active"`, `"active:{id}"`, `"pinned:{id}"`, `"proj:{name}"`, `"sess:{id}"`, `"tree:{section}:{id}"`, `"archived:toggle"`, `"arch:{id}"`) so a session appearing in both `Active` and its project group never collides under `strict_keys(true)`.
- **`poll(s, now_ms)`**: Update `s.sidebar.store.now_ms = now_ms`, call `linger::prune_lingering(&mut s.sidebar.store.lingering, now_ms)`, and tick periodic relative-time refresh (every 30s) so `ago` chips stay fresh. If anything changed, call `rebuild_rows(s)` and return `true`.
- **Selection (`selection.rs`)**: Exact Shift-range (inclusive between `anchor` and `clicked` in `ordered_ids`), Cmd/Ctrl toggle (updates anchor), and plain-click clear semantics from `lib/selection.ts`.

---

## LANE: sidebar-shell

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/AppSidebar.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/ui/sidebar.tsx` (desktop expanded + icon rail + resize behavior only; skip mobile Sheet)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/ui/resize-handle.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/SidebarRowActions.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/SidebarPopoutButton.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/SearchTrigger.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/link/EngineSwitcher.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/hud/AttentionBadge.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/styles/liquid-glass.css` (sidebar vibrancy & glass tokens)

### Owned files
- `rune-ui/src/sidebar/app_sidebar.rs`
- `rune-ui/src/sidebar/chrome.rs`
- `rune-ui/src/sidebar/engine_switcher.rs`
- `rune-ui/src/sidebar/attention_badge.rs`
- `rune-ui/src/sidebar/scenes.rs`

### Seams to implement & call
- Implement all frozen symbols in `app_sidebar.rs` (`view`, `toggle`, `set_open`, `on_key`), `chrome.rs` (`sidebar_nav_row`, `sidebar_row_actions`, `sidebar_popout_button`, `sidebar_search_trigger`, `new_chat_on_menu`), `engine_switcher.rs` (`engine_switcher`), `attention_badge.rs` (`attention_badge`), and `scenes.rs` (`scene_sidebar_open`, `scene_sidebar_open_dark`, `scene_sidebar_rail`).
- Compose child views from other lanes inside `app_sidebar::view`:
  - Expanded mode (`s.sidebar.shell.open`):
    - Header (`52px`, `pl(80.0)` on macOS): `engine_switcher(s, cx, false)`, `.window_drag()` spacer, `sidebar_search_trigger(s, cx, "sidebar/search", false)`, Broadcast (`icons::rss`) ghost button, Collapse (`crate::new_chat::sidebar_toggle::sidebar_toggle_icon(false, ...)`).
    - Top nav menu (`px(6.0)`, `gap(4.0)`): Inbox (`bird` + `attention_badge`), `workspaces::workspace_row(s, cx)`, Chat (`message_circle` + `⌘N` + `new_chat_on_menu`), Task (`hourglass`), Agents (`feather`), Projects (`pyramid`), `library_popover::library_row(s, cx)`, Vault (`vault`), `pinned_decks::pinned_decks_rows(s, cx)`, `desks::desks_section(s, cx)`.
    - Flexible scrollable middle (`grow(1.0).min_h(0.0)`): `session_list::session_list(s, cx)`.
    - Optional multi-select footer: `select_bar::select_bar(s, cx)`.
    - Pinned bottom footer: Settings row (`settings_2`, `"Settings"`, version label, optional `update_ready` dot in `t.status_info_fg`, hover `sidebar_row_actions`).
    - Right-edge `ResizeHandle` overlapping the right border.
    - Shared portals mounted once at root level: `session_menu::session_menu_portal`, `session_menu::delete_session_dialog`, `project_header::project_menu_portal`, `select_bar::bulk_delete_dialog`, `workspaces::workspace_switcher_dialog`, `workspaces::space_editor_dialog`, and `crate::new_chat::pickers::project_style::project_style_dialog` (if not already mounted in `new_chat` when on `Route::Session`).
  - Collapsed rail mode (`!s.sidebar.shell.open && s.sidebar.shell.rail_enabled`):
    - Fixed width `SIDEBAR_WIDTH_ICON` (`56.0`).
    - Top `52px` empty `.window_drag()` band clearing macOS traffic lights.
    - Top utility icon column (`36×36` buttons): Expand (`sidebar_toggle_icon(true)`), `engine_switcher(s, cx, true)` (if multiple engines), `sidebar_search_trigger(s, cx, "sidebar/rail/search", true)`, Broadcast (`icons::rss`).
    - Scrollable icon nav (`grow(1.0).min_h(0.0).scroll_y(...)`): Inbox (+ compact `attention_badge`), `workspaces::workspace_rail(s, cx)`, Chat, Task, Agents, Projects, `library_popover::library_rail(s, cx)`, Vault, `pinned_decks::pinned_decks_rail(s, cx)`, `1px × 32px` divider, `rail::rail_sections(s, cx)`, `rail::rail_desks(s, cx)`.
    - Pinned bottom: Settings icon button (`settings_2` + update dot).
    - Shared portals: `rail::rail_popover_portal`, `workspaces::workspace_switcher_dialog`, `workspaces::space_editor_dialog`, `session_menu::session_menu_portal`, `session_menu::delete_session_dialog`.

### RPCs & Events
- No direct RPC calls required (reads `s.pickers.mesh`, `s.sidebar.store.attention`, `s.route`).
- `Event::UpdateReady(_)` is already handled in `sidebar/mod.rs` (sets `s.sidebar.shell.update_ready = true`).
- Stubbed secondary surfaces (Inbox, Task, Agents, Projects, Vault, Broadcast, Search, Settings, Open in split, Open in new window, Pop-out): set `s.new_chat.status_notice = Some("TODO: <surface> not yet ported".into())` and `s.sidebar.shell.active_nav_stub = Some(...)` where applicable; never panic.

### States & tricky details
- **Keyboard shortcuts (`on_key`)**:
  - `⌘B` / `Ctrl+B` -> `toggle(s, tx)` (returns `true`).
  - `⌘N` / `Ctrl+N` -> `crate::app::navigate(s, Route::NewChat, tx)` (returns `true`).
  - `⌘K` / `Ctrl+K` -> stub notice `"TODO: search dialog not yet ported"` (returns `true`).
  - `⌘1`..=`⌘9` (when no text input is focused) -> `crate::sidebar::workspaces::switch_space_by_index(s, idx, tx)`.
  - `Escape` -> close any open sidebar popover/menu/inline rename before returning `false`.
- **Drag-resize handle**: Use `Cursor::ResizeColumn` (NOT `ColResize`). Track start width in `drag.data` on `Phase::Start`, clamp `(drag.data + drag.dx)` to `SIDEBAR_WIDTH_MIN..=SIDEBAR_WIDTH_MAX` on `Phase::Move`, clear `dragging` on `Phase::End | Phase::Cancel`. Double-click resets to `SIDEBAR_WIDTH_DEFAULT` (`256.0`).
- **Liquid glass vs solid background**: Check `!crate::app::is_headless()` (or match `app.rs` vibrancy check): use `t.lg_base.alpha(t.lg_alpha_sidebar)` + `t.lg_hairline` border when vibrancy is active, otherwise `t.sidebar` + `t.sidebar_border`.
- **Hover row actions (`chrome.rs`)**: Use `.hover_group()` on `sidebar_nav_row` and `.group_opacity(0.0, 1.0)` on `sidebar_row_actions` — never mutate `State` on hover.
- **Window drag safety**: NEVER put `.window_drag()` on the whole header row; ONLY on the empty flex spacer between `EngineSwitcher` and the right-hand buttons, and on the empty 52 px top band of the collapsed rail.
- **Headless scenes (`scenes.rs`)**: Populate realistic, deterministic fixtures (zero network I/O) calling `crate::scenes::seed_connected_new_chat(s)` first, then setting `s.sidebar.shell.open = true` (or `false` + `rail_enabled = true` for `scene_sidebar_rail`), calling `crate::sidebar::sync_header_flags(s)`, seeding 2–3 projects with mineral styles, 2 workspaces/lenses, 10–14 rich `SessionSummary` items (covering Active/streaming, Thinking, Waiting, Unread, Pinned, Multi-project, Ungrouped, Archived, Subagents), `LiveActivity` + `PendingCounts` + `AttentionItem`s, 2–3 roster `AgentSummary` desks, 1–2 pinned `DeckSummary` items, and finally calling `crate::sidebar::store::rebuild_rows(s)` so `rows` and `rows_version` are populated for immediate pixel-accurate rendering.

---

## LANE: sidebar-list

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/SessionList.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/useRememberedScroll.ts`

### Owned files
- `rune-ui/src/sidebar/session_list.rs`
- `rune-ui/src/sidebar/project_header.rs`
- `rune-ui/src/sidebar/select_bar.rs`

### Seams to implement & call
- Implement all frozen symbols in `session_list.rs` (`session_list`, `restore_scroll_for_space`), `project_header.rs` (`project_header_row`, `project_menu_portal`), and `select_bar.rs` (`select_bar`, `bulk_delete_dialog`).
- Keep `ListState` and `ProjectMenuTarget` frozen `pub` fields untouched.
- Call into sibling lanes:
  - `crate::sidebar::session_item::session_item_row(s, t, dark, id, in_active, lingering)` for `Row::Session`
  - `crate::sidebar::agent_tree::agent_tree_row(s, t, dark, root_id)` for `Row::AgentTree`
  - `crate::sidebar::store::rebuild_rows(s)` whenever `collapsed_projects` or `archived_open` changes
  - `crate::sidebar::session_menu::{toggle_archive_session, delete_session_now}` for bulk actions in `select_bar.rs`
  - `crate::new_chat::pickers::project_style::{project_icon, color_for, open_project_style_dialog}` (check exact fn in `src/new_chat/pickers/project_style.rs`) for project icon styling and "Customize…" menu item.

### RPCs & Events
- Delegates session archive/unarchive/delete mutations to `session_menu::toggle_archive_session` and `session_menu::delete_session_now` (which invoke `ArchiveSession` and `DeleteSession`).
- No direct `on_event` needed; reacts purely to `s.sidebar.store.{rows, rows_version, loading, error, running_elsewhere}`.

### States & tricky details
- **MANDATORY `El::virtual_rows`**: Live engines return 4,800+ sessions. Render `s.sidebar.store.rows` inside `col().key("sidebar/session-list").grow(1.0).min_h(0.0).scroll_y(ScrollSpec::vertical()).on_scroll_offset(...).virtual_rows(count, 40.0, key_fn, build_fn).virtual_rows_version(s.sidebar.store.rows_version)`.
- **No `Cx` inside `virtual_rows`**: Capture `let t = crate::theme::tok(cx); let dark = cx.system_dark();` outside `.virtual_rows(...)` and pass `(s, t, dark, ...)` into `project_header_row`, `session_item_row`, and `agent_tree_row`.
- **Empty / Loading / Error states**:
  - `loading && rows.is_empty()` -> subtle skeleton/loading state (`"Loading chats…"` or shimmer placeholders).
  - `error.is_some() && rows.is_empty()` -> error banner in `t.status_danger_fg` with `"Retry"` button calling `crate::sidebar::store::refresh_sessions(s)`.
  - `rows.is_empty()` -> centered subtle empty state (`"No chats yet"`, or space-scoped hint with `"Show all spaces"` action when a non-All space is active).
- **Running-elsewhere pill**: When `s.sidebar.store.running_elsewhere > 0` (active space hides running chats in other projects), render a compact clickable banner at the top of the list (`"{N} running in other spaces"`, green pulse dot via `indicators::pulse_dot`) that switches to the All space (`workspaces::switch_space(s, "all", tx)`).
- **Remembered scroll (`useRememberedScroll`)**: In `.on_scroll_offset(|s: &mut State, off: ScrollOffset, _tx| ...)`, record `s.sidebar.list.scroll_by_space.insert(active_space_id, off.y)`. Implement `restore_scroll_for_space(s, space_id, tx)` via `tx.scroll_to_y("sidebar/session-list", saved_y)` (default `0.0`).
- **ProjectHeader (`project_header.rs`)**: `h(32.0)`, `px(8.0)`, `gap(6.0)`, `radius(8.0)`, `.hover_group()`. Shows `14px` chevron (`chevron_right` / `chevron_down`), `14px` `project_icon` (for named project) or `inbox`/`folder` for Ungrouped, truncated project label (`text_px(13.0, 18.0, weight::MEDIUM)` in `t.fg_secondary`), count/running indicator (`6px` `status_success_fg` dot + count when `running > 0`), and hover-revealed (`group_opacity(0.0, 1.0)`) `+` button (sets `s.pickers.preset_project = name` and navigates to `Route::NewChat`) and `⋯` button (sets `s.sidebar.list.project_menu_target = Some(...)`).
- **Single shared `project_menu_portal`**: Mounted outside `virtual_rows`. Anchored to `PopoverAnchor::Key(target.anchor_key)`. Items: `"New chat"`, `"Customize style…"` (opens `s.pickers.project_style_dialog`), `"Add to space / Move"` or `"Collapse all"` as in `SessionList.tsx`.
- **ArchivedToggle row**: `h(30.0)`, `px(10.0)`, `icons::archive` (`14px`), `"Archived ({count})"`, trailing chevron, toggles `s.sidebar.list.archived_open` and calls `store::rebuild_rows(s)`.
- **Multi-select bar (`select_bar.rs`)**: Returns `None` when `s.sidebar.list.selected_ids.is_empty()`. Otherwise `h(40.0)`, `px(10.0)`, `border_top(1.0, t.sidebar_border)`, shows `"{n} selected"`, `X` clear button, `Archive` / `Unarchive` button (depending on whether all selected are archived), and `Delete` button (`t.destructive`) which opens `bulk_delete_dialog` (`alert_dialog`).

---

## LANE: sidebar-item

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/SessionItem.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/SessionMetaChips.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/chat/Indicators.tsx`

### Owned files
- `rune-ui/src/sidebar/session_item.rs`
- `rune-ui/src/sidebar/session_meta_chips.rs`
- `rune-ui/src/sidebar/indicators.rs`

### Seams to implement & call
- Implement all frozen symbols in `session_item.rs` (`session_item_row`, `start_rename`, `commit_rename`, `cancel_rename`), `session_meta_chips.rs` (`session_meta_chips`), and `indicators.rs` (`thinking_indicator`, `harvest_indicator`, `pty_icon`, `pulse_dot`).
- Reuse Surface 1 helpers (do NOT re-implement):
  - `crate::new_chat::pickers::harness_glyph::{harness_glyph, harness_key, theta_glyph}`
  - `crate::new_chat::pickers::project_style::{project_icon, color_for}`
  - `crate::composer_meta::money::ago`
  - `crate::sidebar::chrome::sidebar_popout_button`
  - `crate::sidebar::selection::next_selection`
  - `crate::sidebar::store::{is_session_running, row_machine_name}`
  - `crate::sidebar::session_menu::open_session_menu`
  - `crate::sidebar::agent_tree::toggle_tree`

### RPCs & Events
- `crate::wire::methods::RenameSession` (`(SessionId, String)` -> `()`) called from `commit_rename(s, tx)` (trim title; if empty or unchanged, cancel; optimistically patch `s.sidebar.store.sessions` title and fire RPC).

### States & tricky details
- **NO `Cx` parameter on `session_item_row`**: Called directly inside `El::virtual_rows`. Use only `s: &State`, `t: Tok`, `dark: bool`.
- **1-row vs 2-row layout parity**:
  - 1-row (`h(36.0)`, `px(10.0)`, `gap(8.0)`, `radius(10.0)`): standard historical chat in project/day bucket.
  - 2-row (`py(6.0)`, `px(10.0)`, `min_h(54.0)`, `gap(4.0)`, `radius(10.0)`): used when `in_active`, `sess.pinned`, currently open (`Route::Session(id)`), or currently running/active. Second row renders `session_meta_chips(s, t, sess, hide_project)` where `hide_project` is `true` when already nested under its project header (and `false` in `Active`/`Pinned`/flat views).
- **Visual states**:
  - **Open/active route**: `fill(t.sidebar_accent)`, title `weight::MEDIUM` in `t.sidebar_accent_foreground`.
  - **Multi-selected**: tinted accent background (`t.sidebar_accent.alpha(0.75)`) + subtle ring/left bar or check state.
  - **Unread**: `6px` dot in `t.fg_accent` (or medium weight title) when `s.sidebar.store.unread.contains(id)` and not currently open.
  - **Lingering finished** (`lingering == true`): `.opacity(0.70)` while fading out in the Active section.
  - **Archived**: muted text (`t.fg_tertiary`), subtle opacity.
  - **Leading glyph (`14px`)**: `LiveActivity::Harvesting` -> `harvest_indicator`; `Thinking | Reasoning | Streaming | Tool` -> `thinking_indicator`; `Waiting` -> `pulse_dot(6.0, t.status_warning_fg)`; pinned idle -> `icons::pin`; else `harness_glyph` for non-default harness (or subtle dot/blank matching `SessionItem.tsx`).
  - **Trailing badges (`.shrink(0.0)`)**:
    - `SessionPending`: compact `12px` indicators for `pending.approvals`/`asks` (`status_warning_fg`), `pending.ptys` (`pty_icon(true, ...)`), `pending.jobs` (`icons::loader_circle` / `icons::cpu`), `pending.reminders` (`icons::bell`) with counts when > 1.
    - `SessionSubagents`: clickable pill (`icons::network` `12px` + child count) that stops propagation / toggles `crate::sidebar::agent_tree::toggle_tree(s, id)`.
    - `MachineChip`: when `row_machine_name(sess, s.pickers.mesh.as_ref())` is `Some(name)` (remote/mesh session), compact muted pill showing machine name.
  - **Hover actions (`.hover_group()` + `.group_opacity(0.0, 1.0)`)**: `sidebar_popout_button(t, ...)` + `⋯` trigger (`icons::ellipsis` `14px`, `24×24`, key `format!("sidebar/menu-btn/{row_key}")`) that opens `session_menu::open_session_menu`. Keep `.opacity(1.0)` when `s.sidebar.menu.open_target` matches this row's `anchor_key`.
  - **Right-click (`.on_secondary_press`)**: Opens `session_menu` at pointer coordinates (`pointer_rect: Some([p.x, p.y, 1.0, 1.0])`).
  - **Click modifiers**: Shift-click or Cmd/Ctrl-click invokes `selection::next_selection` and updates `s.sidebar.list.{selected_ids, anchor_id}` instead of navigating. Plain click clears multi-select (if any) and calls `crate::app::navigate(s, Route::Session(open_target.to_owned()), tx)`.
  - **Inline rename (`SessionEdit`)**: When `s.sidebar.item.editing_id.as_deref() == Some(id)`, replace the title text with a compact inline `rune::text_input(&s.sidebar.item.edit_title)` (`Enter` -> `commit_rename`, `Escape` -> `cancel_rename`, blur -> `commit_rename`).
- **Indicators (`indicators.rs`)**:
  - `thinking_indicator`: wrap `theta_glyph(size, color)` (matching `ThetaGlyph` / `ThinkingIndicator`).
  - `harvest_indicator`: `icons::sparkles` or custom `Shape` matching `HarvestIndicator` in `Indicators.tsx`.
  - `pty_icon`: custom `rune::Shape` (or crisp SVG/path canvas) matching the terminal/live-dot `PtyIcon` in `Indicators.tsx`.
  - `pulse_dot`: circular `el().w(size).h(size).radius(size * 0.5).fill(color)`.

---

## LANE: sidebar-menu

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/SessionItem.tsx` (context menu `SessionMenu`, `ProjectItems`, `SpaceItems`, and `Delete chat?` AlertDialog portions)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/OpenInCli.ts`

### Owned files
- `rune-ui/src/sidebar/session_menu.rs`
- `rune-ui/src/sidebar/open_in_cli.rs`

### Seams to implement & call
- Implement all frozen symbols in `session_menu.rs` (`open_session_menu`, `close_session_menu`, `session_menu_portal`, `delete_session_dialog`, `toggle_pin_session`, `toggle_archive_session`, `delete_session_now`, `move_session_to_project`, `archive_finished_subagents`, `take_session`) and `open_in_cli.rs` (`can_open_in_cli`, `cli_command`, `open_in_cli`).
- Keep `MenuState` and `SessionMenuTarget` frozen `pub` fields untouched.
- Use `crate::ui::dropdown_menu` (or `crate::ui::popover` with `PopoverAnchor::Key` / `PopoverAnchor::Rect`) and `crate::ui::alert_dialog` for `delete_session_dialog`.
- Call `crate::sidebar::session_item::start_rename(s, id, title, tx)` for Rename, `crate::sidebar::store::{rebuild_rows, finished_subagent_count}` for subagent pruning, and `crate::app::navigate(s, Route::NewChat, tx)` if the deleted session is currently open.

### RPCs & Events
- `crate::wire::methods::PinSession` (`(SessionId, bool)` -> `()`)
- `crate::wire::methods::ArchiveSession` (`(SessionId, bool)` -> `()`)
- `crate::wire::methods::DeleteSession` (`(SessionId,)` -> `()`)
- `crate::wire::methods::SetSessionProject` (`(SessionId, Option<String>)` -> `()`)
- `crate::wire::methods::ArchiveFinishedSubagents` (`(SessionId,)` -> `ArchiveFinishedSubagentsResult`)
- `crate::wire::methods::SessionTake` (`(SessionId, String)` -> `SessionOwner`)
- `crate::wire::methods::EngineShell` (`(Option<String>, Option<String>, Option<u16>, Option<u16>)` -> `EngineShell`)
- `crate::wire::methods::ShellInput` (`(String, Option<String>, Option<Vec<Key>>, Option<String>)` -> `()`)

### States & tricky details
- **Single shared portal**: `session_menu_portal` returns `el()` (empty) when `s.sidebar.menu.open_target.is_none()`. When open, look up `SessionSummary` by `target.session_id` in `s.sidebar.store.sessions`; if missing, close and return empty. Anchor to `PopoverAnchor::Rect(r)` when `target.pointer_rect` is `Some(r)` (right-click) and `PopoverAnchor::Key(target.anchor_key)` otherwise (`⋯` button).
- **Menu items parity (exact order from `SessionItem.tsx`)**:
  1. `"Rename"` (`icons::pencil`) -> closes menu and calls `session_item::start_rename`.
  2. `"Pin"` / `"Unpin"` (`icons::pin` / `icons::pin_off`) -> `toggle_pin_session`.
  3. `"Move to project"` (`icons::folder_input`) -> submenu / inline expandable section listing all projects in `s.pickers.projects` (with `project_icon` + checkmark on current) plus `"No project"` (`None`).
  4. `"Spaces"` (`icons::eye`) -> submenu showing spaces containing/eligible for the session's project (or linking to `workspaces::switch_space` / workspace project assignment if applicable, matching `SpaceItems`).
  5. `"Take control"` (only when session is owned remotely, `!sess.here`) -> `take_session`.
  6. `"Archive finished subagents (N)"` (only when `finished_subagent_count > 0`) -> `archive_finished_subagents`.
  7. `"Open in CLI"` (`icons::terminal`, only when `can_open_in_cli(s)`) -> `open_in_cli(s, Some(id))`.
  8. `"Open in split"` / `"Open in new window"` -> stub notice (`TODO`).
  9. Separator + `"Archive"` / `"Unarchive"` (`icons::archive` / `icons::archive_restore`) -> `toggle_archive_session`.
  10. `"Delete"` (`icons::trash_2`, `t.destructive`) -> sets `s.sidebar.menu.delete_confirm_id = Some(id)` and closes menu.
- **Optimistic UI updates**: For `toggle_pin_session`, `toggle_archive_session`, `move_session_to_project`, and `delete_session_now`, patch `s.sidebar.store.sessions` immediately, call `store::rebuild_rows(s)`, and fire the RPC (on error, set `s.new_chat.status_notice` and trigger `store::refresh_sessions(s)`).
- **`OpenInCli` (`open_in_cli.rs`)**: Implement `cli_command(session_id)` matching `OpenInCli.ts` (`t --resume <id>` / `t`, returning `None` if `id` fails `^[A-Za-z0-9_-]+$`). `open_in_cli` spawns `EngineShell` (local/default engine) and sends the command + newline via `ShellInput`, then records a status notice (since Terminal route is not yet ported).

---

## LANE: sidebar-tree

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/AgentTree.tsx`

### Owned files
- `rune-ui/src/sidebar/agent_tree.rs`
- `rune-ui/src/sidebar/subagent_row.rs`

### Seams to implement & call
- Implement all frozen symbols in `agent_tree.rs` (`TREE_CAP`, `toggle_tree`, `fetch_tree`, `on_event`, `poll`, `agent_tree_row`) and `subagent_row.rs` (`subagent_row`).
- Keep `TreeState` frozen `pub` fields untouched; use `s.rpc.call::<M>(params, |s, res, tx| { ... })` (callback-driven via `s.rpc.poll`) for `ListAgents` and `SessionCost`, and use `poll(s, now_ms)` for periodic relative-age refreshes when expanded trees exist.
- Call `crate::sidebar::store::rebuild_rows(s)` inside `toggle_tree` so the virtualized list inserts/removes `Row::AgentTree { root_id }`.
- Reuse `crate::composer_meta::model_label::model_labels`, `crate::composer_meta::money::{ago, cost_short}`, `crate::new_chat::pickers::harness_glyph::harness_glyph`, and `crate::sidebar::indicators::{thinking_indicator, pulse_dot}`.

### RPCs & Events
- `crate::wire::methods::ListAgents` (`(SessionId,)` -> `Vec<AgentInfo>`)
- `crate::wire::methods::SessionCost` (`(SessionId,)` -> `SessionCost`)
- Events in `on_event`: `Event::AgentEvents(SubagentSpawned | ObservedChildChanged | TurnStarted | TurnFinished | SessionDeleted | StreamForked)` -> if the affected root (resolved via `store::root_of`) is in `s.sidebar.tree.expanded_roots`, re-trigger `fetch_tree(s, root_id)`.

### States & tricky details
- **NO `Cx` parameter on `agent_tree_row` / `subagent_row`**: Called inside `El::virtual_rows`. Use only `s: &State`, `t: Tok`, `dark: bool`.
- **Tree hierarchy & `TREE_CAP = 5`**:
  - Build indented parent->child order from `agents_by_root[root_id]` (falling back to sessions with `parent_id == root_id` while loading).
  - Cap visible rows at `TREE_CAP` (`5`) unless `s.sidebar.tree.show_all_roots.contains(root_id)` (prioritize running/active subagents first, matching `capped_tree` in `AgentTree.tsx`).
  - When truncated, render a compact `"Show more ({remaining})"` button row that inserts `root_id` into `show_all_roots` (and `"Show less"` when expanded past cap).
- **SubagentRow layout (`subagent_row.rs`)**:
  - Indented left padding: `8.0 + (depth as f32) * 12.0` px with subtle `1px` vertical guide line (`t.sidebar_border`).
  - `h(28.0)`, `px(6.0)`, `gap(6.0)`, `radius(8.0)`, `text_px(12.0, 16.0, weight::NORMAL)` (active route: `fill(t.sidebar_accent)` + `weight::MEDIUM`).
  - Status dot (`6px`): running -> `thinking_indicator` or `status_success_fg` pulse dot, waiting -> `status_warning_fg`, failed/error -> `status_danger_fg`, done/idle -> `fg_tertiary`.
  - Truncated agent title/role (`grow(1.0).min_w(0.0).truncate().help_when_truncated(...)`).
  - Compact trailing tags (`.shrink(0.0)`): observed source badge (`ACP` / `opencode` / `omp task` when observed child), stream tag (`s1` etc.), short model label, cost via `cost_short`, relative age via `ago`.
  - Clicking opens `Route::Session(agent.id.clone())`.
- **Loading & empty**: Show subtle `"Loading agents…"` row while `loading_roots.contains(root_id)` and `agents_by_root` has no cached entry; show `"No subagents"` if resolved empty.

---

## LANE: sidebar-desks

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/Desks.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/PinnedDecks.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/lib/desks.ts`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/decks/DeckPinIcons.ts`

### Owned files
- `rune-ui/src/sidebar/desks.rs`
- `rune-ui/src/sidebar/pinned_decks.rs`

### Seams to implement & call
- Implement all frozen symbols in `desks.rs` (`start`, `refresh_agents`, `refresh_decks`, `on_event`, `open_desk`, `desks_section`) and `pinned_decks.rs` (`pinned_decks_rows`, `pinned_decks_rail`, `deck_pin_icon`, `deck_pin_color`, `sort_pinned_decks`).
- Keep `DesksState` frozen `pub` fields untouched. Drive all RPCs via `s.rpc.call::<M>(params, |s, res, tx| { ... })` (callback-driven via `s.rpc.poll`, matching `src/new_chat/pickers/mod.rs`).
- Reuse `crate::sidebar::decks::deck_status_dot` for deck runtime dots, `crate::new_chat::pickers::project_style::color_for`, and `crate::sidebar::chrome::{sidebar_nav_row, sidebar_row_actions}`.

### RPCs & Events
- `crate::wire::methods::AgentsList` (`()` -> `Vec<AgentSummary>`)
- `crate::wire::methods::DeskOpen` (`(String,)` -> `SessionId`) -> on success navigate to `Route::Session(session_id)`.
- `crate::wire::methods::DeckList` (`(Option<u32>,)` -> `Vec<DeckSummary>`)
- `crate::wire::methods::DeckPinSet` (`(String, bool, Option<String>, Option<String>, Option<String>, Option<i64>)` -> `DeckSummary`) -> used by Unpin action in pinned deck menu.
- Events in `on_event`: `Event::DecksChanged(_)` -> `refresh_decks(s)`; `Event::AgentGraph(_)` / `Event::TasksChanged(_)` / `Event::RosterAttention(_)` -> `refresh_agents(s)`.

### States & tricky details
- **Desks tile grid (`desks.rs`)**:
  - Return `None` when `s.sidebar.desks.agents.is_empty()`.
  - Section label: `"Agents"` (`text_px(11.0, 14.0, weight::MEDIUM)`, uppercase, `t.fg_tertiary`, `px(8.0).pt(8.0).pb(4.0)`).
  - Responsive tile grid (`flex_wrap` or 4-column rows of `h(44.0)`, `min_w(44.0)`, `radius(10.0)` tiles, `gap(6.0)`): each tile displays the agent's 1–2 letter monogram / icon tinted by agent color, a `6px` status dot (`status_success_fg` working, `status_warning_fg` blocked/attention, `fg_tertiary` idle), tooltip with full agent name + role, and active ring when `active_desk_agent == Some(name)` or `opening_agent == Some(name)`.
  - Clicking a tile calls `open_desk(s, agent.name, tx)` and expands inline `DeskTree` (showing the agent's desk streams / sessions filtered from `s.sidebar.store.sessions`).
- **PinnedDecks (`pinned_decks.rs`)**:
  - `sort_pinned_decks`: filter `deck.pinned` and sort by `pin_order` ascending (None last), then `updated_at` descending, matching `PinnedDecks.tsx`.
  - `pinned_decks_rows`: return `None` if no pinned decks. Otherwise render `h(36.0)` nav rows with `deck_pin_icon(deck.pin_icon.as_deref(), 16.0, icon_color)`, truncated deck title, `6px` `deck_status_dot`, and hover `⋯` button (with `"Unpin"` calling `DeckPinSet` and `"Open"` logging TODO notice).
  - `pinned_decks_rail`: return `None` if no pinned decks. Otherwise `36×36` icon buttons (`radius(10.0)`) with `deck_pin_icon` + `6px` status dot corner badge + tooltip.
  - **`deck_pin_icon`**: Map all 80 matching kebab-case icon keys from `DeckPinIcons.ts` that exist in `crate::icons::*`, normalizing case/underscores/hyphens, and fall back to `crate::icons::layout_dashboard(size, color)` for any unmapped key.
  - **`deck_pin_color`**: Resolve via `crate::new_chat::pickers::project_style::color_for` (supporting mineral color keys) returning `Option<Color>`.

---

## LANE: sidebar-rail

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/Rail.tsx`

### Owned files
- `rune-ui/src/sidebar/rail.rs`
- `rune-ui/src/sidebar/rail_popover.rs`

### Seams to implement & call
- Implement all frozen symbols in `rail.rs` (`rail_sections`, `rail_desks`, `poll`, `close_popover`) and `rail_popover.rs` (`rail_popover_portal`).
- Keep `RailState` and `RailPopoverKind` frozen `pub` fields untouched.
- Read sessions/activities/pending/lingering from `s.sidebar.store`, projects/styles from `s.pickers`, desks from `s.sidebar.desks.agents`, and subagents from `s.sidebar.tree`.
- Call `crate::sidebar::store::{active_roots, is_session_running, open_target, subtrees}`, `crate::sidebar::desks::open_desk`, `crate::sidebar::workspaces::switch_space`, `crate::sidebar::indicators::{thinking_indicator, pulse_dot}`, and `crate::new_chat::pickers::project_style::{project_icon, color_for}`.

### RPCs & Events
- No direct RPCs; delegates desk opening to `desks::open_desk` and chat navigation to `crate::app::navigate(s, Route::Session(id), tx)`.

### States & tricky details
- **Rail sections (`rail.rs`)**: Vertical column (`w_full()`, `items_center()`, `gap(4.0)`) of `36×36` (`radius(10.0)`) icon buttons:
  1. `Active` (`icons::activity` or `thinking_indicator` + count badge) — shown only when active/lingering roots > 0.
  2. `Pinned` (`icons::pin`) — shown only when pinned roots > 0.
  3. Per-project icon buttons (`project_icon` tinted with project color) in active space — show `6px` `t.status_success_fg` running dot in bottom-right corner when project has any running session. Respect `show_all_projects` cap if many projects exist (`+N` overflow button).
  4. `Ungrouped` (`icons::inbox` / `icons::folder`) — shown when ungrouped chats exist.
  5. `RunningElsewhere` (`icons::globe` + `status_success_fg` dot) — shown when `s.sidebar.store.running_elsewhere > 0`.
- **Rail desks (`rail_desks`)**: Return `None` when `s.sidebar.desks.agents.is_empty()`. Otherwise render a `1px × 32px` divider + vertical column of `36×36` monogram buttons with `6px` status dots; hover opens `RailPopoverKind::Desk(name)`, click calls `desks::open_desk`.
- **Hover-dwell opening (`poll`)**: On pointer enter of a rail section button, set `hover_candidate = Some(kind)` and `hover_since_ms = s.sidebar.store.now_ms`. In `poll(s, now_ms)`, once `now_ms.saturating_sub(hover_since_ms) >= 120` (120 ms dwell), promote `open_popover = hover_candidate.clone()` and return `true`. Clicking a rail button opens `open_popover` immediately (or toggles closed if already open).
- **RailPopover (`rail_popover.rs`)**:
  - Anchored to the active rail button's key (`PopoverAnchor::Key(...)`), `Side::Right`, `w(272.0)`, `max_h(420.0)`, `radius(12.0)`, `fill(t.popover)`, `border(1.0, t.border)`, shadow.
  - `PopHeader`: section/project icon + title + count + optional `+` (new chat in project) button.
  - `PopChat`: compact session row (`h(34.0)`, status glyph, truncated title, relative `ago`, unread dot, click navigates to `Route::Session(id)` and closes popover).
  - `PopSubagent`: nested subagent rows under active chats when subagents exist.
  - `PopDesk`: agent header + desk stream rows + `"Open desk"` action.
  - Cap visible items at ~10 with a `"Show all N →"` footer action that expands the sidebar (`crate::sidebar::set_open(s, true)`) and closes the popover.
  - `RailTip`: lightweight hover tooltip using `.help(...)` on rail buttons when popover is not open.

---

## LANE: sidebar-spaces

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/Workspaces.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/WorkspaceSwitcher.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/lib/lens.ts`

### Owned files
- `rune-ui/src/sidebar/workspaces.rs`
- `rune-ui/src/sidebar/workspace_switcher.rs`

### Seams to implement & call
- Implement all frozen symbols in `workspaces.rs` (`start`, `on_event`, `active_lens`, `switch_space`, `switch_space_by_index`, `workspace_row`, `workspace_rail`) and `workspace_switcher.rs` (`workspace_switcher_dialog`, `space_editor_dialog`).
- Keep `SpacesState` frozen `pub` fields untouched.
- **Single source of truth**: Read and update `s.pickers.lenses` and `s.pickers.active_lens_id` (do NOT create a duplicate lenses list). When switching spaces:
  1. Update `s.pickers.active_lens_id` (and mirror to `s.pickers.last_project_by_lens` as in `lens.ts`).
  2. Fire `WorkspaceFocus` RPC.
  3. Call `crate::sidebar::store::rebuild_rows(s)`.
  4. Call `crate::sidebar::session_list::restore_scroll_for_space(s, id, tx)`.

### RPCs & Events
- `crate::wire::methods::WorkspacesList` (`(Option<bool>,)` -> `Vec<Workspace>`)
- `crate::wire::methods::WorkspaceCreate` (`(String, Option<Vec<String>>, Option<String>, Option<String>, Option<String>, Option<String>)` -> `Workspace`)
- `crate::wire::methods::WorkspaceUpdate` (`(String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)` -> `Workspace`)
- `crate::wire::methods::WorkspaceArchive` (`(String,)` -> `WorkspaceArchived`)
- `crate::wire::methods::WorkspaceRestore` (`(String,)` -> `Workspace`)
- `crate::wire::methods::WorkspaceDelete` (`(String,)` -> `WorkspaceDeleted`)
- `crate::wire::methods::WorkspaceSetProjects` (`(String, Option<Vec<String>>, Option<Vec<String>>)` -> `Workspace`)
- `crate::wire::methods::WorkspaceFocus` (`(Option<String>, Option<String>)` -> `()`)
- Events in `on_event`: `Event::AgentWorkspaces(_)` -> refresh workspaces (`WorkspacesList`); if the currently active space was archived remotely, set `s.sidebar.spaces.remote_archived_banner = Some((id, name))` and switch cleanly or offer one-click return to `"All"`.

### States & tricky details
- **`active_lens(s)`**: Return the matching `Lens` from `s.pickers.lenses` for `s.pickers.active_lens_id`, falling back to a default `"All"` lens (`id: "all"`, `name: "All"`, empty/all projects) so callers never unwrap-panic.
- **`switch_space_by_index(s, index, tx)`**: Supports `⌘1`..=`⌘9` where `0` is `"All"` and `1..` map to non-archived user spaces in display order; returns `true` if a valid space existed at `index`.
- **`workspace_row` (expanded)**: `h(36.0)` nav row with `icons::eye` (`16px`), `"Spaces"` label (or active space name with `8px` mineral color dot when a specific space is selected), trailing chevron, clicking toggles `s.sidebar.spaces.popover_open`. Popover (`Side::Right`) lists `"All"` (`⌘1`) + active spaces (`⌘2`..`⌘9`) with color dot, project count, checkmark on active, edit pencil, archive/delete, optional `"Show archived"` toggle, and `"+ New space"` button (opens `space_editor_dialog`).
- **`workspace_rail` (collapsed)**: `36×36` icon button (`icons::eye` + `8px` active space color dot in bottom-right when not `"All"`), clicking toggles `popover_open` (`Side::Right`).
- **`workspace_switcher_dialog` & `space_editor_dialog` (`workspace_switcher.rs`)**:
  - `workspace_switcher_dialog`: modal dialog (via `crate::ui::dialog`) for quick-switching spaces + managing archived spaces + `remote_archived_banner`.
  - `space_editor_dialog`: create (`editor_id == None`) or edit (`editor_id == Some(id)`) dialog with name `TextEdit`, mineral color swatch picker (`PROJECT_COLOR_KEYS`), icon picker (`PROJECT_ICON_NAMES`), project multi-select checkboxes (from `s.pickers.projects`), error banner (`editor_error`), and Save (`WorkspaceCreate` / `WorkspaceUpdate` + `WorkspaceSetProjects`) / Cancel buttons.

---

## LANE: sidebar-library

### Ports (React sources)
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/LibraryPopover.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/CreateTerminal.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/Decks.tsx`
- `/Users/sky/Develop/skymoore/theuth-rune/crates/desktop/ui/src/components/sidebar/Whiteboards.tsx`

### Owned files
- `rune-ui/src/sidebar/library_popover.rs`
- `rune-ui/src/sidebar/create_terminal.rs`
- `rune-ui/src/sidebar/decks.rs`
- `rune-ui/src/sidebar/whiteboards.rs`

### Seams to implement & call
- Implement all frozen symbols in `library_popover.rs` (`start`, `on_event`, `library_row`, `library_rail`), `create_terminal.rs` (`create_terminal_view`), `decks.rs` (`deck_status_dot`, `create_deck`), and `whiteboards.rs` (`create_whiteboard`, `create_note`).
- Keep `LibraryState`, `LibrarySubView`, and `UserTerminalItem` frozen `pub` fields untouched.
- Read decks from `s.sidebar.desks.decks` (do NOT duplicate `DeckList` fetching) and mesh nodes from `s.pickers.mesh`.

### RPCs & Events
- `crate::wire::methods::DocList` (`(Option<DocKind>, Option<u32>)` -> `Vec<DocSummary>`)
- `crate::wire::methods::DocCreate` (`(String, Option<String>, Option<String>)` -> `DocSummary`)
- `crate::wire::methods::DeckCreate` (`(Option<String>, Option<String>, Option<bool>, Option<String>, Option<String>)` -> `DeckDetail`)
- `crate::wire::methods::WhiteboardCreate` (`(Option<String>, Option<String>)` -> `WhiteboardCreated`)
- `crate::wire::methods::EngineShell` (`(Option<String>, Option<String>, Option<u16>, Option<u16>)` -> `EngineShell`)
- Events in `on_event`: `Event::DocumentChanged(_)` -> refresh `DocList`.

### States & tricky details
- **Trigger rows**:
  - `library_row` (expanded): `h(36.0)` nav row (`icons::landmark` `16px`, `"Library"`, hover `sidebar_row_actions`), clicking toggles `s.sidebar.library.open` and resets `subview = LibrarySubView::Main` (and triggers `DocList` if not loaded).
  - `library_rail` (collapsed): `36×36` icon button (`icons::landmark`), clicking toggles `s.sidebar.library.open` (`Side::Right`).
- **LibraryPopover (`w(296.0)`, `max_h(460.0)`, `Side::Right`)**:
  - **Main subview**:
    1. Search bar (`rune::text_input(&s.sidebar.library.query)`, placeholder `"Search library…"`, leading `icons::search`, clear `X` when non-empty).
    2. `"New"` quick-create grid/rows: `"New note"` (`icons::file_text` -> `create_note`), `"New deck"` (`icons::layout_dashboard` -> `create_deck`), `"New whiteboard"` (`icons::pen_tool` / `icons::shapes` -> `create_whiteboard`), `"New terminal"` (`icons::square_terminal` -> switches `subview = LibrarySubView::CreateTerminal` if multiple mesh nodes exist, or spawns local `EngineShell` directly). Show disabled/spinner state when `creating == true` and inline `error` banner if creation fails.
    3. `"Recent"` unified list: merges `s.sidebar.library.docs` (notes + whiteboards by `DocKind`), `s.sidebar.desks.decks` (with `deck_status_dot`), and `s.sidebar.library.user_terminals`, filtered case-insensitively by `query`, sorted by most recent, showing kind icon, truncated title, relative `ago`, and hover open-mode actions (click logs `"TODO: open <kind> <id>"` in `s.new_chat.status_notice` and closes popover).
    4. Empty search result (`"No matches"`) and loading (`loading_docs && docs.is_empty()`) states.
    5. Footer link `"Open Library →"` (logs stub notice and closes popover).
  - **CreateTerminal subview (`create_terminal.rs`)**:
    - Back button (`icons::arrow_left` + `"New terminal"`) returning to `LibrarySubView::Main`.
    - Lists `"This machine"` + online mesh peers from `s.pickers.mesh` with status dot; clicking invokes `EngineShell` on the chosen engine, appends to `s.sidebar.library.user_terminals`, sets status notice, and closes popover.
- **`deck_status_dot` (`decks.rs`)**: Map `DecksRuntimeState` variants cleanly to theme tokens (`Running` -> `t.status_success_fg`, `Starting`/`Degraded` -> `t.status_warning_fg`, `Error`/`Failed` -> `t.status_danger_fg`, `Stopped`/`Idle` -> `t.fg_tertiary` — inspect exact enum variants in `src/wire/types/`).
