# Lane Notes: `sidebar-desks`

Owned files:
- `rune-ui/src/sidebar/desks.rs`
- `rune-ui/src/sidebar/pinned_decks.rs`

React sources ported:
- `crates/desktop/ui/src/components/sidebar/Desks.tsx`
- `crates/desktop/ui/src/components/sidebar/PinnedDecks.tsx`
- `crates/desktop/ui/src/lib/desks.ts`
- `crates/desktop/ui/src/components/decks/DeckPinIcons.ts`

## Crate Dependencies Needed

None. Uses only dependencies already present in `rune-ui/Cargo.toml` (`rune`, `std`).

## Wire-Type Reconciliations vs Lane Brief Summary

1. **`DeckSummary` (`wire/types/decks.rs`)**:
   - The lane brief mentioned `deck.pinned`, `pin_order`, and `updated_at`, while the generated wire struct actually exposes `pin: Option<DeckPin>` (`DeckPin { color: Option<String>, icon: String, label: Option<String>, order: i64 }`), `updated_ms: i64`, `state: DecksRuntimeState`, `active_rev: Option<u64>`, and `pending_rev: Option<u64>`.
   - `sort_pinned_decks` filters `d.pin.is_some()` and sorts by `pin.order` ascending, case-insensitive effective display label (`pin.label` if non-empty else `title`), then `id` ascending — matching `sortPinnedDecks` in `DeckPinIcons.ts` and the frozen skeleton doc comment.
2. **`AgentSummary` (`wire/types/roster.rs`)**:
   - Agent identity lives under `file: RosterAgentFile` (`file.name`, `file.title`, `file.roles: Option<Vec<String>>`), with `desk: Option<String>` and `status: AgentStatus`.
   - `AgentSummary` does not carry a per-agent accent color on the wire; tiles tint the monogram with `t.sidebar_foreground` / `t.sidebar_accent_foreground` (and `t.status_success_fg` while `opening_agent == Some(name)`), matching `Desks.tsx`.
3. **`StreamControl::Lagged(_)` (`wire/types/rpc.rs`)**:
   - Tuple variant (not struct variant); `on_event` refreshes both `agents` and `decks` on stream lag.
4. **RPC method signatures (`wire/methods.rs`)**:
   - `AgentsList`: `()` -> `Vec<AgentSummary>`
   - `DeskOpen`: `(String,)` -> `SessionId`
   - `DeckList`: `(Option<u32>,)` -> `Vec<DeckSummary>` (called with `(Some(50),)` matching `useDecksList(50, true)`)
   - `DeckPinSet`: `(String, bool, Option<String>, Option<String>, Option<String>, Option<i64>)` -> `DeckSummary` (called with `(deck_id, false, None, None, None, None)` for Unpin, with optimistic local removal and rollback on RPC error)

## Cross-Lane Seams & Assumptions

