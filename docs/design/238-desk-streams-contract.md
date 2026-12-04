# 238 — Desk streams: build contract (P1–P3 + Trial)

Status: binding for build lanes of design 238 (`docs/design/238-desk-streams.md`, phases P1–P3 and the Trial). Committed with the cross-lane compiling skeleton on `feat/238-desk-streams`. Where this file and the design differ, **this file wins**. Follow design 238 §0 decisions **S1–S8** verbatim.

P0 is already merged on this branch (`Store::fork` copies `memory` and `endless_*` state via `endless::fork_endless_in`; `Agents::handle(ForkSession)` calls `LogIndex::copy_for_fork`).

---

## 1. Build decisions beyond the design (D1–D13)

- **D1. Migration `0091_desk_streams.sql`, `SessionKind::Stream`, and `SESSIONS_WIRE_SCHEMA = 91`.**
  - Latest migration in `crates/agent/migrations/` is `0090_terminal_history.sql`; the new migration is **`crates/agent/migrations/0091_desk_streams.sql`**.
  - Adds two nullable columns and a partial index on `sessions`:
    ```sql
    ALTER TABLE sessions ADD COLUMN stream_of TEXT REFERENCES sessions(id);
    ALTER TABLE sessions ADD COLUMN stream_fork_seq INTEGER;
    CREATE INDEX IF NOT EXISTS sessions_stream_of
        ON sessions (stream_of) WHERE stream_of IS NOT NULL;
    ```
  - `SessionKind::Stream` serializes as `"stream"` (`#[serde(rename_all = "snake_case")]`, `store/advisor.rs::kind_str` / `kind_of`).
  - Stream session row invariants:
    - `kind = 'stream'`
    - `parent = <desk_session_id>` (automatically covered by `descendants`, `lineage`, `cost_owners`, `memory_identity`, `root_col!`, `PauseTree`/`ResumeTree`, `DeleteSession`, and `Cancel { scope: Tree }`)
    - `desk = NULL` (preserves `UNIQUE INDEX sessions_desk_owner ON sessions (desk, owner) WHERE desk IS NOT NULL`)
    - `stream_of = <desk_session_id>`
    - `stream_fork_seq = <last_copied_seq>` (`NULL` if forked from a desk with 0 committed messages, else `Some(seq)`)
    - `name = <label>` (`"s1"`, `"s2"`, … per desk episode)
    - `title = "<desk_title> · <label>"`
  - Because `sessions` is in `capture::ATTACHED`, Lane A **must** bump `SESSIONS_WIRE_SCHEMA` from `80` to **`91`** in `crates/agent/src/store.rs`, update the column snapshot in `store.rs::sessions_wire_schema_tracks_the_replicated_columns`, and update the `assert_eq!(crate::store::SESSIONS_WIRE_SCHEMA, 91)` guards in `store/projects.rs:333`, `store/whiteboards.rs:180`, and `store/contacts.rs:1205`.
  - **Wire / TS rule (same as 235 B8):** All new RPC/wire fields (`SessionSummary.stream_of`, `SessionSummary.stream_fork_seq`, `AgentFile.streams`) are additive with `#[serde(default, skip_serializing_if = "Option::is_none")]` (or default `1` for `streams`) and `#[cfg_attr(feature = "ts", ts(optional))]`. Lanes do **not** run `just wire-schema-accept` or `just ts-desktop`; the integrator runs them once after merging lanes.

- **D2. `Store::fork_stream` and `Agents` `ForkStream` (safe mid-turn boundary, 0-message desks, communication tree).**
  - `Store::fork_stream(&self, desk: SessionId, label: &str) -> anyhow::Result<(SessionId, Option<i64>)>` refuses with exact error messages:
    - `"no such session"` (missing row)
    - `"cannot fork an external harness session"` (`row.agent.is_some()`)
    - `"streams cannot fork"` (`row.kind == SessionKind::Stream || row.stream_of.is_some()`, S8 depth 1)
    - `"desk streams require log memory mode"` (`row.memory != MemoryMode::Log`, S7)
  - Unlike `Store::fork`, **0 committed messages on `desk` is allowed**: creates an empty log-mode stream session with `stream_fork_seq = None`.
  - **Safe mid-turn cut:** Scan visible `desk` rows (`seq < COALESCE(cut_at, i64::MAX)`) in ascending `seq` order. If the tail ends inside an unclosed tool batch (an `Assistant` message containing `ContentPart::ToolCall` whose call ids do not all have matching `Tool` response parts in subsequent rows), set `eff_end` to that `Assistant` message's `seq` (excluding it and any partial `Tool` responses after it). This avoids mutating message bodies (keeping `endless_units` intact and the prefix byte-identical) and guarantees no provider 400 error from dangling `tool_use` blocks.
  - Copies `messages`, `endless_units`, `endless_nodes`, latest `endless_generations` (within `eff_end` via `endless::fork_endless_in`), `todo_snapshots`, `errors`, `inner_calls`, and `image_refusals`. Does **not** copy `endless_ledger` (streams share the desk-level ledger, D3).
  - Wires `accounting::ensure_owner_in(&mut tx, id, Some(desk))` so all stream token spend rolls up to the desk's `SessionCost.total`.
  - `Agents::handle(ForkStream)` refuses private sessions (`"cannot fork stream from private session"`), calls `store.fork_stream(m.desk, &m.label)`, calls `self.log_index.copy_for_fork(m.desk, id, max_seq)` when `last_seq` is `Some(max_seq)`, calls `self.mirror(m.desk).await` + `self.communication.0.write().record_child(id, m.desk)` (NOT `record_fork` — see D6), invalidates search, and returns `Ok(id)`.

