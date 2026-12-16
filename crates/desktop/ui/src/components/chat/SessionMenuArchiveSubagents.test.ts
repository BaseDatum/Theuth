import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { queryKeys } from '@/lib/rpc'
import { receiveComponent } from '@/rpc/bindings/receive'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import type { AgentInfo } from '@/store/ui-events'
import { SessionMenu } from './SessionMenu'
import { SessionMenu as SidebarSessionMenu, type SessionActions } from '@/components/sidebar/SessionItem'

const notify = vi.hoisted(() => Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) => select({ location: { pathname: '/c/desk1' } }),
}))
vi.mock('@/lib/meeting-link', () => ({ useMeetingForSession: () => null, openMeeting: vi.fn() }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useProjects: () => [] }))

const rpc = vi.hoisted(() => ({
  archive_finished_subagents: vi.fn(async (_session: string) => ({
    archived: ['done-1', 'done-2'],
    count: 2,
    skipped_live: 2,
  })),
  archive_session: vi.fn(async (_session: string, _archived: boolean) => null),
  list_sessions: vi.fn(async () => [] as unknown[]),
}))

const answers: Record<string, (...args: unknown[]) => unknown> = {
  mesh_status: () => ({ self_id: 'me', self_name: 'me', peers: [] }),
  get_approvals: () => ({ global: true, session: true }),
  get_communication: () => ({ global: true, effective: true, scope: 'owner', alias: null }),
  get_always_ask: () => ({ global: [], session: [], inherited: [] }),
  list_sessions: () => rpc.list_sessions(),
  archive_finished_subagents: (s: unknown) => rpc.archive_finished_subagents(s as string),
  archive_session: (s: unknown, a: unknown) => rpc.archive_session(s as string, a as boolean),
}
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => new Proxy({}, { get: (_, k: string) => async (...args: unknown[]) => (answers[k] ?? (() => []))(...args) }),
}))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  return { ...m, useConnection: readyConnection(m.createConnection()) }
})

const child = (id: string, state: 'idle' | 'running', activityState: 'idle' | 'running' | 'waiting'): AgentInfo =>
  receiveComponent('method.agent.output.AgentInfo', {
    id,
    parent: 'desk1',
    depth: 1,
    name: id,
    agent: null,
    model: 'm',
    state: { state },
    started_at: '2026-12-16T00:00:00Z',
    finished_at: state === 'idle' ? '2026-12-16T00:05:00Z' : null,
    last: '',
    activity: {
      state: { state },
      last_active: '2026-12-16T00:05:00Z',
      jobs: 0,
      ptys: 0,
      children: 0,
      working_children: 0,
      live: state === 'running',
      activity: activityState,
      waiting_on: [],
    },
  })

const ready = useConnection.getState().discovery
let unmount = async () => {}

beforeEach(() => {
  vi.clearAllMocks()
  useConnection.setState({ discovery: ready })
  useSessions.setState({ sessions: {} })
  rpc.list_sessions.mockResolvedValue([
    receiveComponent('method.agent.output.SessionSummary', {
      id: 'desk1',
      created_at: '2026-12-16T00:00:00Z',
      updated_at: '2026-12-16T01:00:00Z',
      title: 'theuth desk',
      model: 'm',
      desk: 'theuth',
      archived: false,
      here: true,
    }),
  ])
})

afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
})

test('chat SessionMenu shows Archive finished subagents (N), archives finished children, and keeps live/waiting rows', async () => {
  useSessions.getState().setChildren('desk1', [
    child('done-1', 'idle', 'idle'),
    child('done-2', 'idle', 'idle'),
    child('live-1', 'running', 'running'),
    child('wait-1', 'idle', 'waiting'),
  ])
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(SessionMenu, { session: 'desk1' }))))
  unmount = async () => act(async () => root.unmount())

  const trigger = host.querySelector<HTMLButtonElement>('[aria-label="Session menu"]')!
  await act(async () => trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))

  const item = await vi.waitFor(() => {
    const el = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) =>
      m.textContent?.includes('Archive finished subagents'),
    )
    expect(el).toBeDefined()
    return el!
  })
  expect(item.textContent).toBe('Archive finished subagents (2)')

  await act(async () => {
    item.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }))
  })
  await vi.waitFor(() => expect(rpc.archive_finished_subagents).toHaveBeenCalledWith('desk1'))

  // Archived rows removed from store children; live and waiting rows remain.
  const remaining = Object.keys(useSessions.getState().sessions.desk1?.children ?? {}).sort()
  expect(remaining).toEqual(['live-1', 'wait-1'])
  expect(notify).toHaveBeenCalledWith('Archived 2 finished subagents')
})

test('chat SessionMenu shows Unarchive when viewing an archived child session', async () => {
  rpc.list_sessions.mockResolvedValue([
    receiveComponent('method.agent.output.SessionSummary', {
      id: 'done-1',
      parent: 'desk1',
      name: 'done-1',
      created_at: '2026-12-16T00:00:00Z',
      updated_at: '2026-12-16T01:00:00Z',
      title: 'Finished worker',
      model: 'm',
      archived: true,
      here: true,
    }),
  ])
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(SessionMenu, { session: 'done-1' }))))
  unmount = async () => act(async () => root.unmount())

  const trigger = host.querySelector<HTMLButtonElement>('[aria-label="Session menu"]')!
  await act(async () => trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))

  const unarchive = await vi.waitFor(() => {
    const el = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) => m.textContent === 'Unarchive')
    expect(el).toBeDefined()
    return el!
  })
  await act(async () => {
    unarchive.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }))
  })
  await vi.waitFor(() => expect(rpc.archive_session).toHaveBeenCalledWith('done-1', false))
})

test('sidebar SessionMenu shows Archive finished subagents (N) and calls actions.archiveFinishedSubagents', async () => {
  useSessions.getState().setChildren('desk1', [
    child('done-1', 'idle', 'idle'),
    child('done-2', 'idle', 'idle'),
    child('live-1', 'running', 'running'),
  ])
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  qc.setQueryData(queryKeys.sessions, [])
  const archiveFinishedSubagents = vi.fn()
  const actions = {
    move: vi.fn(),
    pin: vi.fn(),
    archive: vi.fn(),
    archiveFinishedSubagents,
    take: vi.fn(),
    remove: vi.fn(),
    rename: vi.fn(),
  } as unknown as SessionActions

  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () =>
    root.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(SidebarSessionMenu, {
          id: 'desk1',
          shown: 'Desk',
          pinned: false,
          archived: false,
          project: null,
          here: true,
          actions,
          open: true,
          onOpenChange: () => {},
          confirming: false,
          onConfirmingChange: () => {},
          onEdit: () => {},
          trigger: h('button', null, '⋯'),
        }),
      ),
    ),
  )
  unmount = async () => act(async () => root.unmount())

  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((m) =>
    m.textContent?.includes('Archive finished subagents'),
  )!
  expect(item).toBeDefined()
  expect(item.textContent).toBe('Archive finished subagents (2)')
  await act(async () => {
    item.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }))
  })
  expect(archiveFinishedSubagents).toHaveBeenCalledOnce()
})
