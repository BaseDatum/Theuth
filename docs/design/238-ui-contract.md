# 238 — Desk streams: P4 UI build contract

Status: binding plan for P4 (UI) of design 238 (`docs/design/238-desk-streams.md` §4), written against `feat/238-desk-streams` (`0703dcd7e`). P1–P3 (engine) are built and pass live trials (`docs/design/238-desk-streams-contract.md`). Visual target: `docs/design/238-ui-mock.html` (also `/tmp/desk-fork/ui-mock.html`).

---

## 1. Scope and UX invariants

1. **Desk chat rail (`StreamRail`)**: When viewing a desk session (`SessionSummary.desk !== null`) that has **≥ 1 live stream**, render a slim vertical lane rail on the left of the transcript column (`s0` = desk trunk; `s1`, `s2`, … = streams) with fork-point curves anchored to `stream_fork_seq`, pulsing live tips, and curved done-join loops at `<stream sN done>` rows for streams finished within the visible window.
2. **Zero-stream collapse**: When a desk has **0 live streams**, neither the rail nor the header stream pills render — the desk chat layout is byte-for-byte identical to today.
3. **Header stream pills (`StreamHeaderPills`)**: Shown in the 52 px pane header while the desk has ≥ 1 live stream. One pill for `s0` and one per live stream, showing status dot (live/idle), stream label (`s0`/`s1`/…), and current task title (or desk fallback). Integrates with `lib/header.ts` tiers (`slot: 'both'`) so narrow panes collapse pills to a compact `⑂ N` chip + chevron menu rows without overflowing.
4. **Live read-only side drawer (`StreamDrawer`)**: Clicking a rail lane, header pill, or a note row's stream chip/Inspect action opens that stream's live transcript on the right side of the desk pane (non-modal docked panel on wide panes `≥ 960 px`, shadcn `Sheet` overlay on narrow panes/mobile). Reuses `<Transcript session={streamId} compact readOnly />` + `useSessionLoad(streamId)`, adds a fork-point divider at `stream_fork_seq`, and exposes **Stop** (live streams only) and **Open as chat** (`/c/$session`). Clicking `s0` closes the drawer.
5. **Compact note rows (`StreamNoteRow`)**: `<sibling sN> …` and `<stream sN done> …` user-role rows never render as raw user bubbles; they classify in `lib/injected.ts` and render as compact left-aligned rows in the desk transcript (clickable to inspect the stream in the drawer).
6. **Subagent separation**: Streams have `parent = desk` and `kind = 'stream'`. In the desk's `BackgroundArea` / `SubagentDashes`, exclude `kind === 'stream'` so live streams are not double-counted as subagents (subagents spawned *by* a stream have `kind === 'chat'` and continue to appear normally).
7. **Sidebar, Agents view, and Attention graph**:
   - **Sidebar (`Desks.tsx`, `AgentTree.tsx`)** and **Agents view (`AgentSessionRows.tsx`, `OrgChart.tsx`, `AgentDetail.tsx`)**: streams already appear under their desk via `list_agents(desk)` / `list_sessions()`; style `kind === 'stream'` rows with a stream fork glyph, mineral lane accent, `stream` tag, and checked-out task title.
   - **Attention graph**: promote `SessionKind::Stream` from `GraphNodeKind::Child` to a distinct **`GraphNodeKind::Stream`** (`"stream"`), with its own `KIND.stream` encoding, fork/done tree-edge styling, and legend entry (decision rationale in §3).

---

## 2. Data-source audit (what reaches the UI today vs. gaps)

Every UI element traced to exact RPCs, topics, and wire fields on `feat/238-desk-streams`:

| UI element | Cold / snapshot source | Live update source | Reaches UI today? | Gap & resolution |
|---|---|---|---|---|
| **Is this chat a desk?** | `list_sessions()` (`queryKeys.sessions`) → `SessionSummary.desk !== null` | `useInvalidateOn` invalidates `queryKeys.sessions` | **Yes** | None. |
| **Desk's live streams (list + order + fork seq)** | `list_sessions()` → filter `s.stream_of === deskId` (or `s.kind === 'stream' && s.parent === deskId`); `SessionSummary.archived` already uses stream's own flag (`crates/agent/src/store.rs#L570`), so `!s.archived` = live. `list_agents(deskId)` also returns every stream as `AgentInfo` with `kind: 'stream'`, `name: 's1'`, `state`. | **Gap 1**: `Agents::handle(ForkStream)` (`supervisor.rs#L5015-L5050`) publishes **no `AgentEvent`**. `store/reduce.ts` only learns of `s1` after `TurnStarted` → 500 ms `list_sessions` debounce → 300 ms `AgentTree` refetch. **Gap 2**: `Agents::archive_session` (`supervisor.rs#L11903-L11914`), called by `Roster::close_stream`, publishes **no `SessionMetadataChanged`**, so `archived: true` does not promptly invalidate `queryKeys.sessions`. **Gap 3**: `AgentInfo` lacks `stream_fork_seq` (only `SessionSummary` has it). | **Partial** (cold works; live lags ~800 ms on fork and misses archive) | Add `AgentEvent::StreamForked`, emit `SessionMetadataChanged` in `Agents::handle(ArchiveSession)`, and add optional `AgentInfo.stream_fork_seq` (§4). Without B0, UI falls back to `SessionSummary.stream_fork_seq` + `TurnStarted`/`TurnFinished` invalidation. |
| **Each stream's current task** | `tasks_list(EMPTY_FILTER)` (`useTasks()` in `components/tasks/queries.ts`) → `Task.checkout?.session === stream.id` (`Task.id`, `Task.title`, `Task.state`). Fallback: first `wake` entry in stream's `SessionSlice.entries`, else `SessionSummary.title` / `AgentInfo.last`. | `useLiveTasks()` subscribes to `tasks.changed@1` (250 ms trailing debounce, 1 s max) and invalidates `keys.tasks`. | **Yes** | None. Mount `useLiveTasks()` in `LiveSession` (already ref-counted via `liveTasksRegistry`) when a desk has live streams so task checkout updates land within 250 ms. |
| **Each stream's live / idle / approval state** | `SessionSlice[desk].children[streamId].state` (from `list_agents(desk)`) + `SessionSummary.running` / `SessionSummary.archived` + `SessionSlice[streamId].activity`. | Global `agent.events@1` routed in `store/reduce.ts::route` updates `draft[streamId]` (`running`, `activity`) and `draft[desk].children[streamId]` (`state`, `beat`, `started_at`, `finished_at`) — **provided** `draft[streamId].parent` and `draft[desk].children[streamId]` exist (fixed by `StreamForked` in Gap 1). | **Yes** (once registered in `children`) | Fixed by `AgentEvent::StreamForked` (§4). |
| **Stream's live read-only transcript (drawer)** | `api.load_session(streamId, null, 60)` via existing `useSessionLoad(streamId)` + `<Transcript session={streamId} compact readOnly />`. Works for both live and archived (`s2` done) streams. | Global `agent.events@1` (`store/sessions.ts#L1346-L1357`) delivers `TextDelta`, `ReasoningDelta`, `ToolCallStarted`, `ToolCallFinished`, `TurnStarted`, `TurnFinished` straight into `SessionSlice[streamId]` while pinned by `<Transcript>`. | **Yes** | Add `readOnly?: boolean` prop to `<Transcript>` (2 lines, forwarded to `<Message>` and `<ToolRunCard>`). |
| **Stop stream action** | `api.cancel(streamId, null, 'stop')` (existing RPC). | `Session` emits `TurnFinished { stop_reason: "cancelled" }` → `Roster::judge_stream_turn` (`roster/src/lib.rs#L2535-L2559`) returns `Verdict::Release` → `tasks::ReleaseWake` → `close_stream` → archives stream + delivers `<stream sN done> … released (cancelled)` to `s0`. | **Yes** | None. |
| **Open as chat action** | Navigate to `/c/$session` (`params: { session: streamId }`), or open beside in `Panes` on Cmd/Ctrl-click. | Standard `LiveSession` route. | **Yes** | None. |
| **Sibling notes (`<sibling sN> …`) & `<stream sN done> …` rows** | `load_session(deskId, …)` returns persisted `HistoryEntry::User` rows verbatim (no `<time/>` stamp, per `loop_.rs#L8193-L8197`). | **Gap 4**: `Session::append_passive_note_idle` (`loop_.rs#L1654-L1675`) persists the row to `messages` with **no `AgentEvent`**. Mid-turn `drain_steer` (`loop_.rs#L8667-L8678`) skips `InputInjected` because `DeliverNote` pushes `(None, input)`. So live desk chats never show incoming sibling/done notes until reload or next turn settle. | **Cold only** (no live push) | Add `AgentEvent::StreamNote { session, seq, text }` emitted in `append_passive_note_idle` and `take_input` when `is_stream_note(&text)` commits (§4). |
| **Agents view (`AgentSessionRows`, `OrgChart`, `AgentDetail`)** | `useAgentSessions(desk)` (`list_agents(desk)`) + `list_sessions()` + `useTasks()`. | `agent.events@1` via `store/reduce.ts` + `useInvalidateOn`. | **Yes** | Styling `kind === 'stream'` distinctly in `AgentTree` / `AgentSessionRows` / `OrgChart` / `AgentDetail`. |
| **Attention graph** | `agent_graph` RPC (`AgentGraph.nodes`, `edges`). | `agent.graph@1` delta stream (`Graph` actor in `crates/agent/src/graph.rs`). | **Partial** (`Stream` currently mapped to `Child`, no instant `StreamForked` insert) | Promote `GraphNodeKind::Stream` + handle `StreamForked` in `graph.rs` (§3, §4). |