- **D3. Desk-level ledger: keying, node-local item tables, lazy migration from `endless_ledger`, and item-level writes.**
  - Every session resolves its ledger key as **`desk_id = stream_of.unwrap_or(session_id)`** (stream 0 and all its streams share `desk_id`; ordinary chats keep their own `session_id`).
  - Migration `0091_desk_streams.sql` creates two **node-local** tables (NOT in `capture::ATTACHED`, matching `endless_ledger` / `endless_generations`):
    ```sql
    CREATE TABLE desk_ledger_items (
        desk_id TEXT NOT NULL,
        item_id TEXT NOT NULL,      -- 'L1', 'L2', ... monotonic per desk_id
        section TEXT NOT NULL,      -- 'goals' | 'decisions' | 'constraints' | 'open_tasks'
        text TEXT NOT NULL,
        state TEXT NOT NULL,        -- 'open' | 'closed' | 'superseded'
        unit INTEGER,               -- nullable u64
        created INTEGER NOT NULL,   -- generation
        closed INTEGER,             -- nullable generation
        todo INTEGER NOT NULL DEFAULT 0,
        stream TEXT,                -- 's0' | 's1' | ... (NULL for non-stream chats)
        updated_at TEXT NOT NULL,
        PRIMARY KEY (desk_id, item_id)
    );
    CREATE INDEX IF NOT EXISTS desk_ledger_items_desk
        ON desk_ledger_items (desk_id, state);

    CREATE TABLE desk_ledger_meta (
        desk_id TEXT PRIMARY KEY NOT NULL,
        next_id INTEGER NOT NULL DEFAULT 0,
        artefacts_json TEXT NOT NULL DEFAULT '[]',
        suggested_json TEXT NOT NULL DEFAULT '[]',
        scanned INTEGER NOT NULL DEFAULT 0,
        updated_at TEXT NOT NULL
    );
    ```
  - **Lazy transactional migration:** On the first write to `desk_id` (`ensure_ledger_migrated_in(&mut tx, desk_id)`), if `desk_ledger_meta` has no row for `desk_id`, read `endless_ledger WHERE session_id = desk_id`. If present, parse `Ledger::from_json(&body)`, insert all `entries` into `desk_ledger_items`, insert `desk_ledger_meta` (`next_id`, `artefacts_json`, `suggested_json`, `scanned`), and delete the migrated `endless_ledger` row inside the same write transaction. On reads (`Store::ledger_load`), if `desk_ledger_meta` has no row yet, fall back read-only to `endless_ledger`.
  - **Item-level concurrency:** Every mutation (`ledger_add`, `ledger_update`, `ledger_merge_artefacts`, `ledger_mirror_todos`, `ledger_apply_op`) runs inside a single `Store::begin_write()` transaction (serialized by SQLite's 1-connection write pool) and touches only its target row(s) — never overwriting the whole ledger blob.
  - **Todos scoping:** `ledger_mirror_todos` replaces only rows with `todo = 1 AND COALESCE(stream, '') = COALESCE(?stream, '')`, so stream `s1`'s todo list never clobbers stream `s0`'s todos.
  - **Per-session `<ledger>` notes:** `Session` keeps its own in-memory `pending_ledger_notes: Vec<String>` (never stored in the shared table) so taking `<ledger>` notes on one stream never steals another stream's notes. Sibling streams learn of each other's ledger writes via sibling notes (D4/D5) and render the full shared desk ledger on their next trim (235 §8 rule unchanged).
  - **`MemoryMode::Endless` untouched:** `pump.rs` keeps calling `Store::endless_ledger` / `endless_ledger_put` as today; `MemoryMode::Log` (`loop_.rs::log_ledger_snapshot` and `log_ledger_op`) uses the desk-level item API. Switching an `endless` desk to `log` migrates its existing ledger seamlessly on first write.
  - `endless::ledger::Entry` gains `#[serde(default, skip_serializing_if = "Option::is_none")] pub stream: Option<String>`. `Ledger::render_with` formats `- [L3] [s1] …` when `stream` is `Some`.

- **D4. Sibling note delivery as a passive tail unit (prompt-cache safe).**
  - Uses the existing **`QuietInput`** passive path (`crates/agent/src/loop_.rs#L2026-L2055`, `crates/agent/src/supervisor.rs#L2336-L2352`), exposed via `Agents::DeliverNote { session, text }`:
    - When target `session` is **running** (`inflight.is_some()`): `QuietInput` pushes `Input { text, passive: true, ticket: None, .. }` onto `shared.steer`. It is drained at the next tool-batch boundary and appended to the **tail** of `state.history` (strictly below `tools · system · view(markers) · ledger · earlier tail`, so zero bytes above the tail change and provider prompt caching holds). If the turn ends before draining it, `TurnDone` (`loop_.rs#L3377`) parks it in `self.quiet` without opening an extra turn.
    - When target `session` is **idle** (`inflight.is_none()`): `QuietInput` parks it in `self.quiet` without opening a turn.
  - **One refinement in `Session::join_quiet` (`loop_.rs#L1814-L1823`):** Today `join_quiet` drains `self.quiet` only when `private == true` (`scope.is_none() && peer.is_none()`). Change `join_quiet` so parked sibling/stream notes (entries whose text starts with `"<sibling "` or `"<stream "`) are **always** drained ahead of the turn opener even when `peer.is_some()`, while keeping non-note quiet cell results (`<cell_result …>`) private-only per 50 §6.3.
  - If `Agents::quiet` returns `Err` (e.g. tree is paused or actor closed), `DeliverNote` returns `Err` and Roster drops the note without waking the session.

- **D5. Sibling note triggers, file-touch overlap, batching, and hook location.**
  - **Hook location:** `Roster` (`crates/roster/src/lib.rs`, `impl Message<agent::AgentEvent> for Roster`). `Roster` already receives `ToolCallStarted`, `ToolCallFinished`, `TurnFinished` for every session and owns each desk's live stream set (`d.session` as `"s0"` + `d.streams` as `"s1"`, `"s2"`, …). When `d.streams.is_empty()`, all note tracking is skipped (zero overhead for `streams: 1` or idle desks).
  - **Capture:** On `ToolCallStarted { session, call_id, name, args }` for any live stream (including `s0` while `d.streams` is non-empty), record `(session, name, args)` in `d.active_calls`. On `ToolCallFinished { session, call_id, is_error, .. }`, remove `call_id` from `d.active_calls`; if `is_error`, ignore. Otherwise classify into at most one `NoteClause`:
    1. **Task checked out:** `name == "task_checkout"` → `Broadcast("checked out <id>")`
    2. **Task finished / moved:** `name == "task_move"` → `Broadcast("<id> → <state>")` (when `state` is `done`, `review`, `blocked`, or `cancelled`)
    3. **Ledger write:** `name == "ledger"` with `op ∈ {"add", "close", "replace", "accept"}` → `Broadcast("ledger <section>: <short_text>")` (or `"decision: <short_text>"` when `section == "decisions"`)
    4. **Decision recorded:** `name == "ask_user"` (user-answered decision) or `name == "task_note"` when `args.text` contains a decision/choice marker (or `ledger` with `section == "decisions"` above) → `Broadcast("decision: <short_text>")`
    5. **Knowledge write:** `name == "knowledge_put"` → `Broadcast("knowledge <id_or_title>")`
    6. **Send to a person:** `name ∈ {"slack_send", "signal_send", "telegram_send", "email_send", "message_user"}`, OR `name == "send_message"` where `to` targets an external peer/contact (`peer:` / `contact:`, NOT `session:` internal sibling chat) → `Broadcast("sent to <target>")`
    7. **File touch (conditional on overlap):** `name ∈ {"edit", "write_file", "move_text", "copy_text", "indent", "apply_patch"}` — extract normalized `PathBuf` from `args` (`path` / `file_path` / `agent::endless::ledger::artefact_of`), insert `session` into `d.file_touches.entry(path).or_default()`, and push `FileTouch(path)` to the emitting stream's `pending_notes`.
  - **Batching & fan-out (strictly ≤ 1 note per sibling turn):** On `TurnFinished { session, .. }` of any live stream `src` (with label `src_label`, `"s0"` or `"sN"`), drain `pending_notes` of `src`. For every OTHER live stream `target != src` in the desk:
    - Collect deduplicated `Broadcast` clauses plus any `FileTouch(path)` clauses where `d.file_touches.get(&path).is_some_and(|set| set.contains(&target))` (formatted `touched <path>`).
    - If empty, send nothing to `target`.
    - Otherwise join up to 4 clauses with `"; "` (each clause single-line, `<`/`>` sanitized via `agent::endless_ext::quoted`, total body capped at 240 chars):
      ```text
      <sibling s2> checked out T-412; touched deploy/certs.yaml; T-412 → review
      ```
    - Deliver via `agents.tell(agent::DeliverNote { session: target, text })`.
  - On `TurnFinished`, also prune any leftover `d.active_calls` belonging to `session`.

- **D6. Stream peer discovery via `discover_peers` (S6).**
  - Because `ForkStream` sets `sessions.parent = desk`, `sessions.name = label` (`"s1"`, `"s2"`, …), `sessions.kind = 'stream'`, and registers `communication.record_child(stream_id, desk_id)`:
    - Stream 0 and all live streams share the **same communication root** (`their_root == root`), so `Policy::route` permits `send_message` between any pair `(s0, sN)` and `(sM, sN)` under default `Tree` or `Owner` scope.
    - `Agents::directory_from` (`supervisor.rs#L8465-L8580`) automatically lists:
      - From `s1`: `s0` as `PeerRelationship::Parent` (`address: "session:<desk>"`), and `s2` as `PeerRelationship::Sibling` (`name: "s2"`, `address: "session:<s2>"`).
      - From `s0`: `s1`, `s2` as `PeerRelationship::Child` (`name: "s1"`, `"s2"`, `address: "session:<s1>"`).
    - All have `send = true`, `reply = true`, `kind = PeerKind::Native`.
  - `Store::list_sessions` / `PeerRead::fetch` already includes every non-`Advisor` session, so `SessionKind::Stream` is visible to `discover_peers` with no extra query filter.
  - Additionally, `desk::stream_identity` (D9) lists the live siblings' labels and `session:<uuid>` addresses in the stream's `<stream>` notice so it can call `send_message` immediately.

- **D7. `streams: N` in agent front matter (S8).**
  - `AgentFile` (`crates/roster/src/types.rs`) gains `pub streams: u8` (`#[serde(default = "default_streams")]` returning `1`, `#[cfg_attr(feature = "ts", ts(optional))]`).
  - `FrontMatter` (`crates/roster/src/file.rs`) parses `streams: Option<f64>` (matching `tail_low_bytes` so non-integer values give a clear error):
    - `None` → `1`
    - Whole integer in `1..=8` → `v as u8`
    - Anything else (0, negative, > 8, fractional, non-finite) → `Err(format!("streams: expected 1..=8, got {v}"))`
  - `file::render` writes `streams: N\n` only when `f.streams > 1` (preserves `render_parse_round_trip`).
  - `AgentFile` for built-in `theuth` defaults to `streams: 1`.
  - **S7 enforcement:** Setting `streams: 2` on a non-log agent file is valid to parse (since `memory:` may default or change later), but `Desks::streams_cap(agent)` returns `1` unless the desk's active/resolved `MemoryMode == MemoryMode::Log`.

- **D8. Dispatch concurrency cap, checked-out task routing (S4), `delivered` re-key, and `write_budget`.**
  - `DeskRouter` (`crates/tasks/src/lib.rs`) adds three **defaulted** methods (keeping all existing mock routers compiling without changes):
    - `fn streams_cap(&self, agent: &str) -> usize { 1 }`
    - `fn desk_of_session(&self, session: &str) -> Option<String> { None }`
    - `async fn deliver_routed(&self, agent: &str, wake: &Wake, task: Option<&Task>) -> anyhow::Result<Option<String>>` (defaults to calling `self.deliver(agent, wake, task).await.map(|()| None)`).
  - `Tasks::handle(Dispatch)` calls `router.deliver_routed(...)` and passes the returned `session: Option<String>` in `Delivered { wake, ok, session }`.
  - `Ledger::dispatch` (`crates/tasks/src/ledger.rs#L2691-L2850`):
    - Replaces `busy: HashSet<&str>` with:
      - `active_claims: HashMap<&str, usize>` (count of wakes with `claimed_by.is_some()` per agent)
      - `active_tasks: HashSet<(&str, &TaskId)>` (`(agent, task_id)` pairs that already have a claimed wake in flight)
    - For each unclaimed wake `(w, task)` of `agent`:
      - Let `cap = router.streams_cap(&w.agent).max(1)`.
      - **Same-task exclusion (S4):** If `w.task` is `Some(tid)` and `active_tasks.contains(&(agent, tid))`, skip (a stream is already serving a wake for this task).
      - **Checked-out task routing (S4):** If `task` is `Doing` with `checkout.engine == self.engine` and `checkout.session` is a live session of `agent` (checked via `router.agent_for(&c.session).as_deref() == Some(agent)`), this wake routes directly to `checkout.session` (no new stream is forked, so it is eligible even when `active_claims[agent] >= cap`!).
      - **Otherwise:** Require `active_claims[agent] + picked_for_agent < cap`.
    - **Multi-pick per agent:** Collect all eligible candidate wakes per agent, sort descending by `(rank, is_answer_or_blockers_resolved)` then ascending by `created_ms`, and pick up to `remaining_slots` wakes with **distinct `task` ids** (plus any checked-out-task wakes eligible under S4). When `cap == 1` and no checked-out bypass applies, this picks at most 1 wake iff `active_claims == 0` — **identical** to today's behavior.
    - **Claim value:** When `active_claims[agent] == 0` and picking the 1st wake for an idle desk (not a checked-out-holder route), keep `claimed_by = router.desk_for(agent).unwrap_or(DISPATCHING)`. For any concurrent/forked wake (or checked-out-holder wake), set `claimed_by = DISPATCHING` and let `Ledger::delivered(&wake, session)` overwrite it with the real session id returned by `DeliverWake`!
  - **Re-key `Ledger.delivered`:** Replace `delivered: HashMap<(String, TaskId), u64>` with `delivered: HashMap<String, DeliveredWake>` keyed by `wake.id`:
    ```rust
    struct DeliveredWake {
        agent: String,
        task: TaskId,
        session: Option<String>,
        updated_ms: u64,
    }
    ```
    - `finish_wake(&mut self, wake)`: removes `wake.id`.
    - `delivered(&mut self, wake, session)`: updates `claimed_by` in SQLite when `session` is `Some` (and `wake.claimed_by == Some(DISPATCHING)` or differs), and records `entry.session = session`.
    - `episode_closing(&mut self, agent, sessions)`: retains entries whose `agent != agent` OR whose `session` is not in `sessions` (a closing stream never clears sibling deliveries).
    - `complete_wake` / no-progress check: looks up the matching `DeliveredWake` by `(agent, task_id)` (preferring exact `session` match when available).
  - **`write_budget`:** In `Ledger::write_budget` and budget checks (`ledger.rs#L744`, write-budget recording), map `session` through `router.desk_of_session(session).unwrap_or(session)` so all streams of one desk share the desk's 20-task cross-task write cap.

- **D9. Stream identity, subagents of streams, and exemptions (S1, S8).**
  - `desk::Shared` (`crates/roster/src/desk.rs`) tracks live stream metadata: `streams: HashMap<SessionId, StreamMeta>` where `StreamMeta { desk: SessionId, label: String, agent: String }`.
  - `Identities::identity(&self, lineage: &[SessionId])` (`crates/roster/src/lib.rs#L3846`):
    - If `self.shared.stream_meta(lineage[0])` is `Some(meta)` (the session itself is a stream):
      - Build `live_siblings: Vec<(String, SessionId)>` from all other live streams of `meta.desk` (always including `("s0", meta.desk)` plus other active `sM`).
      - Return `Some(desk::stream_identity(&f, journal.as_deref(), self.max_rounds, &meta.label, meta.desk, &live_siblings))`.
      - `desk::stream_identity` = `desk::identity(...)` + one-paragraph `<stream>` notice naming `sN`, `desk` (`s0`), live siblings (`session:<uuid>`), shared log (`log_search(scope="desk")`), shared ledger/knowledge, `send_message`/`discover_peers`, "never write the desk journal", and "finish your assigned request and stop".
    - If `lineage.len() > 1` and `lineage[0]` is NOT a stream (an ordinary subagent spawned by either `s0` or `sN`):
      - Look up the `Doing` task checked out by `lineage[1]` (the immediate parent, whether `s0` or `sN`, falling back to `lineage.last()`). Return `desk::child_identity(&f, task.as_ref())`.
  - **`Agents::child_finished` (`supervisor.rs#L2984`):** If `self.sessions.get(&child).is_some_and(|l| l.kind == SessionKind::Stream)`, do **not** call `self.hand_off(...)` (streams do not send `<message from="session:…">` back to stream 0 on every turn; Roster owns the stream-end note). Still remove `turn_text` and call `self.ledger.handed_off(child, turn)`.
  - **`Agents::handle(SpawnChild)` (`supervisor.rs#L6645`):** When `m.parent` has `kind == SessionKind::Stream`, compute `effective_depth = depth.saturating_sub(1)` before checking `effective_depth >= sub.max_depth`, so streams have the same subagent depth budget as stream 0 (§3.1).
  - **`Roster` `E::SubagentSpawned` (`roster/src/lib.rs#L2737`):**
    - Streams are created by `ForkStream` (not `SpawnChild`), so stream 0's `Serving.rounds` and `Serving.children` are never incremented for a stream.
    - When a stream spawns an ordinary subagent (`parent` is in `d.streams`), increment that stream's `stream.serving.rounds` and insert `child` into `stream.serving.children` (so `judge_stream_turn` defers until the stream's child finishes).

