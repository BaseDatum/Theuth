// Subagent archive visual check, dev only: `bunx vite` then open `/src/dev/subagent-archive-fixture.html`.
// Boots the real app on a desk (`desk-theuth`) with 12 finished subagents and 2 live subagents (1 running, 1 waiting)
// so we can verify the ⋯ SessionMenu action "Archive finished subagents (12)" and the cleaned sidebar list after clicking it.
import { usePanes } from '@/lib/panes'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { AgentInfo } from '@/store/ui-events'
import { bootRealApp, sessionRow } from './webkit/real-app'

const DESK = 'desk-theuth'
const now = Date.now()
const ago = (mins: number) => new Date(now - mins * 60_000).toISOString()

const FINISHED_NAMES = [
  'audit-rpc-routes',
  'check-ios-bindings',
  'refactor-peer-filter',
  'review-migrations',
  'verify-search-index',
  'triage-sidebar-tree',
  'scan-open-waits',
  'bench-store-queries',
  'inspect-desk-streams',
  'lint-settings-panel',
  'check-task-checkouts',
  'summarize-nightly-log',
]

const finishedIds = new Set(FINISHED_NAMES.map((_, i) => `sub-done-${i + 1}`))

let rows: SessionSummary[] = [
  sessionRow(DESK, {
    title: 'theuth desk',
    desk: 'theuth',
    updated_at: ago(1),
    finished_at: ago(2),
  }),
  sessionRow('sub-live-1', {
    parent: DESK,
    name: 'build-release-gate',
    title: 'build-release-gate',
    running: true,
    updated_at: ago(1),
    finished_at: null,
  }),
  sessionRow('sub-wait-1', {
    parent: DESK,
    name: 'wait-ci-deploy',
    title: 'wait-ci-deploy',
    running: false,
    updated_at: ago(4),
    finished_at: ago(4),
  }),
  ...FINISHED_NAMES.map((name, i) =>
    sessionRow(`sub-done-${i + 1}`, {
      parent: DESK,
      name,
      title: name,
      running: false,
      updated_at: ago(90 + i * 45),
      finished_at: ago(90 + i * 45),
    }),
  ),
  sessionRow('chat-notes', {
    title: 'Nightly release checklist',
    project: 'theuth',
    updated_at: ago(30),
  }),
]

const makeAgentInfo = (s: SessionSummary): AgentInfo => {
  const isRunning = s.id === 'sub-live-1'
  const isWaiting = s.id === 'sub-wait-1'
  const state = isRunning
    ? { state: 'running' as const }
    : isWaiting
      ? { state: 'awaiting' as const, from: 'deploy-bot' }
      : { state: 'idle' as const }
  return receiveComponent('method.agent.output.AgentInfo', {
    id: s.id,
    parent: s.parent ?? DESK,
    depth: 1,
    name: s.name ?? s.id,
    agent: null,
    model: 'anthropic/claude-sonnet-4-6',
    state,
    started_at: s.created_at,
    finished_at: isRunning || isWaiting ? null : s.finished_at,
    last: isRunning ? 'Running checks…' : isWaiting ? 'Waiting on deploy-bot' : 'Done.',
    activity: {
      state,
      last_active: s.updated_at,
      jobs: 0,
      ptys: 0,
      children: 0,
      working_children: 0,
      live: isRunning || isWaiting,
      activity: isRunning ? 'running' : isWaiting ? 'waiting' : 'idle',
      waiting_on: isWaiting ? [{ kind: 'reply', id: 'w1', label: 'deploy-bot' }] : [],
    },
  })
}

bootRealApp({
  chat: DESK,
  rows,
  answers: {
    list_sessions: () => rows,
    session_loadout: () => ({
      loadout: {
        is_everything: true,
        profiles: [],
        never_groups: [],
        never_tools: [],
        never_mcp: [],
        never_all_mcp: false,
        groups: [],
        extra_tools: [],
        mcp: [],
      },
      on_request_loads: [],
    }),
    agents_list: () => [
      {
        file: { name: 'theuth', title: 'theuth', description: 'Chief of staff' },
        desk: DESK,
        status: 'working',
        working: true,
      },
    ],
    list_agents: (session) =>
      session === DESK ? rows.filter((r) => r.parent === DESK && !r.archived).map(makeAgentInfo) : [],
    archive_finished_subagents: (session) => {
      if (session !== DESK) return { archived: [], count: 0, skipped_live: 0 }
      const archived: string[] = []
      rows = rows.map((r) => {
        if (finishedIds.has(r.id) && !r.archived) {
          archived.push(r.id)
          return { ...r, archived: true }
        }
        return r
      })
      return { archived, count: archived.length, skipped_live: 2 }
    },
  },
})

const wait = setInterval(() => {
  if (!usePanes.getState().ws || !document.querySelector('[aria-label="Session menu"]')) return
  clearInterval(wait)
  setTimeout(() => Object.assign(window, { __ready: true }), 800)
}, 100)
