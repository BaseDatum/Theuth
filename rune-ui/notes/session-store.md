# Lane Notes: `session-store`

## Owned Files Written
- `rune-ui/src/session/describe.rs`
- `rune-ui/src/session/rows.rs`
- `rune-ui/src/session/scroll.rs`
- `rune-ui/src/session/approvals_store.rs`
- `rune-ui/src/session/store.rs`
- `rune-ui/src/session/reduce.rs`

## Crate Dependencies Needed
- **None.** All 6 files compile against existing dependencies in `rune-ui/Cargo.toml` (`std`, `rune`, `serde_json`, `crate::wire`, `crate::app`, `crate::composer_meta::money::now_ms`).
- RFC 3339 timestamp parsing (`parse_rfc3339_ms`), civil calendar formatting (`format_at_ms`, `gap_label_ms`), LCS diffing (`diff_lines`, `parse_unified`, `word_changes`, `split_rows`), and XML-like harness tag parsing (`classify_injected`, `unwrap_tag`, `split_leading`, `attr_value`) are implemented in pure Rust without `chrono` or `regex`.

## Frozen Seams & Conventions Preserved
All frozen signatures in `rune-ui/src/session/mod.rs` are preserved verbatim:
- `store::{ensure_loaded, load_earlier, slice_mut, toggle_expanded}`
- `reduce::on_event`
- `rows::build_rows`
- `approvals_store::{start, on_event, poll}`
- `describe::{describe_tool, entry_preview}`
- `scroll::{request_jump, poll}`

Decoupling invariant verified: zero imports of `trellis` anywhere under `rune-ui/src/session/`.

## Assumptions About Other Lanes & Coordination Contracts

### 1. `session-transcript` (`transcript.rs`, `live_session.rs`)
- **Scroll container key**: `scroll::transcript_scroll_key(session_id)` returns `format!("transcript:{session_id}")`. `scroll::request_jump` calls `tx.scroll_center_in(transcript_scroll_key(session_id), row_key)` and `scroll::request_follow_bottom` calls `tx.scroll_to_bottom` / `tx.scroll_to_bottom_instant` on that exact key. `session-transcript` should give the transcript `El::scroll` container `.key(crate::session::scroll::transcript_scroll_key(ctx.session_id))`.
- **Virtual row keys**: Every row's key is `crate::session::rows::row_key(row)` (`"entry:<id>"`, `"run:<first_id>"`, `"activity:<first_id>"`, `"prompt:<kind>:<id>"`, `"group:<group_id>"`, `"batch:<batch_id>"`, `"form:<form_id>"`, `"gap:<entry_id>"`). `request_jump` matches targets by `entry.id`, decimal `entry.seq`, `Tool.call_id`, or exact `Row` key, and automatically adds enclosing `Row::Run` / `Row::Activity` keys to `slice.expanded_keys`.
- **Prepend anchoring**: Before calling `store::load_earlier(s, session_id)`, `session-transcript` can optionally capture and pass a `rune::ScrollAnchor` via `scroll::save_prepend_anchor(s, session_id, anchor)`; `scroll::poll` restores it via `tx.scroll_to_anchor(anchor)` once rows settle.
- **Stick-to-bottom callback**: Wire `.on_at_bottom(|s, at, _| crate::session::scroll::on_at_bottom_changed(s, &sid, at))`.
- **Versions**: Use `slice.rows_version` for `El::virtual_rows_version` and `slice.prefix_version` for prepend/prefix invalidation. Tail `TextDelta` / `ReasoningDelta` updates merge in-place and bump ONLY `rows_version`, NEVER `prefix_version`.

### 2. `session-approvals` (`approval_card.rs`, `approval_group_card.rs`, `batch_approval_card.rs`, `ask_card.rs`, `secret_cards.rs`, `element_form_card.rs`)
- **Approval metadata**: `PendingApproval.detail` JSON carries:
  - `args`: original tool arguments JSON
  - `root_session`: root session id
  - `human_only`: bool
  - `always_ask`: bool
  - `always_ask_why`: serialized `AlwaysAskWhy`
  - `requested_by`: serialized `ChatGuest`
  - `secret_reads`: serialized `Option<Vec<SecretReadRef>>`
  - `batch_id`: present (string) when part of a `>= 2`-member secret-read `SecretBatch`
  - `explanation`: mirrored from `ToolsApprovalExplained` when received for a single approval