---

## 3. Attention graph decision: distinct `GraphNodeKind::Stream`

**Decision: Yes — add `GraphNodeKind::Stream` (`"stream"`) in `crates/agent/src/graph.rs`.**

Why overloading `GraphNodeKind::Child` is insufficient:
1. **Single-table visual encoding (`components/attention/graph/encoding.ts`)**: `KIND` is keyed by `GraphNode['kind']`. Today `child` has `tag: null` and plain spawn edges. A `stream` node needs `KIND.stream = { label: 'Stream', tag: 'stream', detail: 'parallel stream forked from its desk' }`, a distinct `GitFork` mark in `NodeBody.tsx`, and its own row in `legend-entries.ts` (which is tested against `encoding.ts`).
2. **Fork and done edge styling (design 238 §4)**: With `node.kind === 'stream'`, `elements.ts` + `edges.tsx` can style the `desk → stream` tree edge as `EDGE.fork` (curved mineral stroke while live; muted/dashed when `node.outcome === 'finished'` to visually indicate done/joined) with zero new graph edge tables on the backend.
3. **Label and fold behavior**: `title_of` (`graph.rs#L420`) and `nodeLabel` (`selectors.ts#L88`) include `Stream` with `Child | Observed` so stream cards display `s1` (not `<desk> · s1`), and `Graph::apply_agent(StreamForked)` inserts the stream node immediately with `kind: GraphNodeKind::Stream` instead of waiting for an async `adopt()` round-trip.
4. **Minimal blast radius**: `GraphNodeKind` is touched in ~6 match arms in `crates/agent/src/graph.rs` and ~6 files in `components/attention/graph/`.

---

## 4. Optional tiny backend lane (Lane B0 — ~120 LOC in `crates/agent`)

All changes are additive, serde-defaulted, and backward-compatible with older clients (`#[serde(default, skip_serializing_if = "Option::is_none")]`, `#[cfg_attr(feature = "ts", ts(optional))]`).

### Exact additions

1. **`crates/agent/src/lib.rs`**:
   - On `AgentInfo`:
     ```rust
     /// 238: highest desk `messages.seq` copied when this stream forked (`None` for non-streams or empty desk).
     #[serde(default, skip_serializing_if = "Option::is_none")]
     #[cfg_attr(feature = "ts", ts(optional))]
     pub stream_fork_seq: Option<i64>,
     ```
   - On `AgentEvent`:
     ```rust
     /// 238 P4: a parallel desk stream was forked (`parent = desk`, `kind = Stream`).
     StreamForked {
         desk: SessionId,
         stream: SessionId,
         label: String,
         #[serde(default, skip_serializing_if = "Option::is_none")]
         #[cfg_attr(feature = "ts", ts(optional))]
         fork_seq: Option<i64>,
         model: String,
     },
     /// 238 P4: a passive sibling (`<sibling sN> …`) or stream-end (`<stream sN done> …`)
     /// note was persisted to `session`'s transcript without opening a turn.
     StreamNote {
         session: SessionId,
         seq: i64,
         text: String,
     },
     ```
   - Update `AgentEvent::session()` / stream-routing helpers in `crates/agent/src/lib.rs` (around `#L4660-L4730`):
     - `StreamForked { desk, stream, .. }` → `policy.announces_child = true`, routes to both `desk` and `stream` (matching `SubagentSpawned`).
     - `StreamNote { session, .. }` → routes to `session` (matching `AdvisoryAdded`).