- **D10. Journal rule (S2, §3.3).**
  - Only stream 0 (`d.session`) ever runs a closing `<journal>` turn or calls `desk::write_journal`.
  - Streams **never** trigger `close_desk` or `write_journal`. Instead, when a stream ends (D11), Roster appends one closed summary entry to the desk-level ledger via `Agents::AppendDeskLedger { desk: d.session, section: Section::Goals, text: format!("[{label}] {summary}"), stream: Some(label), closed: true }`.

- **D11. Stream-end rule, `<stream sN done>` note to stream 0, pause/resume, and `Tick`.**
  - On `AgentEvent::TurnFinished { session, stop_reason, .. }`:
    - If `session` is in `d.streams` for desk `name`:
      1. Set `stream.working = false`, `stream.turns += 1`, `stream.serving.turn_seen = true`, `d.last_active_ms = now_ms()`.
      2. Flush `stream.pending_notes` to all other live streams (D5).
      3. Run `self.judge_stream_turn(&name, session, &stop_reason).await` (reusing `desk::nudges::verdict` against `Self::children_of(session)`):
         - `Verdict::Defer`: keep stream open (its own subagent is still running).
         - `Verdict::Nudge`: send nudge to `session`, set `stream.serving.nudged = true`.
         - `Verdict::Release { min_backoff_ms }`: tell `tasks::ReleaseWake`, then close stream with summary `format!("released ({stop_reason})")`.
         - `Verdict::Block`: block task (`tasks::NoContinuation`), tell `tasks::FinishWake`, then close stream with summary `format!("{task_id} → blocked")`.
         - `Verdict::Handled`: query `tasks::HasHeldWakes { agent, session: session.to_string() }` (returns `true` if any unclaimed wake exists for a task currently checked out by `session`).
           - If `true`: clear `stream.serving`? No — finish the current wake (`tasks::FinishWake`) and keep the stream open for `Dispatch` to deliver the held wake to it! (With `stream.idle_since_ms = Some(now_ms())` so `Tick` closes it after `SERVING_GRACE_MS` if the wake never arrives.)
           - If `false`: tell `tasks::FinishWake`, then close stream with summary `format!("{task_id} → {state}")` (or `"done"` for task-less wakes).
  - **Closing a stream (`Roster::close_stream`):**
    1. Remove `session` from `d.streams`, remove `session` from every set in `d.file_touches` (pruning empty paths), remove `session` from `self.shared` live stream registry (keeping `self.shared.associate(session, name)` so cost and reads stay attributed to the agent).
    2. Compute stream cost delta `cost_usd = (current_session_cost - stream.start_cost_usd).max(0.0)`.
    3. Archive the stream session best-effort: `agents.ask(agent::ArchiveSession { session, archived: true })` (transcript remains searchable in `log.sqlite` and readable via `log_read`).
    4. Append one closed summary line to the desk ledger via `agents.ask(agent::AppendDeskLedger { desk: d.session, section: Section::Goals, text: format!("[{label}] {summary}, {turns} turns, ${cost_usd:.2}"), stream: Some(label.clone()), closed: true })`.
    5. Deliver one passive note to stream 0 via `agents.tell(agent::DeliverNote { session: d.session, text: format!("<stream {label} done> {summary}, {turns} turns, ${cost_usd:.2}") })`.
  - Stream 0 (`d.session`) never closes through `close_stream`.
  - **Pause/Resume (`179`):** `PausedDesk` gains `streams: HashMap<SessionId, StreamServing>` and `finished_streams: HashMap<SessionId, String>`. `PauseTree { desk }` already suspends every descendant with `parent = desk` (streams included); `resume_tree` restores `d.streams` and judges any stream that finished inside the drain window.
  - **`Tick` (`roster/src/lib.rs#L2376`):**
    - `Desk::idle_due` returns `false` whenever `!self.streams.is_empty()`.
    - The 178 W5 stale-serving backstop loops over both `d.serving` and each entry in `d.streams`.