- **Rich side-table accessors in `approvals_store`**:
  - `get_approval_group(group_id) -> Option<ApprovalGroup>`
  - `get_secret_batch(batch_id) -> Option<SecretBatch>`
  - `get_explanation(id_or_group) -> Option<ApprovalExplanation>`
  - `get_secret_meta(id) -> Option<SecretCardMeta>` (carries multi-field `SecretRequestField`s, `expires`, `destination`, and `ExternalUnlockRequested` account/backend/conn)
  - `get_double_prediction(id_or_group) -> Option<Value>`
  - `collapse_after() -> usize`
  - `call_pattern`, `pattern_counts`, `compute_chips`, `compute_call_states`, `build_group_decisions`, `build_batch_decisions`
  - State mutators: `set_group_override`, `seal_secret_batch`, `toggle_batch_excluded_secret`, `toggle_batch_excluded_call`, `set_batch_remember_session`
  - RPC resolvers: `resolve_approval`, `resolve_approval_with_reason`, `resolve_approval_batch`, `resolve_group`, `resolve_secret_batch`, `request_explain_group`, `request_explain_single`, `answer_ask`, `answer_element_form`, `answer_secret`, `answer_unlock`

### 3. `session-messages` & `session-tools` (`message_*.rs`, `tool_run_card.rs`, `activity_group_card.rs`, `job_card.rs`, `code_cards.rs`)
- **Tool `meta` JSON keys populated by `reduce.rs` and `store.rs`**:
  - `files`: `Vec<String>` from `HistoryEntry::Tool` / `ToolCallFinished`
  - `mcp_app`: serialized `McpAppRef`
  - `artifact`: serialized `Artifact` (hydrated via `ListArtifacts` + live `ArtifactShown`)
  - `attachments`: `Vec<AttachmentRef>` from `ContextEntry.attachments`
  - `pending`: `true` while between `ToolCallPending` and `ToolCallStarted`
  - `partial_args`: cumulative partial JSON string from `ToolCallProgress`
  - `job`: `{ id, command, kind, log, name, pty, status, lines, screen, cursor, exit, secs, output, idle_secs, idle_output }` from `ToolsJobEvent`
  - `scrape_progress`: `{ done, inflight, limit }` from `WebScrapeProgress`
  - `sandbox_progress`: `{ name, step, line, pct }` from `SandboxEvent::Progress`
  - `app_call`: `{ request_id, statement_id, tool, status, ms }` from `AppCallChanged`
- **Tool `output` JSON shape**: `Some(json!({ "output": String, "is_error": bool }))`.
- **Fold & Diff helpers**:
  - `rows::{summarize_run, summarize_activity, is_deliverable_tool, is_job_tool, is_python_call, is_python_group, group_artifacts}`
  - `describe::{describe_lines, code_details, result_line, describe_share_publish, diff_lines, parse_unified, pairs_diff, tool_diff, word_changes, split_rows, marks_of, format_at, format_at_ms, fmt_thought, human_secs}`

### 4. `session-chrome` & `status-*` (`header.rs`, `context_view.rs`, `banners.rs`, `composer`)
- Auxiliary per-session fields that do not exist on frozen `SessionSlice` (`context_editable`, `context_reason`, `context_revision`, `context_estimate`, `context_size`, `effort`, `harness_model`, `agent`, `parent`, `name`, `skills`, `undone`, `queued`, `compacting`, `harvesting`, `inputs_parked`, `artifacts`) are exposed via `store::session_meta(session_id) -> SessionMeta`.
- Composer echo deduplication: call `store::mark_sent(session_id, text)` when optimistically appending a user message so `AgentEvent::TurnStarted` stamps `seq` in-place instead of duplicating the entry.
- Context removal tombstones: `reduce::mark_context_removed(s, session_id, &seqs)` marks `Entry::removed = true` in-place without shifting indices, and `AgentEvent::ContextChanged` reloads with a `freshness` bump so server-committed tombstones replace cleanly.

## Design Decisions / Divergences Noted
1. **`GAP_MS` threshold**: React's `lib/time.ts` uses `GAP_MS = 3_600_000` (60 min), while the `session-store` lane specification explicitly states `>= 30 min gap -> Row::Gap("1 h 12 min later · 15:15")`. Implemented `GAP_MS = 30 * 60 * 1_000` (30 min) per the lane specification; adjust the single constant in `describe.rs` if 60 min is preferred.
2. **Side-table state (`LazyLock<Mutex<...>>`)**: Because `SessionState`, `SessionSlice`, `PendingApproval`, `PendingSecret`, and `TranscriptScrollState` are frozen in `session/mod.rs`, auxiliary state (in-flight RPC fences, LRU timestamps, approval group / secret batch collect windows, explanations, entrance animation expiry maps) is stored in thread-safe module-level `LazyLock<Mutex<...>>` tables keyed by session/prompt ID, while every public seam field in `State` (`slices`, `approvals`, `asks`, `secrets`, `forms`, `rows`, `rows_version`, `prefix_version`, `freshness`, `expanded_keys`, `todos`, `next_steps`, `scroll`) stays 100% authoritative.
3. **Timestamps in UTC**: Without a timezone crate dependency, `CivilDateTime::from_unix_ms` formats `HH:MM` and day boundaries in UTC. If local timezone formatting is desired later, `CivilDateTime` is isolated in `describe.rs`.