2. **`crates/agent/src/supervisor.rs` & `crates/agent/src/supervisor/view.rs`**:
   - In `Agents::handle(ForkStream)` (`supervisor.rs#L5048`): read the desk's effective model and publish `AgentEvent::StreamForked { desk: m.desk, stream: id, label: m.label, fork_seq: last_seq, model }`.
   - In `Agents::handle(ArchiveSession)` (`supervisor.rs#L11897`): after `self.archive_session(m.session, m.archived).await?`, publish `AgentEvent::SessionMetadataChanged { session: m.session, project }` so `Roster::close_stream` archiving a stream notifies the UI immediately.
   - In `Agents::info_row` (`supervisor/view.rs#L414`): populate `stream_fork_seq: row.stream_fork_seq`.
3. **`crates/agent/src/loop_.rs`**:
   - In `Session::append_passive_note_idle` (`loop_.rs#L1661`): after `store.append` returns `Ok(seq)`, publish `AgentEvent::StreamNote { session: id, seq, text }`.
   - In `Turn::take_input` (`loop_.rs#L8255-L8264`): when an input satisfies `is_stream_note(&text)` and persists with `Ok(seq)`, publish `AgentEvent::StreamNote { session: self.shared.id, seq, text }`.
4. **`crates/agent/src/graph.rs` & `crates/agent/src/graph/tests.rs`**:
   - Add `GraphNodeKind::Stream` variant (`#[serde(rename_all = "snake_case")]` → `"stream"`).
   - Update `node_kind`: `SessionKind::Stream => Some(GraphNodeKind::Stream)`.
   - Update `title_of` (`#L420`) and `node_from_summary` `name` (`#L708`) to match `GraphNodeKind::Child | GraphNodeKind::Observed | GraphNodeKind::Stream`.
   - Handle `AgentEvent::StreamForked` in `Graph::apply_agent` (`#L1805`) and `Graph::apply_agent` structure-mark match (`#L1440`, `#L1466`) to insert a `GraphNodeKind::Stream` node immediately under `desk`.

> **Wire-binding handoff**: B0 does **not** run `just wire-schema-accept` inside its lane (same rule as 238 P1–P3 D1). After B0 merges, the integrator runs `just ts-desktop` (for local UI development) and, once all lanes are green, `just wire-schema-accept` + `just ts-desktop`.

---

## 5. Component plan (exact paths)

### New files (`crates/desktop/ui/src/`)

| Path | Responsibility |
|---|---|
| `lib/streams.ts` | Pure stream helpers: `isStreamRow(s)`, `liveStreamsOf(deskId, sessions, children)`, `streamColor(label)` (deterministic mineral palette: `s0` → `var(--fg-accent)`, `sN` → `var(--chart-${((N - 1) % 8) + 1})`, never carnelian), `streamTaskOf(streamId, tasks, slice)`, `buildRailGeometry(streams, entries, rowOffsets)` (lane indices, fork y-anchors from `stream_fork_seq`, done-join y-anchors from `stream_done` entries). |
| `components/chat/StreamNoteRow.tsx` | Renders `Entry` kinds `'sibling_note'` and `'stream_done'` as compact left-aligned rows in the desk transcript: stream mineral badge (click → open drawer), parsed semicolon clauses with monospace task/path pills, done-row 3 px left bar + summary + turns/cost meta + `Inspect` button. |
| `components/chat/StreamRail.tsx` | Slim vertical SVG + clickable lane overlay beside the desk transcript (`width = 36 + 18 * extraLanes`, hidden when `liveStreams.length === 0` or on `< sm`). Draws trunk `s0`, curved forks at `stream_fork_seq`, pulsing live tips, and curved done-joins into `s0` for streams that ended in the current window. Clicking a lane calls `onSelect(streamId)`. |
| `components/chat/StreamHeaderPills.tsx` | Header pill group (`s0` + each live stream) rendered inside `Header.tsx`'s `'streams'` slot. Full mode: pill with pulsing/idle status dot, mono label (`s1`), truncated task title (`T-412 cert expiry`), active border when open in drawer. Compact/menu mode (`mode === 'bar'` / `'row'`): single `⑂ N` badge in the bar + one `MenuRow` per live stream in the chevron menu. |
| `components/chat/StreamDrawer.tsx` | Read-only live side drawer for a selected stream (live or recently finished). Docked right-hand flex panel (`w-[380px] lg:w-[420px] border-l border-border-subtle bg-layer-1`) when the pane is `≥ 960 px`, falling back to `Sheet` (`side="right"`) when narrower. Mounts `useSessionLoad(streamId)` + `<Transcript session={streamId} compact readOnly forkSeq={stream.stream_fork_seq} />`. Header shows dot, label, status badge, clickable task link, fork seq + cost meta, **Stop** (`api.cancel(streamId, null, 'stop')`, hidden when archived/done), **Open as chat** (`navigate({ to: '/c/$session', params: { session: streamId } })`), and Close (`×`). |

