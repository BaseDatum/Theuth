# Lane Notes: `sidebar-store`

Owned files:
- `rune-ui/src/sidebar/store.rs`
- `rune-ui/src/sidebar/session_tree.rs`
- `rune-ui/src/sidebar/selection.rs`
- `rune-ui/src/sidebar/linger.rs`

## Crate Dependencies
- None added. Uses only existing workspace dependencies (`rune`, `std::collections::{BTreeMap, BTreeSet}`) and existing crate modules (`crate::app`, `crate::composer_meta::money::now_ms`, `crate::new_chat::pickers::{Lens, MAIN_ID}`, `crate::sidebar::*`, `crate::wire::*`).
- Pure-Rust RFC-3339 / ISO-8601 timestamp parsing (`parse_iso_ms`) and civil-date math (`days_from_civil`) are implemented directly in `session_tree.rs` to avoid needing `chrono` or `unsafe` FFI.

## Assumptions About Other Lanes
1. **`sidebar-spaces` (`crate::sidebar::workspaces::active_lens(s)`)**:
   - `store::rebuild_rows(s)` calls `crate::sidebar::workspaces::active_lens(s)` and assumes it returns the active `Lens` (falling back to synthesized `Lens::main_lens()` with `id == MAIN_ID`, `projects == None`) without panicking even before `workspaces_list` resolves or in headless fixture scenes.
   - `workspaces::switch_space` and `workspaces::on_event` should call `store::rebuild_rows(s)` after updating `s.pickers.active_lens_id` / `s.pickers.lenses` (note: `store::on_event` also rebuilds rows on `Event::AgentWorkspaces(_)` and `Event::AgentProjects(_)`).
2. **`sidebar-list` (`crate::sidebar::session_list::ListState`)**:
   - Reads `s.sidebar.list.collapsed_projects` (using `""` as the key for the `Ungrouped` bucket, matching `ListState` doc comments and React's `SessionList.tsx`) and `s.sidebar.list.archived_open`.
   - Mutates `s.sidebar.list.selected_ids` and `s.sidebar.list.anchor_id` when a session is deleted (`Event::AgentEvents(AgentEvent::SessionDeleted { .. })`) or disappears from a `ListSessions` snapshot.
   - Assumes `session_list.rs` passes `s.sidebar.store.rows_version` to `El::virtual_rows_version` and uses `Row::key` verbatim so `strict_keys(true)` holds across sections.
3. **`sidebar-tree` (`crate::sidebar::agent_tree::TreeState`)**:
   - Reads `s.sidebar.tree.expanded_roots` inside `rebuild_rows(s)` to emit `Row::AgentTree { key: "tree:{section}:{id}", root_id }` directly beneath each expanded root session row.
   - Removes deleted session ids from `s.sidebar.tree.expanded_roots` on `SessionDeleted`.
   - Assumes `agent_tree::toggle_tree` calls `store::rebuild_rows(s)` after mutating `expanded_roots`.
4. **`sidebar-scenes` (`crate::sidebar::scenes`)**:
   - `StoreState::default()` leaves `loading: false` so headless scenes that seed `s.sidebar.store.sessions` directly without calling `store::start(s)` render immediately rather than showing a loading spinner. `store::start(s)` and `store::refresh_sessions(s)` set `loading = true` when `!has_loaded && sessions.is_empty()`.
   - `rebuild_rows(s)` respects a non-zero `s.sidebar.store.now_ms` (allowing deterministic `Today` / `Yesterday` / `Previous 7 days` / `Older` buckets in headless scenes) and falls back to `crate::composer_meta::money::now_ms()` when `now_ms == 0`.
5. **Surface 1 (`crate::app::navigate` and `crate::new_chat::pickers`)**:
   - `crate::app::navigate` already removes `id` from `s.sidebar.store.unread` when navigating to `Route::Session(id)`.
   - `store::on_event` checks `matches!(&s.route, Route::Session(cur) if cur == session)` before inserting into `s.sidebar.store.unread` on `TurnFinished` / `TurnSuspended` / `Error`.
   - Reads project order from `s.pickers.projects: Vec<Project>`.

## Design Decisions & Differences from React Source
1. **Lingering duration (`linger.rs`)**:
   - React's `crates/desktop/ui/src/lib/sidebar-linger.ts` supports a configurable hours preference (`LINGER_DEFAULT_HOURS = 4`, backed by `localStorage` and `SessionSummary.finished_at`).
   - Per `CONTRACT.md` and the frozen `linger.rs` seam (`pub const LINGER_MS: u64 = 8_000;`), Rune implements the 8-second lingering window keyed by `root_id -> expires_at_ms` in `StoreState::lingering`, pruned on every `store::poll(s, now_ms)` tick.
2. **Calendar day bucketing (`day_group` in `session_tree.rs`)**:
   - React uses local browser midnight (`new Date(now).setHours(0, 0, 0, 0)`). Because `rune-ui` has `#![forbid(unsafe_code)]` and no `chrono`/`time` dependency in `Cargo.toml`, `day_group` uses UTC midnight boundaries (`(now_ms as i64).div_euclid(86_400_000) * 86_400_000`). If local timezone offsets are desired later, a small UTC-offset helper or crate can replace `start_of_today` cleanly.
3. **Project bucket ordering in `build_rows`**:
   - Per the lane brief, named project buckets are emitted in `s.pickers.projects` list order first, followed by any remaining implicit project names present on sessions in first-seen (newest-updated) order, with `Ungrouped` (`None`) last. When no session in the unpinned/non-archived set has a project, project headers are omitted and flat time-group headers (`Today`, `Yesterday`, `Previous 7 days`, `Older`) are emitted directly (matching `SessionList.tsx`).
   - Every `Row::key` carries its section prefix (`hdr:active`, `active:{id}`, `hdr:pinned`, `pinned:{id}`, `proj:{name}`, `hdr:day:{proj}:{label}`, `sess:{id}`, `tree:{section}:{id}`, `archived:toggle`, `arch:{id}`) so keys never collide under `strict_keys(true)`.
4. **Idempotent `PendingCounts` tracking in `store.rs`**:
   - Because `ApprovalResolved` and `AskResolved` wire events carry only `id` (not `session`), `StoreState` tracks private per-session ID sets (`job_ids`, `pty_ids`, `reminder_ids`, `approval_ids`, `ask_ids`) plus reverse maps (`approval_to_session`, `ask_to_session`).
   - Reconciling `ListLiveCounts` replaces `job_ids` / `pty_ids` / `reminder_ids` while preserving live `approval_ids` / `ask_ids`; `StreamControl::PendingPrompts` replaces `approval_ids` / `ask_ids` while preserving live job/PTY/reminder sets.
5. **Streaming delta throttling**:
   - High-frequency `TextDelta` / `ReasoningDelta` events only call `rebuild_rows(s)` when the session's `LiveActivity`, `running` flag, or lingering status actually changes, preventing unnecessary virtualizer invalidations on every streamed token.
6. **Non-sidebar slices of `store/sessions.ts` & `store/reduce.ts`**:
   - Transcript entries, composer drafts, streaming message buffers, tool-call cards, advisor transcripts, and pane-splitting state belong to Surface 3+ (chat/transcript views) and are intentionally omitted from `sidebar/store.rs`.
   - `poll(s, now_ms)` initializes `last_tick_ms = now_ms` on its first invocation (returning `false` unless lingering entries were pruned) and ticks `rebuild_rows(s)` every 30s thereafter so relative `ago` chips stay fresh while honoring Rune's rule that `poll` returns `true` only on visible change.
