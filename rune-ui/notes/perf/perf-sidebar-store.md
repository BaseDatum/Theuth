# Performance Pass Notes — `perf-sidebar-store`

## Scope
Owned files modified:
- `rune-ui/src/sidebar/session_tree.rs` (990 lines)
- `rune-ui/src/sidebar/store.rs` (966 lines)
- `rune-ui/src/sidebar/prefs.rs` (222 lines)
- `rune-ui/src/sidebar/agent_tree.rs` (980 lines)

## Audit Sites & Extra Sites Fixed

### 1. `src/sidebar/session_tree.rs:59-93,115-260` (`stall`, `commit-over-budget`)
- Implemented the frozen `SessionIndex` struct (`CONTRACT.md § P.3.3`) with single-pass `O(N)` `SessionIndex::build(sessions: &[SessionSummary]) -> Self`, precomputing:
  - `by_id: HashMap<String, usize>`
  - `root_of: HashMap<String, String>` (amortized `O(N)` with acyclic path compression and exact cycle-termination semantics)
  - `open_target: HashMap<String, String>` (proxy -> mirrored remote root)
  - `mirrored_root_to_proxy: HashMap<String, String>` (remote root -> proxy)
  - `root_chats: HashSet<String>`
  - `subtrees: HashMap<String, Vec<String>>`
- Exposed all frozen public methods (`build`, `get`, `root_of`, `open_target`, `is_root_chat`, `subtree`, plus `len`/`is_empty`) and `pub(crate)` helpers (`contains_id`, `index_of`, `proxy_for_remote_root`, `mirrored_remote_of`).
- Implemented frozen `active_roots_with_index` and `build_rows_with_index` (`CONTRACT.md § P.3.3` exact parameter order) in `O(N)` total time with `O(|active_ids|)` `running_elsewhere`, zero-clone `HashMap<Option<&str>, Vec<&SessionSummary>>` project bucketing, and a single `start_of_today` calculation via `crate::bg::local_utc_offset_ms(effective_now_ms as i64)`.
- Preserved all legacy public functions (`is_root_chat`, `open_target`, `root_of`, `subtrees`, `active_roots`, `build_rows`, `finished_subagent_count`, `is_session_running`, `row_machine_name`) intact and delegating cleanly to `SessionIndex` / `*_with_index` (upgrading internal `RemoteMirrors` and `finished_subagent_count` maps from `BTreeMap`/`BTreeSet` to `HashMap`/`HashSet`).

### 2. `src/sidebar/session_tree.rs:691,726` (`stall` — Owner Warning #5: 28 ms poll block)
- Removed all `std::process::Command` subprocess forks (`date +%z` and `date +%Z`) from `session_tree.rs`.
- `build_rows_with_index` calls `crate::bg::local_utc_offset_ms(effective_now_ms as i64)` directly (DST-accurate and zero-subprocess via `localtime_r`, deterministic `0` in headless mode).
- `pub(crate) fn local_utc_offset_ms() -> i64` delegates to `crate::bg::local_utc_offset_ms(crate::composer_meta::money::now_ms() as i64)` (keeping the 0-arg signature for 4 external callers: `src/session/describe.rs:42`, `src/session/job_card.rs:2357`, `src/status/model.rs:348`, `src/sidebar/session_meta_chips.rs:204`).
- `pub(crate) fn local_tz_abbr() -> &'static str` delegates to `crate::bg::local_tz_abbr()` (deterministic `"UTC"` in headless mode; zero forks).

### 3. `src/sidebar/store.rs:351-425` (`stall` — Owner Warning #4: 2,283 ms update block)
- Added frozen cached fields on `StoreState`: `pub index: SessionIndex`, `pub active_roots: BTreeSet<String>`, `pub rail_rows: Vec<Row>`, `pub rail_elsewhere: usize`, plus private staleness/timer bookkeeping (`sessions_gen`, `indexed_gen`, `indexed_archived_count`, `next_linger_expiry_ms`).
- Fixed `effective_lingering_map` to resolve each session's root via `O(1)` `index.root_of(&sess.id)` instead of `O(N log N)` `session_tree::root_of(&sess.id, sessions)` (eliminating the `O(N^2 log N)` 2.28 s stall).
- Migrated `refresh_sessions` (`ListSessions`) to `s.rpc.call_map::<ListSessions, _>` so `SessionIndex::build(&list)` and `archived_count` run on the `theuth-rpc` worker thread; the UI closure retains live sets via `O(1)` `index.contains_id` (eliminating a 4,874-entry `BTreeSet` allocation), swaps `sessions`/`index`, calls `rebuild_rows(s)`, and arms/cancels `bg::wake_keys::SIDEBAR_LINGER`.
- Updated `rebuild_rows(s)` to check index staleness via `ensure_index_full` (rebuilding `index` ONLY when `sessions` actually mutated — catching `sessions_gen`, length, first/last ID, and `archived_count` mutations from external callers like `scenes.rs`, `select_bar.rs`, and `session_menu.rs`), then compute `active_roots`, `effective_lingering`, `(rows, running_elsewhere)`, and uncollapsed `(rail_rows, rail_elsewhere)` once via `active_roots_with_index` and `build_rows_with_index`.
- **Extra sites fixed in `store.rs`**:
  - `SessionMetadataChanged`: replaced `O(N^2 log N)` loop calling `session_tree::root_of(&x.id, sessions)` with `O(1)` `s.sidebar.store.index.root_of(&x.id)`.
  - `TurnStarted`/`TurnResumed`, `TurnFinished`/`TurnSuspended`/`Error`, `SessionActivityChanged`, `transition_live_activity`: replaced `session_tree::root_of` with `O(1)` `index.root_of`.
  - `TitleChanged`, `SessionOwnerChanged`, `ObservedChildChanged`, `set_running`, `transition_live_activity`: replaced linear `sessions.iter().find` / `sessions.iter_mut().find` with `O(1)` `index.get` / `find_session_mut` (`index.index_of`). `TitleChanged` bumps `sessions_gen` if the `autoresearch-` study prefix changes so `is_root_chat` stays exact.