### Changed files (`crates/desktop/ui/src/`)

| Path | Change |
|---|---|
| `lib/injected.ts` | Add `Injected` variants `'sibling_note'` and `'stream_done'`; parse single-line prefix forms `<sibling sN> …` and `<stream sN done> …` (including multi-line batches) in `classify(text)` and expose `parseStreamNote(line)` helper. |
| `store/sessions.ts` | Add `sibling_note` and `stream_done` to `Entry` union (preserving optional `seq` for idempotent dedupe against settled reload). |
| `store/reduce.ts` | Map `sibling_note` and `stream_done` in `userEntries()`; handle `AgentEvent::StreamForked` (insert `AgentInfo` with `kind: 'stream'` into `draft[desk].children` and set `draft[stream].parent = desk`, no `↳ spawned` info line) and `AgentEvent::StreamNote` (idempotent `addStreamNote` keyed by `seq`, matching `addAdvisory`). |
| `lib/rpc.ts` | In `useInvalidateOn()`, subscribe `StreamForked` to `sessions` (debounced invalidation of `queryKeys.sessions` & `queryKeys.roster`). |
| `lib/header.ts` | Add `'streams'` to `HeaderId` and `headerOrder(..., hasStreams)` with `slot: 'both'` (placed right after `'memory'`). |
| `components/chat/Header.tsx` | Accept optional `streams?: ReactNode` / `streamsDrawer?: { selected: string | null; onSelect(id: string | null): void }` prop and render `<StreamHeaderPills>` in the `'streams'` slot. |
| `components/chat/LiveSession.tsx` | Detect desk (`row?.desk != null`), compute live streams via `useDeskStreams(session)` (`lib/streams.ts` + `useTasks` + `useLiveTasks`), manage `openStreamId: string | null` state (clears on session change), pass pills into `<Header>`, wrap `<Transcript>` in a horizontal flex row with `<StreamRail>` on the left (only when live streams > 0) and `<StreamDrawer>` on the right (only when `openStreamId !== null`). |
| `components/chat/Transcript.tsx` | Add optional `readOnly?: boolean` and `forkSeq?: number | null` props; forward `readOnly` to `<Message>` and `<ToolRunCard>`; render a compact `"Forked from s0 · seq N"` hairline divider before the first row with `seq > forkSeq` when `forkSeq != null`. |
| `components/chat/Message.tsx` | Dispatch `entry.kind === 'sibling_note'` and `entry.kind === 'stream_done'` to `<StreamNoteRow>` (reading an optional `StreamInspectContext` callback provided by `LiveSession` so clicking opens the drawer) and handle them in `describe()` for tombstones. |
| `components/chat/BackgroundArea.tsx` & `components/chat/SubagentStrip.tsx` | Filter out `r.kind === 'stream'` from the desk's `"Subagents"` card and `SubagentDashes` (avoiding double-counting live streams as subagents; children of streams have `kind === 'chat'` and stay visible). |
| `lib/session-tree.ts` | Export `isStream = (r: { kind?: SessionKind }): boolean => r.kind === 'stream'` and `notStream = (r: { kind?: SessionKind }): boolean => r.kind !== 'stream'`. |
| `components/sidebar/AgentTree.tsx` & `components/sidebar/Desks.tsx` | In `SubagentRow`: when `row.kind === 'stream'`, render a `GitFork` glyph in the stream's mineral color, a `stream` micro-tag, and the stream's checked-out task title (when available via optional `taskLabel` or `useTasks`). In `DeskTree`: report live stream + subagent counts clearly (`1 stream · 1 subagent` or `2 live`). |
| `components/agents/AgentSessionRows.tsx` | Show `s0` pill on the desk line whenever a stream child is live/lingering; streams render under the desk via `Branch` + `SubagentRow` with task title and stream styling. |
| `components/agents/OrgChart.tsx` | In `CardStrip` / `StripDot`: give `row.kind === 'stream'` a distinct fork/ring indicator and tooltip (`stream s1 · T-412 · running`), and summarize `"1 stream · 2 live"` when streams are running. |
| `components/agents/AgentDetail.tsx`, `RuntimeAccessFields.tsx`, `wizard.ts` | In `Runs` tab: show `<Badge variant="outline">stream · {s.name}</Badge>` on `s.kind === 'stream'` rows. In `RuntimeFields` + `wizard.ts`: expose `Parallel streams` (`1..=8`, default `1`, enabled/hinted for `log` memory mode) wired to `AgentFile.streams`. |
| `components/attention/graph/{encoding.ts,NodeBody.tsx,elements.ts,edges.tsx,selectors.ts,legend-entries.ts,fixture.ts}` | Add `KIND.stream`, `EDGE.fork` & `EDGE.forkDone` (or dashed finished state on `variant: 'fork'`), `GitFork` icon on `stream` nodes in `NodeBody`, `stream` in `nodeLabel`, stream legend entries, and fixture desk+stream nodes for unit tests. |

