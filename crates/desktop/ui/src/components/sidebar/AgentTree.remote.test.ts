import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { MESH } from '@/lib/remote-roots-fixture'
import { queryKeys } from '@/lib/rpc'
import { usePanes } from '@/lib/panes'
import { receiveComponent } from '@/rpc/bindings/receive'
import { useSessions } from '@/store/sessions'
import type { AgentInfo } from '@/store/ui-events'
import { AgentTree, descendantKey } from './AgentTree'

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => vi.fn(),
  Link: ({ to, params, ...props }: ComponentProps<'a'> & { to: string; params: Record<string, string> }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const agent = (id: string, name: string, parent: string, depth = 1): AgentInfo =>
  receiveComponent('method.agent.output.AgentInfo', { id, parent, depth, name, agent: null, model: 'm', state: { state: 'running' }, started_at: '2026-12-04T17:00:00Z', finished_at: null, last: '' })
let rows: AgentInfo[]
const api = { list_agents: async () => rows }
let unmount = async () => {}
let client: QueryClient
async function mount(active?: string, sessions = MESH) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  client.setQueryData(queryKeys.sessions, sessions)
  await act(async () => root.render(createElement(QueryClientProvider, { client, children: createElement(SidebarProvider, null, createElement(AgentTree, { session: 'parent', active })) })))
  unmount = async () => { await act(async () => root.unmount()) }
}
/** Row name → href, in document order (a child's row follows its parent's). */
const links = () => [...document.querySelectorAll<HTMLAnchorElement>('a[href^="/c/"]')].map((a) => [a.querySelector('.truncate')?.textContent, a.getAttribute('href')] as const)
beforeEach(() => {
  vi.clearAllMocks()
  rows = [agent('local-child', 'native helper', 'parent'), agent('proxy', 'remote worker', 'parent'), agent('lonely-proxy', 'unopened worker', 'parent'), agent('grand', 'its helper', 'remote', 2)]
  useSessions.setState({ sessions: {} })
  usePanes.setState({ focused: null, drag: null })
})
afterEach(async () => {
  await unmount()
  client?.clear()
  document.body.innerHTML = ''
})

test('the remote child is one row under its parent, opening the remote root; local children and an unopened proxy open themselves; its own children nest under it', async () => {
  await mount()
  const out = links()
  expect(out.map(([, href]) => href).sort()).toEqual(['/c/grand', '/c/local-child', '/c/lonely-proxy', '/c/remote'])
  // Once: no row for the proxy beside the one for the remote root.
  expect(out.filter(([name]) => name === 'remote worker')).toEqual([['remote worker', '/c/remote']])
  // Its own child follows it directly.
  const at = out.findIndex(([name]) => name === 'remote worker')
  expect(out[at + 1]).toEqual(['its helper', '/c/grand'])
})

test('with the remote root missing from the list the proxy opens itself', async () => {
  await mount(undefined, MESH.filter((s) => s.id !== 'remote'))
  expect(links().find(([n]) => n === 'remote worker')?.[1]).toBe('/c/proxy')
})

test('the row is the open chat when the remote root is open', async () => {
  await mount('remote')
  const row = [...document.querySelectorAll<HTMLAnchorElement>('a[href="/c/remote"]')]
  expect(row).toHaveLength(1)
  expect(row[0]!.className).toContain('bg-sidebar-accent')
})

test('descendantKey: the remote root’s children belong to the proxy’s subtree', () => {
  expect(descendantKey(MESH, 'parent')).toContain('grand:')
})
