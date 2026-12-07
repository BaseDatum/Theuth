# 243 — Task execution graphs

Status: design v1 · 2026-12-07 · not built · written against `bd/main` `e2d565792`. Changes nothing by default: every task without a `graph` runs on the built-in `freeform` graph, which is today's routing. Starts after tool profiles (task `01a2505c-15d5`); the six build tasks are filed (§2). How it relates to 214, 242, profiles, items, 236, 238 and 233: §0.2.

## 0. The owner's ask

Pushing one feature through the agent team (desk theuth → eng-lead → engineer desk → builder child → review child → merge child → release/qa) costs far more usage than one session with subagents. Five causes:

1. every wake re-reads a big standing prompt;
2. the route a task takes lives in prose (charters, briefs, habits) and is re-derived by each agent on every wake;
3. builds and tests are repeated in cold worktrees at the build, review and merge stages;
4. sent-back rounds are unbounded (some tasks went to 5 rounds);
5. handoffs are prose paperwork.

Tool profiles fix (1). This design fixes the routing. In the owner's words: *"aligning a task to an execution graph, essentially defining in code how a task moves through agents, which predicates that each agent would need a role that we can assign to a part of the graph."*

Rulings, 2026-12-07:

> 1. **Who picks a graph.** Whoever files a task picks its graph. New graphs can be defined: agents can create them and the user approves them. Not everyone uses theuth for software, so graphs and roles are generic. The built-ins must include non-software graphs as well as software ones.
> 2. **Leaving the graph.** An agent's only off-graph move is to send the task back to its manager (`reports_to`). The manager can re-route it, or send it on to the user. No other off-graph arrows.
> 3. **Where graphs live.** Graphs are files, like routines, live-reloaded, in the data dir. Agents can create them, and they land as drafts needing the user's approval before tasks can use them.

### 0.1 What exists today (read from `bd/main`)

- A task has one `owner`, an optional `reviewer`, `blockers`, a `parent` and a `state` (`crates/tasks/src/types.rs#L255-L331`); the states are backlog, todo, doing, review, blocked, done, cancelled (`crates/tasks/src/types.rs#L50-L65`).
- Who may move what is one hand-written table, `Ledger::guard` (`crates/tasks/src/ledger.rs#L1945-L2030`): the reviewer sends back or closes, self-review only against an explicit `done_when`. Nothing in the ledger knows a route: after `review` the next actor is whoever the agent named.
- An episode ends with a `Disposition`: done, review{reviewer}, blocked{on}, delegated{to}, continuing{by} (`crates/tasks/src/types.rs#L513-L536`), applied by `task_update` (`crates/tasks/src/tools.rs#L1375-L1434`). An episode that ends without one is set `blocked: no continuation` (`crates/tasks/src/ledger.rs#L4510-L4518`) and its manager is woken `review` (`crates/tasks/src/types.rs#L408-L424`).
- A wake is a reason from a closed enum of 12 (`crates/tasks/src/types.rs#L337-L364`) raised for one agent (`crates/tasks/src/ledger.rs#L962-L998`) and delivered as one generic input, `Wake: task … Reason: …` plus the task record (`crates/roster/src/desk.rs#L425-L534`). The desk derives what to do from its charter and the thread every time.
- `task_reassign` hands a task to any agent with a stated fit (`crates/tasks/src/ledger.rs#L2472-L2500`); `escalate` files a decision to the caller's manager (`crates/tasks/src/ledger.rs#L3041-L3051`). Both are free arrows.
- The reporting line is `reports_to` read through `DeskRouter::manager_of` (`crates/tasks/src/lib.rs#L83-L95`, `crates/roster/src/lib.rs#L5703-L5709`); `in_line` walks it (`crates/tasks/src/ledger.rs#L1105-L1123`); visibility is `can_see` (`crates/tasks/src/ledger.rs#L4721-L4732`).
- Agents are `agents/<name>.md` with `deny_unknown_fields` front matter (`crates/roster/src/file.rs#L14-L45`). There is no `roles` key; `capabilities` is free prose. `profile:` already exists and means the **compactor** profile `auto|standard|small` (`crates/roster/src/file.rs#L38`, `#L101-L104`, `crates/roster/src/types.rs#L278-L281`).
- `agent_propose` writes a paused file with `proposed_by` and files a `hire_agent` approval as a task owned by the proposer's manager (`crates/roster/src/tools.rs#L287-L300`, `crates/roster/src/proposals.rs#L8-L45`, `crates/roster/migrations/0001_roster.sql#L23-L28`); `ApproveAgent` clears `paused`/`proposed_by` and closes the task (`crates/roster/src/lib.rs#L139-L150`, `#L5340-L5372`).
- Routines are `schedules/<name>.md`, `deny_unknown_fields` front matter parsed by `file::parse` (`crates/schedule/src/file.rs#L671-L707`, `#L718-L735`), the directory watched by `notify` with a 300 ms debounce that sends `Reconcile` (`crates/schedule/src/lib.rs#L4382-L4410`). A routine's `until` check runs a login-shell command with no model, 120 s cap, 2 KiB output tail (`crates/schedule/src/lib.rs#L756-L786`) — the model for mechanical stages.
- `tasks`, `wakes`, `packets` **and `task_events`** replicate across the mesh (`crates/tasks/src/lib.rs#L2150`, `crates/tasks/migrations/0014_task_events_replica.sql#L1-L10`); only the home engine dispatches and checks out (242).