- **D12. `log_search` `scope: "desk"` and stream labels on hits (§3.3).**
  - In `crates/agent/src/log_index/schema.rs`:
    - Bump `SCHEMA_VERSION` from `1` to **`2`**.
    - Add `stream_of TEXT` and `stream_label TEXT` to `log.sqlite`'s `sessions` table (when opening an existing v1 `log.sqlite`, `schema::open` already triggers a clean schema rebuild or runs `ALTER TABLE sessions ADD COLUMN stream_of TEXT; ALTER TABLE sessions ADD COLUMN stream_label TEXT;` + backfill of `sessions`).
  - In `crates/agent/src/log_index/writer.rs`:
    - When inserting/updating a `sessions` row in `log.sqlite` from `sessions.sqlite`, read `sessions.stream_of`, `sessions.name`, `sessions.desk` and populate:
      - `stream_of = row.stream_of`
      - `stream_label = if row.stream_of.is_some() { row.name } else if row.desk.is_some() { Some("s0") } else { None }`
  - In `crates/agent/src/log_index/search.rs`:
    - `Hit` gains `#[serde(skip_serializing_if = "Option::is_none")] pub stream: Option<String>` (selected from `s.stream_label`).
    - `render_hits`: inserts ` stream={st}` right after `session={}` whenever `h.stream` is `Some(st)`:
      `seq=14.0 session=<uuid> stream=s1 role=assistant kind=text at=…`
  - In `crates/agent/src/loop_/log_tools.rs`:
    - `LogSearchArgs.scope` accepts `"session"` (default), `"desk"`, `"all"`, or a session UUID.
    - When `scope == Some("desk")`: query `log.sessions_reader()` for `desk_id = COALESCE((SELECT stream_of FROM sessions WHERE id = ?1), ?1)` and `SELECT id FROM sessions WHERE id = ?desk OR stream_of = ?desk`. Clamp the resulting `Vec<SessionId>` to `allowed` if `allowed.is_some()`. If the session is neither a desk nor a stream, this naturally returns `Scope::Sessions(vec![session])`. Update `LOG_SEARCH` tool description and invalid-scope error string to name `"desk"`.

