# Lane Notes: `session-header`

## Owned Files
- `rune-ui/src/session/header.rs` — 52 px `Header`, inline rename, mineral project badge, mode/memory/stream/watching/owner/loadout/presence/shared/pending chips, search button, `PopoutButton`, compact `HeaderMenu`, `SessionMenu` (`⋯`), Close pane button, and right-side `Sheet` + dialog hosts.
- `rune-ui/src/session/header_menu.rs` — `SessionMenu` (`⋯` dropdown with grouped actions, Approvals radio submenu, Agent messaging checkbox, Move to peer submenu, Wide layout checkbox, Compact submenu, Undo/Redo/Harvest/Open in CLI, Archive/Archive finished subagents/Delete), `RenameDialog`, `DeleteDialog`, inline header rename helpers, and compact `HeaderMenu` (`MenuRow` + chevron popover).
- `rune-ui/src/session/memory_panel.rs` — `MemoryPanel` (`Facts` / `Episodes` / `Epochs` tabs, harvester status chip, mode selector, `LedgerStatus`, `TailBar`, fractal `LineNode` zoom tree, recall/fold/pause/retry/backfill controls, view/tail size controls, compactor model/effort reset, `MemoryFooter`) plus `view_memory_badge` for `Header`.
- `rune-ui/src/session/loadout.rs` — `LoadoutPanel`, `LoadoutHost` (`view_loadout_chip`), and `RestartDialog` (active profiles, extra/never tool overrides, profile selection toggles, restart confirmation).
- `rune-ui/src/session/sheets.rs` — `ToolsSheet` (`Categories` / `Builtins` / `MCP servers` tabs, overrides & reset), `MessagingSheet` (session messaging switch, peer scope toggles, peer tree), and `JobsSheet` (`All` / `Running` / `Failed` / `Finished` filter pills, expandable tail preview, pagination, cancel).
- `rune-ui/src/session/context_view.rs` — `ContextViewBody` (proportional stacked `WindowBar` with interactive legend filtering, role filter pills, `BlockCard` with 3 px accent rail, raw/pretty toggle, pagination, copy, `RemoveContext` for `seq`-backed entries) and `PromptViewBody` (line-numbered syntax-tinted system prompt).
- `rune-ui/src/session/banners.rs` — `view_stack` rendering all 10 banners (`PauseAllBanner`, `PrivateStrip`, `SharedBanner`, `AgentTileBanner`, `CommunicationNotice`, `FallbackNotice`, `OrphansBanner` + `OrphansSheet`, `ResumeBanner`, `OwnerOfflineCard`, `UnreachableCard`).

## Frozen Seams Implemented
- `header::view(s, cx, session_id, pane_leaf, first, read_only) -> El`
- `header_menu::view(s, cx, session_id) -> El`
- `memory_panel::view(s, cx, session_id) -> El`
- `loadout::view(s, cx, session_id) -> El`
- `sheets::view_tools_sheet(s, cx, session_id) -> El`
- `sheets::view_messaging_sheet(s, cx, session_id) -> El`
- `sheets::view_jobs_sheet(s, cx, session_id) -> El`
- `context_view::view_context(s, cx, session_id) -> El`
- `context_view::view_prompt(s, cx, session_id) -> El`
- `banners::view_stack(s, cx, session_id) -> El`

## Design Decisions & Assumptions

1. **Module-Local Caches for Frozen `SessionState` / `SessionSlice`**
   - Because `rune-ui/src/session/mod.rs` is frozen across parallel lanes, rich RPC responses and panel-local UI state (e.g. `SessionMemory`, `SessionKnowledgeHarvester`, `SessionContextView`, `SessionContextBreakdown`, `SessionEffectiveTools`, `SessionLoadout`, `SessionOrphans`, `ApprovalsState`, `CommunicationState`, `JobSummary` lists, expanded zoom nodes, filter tabs, active inline/dialog rename target) are held in module-local `OnceLock<Mutex<...>>` stores inside each owned module.
   - Whenever an async RPC callback or local control updates a module cache, it toggles a hidden `s.ui.toggle("session/.../rev/{session_id}")` key (which is read during `view`) so Rune immediately invalidates and repaints the view tree.
   - Each module exposes `seed_*` helpers (`banners::seed_orphans`, `banners::seed_share_ids`, `context_view::seed_context`, `memory_panel::seed_memory`, `memory_panel::seed_harvester`, `loadout::seed_loadout`, `sheets::seed_jobs`, `sheets::seed_communication`, `header_menu::seed_approvals`, `header_menu::seed_communication`) so headless `s3-scenes` and tests can populate rich deterministic states without a live engine.