---

## 6. Lanes and disjoint file ownership

Three lanes with **strictly disjoint file ownership**. Lane B0 can land first (or in parallel if U1/U2 guard optional fields and regenerate bindings at integration). **Lane U1 and Lane U2 have zero file overlap** and can run fully in parallel.

| Lane | Scope | Owned files (edit ONLY these) |
|---|---|---|
| **B0 — Backend** *(tiny, optional/first)* | `GraphNodeKind::Stream`, `AgentEvent::StreamForked`, `AgentEvent::StreamNote`, `AgentInfo.stream_fork_seq`, `ArchiveSession` → `SessionMetadataChanged`. | `crates/agent/src/lib.rs`, `crates/agent/src/supervisor.rs`, `crates/agent/src/supervisor/view.rs`, `crates/agent/src/loop_.rs`, `crates/agent/src/graph.rs`, `crates/agent/src/graph/tests.rs` |
| **U1 — Desk Chat** *(rail, header pills, side drawer, note rows, store)* | Parsing `<sibling>`/`<stream done>` notes, reducer handling for `StreamForked`/`StreamNote`, `StreamRail`, `StreamHeaderPills`, `StreamDrawer`, `StreamNoteRow`, `<Transcript readOnly forkSeq>`, excluding streams from `SubagentDashes`/`BackgroundArea`. | `crates/desktop/ui/src/lib/injected.ts`, `crates/desktop/ui/src/lib/injected.test.ts`, `crates/desktop/ui/src/lib/streams.ts` *(new)*, `crates/desktop/ui/src/lib/streams.test.ts` *(new)*, `crates/desktop/ui/src/lib/header.ts`, `crates/desktop/ui/src/lib/header.test.ts`, `crates/desktop/ui/src/lib/rpc.ts`, `crates/desktop/ui/src/store/sessions.ts`, `crates/desktop/ui/src/store/reduce.ts`, `crates/desktop/ui/src/store/reduce.test.ts`, `crates/desktop/ui/src/components/chat/StreamNoteRow.tsx` *(new)*, `crates/desktop/ui/src/components/chat/StreamNoteRow.test.ts` *(new)*, `crates/desktop/ui/src/components/chat/StreamRail.tsx` *(new)*, `crates/desktop/ui/src/components/chat/StreamRail.test.ts` *(new)*, `crates/desktop/ui/src/components/chat/StreamHeaderPills.tsx` *(new)*, `crates/desktop/ui/src/components/chat/StreamDrawer.tsx` *(new)*, `crates/desktop/ui/src/components/chat/StreamDrawer.test.ts` *(new)*, `crates/desktop/ui/src/components/chat/Message.tsx`, `crates/desktop/ui/src/components/chat/Transcript.tsx`, `crates/desktop/ui/src/components/chat/Header.tsx`, `crates/desktop/ui/src/components/chat/LiveSession.tsx`, `crates/desktop/ui/src/components/chat/BackgroundArea.tsx`, `crates/desktop/ui/src/components/chat/BackgroundArea.test.ts`, `crates/desktop/ui/src/components/chat/SubagentStrip.tsx` |
| **U2 — Sidebar, Agents View & Attention Graph** | Stream row styling in `Desks`/`AgentTree`/`AgentSessionRows`/`OrgChart`/`AgentDetail`, `streams: N` field in `RuntimeAccessFields`, and `GraphNodeKind::Stream` + fork/done edges across `components/attention/graph/`. | `crates/desktop/ui/src/lib/session-tree.ts`, `crates/desktop/ui/src/components/sidebar/AgentTree.tsx`, `crates/desktop/ui/src/components/sidebar/AgentTree.test.ts`, `crates/desktop/ui/src/components/sidebar/Desks.tsx`, `crates/desktop/ui/src/components/sidebar/Desks.test.ts`, `crates/desktop/ui/src/components/agents/AgentSessionRows.tsx`, `crates/desktop/ui/src/components/agents/OrgChart.tsx`, `crates/desktop/ui/src/components/agents/OrgChart.test.ts`, `crates/desktop/ui/src/components/agents/AgentDetail.tsx`, `crates/desktop/ui/src/components/agents/RuntimeAccessFields.tsx`, `crates/desktop/ui/src/components/agents/RuntimeAccessFields.test.ts`, `crates/desktop/ui/src/components/agents/wizard.ts`, `crates/desktop/ui/src/components/agents/wizard.test.ts`, `crates/desktop/ui/src/components/attention/graph/encoding.ts`, `crates/desktop/ui/src/components/attention/graph/NodeBody.tsx`, `crates/desktop/ui/src/components/attention/graph/NodeBody.test.ts`, `crates/desktop/ui/src/components/attention/graph/elements.ts`, `crates/desktop/ui/src/components/attention/graph/elements.test.ts`, `crates/desktop/ui/src/components/attention/graph/edges.tsx`, `crates/desktop/ui/src/components/attention/graph/selectors.ts`, `crates/desktop/ui/src/components/attention/graph/selectors.test.ts`, `crates/desktop/ui/src/components/attention/graph/legend-entries.ts`, `crates/desktop/ui/src/components/attention/graph/legend-entries.test.ts`, `crates/desktop/ui/src/components/attention/graph/fixture.ts` |