- **D13. `SessionKind::Stream` across `agent` (`loop_.rs`, `supervisor.rs`, `graph.rs`).**
  - `SessionKind::is_conversational(self) -> bool { matches!(self, Self::Chat | Self::Stream) }` (already in skeleton).
  - Lane A updates every `SessionKind::Chat` guard in `crates/agent/src/loop_.rs` (`log_enabled` L6086, `advisor` L4873, `consult` L7215, `chat` L9031, L6750, L8585, L10432) and `crates/agent/src/supervisor.rs` (`advised` L1043) to use `is_conversational()` where streams should behave like a desk chat (especially `log_enabled` — without this, forked streams silently lose log mode!).
  - `crates/agent/src/graph.rs::node_kind` maps `SessionKind::Stream => Some(GraphNodeKind::Child)` for P1–P3 (P4 replaces with `GraphNodeKind::Stream`).

---

## 2. Exact Rust types, messages, and signatures

### Cross-lane skeleton (ALREADY COMMITTED in `crates/agent` — do not change signatures)

Committed in this contract commit so Lane A and Lane B compile simultaneously from minute 0:

```rust
// crates/agent/src/lib.rs
pub enum SessionKind { Chat, Advisor, Observed, Ask, Stream }
impl SessionKind {
    pub fn is_conversational(self) -> bool { matches!(self, Self::Chat | Self::Stream) }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForkStream {
    pub desk: SessionId,
    pub label: String,
}
// impl Message<ForkStream> for Agents { type Reply = Result<SessionId, String>; }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeliverNote {
    pub session: SessionId,
    pub text: String,
}
// impl Message<DeliverNote> for Agents { type Reply = Result<(), String>; }
// (Already wired to `self.quiet(m.session, m.text)` in supervisor.rs!)

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppendDeskLedger {
    pub desk: SessionId,
    pub section: crate::endless::ledger::Section,
    pub text: String,
    pub stream: Option<String>,
    #[serde(default)]
    pub closed: bool,
}
// impl Message<AppendDeskLedger> for Agents { type Reply = Result<String, String>; }
```

### Lane A — `crates/agent`

```rust
// crates/agent/src/lib.rs (additive fields on SessionSummary)
pub struct SessionSummary {
    // ... existing fields ...
    /// 238: desk session id (stream 0) when this row is a parallel stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub stream_of: Option<SessionId>,
    /// 238: highest desk `messages.seq` copied at fork time (`None` if forked from empty desk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub stream_fork_seq: Option<i64>,
}

// crates/agent/src/store.rs
pub const SESSIONS_WIRE_SCHEMA: u32 = 91;

impl Store {
    /// 238 §3.1: fork log-mode `desk` into a `SessionKind::Stream` child session.
    /// Returns `(new_stream_id, last_copied_seq)`.
    pub async fn fork_stream(
        &self,
        desk: SessionId,
        label: &str,
    ) -> anyhow::Result<(SessionId, Option<i64>)>;

    /// 238 §3.3: all session ids in `session`'s desk family (`[desk, s1, s2, ...]`),
    /// or `[session]` if `session` is neither a desk nor a stream.
    pub async fn desk_stream_family(&self, session: SessionId) -> anyhow::Result<Vec<SessionId>>;
}

// crates/agent/src/endless/ledger.rs
pub struct Entry {
    // ... existing fields ...
    /// 238: stream label (`"s0"`, `"s1"`, …) that created/updated this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
}

// crates/agent/src/store/endless.rs
#[derive(Clone, Debug)]
pub enum LedgerItemUpdate {
    Close,
    Replace { text: String },
}

#[derive(Clone, Debug)]
pub struct LedgerUpdateOutcome {
    pub note: String,
    pub entry: crate::endless::ledger::Entry,
}

#[derive(Clone, Debug)]
pub struct LedgerOpResult {
    pub tool_output: String,
    pub section: Option<crate::endless::ledger::Section>,
    pub summary: Option<String>,
}

impl Store {
    /// Load the desk-level ledger for `desk_id` (falling back read-only to legacy `endless_ledger`).
    pub async fn ledger_load(&self, desk_id: SessionId) -> anyhow::Result<crate::endless::ledger::Ledger>;

    /// Atomically add one item to `desk_id`'s ledger (lazily migrating legacy blob first).
    pub async fn ledger_add(
        &self,
        desk_id: SessionId,
        section: crate::endless::ledger::Section,
        text: &str,
        generation: u32,
        stream: Option<&str>,
        closed: bool,
    ) -> anyhow::Result<crate::endless::ledger::Entry>;

    /// Atomically close or replace one item by `item_id` (`L<n>`) without touching other rows.
    pub async fn ledger_update(
        &self,
        desk_id: SessionId,
        item_id: &str,
        update: LedgerItemUpdate,
        generation: u32,
        stream: Option<&str>,
    ) -> anyhow::Result<LedgerUpdateOutcome>;

    /// Merge newly scanned artefacts into `desk_ledger_meta.artefacts_json` (dedup by path, cap `MAX_ARTEFACTS`).
    pub async fn ledger_merge_artefacts(
        &self,
        desk_id: SessionId,
        artefacts: &[crate::endless::ledger::Artefact],
    ) -> anyhow::Result<()>;

    /// Replace only `todo = 1` items scoped to `(desk_id, stream)`.
    pub async fn ledger_mirror_todos(
        &self,
        desk_id: SessionId,
        stream: Option<&str>,
        todos: &[(String, bool)],
        generation: u32,
    ) -> anyhow::Result<()>;

    /// Execute one `ledger` tool op atomically against `desk_id`'s item-level ledger.
    pub async fn ledger_apply_op(
        &self,
        desk_id: SessionId,
        op: &crate::endless::ledger::Op,
        generation: u32,
        stream: Option<&str>,
    ) -> Result<LedgerOpResult, String>;
}

// crates/agent/src/log_index/search.rs
pub struct Hit {
    // ... existing fields ...
    /// 238 §3.3: stream label (`"s0"`, `"s1"`, …) when the hit belongs to a desk or stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
}
```

### Lane B — `crates/tasks` + `crates/roster`

