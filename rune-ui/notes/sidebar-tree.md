# Lane Notes: `sidebar-tree`

## Owned files
- `rune-ui/src/sidebar/agent_tree.rs`
- `rune-ui/src/sidebar/subagent_row.rs`
- `rune-ui/notes/sidebar-tree.md`

## Frozen seams implemented
- `agent_tree.rs`:
  - `pub const TREE_CAP: usize = 5;`
  - `pub struct TreeState` — all 5 frozen `pub` fields (`expanded_roots`, `show_all_roots`, `agents_by_root`, `costs_by_root`, `loading_roots`) kept untouched; added private helpers (`fetch_seq`, `observed_costs`, `last_ago_tick_ms`, `now_ms`).
  - `pub fn toggle_tree(s: &mut State, root_id: &str)`
  - `pub fn fetch_tree(s: &mut State, root_id: String)`
  - `pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx)`
  - `pub fn poll(s: &mut State, now_ms: u64) -> bool`
  - `pub fn agent_tree_row(s: &State, t: Tok, dark: bool, root_id: &str) -> El` (no `Cx` parameter, safe inside `El::virtual_rows`)
- `subagent_row.rs`:
  - `pub fn subagent_row(s: &State, t: Tok, _dark: bool, agent: &AgentInfo, cost: Option<&CostBucket>, depth: usize) -> El` (no `Cx` parameter, safe inside `El::virtual_rows`)

## Assumptions about other lanes
- **`sidebar-store` (`store.rs`, `session_tree.rs`)**:
  - `store::rebuild_rows(s)` reads `s.sidebar.tree.expanded_roots` and emits `Row::AgentTree { root_id }` directly after each expanded root's `Row::Session`, bumping `s.sidebar.store.rows_version`.
  - `s.sidebar.store.rows_version` is passed to `El::virtual_rows_version` by `sidebar-list`, so bumping `s.sidebar.store.rows_version` whenever `list_agents` / `session_cost` / `observed_costs` resolve, `"Show more"` / `"Show less"` toggles, `ObservedChildChanged` patches in place, `SessionDeleted` prunes a child, or `poll` advances the age tick forces `El::virtual_rows` to re-render and re-measure variable-height `Row::AgentTree` blocks.
  - `s.sidebar.store.now_ms` is seeded in headless snapshot scenes for deterministic relative timestamps (`effective_now_ms` falls back to `store.now_ms`, then `composer_meta::money::now_ms()`).
  - **Naming discrepancy**: the lane brief mentioned `store::root_of`, whereas `CONTRACT.md` and the frozen skeleton define `root_of`, `open_target`, and `row_machine_name` in `crate::sidebar::session_tree`. This lane calls `crate::sidebar::session_tree::{root_of, open_target, row_machine_name}`.
  - Because `sidebar/mod.rs` calls `store::on_event` before `agent_tree::on_event`, `SessionDeleted` may already have removed the deleted session from `s.sidebar.store.sessions`. `find_expanded_root` and `SessionDeleted` handling therefore check both `session_tree::root_of` and cached `s.sidebar.tree.agents_by_root`.
- **`sidebar-item` (`indicators.rs`)**:
  - `thinking_indicator(size: f32, color: Color) -> El` and `pulse_dot(size: f32, color: Color) -> El` match the frozen signatures and are reused directly for live theuth running rows and watch-only `Running` dots.
- **`sidebar-shell` (`chrome.rs`)**:
  - `sidebar_popout_button(t: Tok, key: &str, session_id: String) -> El` renders a `24×24` button with `.group_opacity(0.0, 1.0)` driven by its nearest ancestor `.hover_group()`. `subagent_row` wraps the row and pinned popout sibling (`pin(None, Some(2.0), Some(4.0), None)`, vertically centered in the 28 pt row) inside a single `.hover_group()` so clicking popout never triggers row navigation.
- **`sidebar-list` (`session_list.rs`)**:
  - Dispatches `Row::AgentTree { root_id, .. }` to `agent_tree::agent_tree_row(s, t, dark, &root_id)` inside `El::virtual_rows` and tracks `s.sidebar.store.rows_version`.
- **Surface 1 (already built)**:
  - Reuses `crate::app::{Route, State, navigate}`, `crate::composer_meta::model_label::model_labels`, `crate::composer_meta::money::{ago, cost_short, cost_title, format_cents, now_ms}`, `crate::new_chat::pickers::harness_glyph::{HarnessKey, harness_glyph, harness_key}`, `crate::icons::{check, eye, git_fork}`, `crate::theme::{Tok, font, text_px, text_xs_mono, weight}`, and `s.rpc.call::<methods::{ListAgents, SessionCost}>`.

## Key decisions
- **Request fencing**: `fetch_seq: BTreeMap<String, u64>` prevents stale out-of-order `ListAgents` / `SessionCost` callbacks from overwriting newer fetches for the same root.
- **Metered observed child cost (`WatchCostCell`)**: when `ListAgents` resolves, any child with `observed.cost_rule == CostRule::Counted` triggers `SessionCost((child_id,))` and caches it in `TreeState::observed_costs`, matching `WatchCostCell` in `ObservedBar.tsx`.
- **Per-branch `"Show more (N)"` / `"Show less"`**: `show_all_roots` stores the expanded parent id (`root_id` for top-level children, or a nested parent's id for grandchildren), preserving the open session and its ancestor chain via `with_ancestors` even when capped at `TREE_CAP = 5`.
- **Compact relative age + `money::ago` tooltip**: `AgentTree.tsx` displays compact `12s` / `3m` / `2h` / `5d` inline in the 28 pt row while `composer_meta::money::ago` formats `"3 min ago"` / `"just now"`. We render compact `age_short` inline for exact visual parity and attach `composer_meta::money::ago` as the `.help(...)` tooltip.
- **Zero-dependency RFC 3339 parser**: `parse_iso_ms` parses ISO-8601 / RFC 3339 timestamps using Howard Hinnant's `days_from_civil` without adding external date crates.
- **Rune `shrink` semantics**: Rune elements default to `flex-shrink: 0` (`El::shrink()` takes 0 args and sets `flex-shrink: 1`). All trailing badges keep default non-shrinking behavior; only the short model label opts into `.shrink().min_w(0.0).max_w(112.0).truncate()`.

## Crate dependencies needed
- None. Uses only existing dependencies in `rune-ui/Cargo.toml` (`rune`, `serde`, `serde_json`).

## Unported / deferred items (outside Surface 2 scope)
- **`tick` broadcast checkbox mode** (`AgentTree.tsx` lines 65–72, 130–145): used only by the broadcast composer modal (`components/chat/BroadcastDialog.tsx`), not rendered inside the left sidebar (`SessionList.tsx` never passes `tick`).
- **Checked-out `taskLabel` chip on stream rows** (`useTasks()` in `AgentTree.tsx` lines 40, 187–188): requires a tasks store (`list_tasks`) not yet ported in `State`.
- **Split-pane drag (`useSessionDrag`)**: drag-to-split-pane is not yet ported in Surface 2 (`SidebarPopoutButton` click still sets the `TODO` status notice from `chrome.rs`).