### 0.2 How this relates to other designs

- **214 (routine and task graphs)** draws *dependencies between tasks* (`blockers`, `parent`) live. This doc is the *route one task takes through agents*. They meet in one place: 214's node gains the stage chip (D18). 214's renderer (`@xyflow/react`, ELK) draws graph files too.
- **242 (board sync)** — new task columns replicate under plain per-column LWW; `stage` is written only by the home engine, so concurrent writes arise only across a partition, and a terminal `state` winning under 242's policy closes the task whatever `stage` says (the home engine rewrites `stage` to `end` on its next touch). 242's table lists `task_events` as local; that row is stale — migration 0014 made it replicate, which D13 relies on.
- **Tool profiles** (no design doc yet; tasks `01a2505a-7ac1` → `01a2505c-15d5` engine → `-47f5`, `-77d2`, `-7850`, `-789d`) cut cause (1); D16 lists exactly what this design needs from them. **236 (armory)** is superseded by those tasks; its `loadout:` key is not used here.
- **238 (desk streams)** gives a stage with its own `tools_profile` a session of its own (D16).
- **Items** (no design doc yet; engine task `01a25098-b8c4`) sit above tasks; each task under an item runs its own graph (D9).
- **233 (Workspaces)** are UI lenses over projects; to avoid the clash, the warm directory a stage reuses is a `tree` (D12).

## 1. Decisions

**D1. A graph is a file: `~/.theuth/graphs/<name>.md`.** Front matter is the machine part, the body is prose for humans and filers ("when to pick this graph"); the engine never reads the body. Name `[a-z0-9-]{1,32}`, the file stem. `deny_unknown_fields`, parsed with the same `gray_matter` YAML engine as schedules. Shape:

```yaml
---
title: Software feature
description: Build, gate, review on the same tree, merge, release check.
for: [software, code-change]        # kinds of work; free tags, shown when filing
status: approved                    # draft | approved — see D3
proposed_by: agent:eng-lead         # set by graph_draft; cleared on approval
params:                             # filled at filing; substituted shell-quoted
  repo:  { required: true, pattern: "^/[^\\s]+$" }
  base:  { default: "main", pattern: "^[A-Za-z0-9._/-]+$" }
  check: { default: "just check" }
lock: cargo                         # optional: actions of graphs sharing a lock run one at a time per engine
cleanup: true                       # remove the stage tree when the task ends (default true)
start: prepare
stages:
  prepare:
    action: { worktree: { repo: "{{params.repo}}", ref: "{{params.base}}" } }
    tree: new
    next:
      - { when: exit_ok, to: build }
      - { when: exit_fail, to: manager }
  build:
    role: builder
    tree: { same_as: prepare }
    tools_profile: build
    brief: |
      Build {{task.title}} in {{tree.path}} (branch {{tree.branch}}).
      Done when: {{task.done_when}}. Commit; do not merge. Finish with disposition done.
      {{#prev}}Sent back from {{prev.stage}} (round {{round}}/{{limit}}): {{prev.note}}{{/prev}}
    next:
      - { when: done, to: gate }
  gate:
    action: { run: "{{params.check}}", cwd: tree, timeout: 30m }
    next:
      - { when: exit_ok, to: review }
      - { when: exit_fail, to: build, limit: 2, over: manager }
  review:
    role: reviewer
    verdict: true
    tree: { same_as: prepare }
    tools_profile: review
    brief: |
      Review {{tree.head}} in {{tree.path}} against: {{task.done_when}}.
      The gate passed; its output tail: {{prev.output}}. Do not rebuild.
      Answer with verdict accept or send_back and one note.
    next:
      - { when: accept, to: merge }
      - { when: send_back, to: build, limit: 2, over: manager }
  merge: { role: merger, tree: { same_as: prepare }, brief: "…", next: [ { when: done, to: release_check } ] }
  release_check:
    action: { run: "just release-check", cwd: tree, timeout: 20m }
    next:
      - { when: exit_ok, to: end }
      - { when: exit_fail, to: manager }
---
Pick this for a change that adds behaviour and needs a second pair of eyes.
```

