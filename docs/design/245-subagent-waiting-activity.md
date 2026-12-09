# 245 — Subagent Waiting Activity (Engine Wire Shape & As-Built)

Status: as-built (engine half; UI dash update is a separate task consuming this wire shape).
Related: [93-as-built-SUBAGENT-STRIP.md](93-as-built-SUBAGENT-STRIP.md), [112-chat-bottom-stack.md](112-chat-bottom-stack.md), [155-activity.md](155-activity.md), [208-attention-graph.md](208-attention-graph.md).

## Problem

When a subagent's turn ends (`AgentState::Idle`) while it still owns a pending wake — a `remind_me_in` reminder, a scheduled fire, a running background shell job, a live PTY/terminal, an active child of its own, or an outstanding `send_message{await_reply: true}` — the subagent is still active and its dash above the composer should stay visible rather than disappearing.

## Display-Only Constraint

Everything added here is **display state only**:
- Does **not** alter continuation, wake, or quiet-children delivery rules (`Ledger::activity`, `Ledger::child_pending_activity`, `stopped_by_parent`, `PeerActivity::active`, `AgentState`, `PeerLiveState`, `PeerStateWord`, `working_children` all keep their exact prior meanings).
- Stopping a subagent (`stop_subagent`, `StopChild`, `OwnerStopSubagent`) marks its display state `idle` with `waiting_on: []` **immediately**, even if reminders or jobs linger until async cleanup completes. A later `TurnStarted` / `TurnResumed` / respawn clears the explicit-stop override.

## Additive Wire Shape

All new fields use `#[serde(default)]` and keep every existing field unchanged.

### Shared Types (`crates/agent/src/lib.rs`)

- `SessionActivityState`: `"running" | "waiting" | "idle"` (`#[serde(rename_all = "snake_case")]`, default `"idle"`).
  - `"running"`: a turn is actively running or blocked on an approval prompt (or observed child is `running` / `requires_action`).
  - `"waiting"`: not actively running a turn (or blocked mid-turn in `send_message{await_reply: true}`), while owning at least one item in `waiting_on`.
  - `"idle"`: neither running nor waiting on any pending wake, or explicitly stopped.
- `WaitingKind`: `"reminder" | "schedule" | "job" | "terminal" | "child" | "reply"`.
- `WaitingItem`:
  ```json
  {
    "kind": "reminder",
    "id": "r1",
    "label": "check deploy status",
    "due_ms": 1700000300000
  }
  ```
  `due_ms` is omitted (`skip_serializing_if = "Option::is_none"`) when not applicable (`job`, `terminal`, `child`, `reply`, or event-triggered schedules without a fixed fire instant).

### Snapshot Payloads

1. `SessionActivity` (carried on `AgentInfo.activity` in `list_agents` / `list_activity`, `GraphNode.activity` in `agent_graph` / `agent.graph`, and `ActivityOf`):
   ```json
   {
     "state": { "state": "idle" },
     "last_active": "2026-12-08T16:34:00Z",
     "turn_started_at": null,
     "jobs": 0,
     "ptys": 0,
     "children": 0,
     "working_children": 0,
     "asks": null,
     "live": true,
     "waiting_since_ms": null,
     "activity": "waiting",
     "waiting_on": [
       {
         "kind": "reminder",
         "id": "r1",
         "label": "check deploy status",
         "due_ms": 1700000300000
       }
     ]
   }
   ```
2. `PeerActivity` (carried on `PeerInfo.activity` in `discover_peers` / `ListPeers`):
   Same two additive fields (`activity`, `waiting_on`), forwarded directly from `SessionActivity`.

### Live Event Stream (`agent.events@1`)

New additive variant `AgentEvent::SessionActivityChanged`:
```json
{
  "type": "SessionActivityChanged",
  "session": "019a0000-0000-7000-8000-000000000001",
  "activity": "waiting",
  "waiting_on": [
    {
      "kind": "reminder",
      "id": "r7",
      "label": "follow up later",
      "due_ms": 1700000120000
    }
  ]
}
```

Emitted (deduplicated against the last emitted `(activity, waiting_on)` per session) on:
- Turn edges (`TurnStarted`, `TurnResumed`, `TurnFinished`, pause cut)
- Explicit stop (`StopChild` / `stop_subagent` / `OwnerStopSubagent`) and session deletion
- Reminder set / fire / cancel / rearm (`ReminderEvent`, `Settle::Reminder`)
- Non-cell background job start / finish and PTY open / close (forwarded via `CellJobWatch` edge-only messages, plus `Admit`/`Settle` fallback — covers both native and ACP children for any job/PTY managed by `tools::Jobs`, including watched terminals)
- Pending schedule updates (`SetSessionSchedules`, pushed by `crates/schedule`)
- `send_message{await_reply: true}` registration, settlement, drop, and expiry
- Approval requested / resolved
- Observed (watch-only) child state changes (`ObservedChildChanged`)

Every change walks up the ancestor chain (up to 64 hops) and emits `SessionActivityChanged` for each ancestor whose own `(activity, waiting_on)` changed (adding/removing `{ kind: "child", id, label }`), so parent views stay current even when a grandchild changes state while the intermediate child's turn is over.

### Frontend Integration Notes

- Initial load: read `row.activity?.activity` (`"running" | "waiting" | "idle"`) and `row.activity?.waiting_on` from `list_agents` (`AgentInfo`). Treat `activity !== "idle"` (with fallback to existing `live(row.state.state)` for older engines) as active in `stripRows` / `BackgroundArea`.
- Live updates: handle `e.type === "SessionActivityChanged"` in `reduce.ts`'s `trackRow`, patching `row.activity = { ...row.activity, activity: e.activity, waiting_on: e.waiting_on }` on ancestor `children[e.session]` entries.
- Tooltip / card copy: use `waiting_on` items to distinguish `"waiting"` (e.g. reminder countdown from `due_ms`, running job/terminal label, active child name, awaited reply peer) from `"running"`.

## Known Coverage Boundaries

- External-harness (ACP) children are covered for every job, PTY, watched terminal, reminder, awaited reply, and observed child the engine's `Jobs` / `Agents` actors know about. Processes or timers spawned entirely inside an external harness process without calling theuth tools are invisible to the engine.
- Remote-owned sessions on peer engines report `activity: "running" | "idle"` from `SessionSummary.running` on the local graph; detailed remote `waiting_on` stays on the owning engine until replicated.
