import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import type * as Popout from '@/lib/popout'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { openPopout } from '@/lib/popout'
import { usePanes } from '@/lib/panes'
import { receiveComponent } from '@/rpc/bindings/receive'
import { useSessions } from '@/store/sessions'
import type { AgentInfo } from '@/store/ui-events'
import { AgentTree, SubagentRow } from './AgentTree'

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => vi.fn(),
  Link: ({ to, params, ...props }: ComponentProps<'a'> & { to: string; params: Record<string, string> }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: () => true, openPopout: vi.fn(async () => {}) }))

const row = receiveComponent('method.agent.output.AgentInfo', { id: 'child', parent: 'root', depth: 1, name: 'worker', agent: null, model: 'm', state: { state: 'running' }, started_at: '2026-11-16T12:00:00Z', finished_at: null, last: '' })
let rows: AgentInfo[]
const api = { list_agents: async () => rows }
let unmount = async () => {}
let client: QueryClient
async function mount(sidebar = true, seed?: (qc: QueryClient) => void) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  seed?.(client)
  await act(async () => root.render(createElement(QueryClientProvider, { client, children: createElement(SidebarProvider, null,
    sidebar ? createElement(AgentTree, { session: 'root', active: undefined }) : createElement(SubagentRow, { row, active: false, now: 0, cost: undefined }),
  ) })))
  unmount = async () => { await act(async () => root.unmount()) }
}
beforeEach(() => {
  vi.clearAllMocks()
  rows = [row]
  useSessions.setState({ sessions: {} })
  usePanes.setState({ focused: null, drag: null })
})
afterEach(async () => {
  await unmount()
  client?.clear()
  document.body.innerHTML = ''
})

test.each([false, true])('a sidebar agent row pops out its chat (watch-only=%s), without starting a drag', async (observed) => {
  if (observed) rows = [{ ...row, kind: 'observed', observed: receiveComponent('method.agent.output.ObservedMeta', { source: 'omp_task', external: 'child', state: 'running', can_cancel: false, cost_rule: 'unreported', detail: null }) }]
  await mount()
  const button = document.querySelector<HTMLButtonElement>('button[aria-label="Open in new window"]')!
  expect(button.title).toBe('Open in new window')
  expect(button.querySelector('.lucide-app-window')).not.toBeNull()
  expect(button.closest('a')).toBeNull()
  expect(document.querySelectorAll('button[aria-label="Open in new window"]')).toHaveLength(1)
  await act(async () => {
    button.dispatchEvent(Object.assign(new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 10 }), { pointerId: 1, pointerType: 'mouse' }))
    button.dispatchEvent(Object.assign(new MouseEvent('pointermove', { bubbles: true, clientX: 60 }), { pointerId: 1, pointerType: 'mouse' }))
    button.click()
  })
  expect(usePanes.getState().drag).toBeNull()
  expect(openPopout).toHaveBeenCalledExactlyOnceWith({ kind: 'chat', session: 'child' })
})

test('the shared Agents-page row does not gain sidebar-only chrome', async () => {
  await mount(false)
  expect(document.querySelector('a[href="/c/child"]')).not.toBeNull()
  expect(document.querySelector('button[aria-label="Open in new window"]')).toBeNull()
})

test('the tree clock: none without rows, by the second while a row reads seconds, else every 30 s', async () => {
  const { agoStep } = await import('./AgentTree')
  const now = Date.parse('2026-11-25T00:10:00Z')
  const row = (at: string) => ({ started_at: at }) as never
  expect(agoStep(undefined, now, false)).toBeNull()
  expect(agoStep({ a: row('2026-11-25T00:09:30Z') }, now, false)).toBeNull()
  expect(agoStep({ a: row('2026-11-25T00:09:30Z') }, now, true)).toBe(1_000)
  expect(agoStep({ a: row('2026-11-25T00:01:00Z') }, now, true)).toBe(30_000)
  expect(agoStep({ a: row('2026-11-25T00:01:00Z'), b: { activity: { last_active: '2026-11-25T00:09:55Z' } } as never }, now, true)).toBe(1_000)
})

test('a replicated spawn refetches the tree, merging: snapshot rows update, a live row it lacks stays', async () => {
  const { descendantKey } = await import('./AgentTree')
  const { queryKeys } = await import('@/lib/rpc')
  const summary = (id: string, parent: string | null, running = false) => ({ id, parent, running, kind: 'chat', observed: null, finished_at: null }) as never
  await mount()
  expect(Object.keys(useSessions.getState().sessions.root!.children)).toEqual(['child'])
  // A live spawn the next snapshot does not carry yet.
  const live = { ...row, id: 'live', name: 'live' }
  await act(async () => useSessions.getState().setChildren('root', [row, live]))
  // P50's second child lands by replication; its snapshot changes the first child's state.
  rows = [{ ...row, state: { state: 'idle' } as AgentInfo['state'] }, { ...row, id: 'probe2', name: 'win-probe2' }]
  const sessions = [summary('root', null), summary('child', 'root'), summary('probe2', 'root', true), summary('other', null), summary('grand', 'probe2')]
  expect(descendantKey(sessions, 'root').split('\n').map((l) => l.split(':')[0])).toEqual(['child', 'grand', 'probe2'])
  await act(async () => {
    client.setQueryData(queryKeys.sessions, sessions)
    await new Promise((r) => setTimeout(r, 400))
  })
  const children = useSessions.getState().sessions.root!.children
  expect(Object.keys(children).sort()).toEqual(['child', 'live', 'probe2'])
  expect(children.child!.state.state).toBe('idle')
  expect(document.body.textContent).toContain('win-probe2')
})

