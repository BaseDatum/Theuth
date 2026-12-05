# 242 — Task board sync across the mesh (as built)

*Status: as built on `main` (replication via `crates/replica` + per-task homing from [182-task-home.md](182-task-home.md)); terminal-state conflict resolution and two-node loopback tests are marked where they land in parallel with task `01a24772-384e`.*

## What and why

Across paired mesh engines, the task board combines two mechanisms — shapes **(a)** and **(c)** of the design space:

- **(a) Per-column last-writer-wins (LWW) row replication** of the task tables via `replica::attach` (`crates/tasks/src/lib.rs#L1812-L1826`), keyed by hybrid logical clocks (`crates/replica/src/engine.rs#L143-L196`, `crates/replica/src/apply.rs#L1342-L1346`). Any engine can read the full board and accept user edits (comments, answers, priority, reassignments, moves) even while offline or partitioned; disjoint columns merge cleanly and concurrent writes to the same column converge without a coordinator.
- **(c) A per-task home engine (`tasks.home`)** for execution authority (`crates/tasks/migrations/0009_home.sql#L1-L4`, `docs/design/182-task-home.md#L24-L35`). Only the task's home engine dispatches wakes, checks out the task (foreign checkouts fail via `lives_elsewhere` at `crates/tasks/src/ledger.rs#L409-L420`), runs claim/orphan sweeps, and accepts owner-agent writes (`crates/tasks/src/ledger.rs#L385-L390`, `#L428-L439`, `#L2137-L2148`, `#L2770-L2779`).

**Why (a) + (c) instead of the alternatives:**

- **Why not (b) a single leader / hub for all writes and desks?** The initial mesh design ran all agent desks and wake dispatch on one hub lease holder (`docs/design/67-agents.md#L169-L171`). Because agents are per-engine files (with `theuth` present on every engine), a partition or handover-grace window (`mesh.handover_secs`) left two engines dispatching the same replicated wake queue to their own same-named desks and un-claiming each other's in-flight claims (`docs/design/182-task-home.md#L14-L20`). A single write leader would also block offline edits and couple local agents to hub availability.
- **Why trigger-captured per-column LWW instead of SQLite sessions or CRDT extensions?** Spiking SQLite's session extension showed it hooks only one connection (missing recycled `sqlx` pool connections) and carries no HLC on deletes, while `cr-sqlite` carried unproven SQLCipher linking and ~2.5× insert overhead (`docs/design/67-replica-spike.md#L33-L43`).

## How it works

At plugin startup, `TasksPlugin::start` opens `tasks.sqlite` and attaches four tables to the replica (`crates/tasks/src/lib.rs#L1812-L1826`):

```rust
match replica::attach(store.pool(), &["tasks", "wakes", "answered", "packets"]).await {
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

`Engine::attach` inspects each attached table with `PRAGMA table_info` (`crates/replica/src/engine.rs#L1143-L1172`) and installs `AFTER INSERT`, `AFTER UPDATE`, and `AFTER DELETE` triggers writing changed non-PK, non-`hlc` columns into `_replica_log` (`crates/replica/src/engine.rs#L233-L237`, `#L1194-L1245`), which the replica polls every 200 ms into `ChangeBatch`es (`crates/replica/src/engine.rs#L5-L10`, `#L29-L30`). `Store::put` uses `INSERT INTO tasks (...) ON CONFLICT(id) DO UPDATE SET ...` (`crates/tasks/src/store.rs#L199-L250`) so `AFTER UPDATE` triggers (`WHERE NEW.<c> IS NOT OLD.<c>`, `crates/replica/src/engine.rs#L1225-L1228`) only emit columns that actually changed, preventing an unrelated edit from re-stamping a stale `home` or `checkout_json`. Incoming changes compare against per-column clocks in `col_clock` (`crates/replica/src/apply.rs#L1273`, `#L1342-L1346`). `mesh::reannounce_on_connect` re-emits open tasks' `home` column under existing clocks on connect to heal staggered upgrades (`crates/tasks/src/lib.rs#L1815-L1823`, `docs/design/182-task-home.md#L42`).

On creation, `Ledger::create` stamps `home` via `home_for` — this engine if it has the owner agent (or `theuth` / `user`), else the single peer with that agent (`crates/tasks/src/ledger.rs#L902-L906`, `#L1058-L1069`). Before `SetEngine` completes at boot, `home` starts `NULL` and `Ledger::set_engine` stamps locally created tasks (`crates/tasks/src/lib.rs#L1842-L1843`, `crates/tasks/src/ledger.rs#L453-L457`). Legacy `NULL`-home rows are worked only by the hub lease holder (`crates/tasks/src/ledger.rs#L385-L390`) and homed on first checkout (`crates/tasks/src/ledger.rs#L2160-L2162`). Moving a task's home via `Ledger::move_home` checks target reachability and agent presence, writes the new `home`, fences any live checkout (`orphaned = true`, `epoch + 1`, reinforced by `fenced()` checking `c.orphaned || home != c.engine`), drops claimed wakes, moves the thread document's home, and raises a `reassigned` wake (`crates/tasks/src/ledger.rs#L286-L288`, `#L1929-L2014`).