```rust
// crates/tasks/src/lib.rs
#[async_trait::async_trait]
pub trait DeskRouter: Send + Sync {
    // ... existing methods unchanged ...

    /// 238 S7/S8: maximum concurrent streams for `agent` (`>= 1`).
    /// Returns `1` unless the agent's desk runs in `log` memory mode and `streams > 1`.
    fn streams_cap(&self, agent: &str) -> usize {
        let _ = agent;
        1
    }

    /// 238: canonical desk session id for `session` (`Some(desk_id)` for a desk stream,
    /// `None` otherwise). Used to attribute cross-task `write_budget` to the desk.
    fn desk_of_session(&self, session: &str) -> Option<String> {
        let _ = session;
        None
    }

    /// 238: deliver `wake` and return the concrete session id that accepted it (e.g. a newly
    /// forked stream id or the checked-out task's holder), or `None` to keep `desk_for(agent)`.
    async fn deliver_routed(
        &self,
        agent: &str,
        wake: &Wake,
        task: Option<&Task>,
    ) -> anyhow::Result<Option<String>> {
        self.deliver(agent, wake, task).await.map(|()| None)
    }
}

/// `ask` → `bool`: whether any unclaimed wake exists for a task currently checked out by `session`.
#[derive(Clone, Debug)]
pub struct HasHeldWakes {
    pub agent: String,
    pub session: String,
}

// Internal `Delivered` message gains `pub session: Option<String>`.

// crates/roster/src/types.rs
pub struct AgentFile {
    // ... existing fields ...
    /// 238 S8: maximum concurrent streams (`1..=8`, default `1`). Log mode only (S7).
    #[serde(default = "default_streams")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub streams: u8,
}

// crates/roster/src/desk.rs
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteClause {
    /// Sent to every other live stream of the desk.
    Broadcast(String),
    /// Sent only to live streams that have also touched this normalized path.
    FileTouch(std::path::PathBuf),
}

#[derive(Clone, Debug)]
pub struct StreamServing {
    pub label: String,
    pub serving: Serving,
    pub working: bool,
    pub turns: u32,
    pub start_cost_usd: f64,
    pub pending_notes: Vec<NoteClause>,
    /// Set if the stream finished a wake while another held wake for its task is pending.
    pub waiting_next_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct StreamMeta {
    pub desk: SessionId,
    pub label: String,
    pub agent: String,
}

// Added fields on `Desk`:
//   pub streams: HashMap<SessionId, StreamServing>,
//   pub next_stream_n: u32,                                          // starts at 1 per episode
//   pub pending_notes: Vec<NoteClause>,                              // stream 0's turn buffer
//   pub file_touches: HashMap<std::path::PathBuf, HashSet<SessionId>>,
//   pub active_calls: HashMap<String, (SessionId, String, serde_json::Value)>,

// Added methods on `desk::Shared`:
//   pub fn register_stream(&self, stream: SessionId, desk: SessionId, label: &str, agent: &str);
//   pub fn unregister_stream(&self, stream: SessionId);
//   pub fn stream_meta(&self, session: SessionId) -> Option<StreamMeta>;
//   pub fn live_streams_of(&self, desk: SessionId) -> Vec<(String, SessionId)>;
//   pub fn desk_memory(&self, agent: &str) -> Option<agent::MemoryMode>;
//   pub fn set_desk_memory(&self, agent: &str, mode: agent::MemoryMode);

// Added identity helper in `crates/roster/src/desk.rs`:
pub fn stream_identity(
    file: &AgentFile,
    journal: Option<&str>,
    max_rounds: u32,
    label: &str,
    desk_session: SessionId,
    live_siblings: &[(String, SessionId)],
) -> String;

// crates/roster/src/lib.rs
// `DeliverWake` reply changes from `Result<(), String>` to `Result<Option<String>, String>`
// (returning `Ok(Some(target_session_id.to_string()))`).
```

---

## 3. Lanes and disjoint file ownership

Two parallel lanes can build at the same time in `/Users/sky/Develop/skymoore/theuth-238` with **zero file overlap**:

| Lane | Owns (edit ONLY these files) |
|---|---|
| **A — `agent` crate** | `crates/agent/migrations/0091_desk_streams.sql` (new), `crates/agent/src/lib.rs`, `crates/agent/src/store.rs`, `crates/agent/src/store/advisor.rs`, `crates/agent/src/store/endless.rs`, `crates/agent/src/store/projects.rs`, `crates/agent/src/store/whiteboards.rs`, `crates/agent/src/store/contacts.rs`, `crates/agent/src/endless/ledger.rs`, `crates/agent/src/supervisor.rs`, `crates/agent/src/loop_.rs`, `crates/agent/src/log_index/schema.rs`, `crates/agent/src/log_index/writer.rs`, `crates/agent/src/log_index/search.rs`, `crates/agent/src/loop_/log_tools.rs`, `crates/agent/src/graph.rs` |
| **B — `tasks` + `roster`** | `crates/tasks/src/lib.rs`, `crates/tasks/src/ledger.rs`, `crates/roster/src/types.rs`, `crates/roster/src/file.rs`, `crates/roster/src/desk.rs`, `crates/roster/src/lib.rs` |

### Rules for both lanes
- Edit **only** your owned files. The cross-lane skeleton in `crates/agent/src/{lib.rs, store/advisor.rs, graph.rs, supervisor.rs}` is already committed and compiles cleanly; Lane A owns those files and must preserve the exact public signatures of `SessionKind::Stream`, `SessionKind::is_conversational`, `ForkStream`, `DeliverNote`, and `AppendDeskLedger`.
- Never run `just wire-schema-accept`, `just ts-desktop`, or edit `crates/theuth/tests/fixtures/wire/`.
- Never `git stash`, `git reset`, `git checkout .`, `git add -A`, or `git commit -a`. Commit path-scoped: `git -c commit.gpgsign=false commit -m "<lane>: …" -- <your files>`.
- Serialize all Cargo commands under `/tmp/theuth-build.lock`:
  ```bash
  until mkdir /tmp/theuth-build.lock 2>/dev/null; do sleep 10; done
  trap 'rmdir /tmp/theuth-build.lock 2>/dev/null || true' EXIT
  export CARGO_BUILD_JOBS=6 CARGO_TARGET_DIR=/Users/sky/Develop/skymoore/theuth-238/target
  cargo test -p <crate> --lib <filter>
  ```