### Disjointness rules
- U1 checks `r.kind === 'stream'` / `r.kind !== 'stream'` via `lib/streams.ts` (never imports new exports from `lib/session-tree.ts`).
- U2 computes stream lane accent from the contract formula (`s0` → `var(--fg-accent)`, `sN` → `var(--chart-${((N - 1) % 8) + 1})`) locally without importing `lib/streams.ts`.
- Neither U1 nor U2 edits `crates/desktop/ui/src/rpc/bindings/` directly (generated, gitignored) or `crates/theuth/tests/fixtures/wire/`.

---

## 7. Worktree bootstrap, test plan, and gate commands

### 7.1 Fresh worktree setup (`/Users/sky/Develop/skymoore/theuth-238`)

`crates/desktop/ui/tsconfig.json` and `vite.config.ts` resolve `@theuth/apps` / `@openuidev/*` from `packages/apps/node_modules` and `@theuth/documents` from `packages/documents`, and `src/rpc/bindings/` is generated (not checked into git). In a fresh worktree, run these **once** before running Vitest or TypeScript:

```bash
# 1. Install dependencies in all three JS/TS packages
(cd packages/apps && bun install --frozen-lockfile)
(cd packages/documents && bun install --frozen-lockfile)
(cd crates/desktop/ui && bun install --frozen-lockfile)

# 2a. Generate TS bindings BEFORE Lane B0 (fast, no Rust build; fixtures already carry
#     SessionKind::Stream, SessionSummary.stream_of, SessionSummary.stream_fork_seq, AgentFile.streams):
just ts-desktop-from-fixtures

# 2b. Regenerate TS bindings AFTER Lane B0 lands (exports GraphNodeKind::Stream,
#     AgentEvent::StreamForked, AgentEvent::StreamNote, AgentInfo.stream_fork_seq):
just ts-desktop
```

### 7.2 Vitest & Rust test plan

#### Lane B0 (Rust — run under `/tmp/theuth-build.lock`)
- `crates/agent/src/graph/tests.rs`:
  - `node_kind` maps `SessionKind::Stream` → `Some(GraphNodeKind::Stream)`.
  - `StreamForked` event inserts a `GraphNodeKind::Stream` node under its desk with `parent = desk`, `name = Some("s1")`.
  - `title_of` returns `"s1"` for a stream node.
- `crates/agent/src/supervisor.rs` (`supervisor::tests`):
  - `ForkStream` publishes `AgentEvent::StreamForked` with matching `desk`, `stream`, `label`, `fork_seq`.
  - `ArchiveSession` publishes `AgentEvent::SessionMetadataChanged`.
