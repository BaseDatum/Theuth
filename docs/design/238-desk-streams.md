# 238 — Desk streams: one desk, many parallel sessions

Status: design v2 · 2026-12-04 · not built · written against `41d286cd4`. Research: `/tmp/desk-fork/recon.md` (code map), `/tmp/desk-fork/priorart.md` (prior art, cited). Mockup: `desk-fork-mock.html` (artifact; lanes A and C stand, the merge cards in B are superseded by §0 S3).

## The ask

Sky, 2026-12-04, verbatim:

- "Desks run on log sessions and if a request comes in that goes to that desk, it literally just forks the desk into a parallel stream and then they merge back together later so it stays one desk, but it can multitask."
- "The ultimate goal is to get to where you only interact with one agent, it does everything through delegation and you do not have to speak to more than one, it manages and surfaces information when relevant. This is a small step in that direction."
- On staged writes: "If subagents don't need this delayed change complexity, why would this system. Why not just have the merging happen continuously?"
- "Never work the same task ok, but locking files and all is too strong."
- "These streams can communicate with each other too just like any other running sessions, they're not intended to be flying blind."
- "I think we already have something like the task lock for desks." (Yes: task checkout, §2.)

## 0. Decisions in one screen

- **S1. A stream is a session that starts as the desk.** When work arrives for a busy desk, the desk forks into a new session that has the desk's full context (byte-identical prefix, so a prompt-cache hit), the desk's identity and the desk's memory. It is not a subagent: it answers the requester directly, holds tasks and writes memory.
- **S2. Merging is continuous; there is no merge step.** Streams write straight into the desk's shared memory as they work. When a stream finishes, it is simply done; its work is already in the log. No staged writes, no merge packet, no conflict card.
- **S3. Each stream keeps its own conversation.** Transcripts are never spliced or interleaved. What is shared is the log (searchable, every event labelled by stream), knowledge and memory writes, a desk-level ledger, short sibling notes, and messages streams send each other.
- **S4. One task, one stream.** The only hard exclusion. It already exists as task checkout; dispatch routes a wake for a checked-out task to the stream holding it instead of forking.
- **S5. No file locks, no forced worktrees.** Streams edit freely. Overlap is noticed through sibling notes and resolved the way any two sessions resolve it: they talk.
- **S6. Streams are peers.** Each stream discovers and messages its siblings with the existing `discover_peers` / `send_message`. Sibling notes are ambient awareness; anything more, a stream asks for or searches the log.
- **S7. Log mode only.** Streams need 235's append-only, bounded frame and shared index. A desk in `epochs` or `endless` mode never forks; it queues as today.
- **S8. Opt-in and capped.** Agent front matter `streams: N` (default 1 = today's behaviour). Streams cannot fork (depth 1); they may spawn ordinary subagents.

## 1. Why a stream and not a subagent

| | Subagent | Stream |
|---|---|---|
| Starts with | a brief someone wrote | everything the desk knows |
| Cost to start | fresh prompt, cold cache | shared prefix, cached |
| Identity | a helper | the desk itself |
| Talks to the requester | no, reports to its parent | yes, directly |
| Holds tasks, writes memory | no, the parent does | yes |
| The desk while it runs | busy | free |

The last row is the problem being solved. Today a desk counts as busy for its whole serving window, children included (`crates/tasks/src/ledger.rs#L2708-L2848`), and handing new work to a subagent first costs a desk turn to read the request and write a brief. A stream handles the new request immediately, with full context, and no brief loses detail.

Subagents need no staging because they never write the desk's memory: their final report is a one-time merge the parent integrates. Streams do write it, which is why S3–S6 exist. They replace staging with visibility and communication.

## 2. What exists today

| Piece | Today | Where |
|---|---|---|
| One desk per (agent, engine) | unique index `sessions_desk_owner` | `crates/agent/migrations/0025_one_desk_per_agent.sql` |
| Wakes for a busy agent | held by the `busy` set in `Ledger::dispatch` | `crates/tasks/src/ledger.rs#L2708-L2848` |
| Chat/peer input to a busy session | steers the running turn or queues for `TurnDone` (`Session.shared.steer`) | `Agents::route` |
| **Task exclusion** | `checkout` (session, engine, epoch) plus `check_epoch`; one session holds a task | `crates/tasks/src/ledger.rs#L2081-L2086`, `#L763-L792` |
| Session fork | `Store::fork`, used by rewind/edit (design 29) | `crates/agent/src/store.rs#L3338-L3513` |
| Fork bug | fork dropped `sessions.memory` and the `endless_*` state, so a log or endless session came back as `epochs` | fixed on `fix/fork-keeps-memory-mode` (P0) |
| Log mode | frame `tools · system · view(markers) · ledger · tail · input`, `log.sqlite` index over every session, `log_search/read/query` tools | `docs/design/235-*`, `crates/agent/src/log_index/` |
| Ledger | **one JSON blob per session**, `INSERT OR REPLACE` | `crates/agent/src/store/endless.rs#L375-L379`, `loop_.rs#L6092-L6184` |
| Desk journal | **whole file overwritten** at episode close (`write_journal` from `put_away`) | `crates/roster/src/desk.rs#L351-L375`, `crates/roster/src/lib.rs#L1604-L1614` |
| Desk identity | sessions with `lineage.len() > 1` get `child_identity` | `crates/roster/src/lib.rs#L3847-L3890` |
| Attention graph | `GraphNodeKind = Root, Desk, Child, Observed, Peer` | `crates/agent/src/graph.rs#L27-L38` |
| Knowledge | one bundle per desk; writes serialised by a mutex (safe), same-slug writes are last-writer-wins | `crates/knowledge/src/store.rs#L1464-L1475` |

The earlier refusal of forked subagents in `docs/potential-features.md` was about 100k-token `epochs` prefixes diluting attention. Log mode's bounded frame removes that objection (S7).

## 3. Shape

```mermaid
sequenceDiagram
  participant L as tasks Ledger
  participant R as Roster
  participant A as Agents
  participant D as Desk (stream 0)
  participant S as Stream s1
  Note over D: serving wake W1
  L->>R: DeliverWake W2 (task T2, not checked out)
  R->>A: ForkStream(desk)
  A->>S: Store::fork_stream (copy through D's last committed seq)
  R->>S: SendInput(W2) + stream notice
  par
    D->>D: continues W1
  and
    S->>S: checks out T2, works, writes memory
  end
  S-->>D: sibling note (task done, memory write, file touched)
  D-->>S: send_message (when needed)
  S->>R: turn ends, no live children
  R->>L: FinishWake W2; stream closes
```

### 3.1 Stream sessions

- `SessionKind::Stream`, `parent = desk`, `desk = NULL` (the one-desk index still holds). New nullable columns: `stream_of` (desk session id) and `stream_fork_seq`. Because the parent is set, `descendants`, `cost_owners`, `memory_identity`, `PauseTree` and lineage cover streams with no other change.
- `Store::fork_stream(desk)` = `Store::fork` (with the P0 fix) through the desk's last committed message, plus the two columns. Mid-turn forks already work (dangling tool calls are stripped, design 29).
- `Identities::identity` gives `SessionKind::Stream` the **desk** identity plus a one-paragraph stream notice: you are stream `sN` of `<desk>`; siblings and how to reach them; the log is shared; finish your request and stop. Streams are exempt from `Serving.rounds` and `max_depth`; they cannot call `ForkStream`.
- Registered with `Shared::associate(stream, agent)` (`crates/roster/src/desk.rs#L819-L821`) so MCP access, charging and `agent_for` treat it as the desk.
- Stream ids: `s1, s2, …` per desk episode, shown in the UI and in notes.

### 3.2 Dispatch

- `Ledger::dispatch`: replace the boolean `busy` set with `live_streams[agent] < streams_cap(agent)`. A wake whose task is already checked out goes to the session holding the checkout, never to a new stream (S4). Re-key `delivered` from `(agent, task)` to `wake.id` (`#L2844-L2845`, `#L3172`), so one stream closing does not clear a sibling's deliveries.
- `Roster::DeliverWake`: when `Desk.serving` is set and the cap allows, call `ForkStream` and deliver to the new stream; record it in `Desk.streams: HashMap<SessionId, Serving>`.
- Chat, Slack and peer input addressed to a busy desk keeps today's behaviour (steer or queue on the desk). An input becomes a stream only when it is routed as new work (a task wake, or a front-door request in P5). Classifying arbitrary chat as "new topic" is out of scope for v1.

### 3.3 Continuous shared state

| State | Rule |
|---|---|
| Log (`messages` + `log.sqlite`) | Each stream appends to its own session; the index already covers every session. `log_search` gains `scope: desk` (the desk and all its streams), and every hit carries its stream id. |
| Ledger | Moves from per-session blob to **one desk-level ledger** keyed by the desk session; items are added and updated individually (`ledger_add`, `ledger_update` by item id), never blob-overwritten. Every stream's frame renders the same ledger. The 235 rule (ledger below the view, rewritten at trim) stays; a sibling's ledger change reaches a stream through a note until its next trim. |
| Knowledge | Unchanged; already serialised. Same-slug writes stay last-writer-wins and produce a sibling note to the other streams. |
| Tasks | Unchanged checkout semantics (S4). |
| Desk journal | Only the desk session (stream 0) writes `journal/<name>.md`. Streams append one line to the desk's ledger instead. |
| Files | No locks (S5). Touches are recorded (`path`, stream) for notes. |

### 3.4 Sibling notes

- One line each, appended to the **tail** of every other live stream as a passive unit (no extra turn, no rewrite above the tail, so the cache holds): `<sibling s2> renewed staging cert; touched deploy/certs.yaml; T-412 → review`.
- Emitted only for: a task checked out or finished, a ledger or knowledge write, a decision recorded, a send to a person, and a file touch on a path this stream has also touched. Batched per sibling turn: at most one note per sibling turn.
- Everything else, a stream asks its sibling directly (`send_message`) or reads from the log.

### 3.5 Ending

A stream ends when its turn ends `Handled` with no live children and no held wakes for its tasks. It closes (no journal turn), its `Desk.streams` entry is removed, and stream 0 receives one note: `<stream s2 done> T-412 → review, 9 turns, $0.06`. Stream 0 itself never ends this way; it is the desk.

## 4. What the user sees

- **Desk view:** a rail beside the chat with one lane per live stream (mock A); stream pills in the header; click a lane to open its live trace; per lane, **Stop** and **Open as chat**.
- **Agents / attention graph:** `GraphNodeKind::Stream` under its desk, with fork and done edges.
- **Front door (P5):** theuth routes work to desks; the streams strip and inline surfacing as in mock C. Results interrupt only when something needs the user.

## 5. Phases

| Phase | Ships | Done when |
|---|---|---|
| **P0 Fork keeps mode** | `Store::fork` copies `memory`, `endless_*` columns and state within the cut | forking a log or endless session keeps its mode and frame (tests in `agent`); in progress on `fix/fork-keeps-memory-mode` |
| **P1 Stream sessions** | §3.1 | a stream session exists with `parent = desk`, desk identity, pause and cost cover it |
| **P2 Dispatch** | §3.2 + `streams: N` | with `streams: 2`, two task wakes run at once on one log-mode desk; a wake for a checked-out task goes to its holder; `streams: 1` passes every existing ledger test unchanged |
| **P3 Shared state + notes** | §3.3, §3.4, §3.5 | desk-level ledger; sibling notes appear in the tail; streams reach each other with `send_message`; the trunk's cached prefix survives a note (measured) |
| **Trial** | two real task wakes on one test desk | read both transcripts: no stream confuses its own actions with a sibling's; note volume per turn ≤ 3 |
| **P4 UI** | §4 desk view + graph node | the rail renders live from session events; Stop and Open as chat work |
| **P5 Front door** | theuth routes to desks; mock C | one chat drives two desks with streams; only `needs you` items interrupt |

Trial before P4: the remaining risk is note noise, which only real use can calibrate.

## 6. Risks

| Risk | Mitigation |
|---|---|
| A stream mistakes a sibling's action for its own | every note and log hit names its stream; transcripts never mix |
| Note noise dilutes attention | fixed note triggers, one batched line per sibling turn, the rest on demand |
| Two streams edit the same file | notes flag shared paths; the streams talk (S5) |
| Ledger drift between streams | one desk-level ledger with item-level writes |
| Journal clobbered | only stream 0 writes it |
| Runaway fan-out and cost | depth 1, `streams: N`, per-stream budget, Stop |
| Cache loss | forks copy the frozen frame; notes only append to the tail |

## 7. Open questions

1. Front-door routing (P5): should theuth itself become a desk with streams, or a router over desks?
2. Should a stream be able to hand its task back to stream 0 (for example "this needs the deploy context you are holding") rather than messaging it?
3. Default `streams:` for new log-mode agents once the trial passes.