- **`sidebar-shell` (`chrome.rs`, `app_sidebar.rs`)**:
  - Calls `crate::sidebar::chrome::sidebar_nav_row` for expanded pinned deck rows (`h(36.0)` nav row) and `crate::sidebar::chrome::sidebar_popout_button` for the `DeskTree` header pop-out button.
  - Did not call `chrome::sidebar_row_actions` in `pinned_decks_rows` because its frozen signature takes `&'static str` for `path`/`title` (static nav rows); instead, `pinned_decks_rows` mounts a pinned sibling `⋯` button (`size(24.0, 24.0)`) inside the shared `.hover_group()` wrapper (matching `chrome::sidebar_nav_item` + `new_chat_on_menu` so clicking `⋯` never triggers `nav_row`'s `on_press` and avoids nested `button` roles).
  - Reads `s.sidebar.shell.open` to ensure the expanded row dropdown and the collapsed rail dropdown never both mount simultaneously for the same `deck_menu_id`.
  - Reads/writes `s.sidebar.shell.active_nav_stub` (`Some("deck:{id}")`) when clicking a pinned deck so active styling works while the Deck view surface is unported.
- **`sidebar-library` (`decks.rs`)**:
  - Reuses `crate::sidebar::decks::deck_status_dot(t, state) -> Color` inside `deck_live_dot(t, deck) -> Option<(Color, &'static str)>` so `Stopped`/`Paused` decks hide the dot unless `pending_rev.is_some() && active_rev.is_none()` (matching `Decks.tsx`).
- **`sidebar-tree` (`agent_tree.rs`)**:
  - Calls `fetch_tree(s, desk_id)` when opening a desk via `open_desk`.
  - Delegates `DeskTree` body rendering to `crate::sidebar::agent_tree::agent_tree_row(s, t, dark, desk_id)` whenever `s.sidebar.tree.agents_by_root` has an entry or `loading_roots` contains `desk_id`.
  - Falls back to rendering filtered child sessions from `s.sidebar.store.sessions` (`fallback_desk_sessions`) when `agents_by_root` has not yet been populated (e.g. static scenes or before `list_agents` resolves).
- **`sidebar-store` (`store.rs`, `session_tree.rs`)**:
  - Reuses `crate::sidebar::session_tree::{subtrees, is_session_running}` and `crate::sidebar::store::refresh_sessions`.
  - Reads `s.sidebar.store.{sessions, activities, pending}`.
- **Surface 1 (`new_chat/pickers/project_style.rs`, `app.rs`, `ui/`)**:
  - `deck_pin_color` strips an optional `"project-"` prefix, resolves via `project_style::resolve_color_key`, and maps via `project_style::color_for`, returning `None` when unset or unrecognized.
  - Writes non-panicking TODO / RPC error notices to `s.new_chat.status_notice`.
  - Uses `crate::app::navigate(s, Route::Session(id), tx)` on desk open and `DeskTree` header / fallback row clicks.

## Parity Decisions & Open Items

1. **Agents section header**: Styled per `CONTRACT.md` & lane brief as uppercase `"AGENTS"` at `11px` (`text_px(11.0, 14.0, weight::MEDIUM).tracking(0.55)`), `t.fg_tertiary`, `px(8.0).pt(8.0).pb(4.0)`.
2. **Active desk fallback**: `open_idx` matches `Route::Session(id)` against each desk's `id` and its `subtrees` descendants (mirroring `Desks.tsx`). It falls back to `s.sidebar.desks.active_desk_agent` only when `s.route` is `Route::NewChat` (no active session), so static scenes / pre-navigation states highlight the selected desk without keeping a `DeskTree` stuck open when navigating to an unrelated chat.
3. **`DeckPinIcons` catalog coverage**: `deck_pin_icon` normalizes kebab-case / snake_case / camelCase / PascalCase / whitespace keys and maps all 81 matching catalog icons present in `crate::icons::*` (including `icons::r#box` and aliases `triangle-alert`, `square-check`, `alert-circle`, `link2`), falling back to `icons::layout_dashboard(size, color)` for the remaining 106 catalog icons not yet generated in `icons.rs`.
4. **Unported surfaces & features (deferred beyond Surface 2)**:
   - Deck view route (`/decks/$id`), split-pane open (`Open in new pane`), and pop-out window (`Open in new window`) log non-panicking TODO notices to `s.new_chat.status_notice`.
   - Drag-to-pane (`usePaneDrag` in `Desks.tsx` and `PinnedDecks.tsx`) is out of scope for Surface 2.
   - `Desks.tsx` Broadcast `tick` mode (`broadcastTick` / tick pill) is out of scope for Surface 2 (`AppSidebar.tsx` does not pass `tick` in the standard sidebar view).
   - `DeckPinIcons.ts` catalog search helper (`searchDeckPinIcons`, used by the Deck pin-customization dialog outside the sidebar) is not needed in Surface 2.
   - CSS `animate-pulse` on live dots / opening tile monogram is represented statically with semantic colors and `dim(0.70)` while opening; pulse animations can be added later if desired.
