# Lane Notes: `session-tools-core`

## Owned Files Written
- `rune-ui/src/session/message_tool.rs`
- `rune-ui/src/session/tool_run_card.rs`
- `rune-ui/src/session/activity_group_card.rs`
- `rune-ui/src/session/code_cards.rs`
- `rune-ui/src/session/job_card.rs`

## Crate Dependencies
No new `Cargo.toml` dependencies required. Everything builds on existing workspace crates (`rune`, `rune-kit` with `diff`, `syntax`, `ansi_log`, `Spinner`, plus `serde_json`).
- `ShowTimeCard` implements pure-Rust UTC civil calendar formatting (Howard Hinnant's `civil_from_days`) and delta/relative formatting rather than adding `chrono` or `time`.

## Cross-Lane Seams & Assumptions

### 1. Expanded State Keys (`session-store`, `s3-scenes`)
- Per-card/group expansion reads `s.session.slices.get(ctx.session_id)` and checks `slice.expanded_keys`, mutating directly via `crate::session::store::slice_mut(s, &sid).expanded_keys` (since `store::toggle_expanded` is owned by `session-store` and was a `todo!()` stub during parallel development).
- Key conventions used in `slice.expanded_keys`:
  - Individual tool cards (`PlainTool`, `ScrapeCard`): `tool:{call_id}`
  - Tool runs (`ToolRunCard` / `PythonGroup`): `run:{row_key}`
  - Activity groups (`ActivityGroupCard`): `activity:{row_key}`
- Auxiliary ephemeral UI toggles (copy confirmation, diff unified/split mode, diff "show all lines", file collapse in multi-file diffs, job output expand/wrap, `CellCode` expand, inline diff/file card preview toggle) live in `s.ui` (`UiState`) with scoped keys (`diff-split:...`, `diff-all:...`, `job-wrap:...`, `cell-open:...`, etc.) so frozen `SessionState` stays untouched.

### 2. `EntryKind::Tool` Data Shape (`session-store`, `session-transcript`)
- `output: Option<serde_json::Value>`: handled transparently whether it is `Value::String`, `Value::Object { text | output | error | ... }`, or arbitrary JSON (`output_as_text`).
- `meta: serde_json::Value`: checked defensively for both camelCase and snake_case keys that `session-store` / `reduce.rs` may attach:
  - `meta.roster` (non-empty array) -> dispatches to `peers::view_roster_card`
  - `meta.mcpApp` / `meta.mcp_app` (with optional `unavailable` / `unavailableReason`) -> dispatches to `mcp_app_card::view` or falls back to `PlainTool` with unavailability footer
  - `meta.media_kind` / `meta.mediaKind` (`"image"`, `"compare"`, `"audio"`, `"video"`) or `image_edit`/`generate_image` with `meta.image`/`meta.media` -> dispatches to `media_image::view` / `media_compare::view` / `media_player::view`
  - `meta.job` (object) -> embeds `JobCard` inside expanded `PlainTool`, and `start_job`/`run_job` dispatch directly to `job_card::view_job`
  - `meta.parentCallId` / `meta.parent_call_id` -> renders `↳` child-call glyph instead of `Wrench`
  - `meta.progress` / `meta.status_text` / `meta.statusText`, `meta.sandbox` / `meta.sandboxNote`, `meta.envs` / `meta.env`
  - `meta.tileId` / `meta.tile_id` for `show_diff`, `show_file`, `show_view`, `show_deck`
  - `meta.content` / `meta.patch` / `meta.diff` / `meta.files` for inline preview in `FileViewCard` and `DiffViewCard`
  - `meta.screenContext` / `meta.screen_context` for `ScreenContextCard`
  - `meta.reminder_id` / `meta.state` for `ReminderCard`

### 3. `MessageTool` Dispatch Matrix (`session-tools-rich`, `session-artifacts`, `session-media`, `session-approvals`, `session-peers-harness`)
- Dispatches to exact frozen sibling signatures:
  - `ask_card::view_answered` (`ask_user` when `ToolStatus::Done`)
  - `peers::view_roster_card` (`meta.roster` non-empty)
  - `mcp_app_card::view` (`meta.mcpApp` / `meta.mcp_app`)
  - `artifact_card::view` (`show`, `app`, `task_draft`, `agent_draft`, `routine_draft`, `autoresearch_draft`, `graph_draft`)
  - `web_archive_card::view` (`archive_page`)
  - `view_cards::view_show_card` (`show_web`, `show_pty`, `show_window`, `show_desktop`, `show_note`, `show_whiteboard`, `wb_create`, `desktop_handoff`)
  - `share_publish_card::view` (`share_publish`)
  - `secret_cards::view_show` (`secret_show`)
  - `env_profile_cards::view` (`env_draft`, `profile_draft`, `env_request`, `env_login`, `env_request_access`)
  - `todo_card::view` (`todo_write`, `todos`, `update_todo`, `todo`)
  - `send_card::view` (`send_message`, `peer_message`)
  - `misc_cards::{view_invoke, view_skill, view_board}` (`invoke`, `load_skill`, `board_create`, `item_create` with `meta.board`)
  - `media_{image,compare,player}::view`
- Note: `browser_show_element` is an interactive form prompt routed via `Row::Form` -> `element_form_card::view(s, cx, ctx, form_id, from)` in `message.rs` (since `element_form_card::view` takes `form_id`, not `&Entry`).
- Note: `message_tool::view`, `tool_run_card::view`, and `activity_group_card::view` all render attached `prompts: &[PromptRef]` via `crate::session::message::view_prompt(s, cx, ctx, prompt, None)` regardless of collapsed/expanded state so approvals/asks/secrets are never hidden.

### 4. `DiffBody` & `rune_kit::diff`
- `rune_kit::diff::DiffView` requires an owned `&DiffState` persisted in `State`, which is not part of frozen `SessionState`.
- Instead, `code_cards.rs` uses `rune_kit::diff`'s pure diff engine (`FileDiff::from_texts`, `FileDiff::between`, `parse`, `pair_lines`, `Hunk::split_rows`, `Line::changes`) paired with `rune_kit::syntax::Highlighter::builtin().shared_spans(...)` and `Span { bg: Some(...), .. }` word-change highlighting, wrapped inside a bounded `w_full().min_w(0.0)` + `scroll_xy()` container. This gives full unified + split toggle, word-level change highlights, syntax coloring, collapsible multi-file headers, and row-cap expansion without changing frozen `SessionState`.

### 5. `describe.rs` Independence
- `describe.rs` only exposes `describe_tool(name, input) -> String`, whereas `PlainTool` and `ToolRunCard` need `code_details`, `describe_lines`, and `result_line` (mirroring `lib/describe.ts`). Those helpers are implemented directly in `message_tool.rs` so this lane does not depend on extra un-frozen symbols in `describe.rs`.

### 6. Panes Integration (Decoupling Verified)
- Zero imports of `trellis` anywhere in `rune-ui/src/session/`.
- Pane-opening cards (`DiffViewCard`, `FileViewCard`, `ViewOpenedCard`, `JobCard`) call only the frozen `crate::panes` adapter helpers (`open_surface_tile`, `open_view_from_card`, `popout_button::view`) and inspect `s.panes.tiles` to choose between `Focus`, `Reopen`, and `Open`.

## Open Items / Follow-ups for Integrator
1. **Live RPC hydration on inline preview**: `DiffViewCard` and `FileViewCard` currently render inline previews whenever diff/file text is already present in `entry.input`, `entry.output`, or `entry.meta`. If the backend only returns a receipt (`diff view opened ...` / `file view opened ...`) without inline text and the user clicks Preview in compact mode, wiring a cached fetch via `DiffViewRead` / `FileViewRead` into `SessionState` would populate inline text on demand.
2. **Live `JobLog` tail streaming**: `JobCard` renders `meta.job.log` / `entry.output` through `rune_kit::ansi_log::AnsiLogView` and wires the `Kill` button to `CancelJob`. Streaming incremental `JobLog` pages for long-running background jobs can be populated into `entry.meta["job"]["log"]` by `session-store` / `reduce.rs`.
3. **Copy feedback auto-reset**: Clicking Copy sets a confirmation flag in `s.ui` (`Copied` with green check icon); a 1.5s auto-reset timer could be added in `session::poll` if desired.
4. **Local timezone conversion in `ShowTimeCard`**: `ShowTimeCard` formats instants accurately in UTC (and displays the receipt's `iso`/`tz` fields); if local-timezone offset conversion is desired in Rune without JS `Intl.DateTimeFormat`, a lightweight local UTC offset helper or `jiff`/`chrono` crate can be plugged into `split_utc_ms`.