`end` and `manager` are reserved stage targets: `end` closes the task (`done`, `done_because: criteria_met` written by `system`); `manager` is the send-back of D9. `user` is a reserved **role**.

**D2. Load, validate, live-reload like schedules.** A `Graphs` actor in `crates/tasks` (new module `graph/`) reads `graphs/` at start and on every `notify` event, non-recursive, 300 ms debounce, then `Reconcile` — the schedule idiom (`crates/schedule/src/lib.rs#L4382-L4410`). Validation returns one user-facing reason per failure, like `file::parse`:
- unknown key; `start` not a stage; a `to` that is not a stage, `end` or `manager`;
- a stage unreachable from `start`, or a stage from which `end` is unreachable;
- a stage with both or neither of `role` / `action`; `verdict: true` without a role;
- a `when` not legal for the stage kind (D4); a `{{var}}` outside the closed set (D10);
- a `tree.same_as` naming a stage that does not precede it on every path;
- a back edge (a `to` reaching an earlier stage in a DFS from `start`) without `limit` — defaulted to 2 and written into the parsed form (D5);
- role or param names outside `[a-z][a-z0-9-]{0,31}`; a `params` pattern that does not compile;
- **the closing rule:** every path to `end` passes a `verdict` stage whose role differs from the first role stage, or the graph declares `requires: [done_when]` — the self-review rule of `crates/tasks/src/ledger.rs#L2009-L2019`, kept.

A broken file keeps its last approved version usable for tasks already on it; new filings onto it are refused with the reason.

**D3. Draft → approved, versioned, the user approves.** A file's text has a sha256. Approval (the user only — a graph routes everyone's work and runs commands) writes a row to a new replicated table `graph_versions(name, version INTEGER, sha256, text, approved_by, approved_ms, PRIMARY KEY(name, version))` and sets `status: approved`, clears `proposed_by`. A file is *usable* at its latest approved version. Text whose hash differs from the latest approved row is **pending** whatever its `status:` says: writing `status: approved` by hand or by an agent approves nothing, the recorded hash does. The Graphs view shows a pending edit as a diff against the approved version with one Approve press (§E). Tasks pin `name@version` at filing (D7) and keep it through later edits; old versions are never deleted while a task references them.

**D4. Predicates are a closed set, evaluated by the engine.**

| `when:` | Stage kind | Holds when |
|---|---|---|
| `exit_ok` / `exit_fail` / `exit: [codes]` | action | the action's exit status is 0 / non-zero / in the list; a timeout or spawn error is `exit_fail` |
| `done` | role, no verdict | the holder disposed `done` (D9) |
| `accept` / `send_back` | role, `verdict: true` | the holder's verdict (D9) |
| `checks_done` | role | the holder's stage packet lists checks and every one is `done: true` (the review-packet `checks` shape, `crates/tasks/src/tools.rs#L1386-L1407`) |
| `set: <field>` | any | the task field is non-empty; fields: `done_when`, `external`, `attachments`, `tree` |
| `round_below: N` | any | this stage has been entered fewer than N times |
| `approve` / `refuse` | role `user` | the user's answer on the stage's decision packet |
| `always` | any | — |