- Wait for both lanes to finish before running cross-crate end-to-end tests (`roster` calling Lane A's real `ForkStream` and `AppendDeskLedger`).

---

## 4. Per-lane test list and gate commands

### Lane A tests (`crates/agent`)

| Test name (module) | What it asserts |
|---|---|
| `store::tests::sessions_wire_schema_tracks_the_replicated_columns` | Updated snapshot includes `stream_of,stream_fork_seq` at `SESSIONS_WIRE_SCHEMA == 91`. |
| `store::tests::fork_stream_copies_log_mode_and_sets_columns` | `Store::fork_stream` on a log-mode desk sets `kind = Stream`, `parent = desk`, `desk = None`, `stream_of = Some(desk)`, `stream_fork_seq = Some(last_seq)`, `name = "s1"`, `cost_owners.parent = Some(desk)`, and copies messages + latest generation. |
| `store::tests::fork_stream_allows_empty_desk` | Forking a log-mode desk with 0 messages succeeds with `stream_fork_seq = None`. |
| `store::tests::fork_stream_trims_dangling_tool_call` | Mid-turn fork when the desk's last row is an unclosed `Assistant(ToolCall)` excludes that incomplete step so the stream has valid alternating history and no dangling `tool_use`. |
| `store::tests::fork_stream_refuses_non_log_and_nested_stream` | Refuses `Epochs` and `Endless` desks (S7) and refuses forking an existing `SessionKind::Stream` (S8 depth 1). |
| `store::endless::tests::desk_ledger_migrates_legacy_blob_lazily` | First item-level write migrates an existing `endless_ledger` JSON blob into `desk_ledger_items` + `desk_ledger_meta`, preserves `next_id` / entries / artefacts, and removes the legacy row. |
| `store::endless::tests::desk_ledger_concurrent_item_writes_do_not_clobber` | Concurrent `ledger_add` and `ledger_update` from `s0` and `s1` against the same `desk_id` produce distinct `L<n>` ids with zero lost items. |
| `store::endless::tests::desk_ledger_todos_scoped_by_stream` | `ledger_mirror_todos` for `s1` does not overwrite `s0`'s mirrored todos. |
| `supervisor::tests::fork_stream_registers_sibling_communication_and_skips_handoff` | `ForkStream` calls `record_child` (so `s0`, `s1`, `s2` discover each other via `discover_peers` and `send_message` routes between them), `child_finished` does NOT hand off a `<message>` to `s0`, and `SpawnChild` from `s1` is exempt from the parent-depth penalty. |
| `loop_::tests::stream_session_enables_log_mode_and_desk_ledger` | A `SessionKind::Stream` actor has `log_enabled().is_some()`, shares the desk ledger key, and keeps per-session `pending_ledger_notes`. |
| `loop_::tests::deliver_note_appends_passive_tail_without_waking_or_busting_prefix` | `DeliverNote` delivered while idle parks in `self.quiet` without starting a turn; delivered while running lands at the tail; the frozen view + ledger + prior tail messages before the note remain byte-identical (prompt-cache prefix preserved). |
| `log_index::search::tests::render_hits_includes_stream_label` | Hits for desk (`s0`) and stream (`s1`) sessions include `stream=s0` / `stream=s1` in rendered output. |
| `loop_::log_tools::tests::log_search_scope_desk_returns_all_streams_and_respects_isolation` | `log_search(q, scope="desk")` searches `s0`, `s1`, and `s2` together, excludes unrelated sessions, and clamps to `allowed` for isolated-memory desks. |

**Lane A gate commands (one at a time under lock):**
```bash
cargo check -p agent
cargo test -p agent --lib store::tests::fork_stream
cargo test -p agent --lib store::tests::sessions_wire_schema
cargo test -p agent --lib store::endless::tests::desk_ledger
cargo test -p agent --lib log_index::
cargo test -p agent --lib loop_::log_tools::
```

### Lane B tests (`crates/tasks` + `crates/roster`)

| Test name (module) | What it asserts |
|---|---|
| `tasks::ledger::tests::dispatch_cap_two_delivers_two_distinct_tasks` | With `streams_cap == 2`, two wakes for distinct tasks both dispatch concurrently; a third wake waits until one finishes. |
| `tasks::ledger::tests::dispatch_cap_one_unchanged` | With `streams_cap == 1`, existing serial busy behavior holds (plus all existing `tasks::ledger` tests pass unchanged). |
| `tasks::ledger::tests::dispatch_same_task_never_runs_on_two_streams` | Two wakes for the same `TaskId` never dispatch concurrently (S4). |
| `tasks::ledger::tests::dispatch_routes_checked_out_task_to_holder` | A new wake (`Answer`/`Comment`) for an already-checked-out `Doing` task routes to the holding session even when other streams are busy, without forking a new stream (S4). |
| `tasks::ledger::tests::delivered_keyed_by_wake_id_survives_sibling_close` | `episode_closing` for `[s1]` removes only `s1`'s delivery tracking and leaves `s0`'s `delivered` entry intact. |
| `tasks::ledger::tests::write_budget_shared_across_desk_streams` | Writes from `s0` and `s1` charge against the same `desk_of_session` 20-task write budget. |
| `roster::file::tests::streams_frontmatter_parse_validate_and_render` | `streams` defaults to `1` (omitted on render), accepts `1..=8`, round-trips `streams: 3`, and rejects `0`, `9`, `-1`, `1.5`. |
| `roster::desk::tests::stream_identity_includes_desk_charter_and_siblings` | `stream_identity` contains the full desk charter + `<stream>` notice naming `sN`, `s0`, live sibling addresses, and "never write the desk journal". |
| `roster::tests::deliver_wake_forks_stream_when_busy_and_log_mode` | Busy log-mode desk with `streams: 2` forks `s1` on second distinct wake; non-log desk (`epochs`/`endless`) refuses/holds instead of forking (S7). |
| `roster::tests::deliver_wake_routes_checked_out_task_to_holding_stream` | Wake for task checked out by `s1` delivers to `s1`, not `s0` or a new `s2` (S4). |
| `roster::tests::sibling_notes_batched_once_per_turn_and_file_overlap_gated` | Multiple qualifying tool calls in one `s1` turn produce **at most 1** `<sibling s1> …` note to `s0`; a file edit by `s1` notifies `s0` **only** if `s0` also touched that path. |
| `roster::tests::stream_end_archives_updates_ledger_not_journal_and_notifies_s0` | When `s1` ends `Handled` with no live children and no held wakes, `journal/<name>.md` is NOT written, `s1` is removed from `Desk.streams` and archived, `AppendDeskLedger` is called, and `s0` receives `<stream s1 done> …`. |
| `roster::tests::stream_end_defers_while_child_running` | A stream with a running subagent returns `Verdict::Defer` and does not close until the child finishes. |
| `roster::tests::paused_desk_preserves_streams_across_pause_resume` | `pause_tree` stashes active `streams` in `PausedDesk`; `resume_tree` restores them. |

**Lane B gate commands (one at a time under lock):**
```bash
cargo check -p tasks
cargo check -p roster
cargo test -p tasks --lib ledger::tests::
cargo test -p roster --lib
```

---

## 5. Trial method (live two-stream validation before P4)

### Isolation & vault reality check

- **Never touch `~/.theuth` or the owner's running `theuth` daemon.**
- **`~/.theuth/secrets.sqlite` (formerly `secrets.vault`) cannot be unlocked by a second instance on a temp data dir:** per design 225 (`crates/secrets/src/key.rs:2`), the macOS Keychain item wrapping the vault DEK is keyed by `service = "theuth"`, `account = "secrets:<canonical data_dir>"`. Even if copied (which is forbidden), a second instance with `--data-dir /tmp/…` cannot decrypt it.
- **How the isolated headless instance reaches a real provider:** `crates/agent/src/supervisor.rs#L14250-L14442` (`Auth`) automatically falls back to standard provider environment variables (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `OPENCODE_API_KEY`) when the temp vault has no entry — or accepts a key loaded directly into the temp vault via `t --data-dir "$TRIAL_DIR" --secret-set <provider>` (or local keyless `ollama` / `omlx`).
- **Config key `secrets.key_store: file`:** Mandatory for the temp data dir so macOS Keychain is never polluted with a temp-dir entry (`secrets.key` stays inside `$TRIAL_DIR` and is deleted with it).

### Recommended model for the trial desk

- **Primary pick:** **`anthropic/claude-haiku-4-5`** (fast, inexpensive, supports Anthropic prompt caching so `model_calls.cache_read_tokens` directly verifies prefix-cache hits on the forked stream `s1` and after sibling notes!).
- **Alternative picks (if another key is exported):** `google/gemini-2.5-flash` (`GEMINI_API_KEY`) or `openai/gpt-4.1-mini` (`OPENAI_API_KEY`).

### Option (a) — Preferred: Headless second instance on an isolated temp data dir

Requires a built `t` binary (`cargo build -p theuth --bin t` under lock) and one provider API key in the environment (e.g. `ANTHROPIC_API_KEY`).

1. **Create isolated temp workspace and config:**
   ```bash
   export TRIAL_DIR="$(mktemp -d /tmp/theuth-238-trial.XXXXXX)"
   export TRIAL_WORK="$TRIAL_DIR/work"
   mkdir -p "$TRIAL_DIR/agents" "$TRIAL_WORK"

   cat > "$TRIAL_DIR/config.yaml" <<'EOF'
   agent:
     model: anthropic/claude-haiku-4-5
     communication: true
     log:
       index: true
   rpc:
     listen: 127.0.0.1:17777
   secrets:
     key_store: file
   tools:
     approvals: false
     policy:
       read_only: allow
       mutating: allow
       destructive: ask
   link:
     enabled: false
   a2a:
     enabled: false
   signal:
     enabled: false
   slack:
     enabled: false
   telegram:
     enabled: false
   EOF
   ```

2. **Create the log-mode test desk (`streams: 2`):**
   ```bash
   cat > "$TRIAL_DIR/agents/trial-desk.md" <<EOF
   ---
   title: Trial Desk
   model: anthropic/claude-haiku-4-5
   memory: log
   streams: 2
   tools: mutating
   ---
   You are the trial desk working in $TRIAL_WORK.
   When woken for a task: check it out with task_checkout, perform the requested file edit in $TRIAL_WORK, record a brief decision with the ledger tool, and move the task to review with task_move.
   Never confuse your own work with a sibling stream's notes.
   EOF
   ```

3. **Start the isolated headless engine** (wait until `$TRIAL_DIR/engine.json` and `$TRIAL_DIR/token` appear):
   ```bash
   THEUTH_DATA_DIR="$TRIAL_DIR" \
     /Users/sky/Develop/skymoore/theuth-238/target/debug/t --data-dir "$TRIAL_DIR" --headless \
     > "$TRIAL_DIR/engine.log" 2>&1 &
   TRIAL_PID=$!
   for _ in $(seq 1 60); do
     [ -s "$TRIAL_DIR/token" ] && [ -s "$TRIAL_DIR/engine.json" ] && break
     sleep 0.5
   done
   ```

4. **Submit two real tasks in rapid succession via WebSocket JSON-RPC (`task_create`)** so Task 2 arrives while stream 0 is busy on Task 1 (triggering `ForkStream` → `s1`):
   ```bash
   python3 - "$TRIAL_DIR" <<'PY'
   import asyncio, json, pathlib, sys
   import websockets  # or `bun -e` using built-in WebSocket if websockets is absent

   d = pathlib.Path(sys.argv[1])
   token = (d / "token").read_text().strip()
   listen = json.loads((d / "engine.json").read_text())["listen"]
   url = f"ws://{listen}/?token={token}"

   async def rpc(ws, req_id, method, params):
       await ws.send(json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}))
       while True:
           msg = json.loads(await ws.recv())
           if msg.get("id") == req_id:
               assert "error" not in msg, msg
               return msg["result"]

   async def main():
       async with websockets.connect(url) as ws:
           t1 = await rpc(ws, 1, "task_create", {
               "state": "todo",
               "title": "Write alpha status note",
               "brief": f"Create {d}/work/alpha.txt with 3 lines summarizing service alpha, record a ledger decision, then move to review.",
               "owner": "agent:trial-desk",
               "done_when": "alpha.txt exists and ledger decision recorded",
           })
           print("Created T1:", t1["id"])
           await asyncio.sleep(1.5)  # let stream 0 claim T1 and enter its turn
           t2 = await rpc(ws, 2, "task_create", {
               "state": "todo",
               "title": "Write beta status note",
               "brief": f"Create {d}/work/beta.txt with 3 lines summarizing service beta, check discover_peers, record a ledger decision, then move to review.",
               "owner": "agent:trial-desk",
               "done_when": "beta.txt exists and ledger decision recorded",
           })
           print("Created T2:", t2["id"])

   asyncio.run(main())
   PY
   ```
   *(If `websockets` is not installed in Python, run the equivalent 20-line script with `bun -e` using Node/Bun's built-in `WebSocket`.)*

5. **Wait for both tasks to reach `review` (or `done`) and inspect both transcripts + cache metrics:**
   ```bash
   # Poll tasks list via CLI until both tasks are in review:
   t --data-dir "$TRIAL_DIR" tasks list --owner agent:trial-desk

   # Inspect sessions (verify one desk s0 and one forked stream s1):
   sqlite3 -header -column "$TRIAL_DIR/sessions.sqlite" \
     "SELECT id, kind, name, desk, stream_of, stream_fork_seq, archived, title FROM sessions;"

   # Read full transcripts of stream 0 and stream s1:
   sqlite3 "$TRIAL_DIR/sessions.sqlite" \
     "SELECT s.name, m.seq, m.body FROM messages m JOIN sessions s ON s.id = m.session_id ORDER BY s.created_at, m.seq;" \
     > "$TRIAL_DIR/transcripts.txt"

   # Verify desk-level ledger items and prompt cache reads:
   sqlite3 -header -column "$TRIAL_DIR/sessions.sqlite" \
     "SELECT item_id, section, state, stream, text FROM desk_ledger_items ORDER BY item_id;"
   sqlite3 -header -column "$TRIAL_DIR/sessions.sqlite" \
     "SELECT owner_id, requested_model, input_tokens, cache_read_tokens, cache_write_tokens FROM model_calls ORDER BY created_at;"

   # Stop headless engine and clean up:
   kill "$TRIAL_PID" && wait "$TRIAL_PID" 2>/dev/null || true
   ```

6. **Trial pass criteria (design 238 §5):**
   - Both `s0` (desk) and `s1` (`kind = 'stream'`, `stream_of = s0.id`) exist and ran overlapping turns.
   - `alpha.txt` and `beta.txt` both exist; both tasks reached `review` with distinct checkout sessions (`s0` vs `s1`).
   - Reading `$TRIAL_DIR/transcripts.txt`: neither stream confuses its own actions with its sibling's; `<sibling …>` note volume per turn is **≤ 3** (guaranteed ≤ 1 per sibling turn); `s0` received `<stream s1 done> …`.
   - `desk_ledger_items` holds decisions from both `s0` and `s1` plus `s1`'s closing summary; `journal/trial-desk.md` was **not** written by `s1`.
   - `model_calls.cache_read_tokens > 0` on `s1` and on `s0` turns following a sibling note (proving the prefix cache held).

### Option (b) / (c) — Fallback when no provider API key is available in env

If the orchestrator's shell has no `ANTHROPIC_API_KEY` / `GEMINI_API_KEY` / `OPENAI_API_KEY` / `OPENROUTER_API_KEY` (and no local `ollama`/`omlx` server is running):
1. **Report plainly** that `~/.theuth/secrets.sqlite` cannot be unlocked from an isolated data dir (macOS Keychain DEK is bound to `~/.theuth`'s path and `~/.theuth` is off-limits), and ask the owner to run the Option (a) script with an exported key for the live-model trial.
2. **Automated deterministic fallback (Option c):** Run a full-stack `roster` integration test (`cargo test -p roster --lib desk_streams_e2e_scripted_model`) using a local `tokio::net::TcpListener` scripted OpenAI/Anthropic SSE server (same pattern as `crates/agent/src/loop_/interrupt_tests.rs:79`). The test wires real `Store` + `LogIndex` + `Agents` + `Tasks` + `Roster` on a `TempDir`, scripts two overlapping multi-step turns (checkout → file write → `ledger` write → `discover_peers` → `task_move`), and asserts:
   - `s1` forks while `s0` is mid-turn;
   - `s1`'s HTTP request body shares an exact byte-identical prefix with `s0`'s frozen frame;
   - `s0` receives a single batched `<sibling s1> …` passive tail note without busting the preceding messages;
   - both `s0` and `s1` writes land in `desk_ledger_items`;
   - `s1` archives on completion, appends its closed summary line to `desk_ledger_items` (never `journal/`), and delivers `<stream s1 done> …` to `s0`.