- `crates/agent/src/loop_.rs` (`loop_::tests`):
  - `deliver_note_to_idle_session_persists_without_turn` also publishes `AgentEvent::StreamNote { session, seq, text }`.
  - Mid-turn passive note drain publishes `AgentEvent::StreamNote`.

#### Lane U1 (Vitest — run in `crates/desktop/ui`)
- `src/lib/injected.test.ts`: parses `<sibling s1> …`, `<stream s2 done> T-412 → review, 9 turns, $0.06`, multi-line batches, and leaves malformed/user-quoted `<sibling>` text as `null`.
- `src/lib/streams.test.ts` *(new)*: `liveStreamsOf` hides archived streams and returns empty for non-desks; `streamTaskOf` matches `Task.checkout.session` and falls back cleanly; `streamColor` never returns carnelian; `buildRailGeometry` anchors fork points to `stream_fork_seq` and done joins to `stream_done` rows.
- `src/store/reduce.test.ts`: `StreamForked` registers `kind: 'stream'` in `draft[desk].children` without inserting a `↳ spawned` info line; subsequent `TurnStarted`/`TurnFinished` on `s1` updates `draft[desk].children[s1]`; `StreamNote` interjects `sibling_note`/`stream_done` and deduplicates by `seq` against settled reload.
- `src/lib/header.test.ts`: `'streams'` item renders inline at tier 0 and collapses to `bar` + `menu` at tiers 1–2.
- `src/components/chat/StreamNoteRow.test.ts` *(new)*: static markup check for sibling note clauses, done-row summary/turns/cost, and Inspect callback wiring.
- `src/components/chat/StreamRail.test.ts` *(new)*: renders `null` when 0 live streams (collapse invariant); renders `s0` + live lane paths + done-join curve when live streams ≥ 1.
- `src/components/chat/StreamDrawer.test.ts` *(new)*: renders read-only header, task link, Stop button (only when live, calls `api.cancel(id, null, 'stop')`), and Open as chat link; hides Stop when archived/done.
- `src/components/chat/BackgroundArea.test.ts`: desk with 1 live stream + 0 ordinary subagents does not render a Subagents card or subagent dash; child of a stream (`kind: 'chat'`) still renders.

#### Lane U2 (Vitest — run in `crates/desktop/ui`)
- `src/components/sidebar/AgentTree.test.ts` & `Desks.test.ts`: `kind: 'stream'` row renders fork glyph + `stream` tag under its desk; `DeskTile` live count includes running streams.
- `src/components/agents/OrgChart.test.ts`: `CardStrip` distinguishes live stream dots from subagent dots.
- `src/components/agents/RuntimeAccessFields.test.ts` & `wizard.test.ts`: `streams` selector persists `1..=8`, defaults to `1`, warns/notes log-mode requirement when `memory !== 'log'`.
- `src/components/attention/graph/{NodeBody,elements,selectors,legend-entries}.test.ts`: `kind: 'stream'` card renders `stream` tag + fork icon + `s1` label; `desk → stream` edge carries `variant: 'fork'` (solid when live, finished/done style when `outcome === 'finished'`); legend includes Stream card and Fork edge entries.

### 7.3 Gate commands

Run in `crates/desktop/ui`:

```bash
# Lane U1 targeted tests
bunx vitest run \
  src/lib/injected.test.ts \
  src/lib/streams.test.ts \
  src/lib/header.test.ts \
  src/store/reduce.test.ts \
  src/components/chat/StreamNoteRow.test.ts \
  src/components/chat/StreamRail.test.ts \
  src/components/chat/StreamDrawer.test.ts \
  src/components/chat/BackgroundArea.test.ts

# Lane U2 targeted tests
bunx vitest run \
  src/components/sidebar/AgentTree.test.ts \
  src/components/sidebar/Desks.test.ts \
  src/components/agents/OrgChart.test.ts \
  src/components/agents/RuntimeAccessFields.test.ts \
  src/components/agents/wizard.test.ts \
  src/components/attention/graph/NodeBody.test.ts \
  src/components/attention/graph/elements.test.ts \
  src/components/attention/graph/selectors.test.ts \
  src/components/attention/graph/legend-entries.test.ts

# Typecheck (both lanes + integration)
bunx tsc --noEmit
bun run check
```

Run in repo root for Lane B0 (under `/tmp/theuth-build.lock`):

```bash
cargo test -p agent --lib graph::tests
cargo test -p agent --lib supervisor::tests::fork_stream
cargo test -p agent --lib loop_::tests::deliver_note
```