`when:` takes one predicate or a list (all must hold). Transitions are tried in file order; the first that holds wins; none holds → `manager` with the reason `no transition matched`. **Why closed:** the user approves a graph once and it then runs unattended, so what it can do must be readable in the file and in its picture; the engine must decide with no model (cheap, deterministic, testable); and `graph_draft` is agent-callable — arbitrary code in a predicate would let an agent approve-launder a program. Anything richer goes in an `action` (D11), whose command the user approved by name and whose only output the engine reads is the exit status.

**D5. Loop limits.** Every back edge carries `limit` (default 2) and `over` (default `manager`; or a stage, or `user`). The engine counts traversals per task per edge in `rounds` (D7); traversal `limit + 1` goes to `over` instead, with `round limit 2 reached at review → build` in the thread. Stages whose role is `user` have no default limit (the user may send back as often as they like).

**D6. Roles on agents and resolution.** Agent front matter gains `roles: [builder, reviewer]` (list; role names as D2). `theuth`'s roles live in `roster.theuth` config like its other runtime fields. Resolving a stage's role for a task, in order:
1. **Explicit:** the filer's `assign: {reviewer: rv-1}` on `task_create`, if that agent holds the role, is unpaused and is in the filer's line (`in_line`) — else refused at filing.
2. **Candidates:** unpaused agents holding the role (`DeskRouter::is_paused`, `has_agent` on the home engine), searched in the filer's subtree (filer included), then its manager's subtree, walking up to the root; the first non-empty ring wins. The filer is `Task.created_by`; a user-filed task searches the whole roster.
3. **Choosing among several:** prefer candidates that own or reviewed a task in the same `project` closed in the last 7 days (warm context; agents have no project field — `crates/roster/src/file.rs#L14-L45`); then least loaded = fewest open tasks (`todo|doing|review|blocked`) owned or reviewed; then name order.
4. **No holder:** the filer's manager (`manager_of`; the user above the root). The event says `no holder for role reviewer`.
Resolution happens on stage entry, not at filing, so a hire or pause in between is honoured. A stage re-entered after a send-back goes to the same holder as before when still eligible.

**D7. Task fields, additive.** Migration `0015_graphs.sql` adds replicated nullable columns to `tasks` (and to `COLS`, `crates/tasks/src/store.rs#L170-L173`):

```rust
pub struct Task {
    // … existing fields …
    /// `name@version`; `None` = `freeform` (today's routing).
    #[serde(default)] pub graph: Option<String>,
    /// Current stage id; `None` under freeform. `"@manager"` while sent back (D9).
    #[serde(default)] pub stage: Option<String>,
    /// Filled `params` of the graph.
    #[serde(default)] pub params: BTreeMap<String, String>,
    /// Filer's explicit role holders.
    #[serde(default)] pub assign: BTreeMap<String, Owner>,
    /// Traversals per back edge, `"gate>build" → 1`.
    #[serde(default)] pub rounds: BTreeMap<String, u32>,
    /// The stage tree (D12).
    #[serde(default)] pub tree: Option<StageTree>,
}
pub struct StageTree { pub engine: String, pub path: String, pub branch: Option<String>, pub head: Option<String> }
```

There is no migration of existing rows: `NULL` graph is freeform. `freeform` is built-in, has no stages and is not overridable.

**D8. States are derived from the stage.** The engine writes `state` whenever it writes `stage`, so the board, `task_inbox`, wake `applies_to` and the 242 terminal-wins merge keep working unchanged:

| Stage | `owner` | `reviewer` | `state` |
|---|---|---|---|
| role, not verdict | the holder | the next verdict stage's holder if resolved, else unchanged | `todo` on entry; `doing` on checkout |
| role, `verdict: true` | unchanged (the last doer) | the holder | `review` |
| role `user`, verdict | unchanged | `user` | `review` (shows in `task_waiting_on_user`) |
| role `user`, no verdict | `user` | unchanged | `todo` |
| action | unchanged | unchanged | `doing`, no checkout |
| `@manager` | the manager | unchanged | `todo` |
| `end` | unchanged | unchanged | `done` |
| any, open `blockers` | unchanged | unchanged | `blocked` (stage kept) |

