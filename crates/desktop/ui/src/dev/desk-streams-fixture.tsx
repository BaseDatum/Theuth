// 238 P4 desk-streams visual fixture, dev only:
//   bunx vite --port 5288 --strictPort
//   open /src/dev/desk-streams-fixture.html?view=A&theme=light  (A | B | C | D, light | dark)
// Renders the REAL components (LiveSession, StreamRail, StreamHeaderPills, StreamDrawer, StreamNoteRow,
// Desks, AgentTree, and Attention Graph Canvas) against seeded stores and a local fake Api (no engine).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect, useMemo, useState } from 'react'
import { createRoot } from 'react-dom/client'
import Canvas from '@/components/attention/graph/Canvas'
import { GRAPH_FIXTURE_NOW, GRAPH_STREAM_FIXTURE } from '@/components/attention/graph/fixture'
import { LegendPopover } from '@/components/attention/graph/Legend'
import { fromSnapshot } from '@/components/attention/graph/reducer'
import { TTL_DEFAULTS, visibleGraph } from '@/components/attention/graph/ttl'
import { LiveSession } from '@/components/chat/LiveSession'
import { Desks } from '@/components/sidebar/Desks'
import { EMPTY_FILTER, keys as taskKeys } from '@/components/tasks/queries'
import { SidebarGroup, SidebarGroupContent, SidebarMenu, SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useDrafts } from '@/lib/drafts'
import { usePanes } from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { CostBucket, SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { AgentSummary, Task } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { empty } from '@/store/reduce'
import type { Entry, SessionSlice } from '@/store/sessions'
import type { AgentInfo } from '@/store/ui-events'

type ViewKind = 'A' | 'B' | 'C' | 'D' | 'E' | 'F'
const query = new URLSearchParams(location.search)
const rawView = (query.get('view') ?? 'A').toUpperCase()
const VIEW: ViewKind =
  rawView === 'B' || rawView === 'C' || rawView === 'D' || rawView === 'E' || rawView === 'F'
    ? rawView
    : 'A'
const THEME = query.get('theme') === 'dark' ? 'dark' : 'light'
const FOCUS_TIP = query.get('tip') === '1'
document.documentElement.classList.toggle('dark', THEME === 'dark')

const NOW_MS = Date.parse('2026-12-04T17:30:00Z')
const isoAgo = (min: number) => new Date(NOW_MS - min * 60_000).toISOString()

const DESK_OPS = 'desk-ops'
const DESK_THEUTH = 'desk-theuth'
const DESK_SEC = 'desk-security'
const STREAM_S1 = 'desk-ops-s1'
const STREAM_S1_CHILD = 'desk-ops-s1-check'
const STREAM_S2 = 'desk-ops-s2'
const CHAT_LOG = 'chat-log-main'
const CHAT_LOG_S1 = 'chat-log-s1'
const CHAT_LOG_S2 = 'chat-log-s2'
const CHAT_EPOCHS = 'chat-epochs-main'

const msgContext = (seq: number) => ({
  target: { kind: 'message' as const, seq },
  active: true,
  removed: false,
  remove_with: [],
  attachments: [],
})

function makeSummary(over: Partial<SessionSummary> & { id: string }): SessionSummary {
  return {
    agent: null,
    archived: false,
    context_size: 200_000,
    created_at: isoAgo(45),
    cwd: '/srv/infra/production',
    desk: null,
    effort: null,
    environments: [],
    epoch: 1,
    finished_at: null,
    harness_model: null,
    here: true,
    kind: 'chat',
    memory: 'log',
    model: 'claude-sonnet-4',
    name: null,
    notebook: null,
    observed: null,
    owner: 'local',
    parent: null,
    pinned: false,
    project: 'infra',
    retention: 'durable',
    running: false,
    stream_fork_seq: null,
    stream_of: null,
    tags: [],
    title: over.id,
    updated_at: isoAgo(1),
    ...over,
  }
}

const HAS_LIVE_STREAMS = VIEW === 'A' || VIEW === 'C'

const SESSIONS_LIST: SessionSummary[] = [
  makeSummary({
    id: DESK_THEUTH,
    desk: 'theuth',
    name: 'theuth',
    title: 'theuth',
    running: true,
    updated_at: isoAgo(1),
  }),
  makeSummary({
    id: DESK_OPS,
    desk: 'ops',
    name: 'ops',
    title: 'ops',
    running: VIEW === 'A' || VIEW === 'C',
    updated_at: isoAgo(0.5),
  }),
  makeSummary({
    id: DESK_SEC,
    desk: 'security',
    name: 'security',
    title: 'security',
    running: false,
    updated_at: isoAgo(18),
  }),
  ...(HAS_LIVE_STREAMS
    ? [
        makeSummary({
          id: STREAM_S1,
          kind: 'stream',
          parent: DESK_OPS,
          stream_of: DESK_OPS,
          stream_fork_seq: 184,
          name: 's1',
          title: 'T-412 cert expiry',
          running: true,
          archived: false,
          created_at: isoAgo(6),
          updated_at: isoAgo(0.2),
        }),
        ...(VIEW === 'C'
          ? [
              makeSummary({
                id: STREAM_S1_CHILD,
                kind: 'chat',
                parent: STREAM_S1,
                name: 'cert-check',
                title: 'cert-check',
                running: true,
                archived: false,
                created_at: isoAgo(3),
                updated_at: isoAgo(0.1),
              }),
            ]
          : []),
      ]
    : []),
  makeSummary({
    id: STREAM_S2,
    kind: 'stream',
    parent: DESK_OPS,
    stream_of: DESK_OPS,
    stream_fork_seq: 179,
    name: 's2',
    title: 'T-398 pager alert rules',
    running: false,
    archived: true,
    created_at: isoAgo(22),
    finished_at: isoAgo(12),
    updated_at: isoAgo(12),
  }),
  // Non-desk Log-mode chat with parallel streams (`view=E`)
  makeSummary({
    id: CHAT_LOG,
    desk: null,
    memory: 'log',
    title: 'Release readiness check',
    running: true,
    updated_at: isoAgo(0.2),
  }),
  makeSummary({
    id: CHAT_LOG_S1,
    kind: 'stream',
    desk: null,
    memory: 'log',
    parent: CHAT_LOG,
    stream_of: CHAT_LOG,
    stream_fork_seq: 12,
    name: 's1',
    title: 'Release readiness check · s1',
    running: true,
    archived: false,
    created_at: isoAgo(3),
    updated_at: isoAgo(0.1),
  }),
  makeSummary({
    id: CHAT_LOG_S2,
    kind: 'stream',
    desk: null,
    memory: 'log',
    parent: CHAT_LOG,
    stream_of: CHAT_LOG,
    stream_fork_seq: 8,
    name: 's2',
    title: 'Release readiness check · s2',
    running: false,
    archived: true,
    created_at: isoAgo(10),
    finished_at: isoAgo(5),
    updated_at: isoAgo(5),
  }),
  // Non-desk Epochs chat (`view=F`, parallel stream action disabled with refusal tooltip)
  makeSummary({
    id: CHAT_EPOCHS,
    desk: null,
    memory: 'epochs',
    title: 'Draft changelog notes',
    running: true,
    updated_at: isoAgo(0.3),
  }),
]

const AGENT_INFO_S1: AgentInfo = receiveComponent('method.agent.output.AgentInfo', {
  id: STREAM_S1,
  parent: DESK_OPS,
  depth: 1,
  name: 's1',
  kind: 'stream',
  stream_fork_seq: 184,
  agent: null,
  model: 'claude-sonnet-4',
  state: { state: 'running' },
  started_at: isoAgo(6),
  finished_at: null,
  last: 'Rotating staging wildcard cert issuer',
})

const AGENT_INFO_S1_CHILD: AgentInfo = receiveComponent('method.agent.output.AgentInfo', {
  id: STREAM_S1_CHILD,
  parent: STREAM_S1,
  depth: 2,
  name: 'cert-check',
  kind: 'chat',
  agent: null,
  model: 'claude-haiku-4-5',
  state: { state: 'running' },
  started_at: isoAgo(3),
  finished_at: null,
  last: 'Verifying TLS SAN list on staging edge',
})

const AGENT_INFO_S2: AgentInfo = receiveComponent('method.agent.output.AgentInfo', {
  id: STREAM_S2,
  parent: DESK_OPS,
  depth: 1,
  name: 's2',
  kind: 'stream',
  stream_fork_seq: 179,
  agent: null,
  model: 'claude-sonnet-4',
  state: { state: 'idle' },
  started_at: isoAgo(22),
  finished_at: isoAgo(12),
  last: 'T-398 → review',
})

const CHAT_LOG_CHILDREN: AgentInfo[] = [
  receiveComponent('method.agent.output.AgentInfo', {
    id: CHAT_LOG_S1,
    parent: CHAT_LOG,
    depth: 1,
    name: 's1',
    kind: 'stream',
    stream_fork_seq: 12,
    agent: null,
    model: 'claude-sonnet-4',
    state: { state: 'running' },
    started_at: isoAgo(3),
    finished_at: null,
    last: 'Comparing staging migrations against main',
  }),
  receiveComponent('method.agent.output.AgentInfo', {
    id: CHAT_LOG_S2,
    parent: CHAT_LOG,
    depth: 1,
    name: 's2',
    kind: 'stream',
    stream_fork_seq: 8,
    agent: null,
    model: 'claude-sonnet-4',
    state: { state: 'idle' },
    started_at: isoAgo(10),
    finished_at: isoAgo(5),
    last: 'Checked CI flake history',
  }),
]

const OPS_CHILDREN: AgentInfo[] = VIEW === 'A'
  ? [AGENT_INFO_S1, AGENT_INFO_S2]
  : VIEW === 'C'
    ? [AGENT_INFO_S1, AGENT_INFO_S1_CHILD, AGENT_INFO_S2]
    : [AGENT_INFO_S2]

const TASKS_LIST: Task[] = [
  {
    id: 'T-408',
    title: 'deploy review',
    state: 'doing',
    checkout: { session: DESK_OPS, engine: 'local', epoch: 1, orphaned: false },
  } as unknown as Task,
  ...(HAS_LIVE_STREAMS
    ? [
        {
          id: 'T-412',
          title: 'cert expiry',
          state: 'doing',
          checkout: { session: STREAM_S1, engine: 'local', epoch: 1, orphaned: false },
        } as unknown as Task,
      ]
    : []),
  {
    id: 'T-398',
    title: 'pager alert rules',
    state: 'review',
    checkout: { session: STREAM_S2, engine: 'local', epoch: 1, orphaned: false },
  } as unknown as Task,
]

const AGENTS_LIST: AgentSummary[] = [
  { desk: DESK_THEUTH, status: 'working', file: { name: 'theuth', title: 'Theuth' } } as unknown as AgentSummary,
  { desk: DESK_OPS, status: VIEW === 'B' ? 'idle' : 'working', file: { name: 'ops', title: 'Ops Desk' } } as unknown as AgentSummary,
  { desk: DESK_SEC, status: 'idle', file: { name: 'security', title: 'Security Desk' } } as unknown as AgentSummary,
  { desk: null, status: 'idle', file: { name: 'maya', title: 'Maya' } } as unknown as AgentSummary,
]

const DESK_OPS_ENTRIES: Entry[] = [
  {
    id: 'ops-e1',
    kind: 'user',
    text: 'Review the staging deploy manifest for `api-gw` and confirm rollback gates before the 18:00 UTC release window.',
    turn: 179,
    at: NOW_MS - 18 * 60_000,
    context: msgContext(179),
  },
  {
    id: 'ops-e2',
    kind: 'assistant',
    text: 'I am pulling the `api-gw` Helm diff for staging and verifying pod disruption budgets across `eu-west-1` and `us-east-1`.',
    open: false,
    turn: 179,
    at: NOW_MS - 17 * 60_000,
    context: msgContext(181),
  },
  {
    id: 'ops-e3',
    kind: 'tool',
    callId: 'call-helm-diff',
    name: 'shell',
    args: { command: 'helm diff upgrade api-gw ./charts/api-gw -n staging --allow-unreleased' },
    pending: false,
    child: false,
    at: NOW_MS - 16 * 60_000,
    context: msgContext(182),
    result: {
      output: 'staging, api-gw, Deployment (apps) has changed:\n  image: ghcr.io/acme/api-gw:v2.14.2 -> v2.14.3\n  replicas: 4 -> 6',
      isError: false,
      files: [],
    },
  },
  {
    id: 'ops-e4',
    kind: 'assistant',
    text: 'Helm diff looks clean — only the image tag bump (`v2.14.3`) and replica headroom (`4 -> 6`). Checking canary error budget and rollback trigger thresholds next.',
    open: false,
    turn: 179,
    at: NOW_MS - 14 * 60_000,
    context: msgContext(184),
  },
  ...(VIEW === 'A'
    ? [
        {
          id: 'ops-e5',
          kind: 'sibling_note' as const,
          stream: 's1',
          text: 'checked out T-412; inspecting ingress-tls.yaml and staging wildcard cert expiry',
          seq: 185,
          at: NOW_MS - 5 * 60_000,
        },
      ]
    : []),
  {
    id: 'ops-e6',
    kind: 'stream_done',
    stream: 's2',
    text: 'T-398 → review; verified pager routing thresholds in alerts/pager.yaml, 9 turns, $0.06',
    summary: 'T-398 → review; verified pager routing thresholds in alerts/pager.yaml',
    turns: 9,
    cost: '$0.06',
    seq: 186,
    at: NOW_MS - 3 * 60_000,
  },
  {
    id: 'ops-e7',
    kind: 'assistant',
    text:
      VIEW === 'A'
        ? 'Canary latency in `eu-west-1` is holding at `p99 = 38 ms` with zero 5xx spikes over the last 30 minutes. I see `s1` picked up `T-412` on the staging cert renewal and `s2` finished `T-398` — checking the final rollback hook before signing off…'
        : 'Canary latency in `eu-west-1` is holding at `p99 = 38 ms` with zero 5xx spikes. Rollback hooks and PDBs are verified; staging deploy `v2.14.3` is clear for the 18:00 UTC window.',
    open: VIEW === 'A',
    turn: 179,
    at: NOW_MS - 20_000,
    context: msgContext(187),
  },
]

const STREAM_S1_ENTRIES: Entry[] = [
  {
    id: 's1-e0',
    kind: 'assistant',
    text: 'Helm diff looks clean — only the image tag bump (`v2.14.3`) and replica headroom (`4 -> 6`).',
    open: false,
    turn: 179,
    at: NOW_MS - 14 * 60_000,
    context: msgContext(184),
  },
  {
    id: 's1-e1',
    kind: 'wake',
    task: 'T-412',
    title: 'cert expiry',
    reason: 'Parallel stream forked while ops desk trunk is busy on T-408',
    state: 'doing',
    owner: 'ops',
    body: 'Staging wildcard certificate expires in < 72 h. Inspect ingress-tls.yaml and run ACME dry-run renewal.',
    at: NOW_MS - 6 * 60_000,
    context: msgContext(185),
  },
  {
    id: 's1-e2',
    kind: 'tool',
    callId: 'call-cert-check',
    name: 'shell',
    args: { command: 'openssl x509 -in /etc/tls/staging-wildcard.pem -noout -dates -subject' },
    pending: false,
    child: false,
    at: NOW_MS - 4 * 60_000,
    context: msgContext(186),
    result: {
      output: 'notBefore=Sep 08 04:00:00 2026 GMT\nnotAfter=Dec 07 04:00:00 2026 GMT\nsubject=CN = *.staging.acme.internal',
      isError: false,
      files: [],
    },
  },
  {
    id: 's1-e3',
    kind: 'assistant',
    text: 'Confirmed: `*.staging.acme.internal` expires in **58 hours** (`Dec 07 04:00 UTC`). Updating the `cert-manager.io/cluster-issuer` annotation in `k8s/staging/ingress-tls.yaml` and verifying the ACME staging challenge…',
    open: true,
    turn: 185,
    at: NOW_MS - 15_000,
    context: msgContext(187),
  },
]

function makeSlice(id: string, over: Partial<SessionSlice>): SessionSlice {
  return {
    ...empty(id),
    loaded: true,
    more: false,
    todos: { items: [], revision: 0 } as unknown as SessionSlice['todos'],
    ...over,
  }
}

const seedSlices: Record<string, SessionSlice> = {
  [DESK_OPS]: makeSlice(DESK_OPS, {
    title: 'ops',
    name: 'ops',
    model: 'claude-sonnet-4',
    running: VIEW === 'A' || VIEW === 'C',
    activity: VIEW === 'A' ? 'thinking' : 'idle',
    statusText: VIEW === 'A' ? 'Verifying rollback hook for eu-west-1…' : '',
    entries: DESK_OPS_ENTRIES,
    children: Object.fromEntries(OPS_CHILDREN.map((c) => [c.id, c])),
  }),
  [STREAM_S1]: makeSlice(STREAM_S1, {
    title: 'T-412 cert expiry',
    name: 's1',
    kind: 'stream',
    parent: DESK_OPS,
    model: 'claude-sonnet-4',
    running: true,
    activity: 'thinking',
    statusText: 'Running cert-manager dry-run…',
    entries: STREAM_S1_ENTRIES,
  }),
  [STREAM_S2]: makeSlice(STREAM_S2, {
    title: 'T-398 pager alert rules',
    name: 's2',
    kind: 'stream',
    parent: DESK_OPS,
    model: 'claude-sonnet-4',
    running: false,
    entries: [
      {
        id: 's2-e1',
        kind: 'assistant',
        text: 'Verified `alerts/pager.yaml` escalation tiers and moved `T-398` to review.',
        open: false,
        turn: 179,
        at: NOW_MS - 12 * 60_000,
        context: msgContext(180),
      },
    ],
  }),
  [CHAT_LOG]: makeSlice(CHAT_LOG, {
    title: 'Release readiness check',
    model: 'claude-sonnet-4',
    running: true,
    activity: 'thinking',
    statusText: 'Auditing API compatibility diffs…',
    entries: [
      {
        id: 'cl-e1',
        kind: 'user',
        text: 'Audit the release branch against `main` for breaking API or schema changes before we cut v2.15.',
        turn: 8,
        at: NOW_MS - 11 * 60_000,
        context: msgContext(8),
      },
      {
        id: 'cl-e2',
        kind: 'assistant',
        text: 'Checking the OpenRPC schema diff and migration list now. I will flag any breaking wire or database changes.',
        open: false,
        turn: 8,
        at: NOW_MS - 9 * 60_000,
        context: msgContext(12),
      },
      {
        id: 'cl-e3',
        kind: 'sibling_note',
        stream: 's1',
        text: 'touched db/migrations/0094_sessions.sql; knowledge release/v2.15-notes',
        seq: 13,
        at: NOW_MS - 2 * 60_000,
      },
      {
        id: 'cl-e4',
        kind: 'stream_done',
        stream: 's2',
        text: 'Checked CI flake history — last 12 runs green, 2 turns, $0.03',
        summary: 'Checked CI flake history — last 12 runs green',
        turns: 2,
        cost: '$0.03',
        seq: 14,
        at: NOW_MS - 5 * 60_000,
      },
      {
        id: 'cl-e5',
        kind: 'assistant',
        text: 'The OpenRPC diff adds only `fork_stream_send` with backward-compatible optional params. Verifying the remaining RPC forwarder tests while `s1` checks the SQLite migrations…',
        open: true,
        turn: 8,
        at: NOW_MS - 15_000,
        context: msgContext(15),
      },
    ],
    children: Object.fromEntries(CHAT_LOG_CHILDREN.map((c) => [c.id, c])),
  }),
  [CHAT_LOG_S1]: makeSlice(CHAT_LOG_S1, {
    title: 'Release readiness check · s1',
    name: 's1',
    kind: 'stream',
    parent: CHAT_LOG,
    model: 'claude-sonnet-4',
    running: true,
    activity: 'thinking',
    statusText: 'Inspecting SQLite migrations…',
    entries: [
      {
        id: 'cl-s1-e0',
        kind: 'stream_start',
        label: 's1',
        agent: '',
        siblings: ['s0'],
        text: '<stream>\nYou are parallel stream `s1` of this session\n</stream>',
        message: 'Check whether any SQLite migrations require table rewrites on upgrade',
        at: NOW_MS - 3 * 60_000,
      },
      {
        id: 'cl-s1-e1',
        kind: 'assistant',
        text: 'Inspecting `crates/agent/migrations/0091..0094` — all four are additive `ALTER TABLE ADD COLUMN` or `CREATE INDEX IF NOT EXISTS` statements, safe for online upgrades.',
        open: true,
        turn: 13,
        at: NOW_MS - 20_000,
        context: msgContext(13),
      },
    ],
  }),
  [CHAT_LOG_S2]: makeSlice(CHAT_LOG_S2, {
    title: 'Release readiness check · s2',
    name: 's2',
    kind: 'stream',
    parent: CHAT_LOG,
    model: 'claude-sonnet-4',
    running: false,
    entries: [
      {
        id: 'cl-s2-e1',
        kind: 'assistant',
        text: 'Checked the last 12 CI runs on `main` — zero flakes in `agent` or `roster`.',
        open: false,
        turn: 9,
        at: NOW_MS - 5 * 60_000,
        context: msgContext(9),
      },
    ],
  }),
  [CHAT_EPOCHS]: makeSlice(CHAT_EPOCHS, {
    title: 'Draft changelog notes',
    model: 'claude-sonnet-4',
    running: true,
    activity: 'thinking',
    statusText: 'Summarizing commits since v2.14…',
    entries: [
      {
        id: 'ce-e1',
        kind: 'user',
        text: 'Draft user-facing release notes for v2.15 from the merged PRs.',
        turn: 1,
        at: NOW_MS - 2 * 60_000,
        context: msgContext(1),
      },
      {
        id: 'ce-e2',
        kind: 'assistant',
        text: 'Grouping highlights by workspace feature and filtering out internal refactors…',
        open: true,
        turn: 1,
        at: NOW_MS - 10_000,
        context: msgContext(2),
      },
    ],
  }),
}

const bucket = (nanos: string): CostBucket => ({
  calls: 4,
  dispatched: 4,
  returned: [{ currency: 'USD', nanos }],
  estimated_for_unavailable: [],
  tokens: { input: 12_000, output: 1_800, cache_read: 8_000, cache_write: 0, unknown_calls: 0 },
  unavailable: 0,
  unresolved: 0,
})
const costResp = (nanos: string) => ({
  direct: bucket(nanos),
  descendants: bucket('0'),
  total: bucket(nanos),
  history_coverage: 'complete',
  scope: 'direct',
  remote_meter_gaps: 0,
  delta_suspected: false,
  remote_tokens: [],
  children: [],
})

const qc = active().qc
qc.setDefaultOptions({ queries: { staleTime: Number.POSITIVE_INFINITY, retry: false } })
qc.setQueryData(queryKeys.sessions, SESSIONS_LIST)
qc.setQueryData(taskKeys.tasksList(EMPTY_FILTER), TASKS_LIST)
qc.setQueryData(taskKeys.agents, AGENTS_LIST)
qc.setQueryData(queryKeys.sessionCost(STREAM_S1), costResp('40000000'))
qc.setQueryData(queryKeys.sessionCost(STREAM_S2), costResp('60000000'))
qc.setQueryData(queryKeys.sessionCost(DESK_OPS), costResp('110000000'))
qc.setQueryData(queryKeys.sessionCost(CHAT_LOG_S1), costResp('20000000'))
qc.setQueryData(queryKeys.sessionCost(CHAT_LOG_S2), costResp('30000000'))

active().sessions.setState({ sessions: seedSlices })
usePanes.setState({ focused: VIEW === 'E' ? CHAT_LOG : VIEW === 'F' ? CHAT_EPOCHS : DESK_OPS })
if (VIEW === 'E') {
  useDrafts.getState().setText(CHAT_LOG, 'Also verify whether the iOS build check passed on this branch')
} else if (VIEW === 'F') {
  useDrafts.getState().setText(CHAT_EPOCHS, 'Check if any docs links broke')
}

const api = new Proxy({} as Api, {
  get: (_t, name: string) => {
    if (name === 'then') return undefined
    return async (...args: unknown[]) => {
      switch (name) {
        case 'list_sessions':
          return SESSIONS_LIST
        case 'list_agents':
          return args[0] === DESK_OPS ? OPS_CHILDREN : args[0] === CHAT_LOG ? CHAT_LOG_CHILDREN : []
        case 'tasks_list':
          return TASKS_LIST
        case 'agents_list':
          return AGENTS_LIST
        case 'session_cost': {
          const id = args[0] as string
          if (id === STREAM_S1) return costResp('40000000')
          if (id === STREAM_S2) return costResp('60000000')
          return costResp('110000000')
        }
        case 'get_todos':
          return { items: [], revision: 0 }
        case 'list_artifacts':
        case 'list_reminders':
        case 'list_terminals':
        case 'terminals_list':
        case 'list_skills':
        case 'list_plugins':
        case 'plugin_surfaces':
        case 'list_mcp':
        case 'list_shares':
        case 'share_list':
        case 'sharing_list':
        case 'contacts_list':
        case 'contact_list':
        case 'list_models':
        case 'project_list':
        case 'session_orphans':
        case 'session_whiteboards':
        case 'list_acp':
        case 'list_schedules':
          return []
        case 'list_peer_messages':
          return { awaiting_answer: [], awaiting_reply: [], cursor: null, messages: [] }
        case 'mesh_status':
          return { joined: false, nodes: [], peers: [], self_id: 'local', self_name: 'local' }
        case 'get_advisor':
        case 'advisor_status':
          return { state: 'off', notes: [] }
        case 'session_memory':
          return null
        case 'cancel':
          return null
        default:
          if (name.startsWith('list_') || name.endsWith('_list')) return []
          return null
      }
    }
  },
})

active().connection.setState({
  api,
  client: {} as RpcClient,
  info: null,
  state: 'open',
  discovery: { ...active().connection.getState().discovery, phase: 'legacy' },
})

function DeskChatView({ autoOpenS1 }: { autoOpenS1: boolean }) {
  useEffect(() => {
    if (!autoOpenS1) return
    let done = false
    const tryOpen = () => {
      if (done) return
      const btn = document.querySelector<HTMLButtonElement>('button[title^="s1"]')
      if (btn) {
        done = true
        btn.click()
      }
    }
    tryOpen()
    const t1 = setTimeout(tryOpen, 80)
    const t2 = setTimeout(tryOpen, 250)
    return () => {
      clearTimeout(t1)
      clearTimeout(t2)
    }
  }, [autoOpenS1])

  return (
    <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background">
      <LiveSession session={DESK_OPS} first />
    </div>
  )
}

function SidebarStreamsView() {
  return (
    <div className="flex h-dvh w-screen bg-background">
      <aside
        aria-label="Sidebar preview"
        className="flex h-full w-[300px] shrink-0 flex-col border-r border-border-subtle bg-sidebar px-2 py-3 text-sidebar-foreground"
      >
        <div className="mb-2 flex items-center justify-between px-2">
          <span className="text-xs font-semibold tracking-tight text-foreground">theuth</span>
          <span className="rounded bg-sidebar-accent px-1.5 py-0.5 font-mono text-[10px] text-fg-tertiary">238 · Desks</span>
        </div>
        <SidebarGroup className="p-0">
          <SidebarGroupContent>
            <SidebarMenu>
              <Desks active={DESK_OPS} />
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>
      </aside>
      <div className="flex flex-1 items-center justify-center p-8 text-sm text-fg-tertiary">
        <div className="max-w-md space-y-2 text-center">
          <p className="font-medium text-foreground">Sidebar · Desks &amp; AgentTree (ops active)</p>
          <p>
            Active desk tile <code className="font-mono text-foreground">O</code> shows working dot + live count{' '}
            <code className="font-mono text-foreground">2</code>; below it, <code className="font-mono text-foreground">DeskTree</code> lists{' '}
            <code className="font-mono text-foreground">s1 · T-412 cert expiry</code> (mineral fork + stream micro-tag), its live child{' '}
            <code className="font-mono text-foreground">cert-check</code>, and finished{' '}
            <code className="font-mono text-foreground">s2</code> dimmed.
          </p>
        </div>
      </div>
    </div>
  )
}

function GraphStreamsView() {
  const state = useMemo(() => fromSnapshot(GRAPH_STREAM_FIXTURE), [])
  const view = useMemo(() => visibleGraph(state, new Map(), TTL_DEFAULTS, GRAPH_FIXTURE_NOW), [state])
  const [selected, setSelected] = useState<string | null>('d1.s1')
  const [fitNonce] = useState(1)

  return (
    <div className="flex h-dvh w-screen flex-col bg-background">
      <header className="flex h-11 shrink-0 items-center justify-between border-b border-border-subtle bg-layer-1 px-4">
        <div className="flex items-center gap-2 text-sm font-medium text-foreground">
          <span>Attention Graph</span>
          <span className="font-mono text-xs text-fg-tertiary">GRAPH_STREAM_FIXTURE · ops desk + s1 (live) + cert-check + s2 (finished)</span>
        </div>
        <LegendPopover />
      </header>
      <div className="relative min-h-0 flex-1">
        <Canvas
          state={state}
          view={view}
          now={GRAPH_FIXTURE_NOW}
          highlight={null}
          selected={selected}
          focus={null}
          follow={false}
          fitNonce={fitNonce}
          onNodeClick={(id) => setSelected((prev) => (prev === id ? null : id))}
          onEdgeClick={() => {}}
          onPaneClick={() => setSelected(null)}
        />
      </div>
    </div>
  )
}

function ChatStreamsView({ session, autoOpenS1 }: { session: string; autoOpenS1: boolean }) {
  useEffect(() => {
    if (!FOCUS_TIP) return
    const focusWrap = () => {
      const el = document.querySelector<HTMLElement>('[data-parallel-stream-wrap]')
      el?.focus()
    }
    const t = setTimeout(focusWrap, 250)
    return () => clearTimeout(t)
  }, [])
  useEffect(() => {
    if (!autoOpenS1) return
    let done = false
    const tryOpen = () => {
      if (done) return
      const btn = document.querySelector<HTMLButtonElement>('button[title^="s1"]')
      if (btn) {
        done = true
        btn.click()
      }
    }
    tryOpen()
    const t1 = setTimeout(tryOpen, 80)
    const t2 = setTimeout(tryOpen, 250)
    return () => {
      clearTimeout(t1)
      clearTimeout(t2)
    }
  }, [autoOpenS1])

  return (
    <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background">
      <LiveSession session={session} first />
    </div>
  )
}

function FixturePage() {
  if (VIEW === 'A') return <DeskChatView autoOpenS1 />
  if (VIEW === 'B') return <DeskChatView autoOpenS1={false} />
  if (VIEW === 'C') return <SidebarStreamsView />
  if (VIEW === 'E') return <ChatStreamsView session={CHAT_LOG} autoOpenS1 />
  if (VIEW === 'F') return <ChatStreamsView session={CHAT_EPOCHS} autoOpenS1={false} />
  return <GraphStreamsView />
}

const rootRoute = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider defaultOpen>
        <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background">
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const indexRoute = createRoute({ getParentRoute: () => rootRoute, path: '/', component: FixturePage })
const chatRoute = createRoute({ getParentRoute: () => rootRoute, path: '/c/$session', component: FixturePage })
const taskRoute = createRoute({ getParentRoute: () => rootRoute, path: '/tasks/$id', component: FixturePage })
const router = createRouter({
  routeTree: rootRoute.addChildren([indexRoute, chatRoute, taskRoute]),
  history: createMemoryHistory({ initialEntries: [`/c/${DESK_OPS}`] }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