test('theuth subagents show animated ThetaGlyph while running and frozen when idle; external harnesses keep their own pulsing mark', async () => {
  rows = [
    { ...row, id: 'th-run', name: 'th-run', agent: null, state: { state: 'running' } as AgentInfo['state'] },
    { ...row, id: 'th-idle', name: 'th-idle', agent: null, state: { state: 'idle' } as AgentInfo['state'] },
    { ...row, id: 'ext-run', name: 'ext-run', agent: 'claude-acp', state: { state: 'running' } as AgentInfo['state'] },
  ]
  await mount()
  const link = (id: string) => document.querySelector<HTMLAnchorElement>(`a[href="/c/${id}"]`)!

  const thRun = link('th-run')
  expect(thRun.querySelector('.theta-glyph-eclipse')).not.toBeNull()
  expect(thRun.querySelector('mask .theta-glyph-eclipse')).not.toBeNull()
  expect(thRun.querySelector('.lucide-bot')).toBeNull()
  expect(thRun.querySelector('.text-success')?.className).not.toContain('animate-pulse')

  const thIdle = link('th-idle')
  expect(thIdle.querySelector('.theta-glyph-rest')).not.toBeNull()
  expect(thIdle.querySelector('.theta-glyph-eclipse')).toBeNull()
  expect(thIdle.querySelector('.lucide-bot')).toBeNull()

  const extRun = link('ext-run')
  expect(extRun.querySelector('.theta-glyph-eclipse')).toBeNull()
  expect(extRun.querySelector('.theta-glyph-rest')).toBeNull()
  expect(extRun.querySelector('.text-success')?.className).toContain('animate-pulse')
})

test('238: kind="stream" rows render a mineral fork glyph, stream micro-tag, checked-out task title, and dim when finished', async () => {
  const { keys, EMPTY_FILTER } = await import('@/components/tasks/queries')
  rows = [
    { ...row, id: 'stream-1', name: 's1', kind: 'stream', state: { state: 'running' } as AgentInfo['state'] },
    { ...row, id: 'stream-2', name: 's2', kind: 'stream', state: { state: 'idle' } as AgentInfo['state'] },
  ]
  await mount(true, (qc) => {
    qc.setQueryData(keys.tasksList(EMPTY_FILTER), [
      { id: 't-412', title: 'T-412 cert expiry', checkout: { session: 'stream-1', engine: 'local', epoch: 1, orphaned: false } },
    ])
  })
  const s1 = document.querySelector<HTMLAnchorElement>('a[href="/c/stream-1"]')!
  expect(s1.querySelector('.lucide-git-fork')).not.toBeNull()
  expect(s1.querySelector('.lucide-git-fork')?.getAttribute('style')).toContain('var(--chart-1)')
  expect(s1.querySelector('[data-stream-tag]')?.textContent).toBe('stream')
  expect(s1.textContent).toContain('s1')
  expect(s1.textContent).toContain('T-412 cert expiry')
  expect(s1.title).toContain('s1 · stream · T-412 cert expiry · running')
  expect(s1.className).not.toContain('opacity-65')

  const s2 = document.querySelector<HTMLAnchorElement>('a[href="/c/stream-2"]')!
  expect(s2.querySelector('.lucide-git-fork')).not.toBeNull()
  expect(s2.querySelector('.lucide-git-fork')?.getAttribute('style')).toContain('var(--chart-2)')
  expect(s2.querySelector('[data-stream-tag]')?.textContent).toBe('stream')
  expect(s2.className).toContain('opacity-65')
})

test('archived subagents leave AgentTree immediately and are dropped by mergeChildren on refetch', async () => {
  const { queryKeys } = await import('@/lib/rpc')
  const finished = { ...row, id: 'done-child', name: 'done-child', state: { state: 'idle' } as AgentInfo['state'] }
  const live = { ...row, id: 'live-child', name: 'live-child', state: { state: 'running' } as AgentInfo['state'] }
  rows = [finished, live]
  await mount()
  expect(document.querySelector('a[href="/c/done-child"]')).not.toBeNull()
  expect(document.querySelector('a[href="/c/live-child"]')).not.toBeNull()

  // Engine archives `done-child`: `list_agents` now returns only `live-child` and `list_sessions` flags `done-child` archived.
  rows = [live]
  const summary = (id: string, parent: string | null, archived = false, running = false) =>
    ({ id, parent, archived, running, kind: 'chat', observed: null, finished_at: null }) as never
  await act(async () => {
    client.setQueryData(queryKeys.sessions, [
      summary('root', null, false, false),
      summary('done-child', 'root', true, false),
      summary('live-child', 'root', false, true),
    ])
    await new Promise((r) => setTimeout(r, 400))
  })
  expect(document.querySelector('a[href="/c/done-child"]')).toBeNull()
  expect(document.querySelector('a[href="/c/live-child"]')).not.toBeNull()
  expect(Object.keys(useSessions.getState().sessions.root!.children)).toEqual(['live-child'])
})

test('SubagentRow and AgentTree container constrain width with min-w-0 and overflow-hidden', async () => {
  await mount()
  const link = document.querySelector<HTMLAnchorElement>('a[href="/c/child"]')!
  expect(link.className.split(/\s+/)).toEqual(expect.arrayContaining(['min-w-0', 'overflow-hidden']))
  const tree = link.closest<HTMLElement>('.flex-col')!
  expect(tree.className.split(/\s+/)).toContain('min-w-0')
})