An action stage is `doing` with `checkout: None`; the orphan sweep skips checkout-less rows (`crates/tasks/src/ledger.rs#L4334-L4336`), and the action runner owns recovery (D11). `backlog` is "filed, not started": `todo` starts the graph at `start`. The user may still move anything (`crates/tasks/src/ledger.rs#L1948-L1961`): dropping a graph task in a column opens a menu of the stages that map to that column and sets the one picked (`@manager` when none maps), with an event; `done`/`cancelled` drops set `end`/cancel as today.

**D9. Dispositions, moves and the one off-graph arrow, under a graph (freeform unchanged).**
- `done` → "my stage is done": evaluate `next`. It never closes the task; only `end` does.
- `review{reviewer}` → refused: `this task runs graph software-feature@3; finish the stage with disposition done — the graph sends it to review (rv-1)`. Naming a reviewer is an off-graph arrow.
- `blocked{on}` / `delegated{to}` / `continuing{by}` → unchanged and stay in the stage; `BlockersResolved`/`ChildrenCompleted` wake the stage holder. A delegated child runs its own graph (the delegator picks, default freeform).
- **Verdicts:** `task_update(id, verdict: "accept" | "send_back", note)` from the verdict-stage holder; the note becomes `{{prev.note}}` for the next stage. `task_move review → done|todo` on a graph task is mapped to `accept`/`send_back`.
- **Send back to manager** — new disposition `returned { why }`: the stage holder hands the task to its own `reports_to`; `stage = "@manager"`, `owner = manager`, wake `reassigned`, thread `returned from review: <why>`. It is the only off-graph move an agent has. From `@manager` the manager (or anyone above it, or the user) either calls `task_route(id, stage, why)` — re-enter any stage, optionally `graph:` to switch graph (new pin, `rounds` cleared) — or `returned` again, which walks one level up and ends at the user.
- `task_reassign` → allowed only to another eligible holder of the current stage's role (same stage); anything else is refused with `send it back to your manager (disposition returned)`.
- `escalate` → unchanged: it asks a question, the task stays in its stage blocked on `decision:<id>`.
- An episode that closes without a disposition (`no continuation`) is treated as `returned` with that reason.
- Items (task `01a25098-b8c4`, no design doc yet) group tasks; each task runs its own graph; an item's computed status reads `state`, which D8 keeps meaningful. Nothing in items reads `stage`.

**D10. Targeted wakes carry the stage brief.** On entering a role stage the engine raises exactly one wake, for the resolved holder: `assigned` when the owner changes, `resumed` when the same holder re-enters after a send-back, `review` for a verdict stage. **No new `WakeReason`:** `wakes` replicates and the enum is closed (`crates/tasks/src/types.rs#L337-L364`), so a new variant would be unparseable on an older peer. Nobody else is woken by a graph transition (today a review hand-back also wakes via the reviewer the agent picked; here the graph picked). `wake_text` gains, after `<task>`, one block:

```text
<stage graph="software-feature@3" stage="review" round="1/2" verdict="true" tree="/tmp/wt-x" next="accept → merge · send_back → build">
Review 9f3c2a1 in /tmp/wt-x against: … The gate passed; its output tail: … Do not rebuild.
</stage>
```

