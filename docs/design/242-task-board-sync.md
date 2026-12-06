# 242 — Task board sync across the mesh (as built)

*Status: as built on `main` — replication via `crates/replica`, per-task homing from [182-task-home.md](182-task-home.md), the terminal-wins `tasks.state` merge policy, and the two-node loopback convergence tests are all on `main`.*

## What and why

Across paired mesh engines, the task board combines two mechanisms — shapes **(a)** and **(c)** of the design space:

- **(a) Per-column last-writer-wins (LWW) row replication** of the task tables via `replica::attach` (`crates/tasks/src/lib.rs#L1858`, `#L1954-L1971`), keyed by hybrid logical clocks (`crates/replica/src/engine.rs#L143-L196`, `crates/replica/src/apply.rs#L1406-L1410`), with a custom per-column merge policy on `tasks.state` (`crates/tasks/src/lib.rs#L1872-L1911`). Any engine can read the full board and accept user edits (comments, answers, priority, reassignments, moves) even while offline or partitioned; disjoint columns merge cleanly and concurrent writes to the same column converge without a coordinator.
- **(c) A per-task home engine (`tasks.home`)** for execution authority (`crates/tasks/migrations/0009_home.sql#L1-L4`, `docs/design/182-task-home.md#L24-L35`). Only the task's home engine dispatches wakes, checks out the task (foreign checkouts fail via `lives_elsewhere` at `crates/tasks/src/ledger.rs#L494-L506`), runs claim/orphan sweeps, and accepts owner-agent writes (`crates/tasks/src/ledger.rs#L470-L475`, `#L513-L524`, `#L2323-L2334`, `#L2965-L2974`).

**Why (a) + (c) instead of the alternatives:**

- **Why not (b) a single leader / hub for all writes and desks?** The initial mesh design ran all agent desks and wake dispatch on one hub lease holder (`docs/design/67-agents.md#L169-L171`). Because agents are per-engine files (with `theuth` present on every engine), a partition or handover-grace window (`mesh.handover_secs`) left two engines dispatching the same replicated wake queue to their own same-named desks and un-claiming each other's in-flight claims (`docs/design/182-task-home.md#L14-L20`). A single write leader would also block offline edits and couple local agents to hub availability.
- **Why trigger-captured per-column LWW instead of SQLite sessions or CRDT extensions?** Spiking SQLite's session extension showed it hooks only one connection (missing recycled `sqlx` pool connections) and carries no HLC on deletes, while `cr-sqlite` carried unproven SQLCipher linking and ~2.5× insert overhead (`docs/design/67-replica-spike.md#L33-L43`).

## How it works

At plugin startup, `TasksPlugin::start` opens `tasks.sqlite`, registers `StateMergePolicy` on `tasks.state`, and attaches four tables (`REPLICATED_TABLES`, `crates/tasks/src/lib.rs#L1858`) to the replica (`crates/tasks/src/lib.rs#L1954-L1971`):

```rust
if let Err(e) = replica::set_column_merge("tasks", "state", state_merge_policy()).await {
    tracing::debug!("tasks: state merge policy not registered ({e})");
}
match replica::attach(store.pool(), REPLICATED_TABLES).await {
    Ok(handle) => {
        tracing::info!("tasks: tasks, wakes, answered and packets replicate");
        // 182 M1: homes of open tasks reach a peer that attached the
        // column late (a staggered upgrade) — under their own clocks.
        mesh::reannounce_on_connect(
            rt,
            handle,
            "tasks",
            "home IS NOT NULL AND state NOT IN ('done', 'cancelled') AND id <> ?",
            Some(&["home"]),
        );
    }
    Err(e) => tracing::debug!("tasks: local only ({e})"),
}
```

`Engine::attach` inspects each attached table with `PRAGMA table_info` (`crates/replica/src/engine.rs#L1171-L1200`) and installs `AFTER INSERT`, `AFTER UPDATE`, and `AFTER DELETE` triggers writing changed non-PK, non-`hlc` columns into `_replica_log` (`crates/replica/src/engine.rs#L233-L237`, `#L1222-L1273`), which the replica polls every 200 ms into `ChangeBatch`es (`crates/replica/src/engine.rs#L5-L10`, `#L29-L30`). `Store::put` / `Store::put_reopen` use `INSERT INTO tasks (...) ON CONFLICT(id) DO UPDATE SET ...` (`crates/tasks/src/store.rs#L261-L343`) so `AFTER UPDATE` triggers (`WHERE NEW.<c> IS NOT OLD.<c>`, `crates/replica/src/engine.rs#L1253-L1256`) only emit columns that actually changed, preventing an unrelated edit from re-stamping a stale `home` or `checkout_json`. Incoming changes compare against per-column clocks in `col_clock` (`crates/replica/src/apply.rs#L1279`, `#L1406-L1410`), delegating to any registered `ColumnMerge` policy before falling back to LWW (`crates/replica/src/apply.rs#L1348-L1405`). `mesh::reannounce_on_connect` re-emits open tasks' `home` column under existing clocks on connect to heal staggered upgrades (`crates/tasks/src/lib.rs#L1960-L1968`, `docs/design/182-task-home.md#L42`).