```mermaid
sequenceDiagram
  participant A as Engine A (home)
  participant R as Replica (per-column LWW)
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
| `tasks` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1812`. All 26 non-PK, non-`hlc` columns (`crates/tasks/src/store.rs#L162-L165`): `title`, `brief`, `owner`, `state`, `reviewer`, `blockers_json`, `parent`, `project`, `where_`, `harness`, `external_json`, `thread`, `checkout_json`, `schedule_name`, `schedule_fire_ms`, `created_by`, `created_ms`, `updated_ms`, `no_progress_count`, `next_wake_after_ms`, `done_when`, `attachments_json`, `priority`, `home`, `resolved_blockers_json`, `accent`. |
| `wakes` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1812`. Columns: `agent`, `task`, `reason`, `key`, `count`, `claimed_by`, `created_ms` (`crates/tasks/migrations/0001_tasks.sql#L34-L44`). Filtered per home before dispatch (`crates/tasks/src/ledger.rs#L3018-L3048`). |
| `answered` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1812`. Columns: `sender`, `timestamp` (`crates/tasks/migrations/0002_answered.sql#L3-L8`). Deduplicates channel replies across lease handovers. |
| `packets` | **Yes** | Attached in `crates/tasks/src/lib.rs#L1812`. Columns: `task`, `kind`, `json`, `at_ms` (`crates/tasks/migrations/0007_packets.sql#L6-L13`). Decision/review packets visible and answerable from any engine. |
| Task threads (`tasks.thread`) | **Yes (via `document`)** | The `thread` id replicates on `tasks`; the thread itself is a `Binding::TaskThread` document (`crates/tasks/src/thread.rs#L40-L67`) whose index replicates via `document`'s `replica::attach` (`crates/document/src/lib.rs#L290`) and whose Yjs CRDT state syncs across peers via `theuth/docsync/1` (with `documents/mirror/` merge-on-apply fallback, `crates/document/src/mirror.rs#L3-L15`). Thread homing follows `move_home` (`crates/tasks/src/thread.rs#L69-L82`, `crates/tasks/src/ledger.rs#L1988-L1990`). |
| `task_events` | **No** | Not attached (`crates/tasks/migrations/0001_tasks.sql#L47-L57`). Explicitly engine-local (`crates/tasks/src/store.rs#L667-L677` relies on local `created` events for `home` backfill). |
| `activity`, `activity_cursor` | **No** | Engine-local feed tailing `task_events` (`crates/tasks/migrations/0004_activity.sql#L1-L20`, `crates/tasks/src/activity.rs#L1-L6`). |
| `write_budget` | **No** | Local per-session cross-task write cap (`crates/tasks/migrations/0001_tasks.sql#L59-L63`). |
| `home_backfill` | **No** | Local one-time migration marker (`crates/tasks/migrations/0009_home.sql#L6-L10`). |
| `_replica_log` | **No** | Local trigger staging table drained into the replica outbox (`crates/replica/src/engine.rs#L1174-L1189`). |

## Conflict rule for `state`

*Landing with task `01a24772-384e` (branch `th/01a24772-board-converge`).*

On current `main`, `tasks.state` merges under plain per-column HLC LWW (`crates/replica/src/apply.rs#L1342-L1346`), so a concurrent non-terminal write with a slightly higher clock can overwrite a terminal state. Per the owner decision of 2026-12-05, **`done` and `cancelled` win over concurrent replicated writes**, and **reopening a closed task is an explicit, newer user action** rather than an accidental LWW overwrite.

## Tests

- **Planned two-node loopback test (`crates/tasks/tests/`):** *landing with task `01a24772-384e` (branch `th/01a24772-board-converge`)* — end-to-end two-engine replication test exercising convergence across paired `tasks.sqlite` stores and the terminal-state conflict rule (`crates/tasks/tests/` does not yet exist on `main`).
- **Existing single-ledger unit tests:** checkout refusal for foreign-homed and `NULL`-home tasks (`crates/tasks/src/ledger.rs#L8113-L8145`) and `move_home` checks including offline-home moves (`crates/tasks/src/ledger.rs#L8264`, `#L8375`).

## Open questions

1. **Terminal-vs-terminal and reopen mechanics for `state`:** When `01a24772-384e` lands, how are concurrent `done` vs `cancelled` resolved, and how does the apply path distinguish an explicit newer user reopen from a concurrent pre-close write (e.g. a column-specific merge rule in `crates/replica`, a monotonic reopen counter, or causal clock ordering)?
2. **Partitioned `move_home`:** If two disconnected engines both move an offline-homed task to different targets, plain LWW on `tasks.home` converges on one target, while each side may have emitted a `reassigned` wake and thread `MoveHome`; whether extra fencing is needed beyond `fenced()` (`crates/tasks/src/ledger.rs#L286-L288`) is unverified.
3. **Replicated audit history:** `task_events` and `activity` are currently engine-local (`crates/tasks/migrations/0004_activity.sql#L1`); whether cross-node audit history should stay in the replicated task thread document or eventually replicate `activity` remains open.
4. **Late-connecting peers:** The boot first-sync latch waits only for peers connected at startup (`docs/design/182-task-home.md#L93-L96`); a peer that reconnects later merges via LWW and `fenced()`, and any local work already performed outside the ledger (files, shell) stays where it ran (`docs/design/182-task-home.md#L100-L101`).