Template variables are a closed set: `task.title`, `task.brief`, `task.done_when`, `task.id`, `params.<name>`, `tree.path|branch|head|engine`, `prev.stage`, `prev.note`, `prev.output` (the last action's 2 KiB tail), `round`, `limit`, `holder`, plus the section `{{#prev}}…{{/prev}}` shown only after a transition. Rendering is literal substitution, no logic.

**D11. Mechanical stages run in the engine, with no model.** `action` is one of:
- `run: <command>` with `cwd: tree | <absolute path>`, `timeout` (default 20m, max 2h), `environments: [names]` (232): the `until_check` path (`crates/schedule/src/lib.rs#L767-L786`) with the timeout raised, on the task's home engine, as actor `system`.
- `worktree: { repo, ref }`: `git -C repo worktree add --detach <data_dir>/trees/<task-id> ref`; sets `Task.tree`.
- `cleanup`: removes the tree (`git worktree remove` or the directory under `trees/`); also run automatically at `end` and at cancel when the graph says `cleanup: true`.

Params are substituted shell-quoted; nothing else is interpolated. The approved file text is the approval of the command: no per-run approval card (open question Q2). Output tail → thread (folded) and `prev.output`; exit → predicate. Concurrency: at most `graphs.max_actions` (default 2) running per engine, and one at a time per `lock:` name — builds on one machine queue instead of colliding. Recovery: the runner writes `action_start`/`action_end` task events; at engine start, an action stage with a start and no end is re-run, so actions must be idempotent (documented in the file format; `worktree` and `cleanup` are by construction).

**D12. Tree continuity.** "Workspace" already names 233's lenses over projects, so the key is `tree:`. `tree: new` — this stage creates the tree (a `worktree` action, or a role holder setting `task_update(tree: {…})`). `tree: { same_as: <stage> }` — the stage uses that tree: placement pins `where` to `tree.engine` (67 §8, `place`), the brief gets `tree.path`, action `cwd: tree` resolves to it. Missing path on entry → `manager` with `tree gone: <path>`. This is what lets review and merge reuse the build's warm `target/` instead of three cold builds.

**D13. Every transition is a task event.** `task_events` rows (replicated since 0014): `field: "stage"`, before/after stage ids; `field: "transition"`, after `gate → build when exit_fail round 1/2`; `field: "holder"` when resolution picked someone, after `rv-1 (role reviewer, least loaded)`; `action_start`/`action_end` with exit status. `TaskChanged{kind: Moved}` fires as today; the thread gets one line per transition.

**D14. Agent drafts, user approves.** `graph_draft(name, text)` writes `graphs/<name>.md` with `status: draft`, `proposed_by: agent:<caller>`, refuses an existing approved name unless `replace: true` (which writes the pending edit, D3), validates first (errors returned, nothing written), then files a task owned by **the user** — `Approve graph <name>`, brief = the file's facts, the picture link and how to approve — mirroring `hire_task` (`crates/roster/src/proposals.rs#L8-L45`) but not via the proposer's manager, because ruling 1 says the user approves. `graphs.approve` (RPC, user only) records the version (D3) and closes that task `done`; `graphs.discard` deletes a draft file and cancels it. Agent writes under `~/.theuth` outside `graph_draft` are refused once profiles' `setup` group is off; either way an agent's file write approves nothing (D3).

**D15. Tools and wire, all additive.**

| Tool | Risk | Who | Does |
|---|---|---|---|
| `graph_list(for?)` | read_only | all | name, title, for, status, latest version, pending edit, built-in |
| `graph_get(name, version?)` | read_only | all | the parsed graph, stage list, the text, a mermaid picture |
| `graph_draft(name, text, replace?)` | mutating | agents | D14 |
| `task_route(id, stage, graph?, why)` | mutating | holder of `@manager`, above, user | D9 |
| `task_create` / `task_draft` | — | — | gain `graph`, `params`, `assign` |
| `task_update` | — | — | gains `verdict`, `note`, `tree`; `Disposition::Returned { why }` |

RPC: `graphs.list`, `graphs.get`, `graphs.approve`, `graphs.discard` (new `GraphsApi`), event `graphs.changed@1 { name }`; `Task` and `TaskCreate`/`TaskPatch` gain the D7 fields with `#[serde(default)]`; golden fixtures added, none changed. `task_draft` (in `crates/app/src/draft.rs#L65-L102`) passes `graph`/`params`/`assign` through to the card and to `task_create`.

**D16. Profiles per stage.** A stage may name `tools_profile: <profile>` (not `profile:` — that key is the compactor's on agents). The holder's stage session runs on `holder's default profile ∩ stage profile` (per group, the least permissive of Included/On request/Off), so a stage can only narrow what its holder already may do. Profiles are fixed per session, so a stage with a `tools_profile` is delivered to a desk **stream** (238) opened with that profile, not to the desk's main session. This needs from the profiles work (task `01a2505c-15d5`) first: (P1) profiles named and listable with validation, so D2 can check `tools_profile`; (P2) a session can be started with a given profile; (P3) the meet (∩) of two profiles, next to stacking's join; (P4) the agent front-matter key for profiles is not `profile:` (taken). Without P1–P3, D16 is skipped and stages run on the holder's default — the rest of the design does not depend on it.

**D17. Built-in graphs** ship in the binary, are approved by construction, are shown read-only in the Graphs view, and can be copied to a file (which then needs approval). A file named like a built-in overrides it once approved. Default sent-back limit 2, then `manager`, everywhere below. Roles are generic names; this install maps them in (F).

| Graph | Stages (→ on the main path; `limit` on back edges) |
|---|---|
| `freeform` | none — today |
| `simple` | `do` (doer) → `check` (reviewer, verdict): accept → end; send_back → do ≤2 |
| `software-fix` | `prepare` (worktree) → `build` (builder) → `gate` (run `check`): ok → `merge` (merger, light: read the diff, land, push); fail → build ≤2 → `end`. `requires: [done_when]` |
| `software-feature` | D1's file: prepare → build → gate → `review` (reviewer, same tree, verdict) → `merge` (merger, same tree) → `release_check` (run) → end; gate fail and send_back → build ≤2 |
| `release` | `prepare` (worktree at `base`) → `cut` (releaser) → `verify` (run `smoke`): fail → cut ≤2 → `approve` (user, verdict) → `publish` (releaser) → end |
| `research` | `research` (researcher) → `write_up` (writer) → `read` (user, verdict): accept → end; send_back → write_up |
| `content` | `draft` (writer) → `edit` (editor, verdict): send_back → draft ≤2; accept → `approve` (user, verdict): accept → end; send_back → draft |
| `errand` | `do` (doer) → `confirm` (user, verdict): accept → end; send_back → do |

```mermaid
stateDiagram-v2
  direction LR
  [*] --> prepare
  prepare --> build: exit_ok
  build --> gate: done
  gate --> review: exit_ok
  gate --> build: exit_fail ≤2
  review --> merge: accept
  review --> build: send_back ≤2
  merge --> release_check: done
  release_check --> [*]: exit_ok
  note right of review: same tree as prepare
```

```mermaid
stateDiagram-v2
  direction LR
  [*] --> research
  research --> write_up: done
  write_up --> read: done
  read --> [*]: accept
  read --> write_up: send_back
  note right of read: role user
```

**D18. UI.** A Graphs view (`/graphs`, beside Routines): list with status chips (built-in, approved vN, draft, pending edit, broken + reason), open → the graph drawn with the 214 stack (`@xyflow/react`, ELK `RIGHT`), stages as cards (role or action, brief, profile, tree), edges labelled with `when` and `limit`; a draft or pending edit shows the diff and Approve / Discard. The task page draws the task's pinned graph with the current stage lit, visited edges with their round counts, and each stage's holder. The board card shows a stage chip (`review · 1/2`), and the 214 task graph shows it in the node. Freeform tasks show nothing new.

**D19. Cost and how it is measured.** What each mechanism removes, by cause: (2) route in prose → the stage brief and `next` line replace re-deriving the route on every wake, and only one desk is woken per stage; (3) cold rebuilds → `tree: same_as` plus one mechanical gate: review reads `prev.output` and the diff instead of rebuilding, merge lands the warm tree; (4) unbounded rounds → `limit` 2, then the manager, who decides once; (5) prose handoffs → a typed verdict with one note; mechanical stages cost no tokens at all; (1) prompt weight → `tools_profile` narrows each stage's session on top of what profiles do. Measured with the task cost rollup (task `01a24df4-bc5c`, accepted at `551dba2d1`, merge row `01a24fb5-6e15`, not yet on `bd/main`): for eng-lead's team, the last 15 closed freeform tasks per kind (fix, feature) before adoption vs the first 15 on `software-fix`/`software-feature` after; report median and p90 cost per task, wakes per task (`task_events` `field = wake`), rounds per task and wall-clock to done.

## 2. Work breakdown

Six tasks, filed 2026-12-07, owner eng-lead. Order: A and B in parallel; C after A and B; D after C; E after A and C; F last. B's D16 half waits on profiles `01a2505c-15d5`.

- **(A) Graph files** — `01a251be-6f00`. `crates/tasks/src/graph/{file,validate,store}.rs`: D1 format, D2 loader/validation/watcher, D3 hashes, `graph_versions` table (replicated), draft/approve/discard (D14), `graph_list`/`graph_get`/`graph_draft`, `GraphsApi` + `graphs.changed@1` (D15). Built-in graph *definitions* live here as embedded text, validated in a test.
- **(B) Roles** — `01a251be-7052`. `roles:` in `agents/<name>.md` and `roster.theuth` (`crates/roster/src/file.rs` front matter, render, `agent_put`/`agent_propose`/`agent_draft` fields, `agents_list` output); `DeskRouter::roles_of(agent)`; the D6 resolver in `crates/tasks/src/graph/resolve.rs` as a pure function over a roster snapshot and task counts; D16 profile meet once P1–P3 exist.
- **(C) Engine** — `01a251be-70a3`. Migration `0015_graphs.sql` (D7); transition evaluator (D4, D5), state derivation (D8), disposition mapping, `verdict`, `returned`, `task_route` (D9); targeted wake + `<stage>` block in `wake_text_with_comments` (D10); action runner with locks, cap and restart recovery (D11); tree pinning (D12); events (D13).
- **(D) Filing** — `01a251be-7109`. `task_create`/`task_draft`/`task_update` gain `graph`, `params`, `assign`, refusal texts for off-graph moves, desk-protocol text ("pick a graph when filing; `graph_list for: …`"), the eight built-ins of D17 with briefs written.
- **(E) UI** — `01a251be-7147`. D18: Graphs view, task-page graph, board stage chip, approve/discard, pending-edit diff.
- **(F) Adoption** — `01a251be-718e`. On this install: give agents roles (eng-lead's builders `builder`, reviewers `reviewer`, the integration desk `merger`, release `releaser`, research `researcher`/`writer`); eng-lead files fixes on `software-fix` and features on `software-feature` with this repo's `params` (`repo`, `base: main`, `check`) and `lock: cargo`; take the D19 baseline before switching and report after 15 tasks of each kind. Needs the cost rollup on `bd/main`.

## 3. Checks

- **A:** parse/render round trip for every built-in; each D2 refusal has a test with its exact reason; a file edit in a temp `graphs/` is seen within 1 s; `status: approved` written by hand with a changed hash is `pending`, and a task filed meanwhile pins the previous version; a broken file leaves existing tasks running on their pinned version.
- **B:** resolver table tests: explicit assign in line / out of line, subtree before manager's subtree, paused excluded, warm-project preference, least-loaded tie-break, no holder → filer's manager, user-filed searches the roster; `roles:` survives `agent_put` rewrite and `set_key`.
- **C:** for each built-in, a ledger test drives the full path and every back edge to its limit and asserts the `over` target, the derived `state` per D8, exactly one wake per entry to the right agent with the right reason, and the `task_events` rows; `review{reviewer}` and an out-of-role `task_reassign` are refused with the D9 text; `returned` twice reaches the user; an action killed mid-run is re-run once after restart; two tasks sharing `lock: cargo` never run actions concurrently; a missing tree goes to the manager; freeform tasks pass the whole existing ledger suite unchanged.
- **Mesh:** a two-node test (`crates/tasks/tests/two_node_sync.rs` style): stage, state and rounds converge; only the home engine runs actions; a peer without a graph version row shows the task and refuses to act on it.
- **Wire:** new golden fixtures for `GraphsApi` and `graphs.changed@1`; old `Task`/`TaskCreate` fixtures parse unchanged.
- **D:** `task_create(graph: "research")` with a missing required param is refused before anything is written; a draft card carries the graph and files it.
- **E:** Graphs view renders every built-in; approving a draft from the view makes it fileable.
- **F:** the before/after report of D19, posted to the task.

## 4. Open questions

1. **Hand edits.** D3 makes any text change to an approved file pending until the user presses Approve — including the user's own edit in an editor. Is one press acceptable, or should a hand edit while no agent session wrote the file count as approved?
2. **Commands without a per-run approval.** D11 treats the user's approval of the graph file as the approval of its `run` commands, so a gate runs unattended with no approval card even when `tools.policy` would ask for that command in a session. Is that the rule, or should actions run under the filer's policy (and park the task on an approval when it asks)?
3. **Freeform after adoption.** Once eng-lead's team is on software graphs (F), should freeform stay allowed for software work on that team, or should filing software work there without a graph be refused?