On creation, `Ledger::create` stamps `home` via `home_for` — this engine if it has the owner agent (or `theuth` / `user`), else the single peer with that agent (`crates/tasks/src/ledger.rs#L1079-L1083`, `#L1235-L1246`). Before `SetEngine` completes at boot, `home` starts `NULL` and `Ledger::set_engine` stamps locally created tasks (`crates/tasks/src/lib.rs#L1987-L1988`, `crates/tasks/src/ledger.rs#L542-L567`). Legacy `NULL`-home rows are worked only by the hub lease holder (`crates/tasks/src/ledger.rs#L470-L475`) and homed on first checkout (`crates/tasks/src/ledger.rs#L2349-L2351`). Moving a task's home via `Ledger::move_home` checks target reachability and agent presence, writes the new `home`, fences any live checkout (`orphaned = true`, `epoch + 1`, reinforced by `fenced()` checking `c.orphaned || home != c.engine`), drops claimed wakes, moves the thread document's home, and raises a `reassigned` wake (`crates/tasks/src/ledger.rs#L291-L293`, `#L2112-L2197`).

```mermaid
sequenceDiagram
  participant A as Engine A (home)
  participant R as Replica (per-column LWW + state policy)
  participant B as Engine B (peer)
  A->>A: Ledger::create() stamps home = A, writes tasks + wakes
  A->>R: _replica_ai_tasks trigger -> _replica_log -> ChangeBatch
  R-->>B: apply() writes task row (home = A) into B's tasks.sqlite
  B->>B: dispatch() filters wakes via ours()/works() -> skips A-homed task
  B->>B: Ledger::checkout() on B -> works(t) is false
  B-->>B: Err("task <id> lives on A — move it here first")
```

## What replicates and what does not

| Table / store | Replicates? | Mechanism & columns |
|---|---|---|
| `tasks` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1957` (`REPLICATED_TABLES`, `#L1858`). All 27 non-PK, non-`hlc` columns — the 26 in `COLS` (`crates/tasks/src/store.rs#L170-L173`): `title`, `brief`, `owner`, `state`, `reviewer`, `blockers_json`, `parent`, `project`, `where_`, `harness`, `external_json`, `thread`, `checkout_json`, `schedule_name`, `schedule_fire_ms`, `created_by`, `created_ms`, `updated_ms`, `no_progress_count`, `next_wake_after_ms`, `done_when`, `attachments_json`, `priority`, `home`, `resolved_blockers_json`, `accent`, plus `reopened_after` (`crates/tasks/migrations/0013_reopened_after.sql#L5`). |
| `wakes` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1957`. Columns: `agent`, `task`, `reason`, `key`, `count`, `claimed_by`, `created_ms` (`crates/tasks/migrations/0001_tasks.sql#L34-L44`). Filtered per home before dispatch (`crates/tasks/src/ledger.rs#L3234-L3264`). |
| `answered` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1957`. Columns: `sender`, `timestamp` (`crates/tasks/migrations/0002_answered.sql#L3-L8`). Deduplicates channel replies across lease handovers. |
| `packets` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1957`. Columns: `task`, `kind`, `json`, `at_ms` (`crates/tasks/migrations/0007_packets.sql#L6-L13`). Decision/review packets visible and answerable from any engine. |
| Task threads (`tasks.thread`) | **Yes (via `document`)** | The `thread` id replicates on `tasks`; the thread itself is a `Binding::TaskThread` document (`crates/tasks/src/thread.rs#L40-L67`) whose index replicates via `document`'s `replica::attach` (`crates/document/src/lib.rs#L290`) and whose Yjs CRDT state syncs across peers via `theuth/docsync/1` (with `documents/mirror/` merge-on-apply fallback, `crates/document/src/mirror.rs#L3-L15`). Thread homing follows `move_home` (`crates/tasks/src/thread.rs#L69-L82`, `crates/tasks/src/ledger.rs#L2171-L2173`). |
| `task_events` | **No** | Not attached (`crates/tasks/migrations/0001_tasks.sql#L47-L57`). Explicitly engine-local (`crates/tasks/src/store.rs#L760-L770` relies on local `created` events for `home` backfill). |
| `activity`, `activity_cursor` | **No** | Engine-local feed tailing `task_events` (`crates/tasks/migrations/0004_activity.sql#L1-L20`, `crates/tasks/src/activity.rs#L1-L6`). |
| `task_thread_entries`, `task_wake_cursors` | **No** | Local thread entry index (`since_ms`) and per-agent comment-wake delivery cursors (`crates/tasks/migrations/0012_thread_entries.sql#L1-L21`). |
| `write_budget` | **No** | Local per-session cross-task write cap (`crates/tasks/migrations/0001_tasks.sql#L59-L63`). |
| `home_backfill` | **No** | Local one-time migration marker (`crates/tasks/migrations/0009_home.sql#L6-L10`). |
| `_replica_log` | **No** | Local trigger staging table drained into the replica outbox (`crates/replica/src/engine.rs#L1202-L1218`). |

## Conflict rule for `state`