### 4. `src/sidebar/store.rs:327-348` (`idle-draw`)
- Preserved `pub fn poll(s: &mut State, now_ms: u64) -> bool` signature unchanged and added frozen `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>` (consumed by `sidebar/mod.rs` to arm/cancel `bg::wake_keys::SIDEBAR_LINGER`).
- Tracks `next_linger_expiry_ms` from `effective_lingering` so persisted `finished_at` lingers also wake and expire accurately, and returns `None` when headless or when no linger expiry or visible sidebar rows exist.

### 5. `src/sidebar/prefs.rs:108,157,179-180` (`first-frame`, `stall`)
- Implemented frozen `pub fn hydrate_async()` (`CONTRACT.md § P.3.3`): no-op in headless mode; otherwise dispatches `crate::bg::read_file_then(path, |s, res, tx| { ... apply_prefs(s, prefs); ... tx.instant(); })`, calling `tx.live_only()` when missing/unparseable, and rebuilding rows + re-syncing `SIDEBAR_LINGER` if `sessions` have already loaded.
- Preserved `pub fn load() -> UiPrefs` and `pub fn hydrate_state(s: &mut State)` for tests (delegating to shared `parse_prefs` and `apply_prefs`).
- Rewrote `pub fn save_state(s: &State)` to serialize `UiPrefs` to `Vec<u8>` and dispatch `crate::bg::write_file_atomic(path, json)` — zero main-thread `std::fs` calls.

### 6. `src/sidebar/agent_tree.rs:226-265` (`idle-draw`, `commit-over-budget`)
- Preserved `pub fn poll(s: &mut State, now_ms: u64) -> bool` signature unchanged (gating on sidebar visibility and resetting `last_ago_tick_ms = 0` when collapsed) and added frozen `pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64>` for `bg::wake_keys::SIDEBAR_AGENT_AGO`.
- Armed/cancelled `bg::wake_keys::SIDEBAR_AGENT_AGO` directly inside `fetch_tree`'s `ListAgents` callback when agent snapshots land.
- Eliminated `O(N)` session scans and 4,874-entry `HashMap` allocations in `agent_tree_row`, `render_branch`, `capped_tree`, `rank_agent`, and `fallback_agents_from_sessions`:
  - Removed per-frame `by_session_id` `HashMap` and `build_mirrors(sessions)` full scan; replaced with `O(1)` `s.sidebar.store.index.get(...)` and `index.proxy_for_remote_root(...)` (with transparent unindexed fallback only when `index.len() != sessions.len()`).
  - Updated `fallback_agents_from_sessions` to iterate only `index.subtree(root_id)` (`O(|subtree|)`) for active roots.
  - Eliminated redundant second `capped_tree` sort pass when computing `can_collapse` in `render_branch`.
- **Extra site fixed in `agent_tree.rs`**: `find_expanded_root` (called on `AgentEvent` notifications) now uses `O(1)` `s.sidebar.store.index.root_of(id)` instead of `O(N log N)` `session_tree::root_of`.

## Key Decisions
1. **`local_utc_offset_ms()` 0-arg signature preserved**: Four external files outside our lane (`src/session/describe.rs:42`, `src/session/job_card.rs:2357`, `src/status/model.rs:348`, `src/sidebar/session_meta_chips.rs:204`) call `session_tree::local_utc_offset_ms()` with 0 args. Keeping the 0-arg wrapper delegating to `crate::bg::local_utc_offset_ms(crate::composer_meta::money::now_ms() as i64)` avoids cross-lane signature breaks while `build_rows_with_index` passes `effective_now_ms as i64` directly for DST accuracy.
2. **`rail_rows` lingering input (`&s.sidebar.store.lingering`)**: Pre-pass `rail.rs:219` passed `&s.sidebar.store.lingering` (rather than `&effective_lingering`) when building uncollapsed rail rows. In `scenes.rs`, `sess-03b` has `finished_at` 35 minutes before `SCENE_NOW_MS` while `s.sidebar.store.lingering` is empty; passing `&s.sidebar.store.lingering` for `rail_rows` guarantees 0 visual diffs on `scene_sidebar_rail` and `scene_sidebar_rail_popover` against pre-pass baselines.
3. **External `sessions` mutation staleness guard (`ensure_index_full`)**: Headless scenes (`scenes.rs:368`), bulk deletes (`select_bar.rs:110`, `session_menu.rs:949`), and archive toggles (`session_menu.rs:914,1037`) mutate `s.sidebar.store.sessions` directly before calling `store::rebuild_rows(s)`. `ensure_index_full` detects length, boundary-ID, `sessions_gen`, and `archived_count` changes and rebuilds `SessionIndex` automatically so scenes and external mutations stay 100% consistent.

## Deviations
- None. All frozen signatures in `CONTRACT.md § P.3.3` and `§ P.3.4` are implemented verbatim and verified against sibling lanes (`perf-sidebar-indicators`, `perf-sidebar-rail`, `perf-rpc-host`).

## Required Integrator Edits Outside Owned Files
- None.