2. **Decoupling Invariant (`trellis`)**
   - Zero files in `rune-ui/src/session/` import `trellis`.
   - `header.rs` calls `crate::panes::popout_button::view_with_close` (using `crate::panes::PopoutTarget::Session`) and `crate::panes::lib_panes::close_leaves` for the multi-pane close button (`s.panes.leaves.len() > 1`), neither of which leaks `trellis` types into `session`.

3. **Window Drag Region**
   - In `header.rs`, `.window_drag()` is attached **exclusively** to the empty `grow(1.0)` spacer between the title/project/mode group and the right-hand chips/controls. The double-clickable title, sidebar toggle, chips, search button, popout button, compact chevron, `⋯` menu, and close-pane button all receive pointer presses cleanly.

4. **Shared `TextEdit` for Header Rename**
   - Inline header rename (double-click on title) and `RenameDialog` (from `⋯` → Rename) reuse `s.sidebar.item.edit_title` (disengaging `s.sidebar.item.editing_id = None` on activation so sidebar and header never simultaneously mount inputs bound to the same `TextEdit`). Both commit via `methods::RenameSession` and optimistically update `s.session.slices[session_id].title` and `s.sidebar.store.sessions`.

5. **Cross-Lane Integration Points**
   - `crate::status::view_stream_header_pills(s, cx, session_id)` (lane `status-streams`) is called directly in the full-tier header bar.
   - `crate::session::peers::view_presence_chip(s, cx, session_id)` and `crate::session::share_chat::{view_dialog, refresh_shares}` (lane `session-peers-share`) are called from `header.rs` and `header_menu.rs`.
   - `crate::sidebar::session_menu::{toggle_pin_session, toggle_archive_session, delete_session_now, archive_finished_subagents, take_session}` and `crate::sidebar::open_in_cli::{can_open_in_cli, open_in_cli}` (Surface 2) are reused directly without duplication.
   - `OpenSheet::HeaderMenu`: `header_menu::view` opens its dropdown when either `s.ui.is_open(&session_menu_key(session_id))` OR `s.session.open_sheet == Some((session_id, OpenSheet::HeaderMenu))`, allowing headless scenes (e.g. `session-header-panels`) to open the menu purely through `State`.

6. **Crate Dependencies Needed**
   - None beyond crates already in `rune-ui/Cargo.toml` (`rune`, `serde_json`, `std`).

## Open Items for Integrator
- **Approvals Sheet**: React `Header.tsx` mounts `<ApprovalsSheet>` when clicking the pending approvals pill (`●N`). Since `session-approvals` owns `approval_card.rs` (inline cards) and there is no frozen `OpenSheet::Approvals` variant, clicking the pending approvals pill currently opens `OpenSheet::Tools`. If a dedicated Approvals sheet is added during integration, swap that one handler in `header.rs`.
- **Global Search Modal**: In compact `HeaderMenu`, clicking `"Search chats"` currently sets `s.new_chat.status_notice` (matching Surface 1's `new_chat/search_trigger.rs`); wire it to the global command/search dialog once Surface 4 lands.
- **Unported Auxiliary Header Dialogs**: `CostDialog`, `TerminalViewer`, `BrowserLive`, and `CodeMapSheet` are out of scope for `session-header` (owned by other surfaces/lanes) and are not mounted in `header.rs`.
- **System Prompt Sheet Key**: Because `OpenSheet` does not have a `Prompt` variant, `System prompt` uses `s.ui.open(header_menu::prompt_sheet_key(session_id))` and is hosted inside `header::view_header_sheets`.
- **Live Event Invalidation**: Calling `memory_panel::fetch_memory`, `loadout::fetch_loadout`, `context_view::fetch_context`, or `sheets::fetch_*` on relevant wire events (`EndlessChanged`, `TitleChanged`, `JobChanged`, etc.) in `session/reduce.rs` can be wired by the integrator if live push updates while a sheet is open are desired.