`tasks.state` uses a custom `replica::ColumnMerge` policy (`crates/replica/src/types.rs#L161-L178`), registered as `StateMergePolicy` before `replica::attach` (`crates/tasks/src/lib.rs#L1872-L1922`, `#L1954-L1957`, `crates/replica/src/engine.rs#L431-L454`) and evaluated during `apply_row` whenever an incoming write competes with an existing clocked local value (`crates/replica/src/apply.rs#L1348-L1405`):

- **Terminal states win over concurrent non-terminal writes:** In `StateMergePolicy::wins` (`crates/tasks/src/lib.rs#L1883-L1904`), `done` and `cancelled` beat any concurrent non-terminal state (`backlog`, `todo`, `doing`, `review`, `blocked`) even if the non-terminal write carries a strictly newer HLC. Same-class writes (both non-terminal, or terminal vs terminal such as `done` vs `cancelled`) fall back to standard HLC LWW (`ctx.incoming_hlc > ctx.local_hlc`, `crates/tasks/src/lib.rs#L1886-L1888`, tie-broken deterministically by `origin` in `crates/replica/src/types.rs#L27-L40`).
- **Explicit reopens via `reopened_after`:** Migration `0013_reopened_after.sql` adds the replicated causal marker column `tasks.reopened_after TEXT` (`crates/tasks/migrations/0013_reopened_after.sql#L1-L5`). When `Ledger::update` transitions a task out of `done`/`cancelled` into a non-terminal state (`crates/tasks/src/ledger.rs#L1845-L1851`), it persists through `Ledger::save_reopen` → `Store::put_reopen` (`crates/tasks/src/ledger.rs#L791-L800`, `crates/tasks/src/store.rs#L268-L343`), which reads the row's prior `hlc`, ticks `next_hlc` strictly past it (`crates/tasks/src/store.rs#L215-L250`), and atomically writes that prior row HLC into `reopened_after` (monotonically keeping the maximum). `StateMergePolicy::context_columns` requests `reopened_after` (`crates/tasks/src/lib.rs#L1879-L1881`), which `apply_row` resolves to its effective post-LWW value across local state and the incoming batch (`crates/replica/src/apply.rs#L1360-L1391`) and Negentropy repair ships alongside `state` without skipping policy columns on peer clock dominance (`crates/replica/src/reconcile.rs#L654-L711`). A non-terminal write supersedes a terminal write at `terminal_hlc` if and only if `reopened_after >= terminal_hlc` and the non-terminal write's HLC is strictly greater than `terminal_hlc` (`crates/tasks/src/lib.rs#L1889-L1903`).

## Tests

- **Two-node loopback convergence suite (`crates/tasks/tests/two_node_sync.rs`):** Exercises two `Engine` + `Store` + `Ledger` nodes wired via `tasks::attach_replica` over an in-process `replica::Transport` switch:
  - `create_move_and_home_checkout_refusal` (`crates/tasks/tests/two_node_sync.rs#L325-L420`): creating on A replicates `id`, `owner`, `state`, and `home` to B; moving on B replicates back to A; B is refused checkout of an A-homed task while A succeeds.
  - `partition_divergent_moves_converge_without_duplicates` (`crates/tasks/tests/two_node_sync.rs#L425-L557`): after partitioning, divergent moves, disjoint column edits, and independent creates on both nodes converge on reconnect to identical board rows with zero duplicates.
  - `terminal_done_wins_over_later_concurrent_doing_and_reopen_propagates` (`crates/tasks/tests/two_node_sync.rs#L564-L642`): a partitioned `done` beats a home-node `doing` checkout with a strictly newer HLC, and a subsequent connected reopen (`done → todo`) propagates to both nodes.
  - `terminal_cancelled_wins_over_later_concurrent_doing_and_reopen_propagates` (`crates/tasks/tests/two_node_sync.rs#L650-L759`): same for `cancelled` vs newer concurrent `doing`, followed by a connected reopen on the home node and a second partition where a new `done` again beats a later concurrent `doing`.
- **Single-ledger unit tests:** checkout refusal for foreign-homed and `NULL`-home tasks (`crates/tasks/src/ledger.rs#L8607-L8653`) and `move_home` checks including offline-home moves (`crates/tasks/src/ledger.rs#L8756`, `#L8867`).

## Open questions

1. **Partitioned `move_home`:** If two disconnected engines both move an offline-homed task to different targets, plain LWW on `tasks.home` converges on one target, while each side may have emitted a `reassigned` wake and thread `MoveHome`; whether extra fencing is needed beyond `fenced()` (`crates/tasks/src/ledger.rs#L291-L293`) is unverified.
2. **Replicated audit history:** `task_events` and `activity` are currently engine-local (`crates/tasks/migrations/0004_activity.sql#L1`); whether cross-node audit history should stay in the replicated task thread document or eventually replicate `activity` remains open.
3. **Late-connecting peers:** The boot first-sync latch waits only for peers connected at startup (`docs/design/182-task-home.md#L93-L96`); a peer that reconnects later merges via LWW and `fenced()`, and any local work already performed outside the ledger (files, shell) stays where it ran (`docs/design/182-task-home.md#L100-L101`).
