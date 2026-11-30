import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { ObservedMeta, SessionSummary } from '@/rpc/bindings/method.agent.output'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  Link: ({ children, to, params, ...rest }: { children?: unknown; to: string; params?: Record<string, string> }) =>
    h('a', { ...rest, href: `${to}:${JSON.stringify(params ?? {})}` }, children as never),
  useNavigate: () => navigate,
}))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => true }))
const parent: SessionSummary = receiveComponent('method.agent.output.SessionSummary', {
  id: 'p1', created_at: '2026-11-24T10:00:00Z', updated_at: '2026-11-24T10:00:00Z', title: 'Chat UI polish: sidebar rail', tags: [], model: 'm',
  parent: null, name: null, effort: null, agent: null, cwd: null, pinned: false, archived: false, project: null, notebook: null,
  retention: 'durable', running: false, owner: '', epoch: 1, memory: 'epochs', here: true,
})
const observed: ObservedMeta = receiveComponent('method.agent.output.ObservedMeta', {
  can_cancel: false, cost_rule: 'inside_parent', description: null, detail: null, external: 'ext-1',
  source: 'omp_task', state: 'running', stop: null, tool_call: null,
})
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof import('@/lib/rpc')>()), useApi: () => ({ list_sessions: async () => [parent] }) }))

const { ParentItem } = await import('./Header')

let unmount = async () => {}
afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
  navigate.mockClear()
})
async function mount(el: ReactElement) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const client = new QueryClient()
  await act(async () => root.render(h(QueryClientProvider, { client }, h(TooltipProvider, null, el))))
  await act(async () => new Promise((r) => setTimeout(r, 0)))
  unmount = async () => {
    await act(async () => root.unmount())
    client.clear()
  }
  return host
}

test('a normal subagent renders nothing in the header (its up-to-parent control lives in BackgroundArea)', async () => {
  const full = await mount(h(ParentItem, { parent: 'p1', mode: 'full' }))
  expect(full.innerHTML).toBe('')
  await unmount()
  const bar = await mount(h(ParentItem, { parent: 'p1', mode: 'bar' }))
  expect(bar.innerHTML).toBe('')
})

test('a watch-only child renders the Watching badge and parent link in full mode, and badge only in compact bar mode', async () => {
  const full = await mount(h(ParentItem, { parent: 'p1', mode: 'full', observed }))
  expect(full.textContent).toContain('Watching')
  const link = full.querySelector('a')
  expect(link?.textContent).toContain('inside Chat UI polish: sidebar rail · omp task')
  await unmount()
  const bar = await mount(h(ParentItem, { parent: 'p1', mode: 'bar', observed }))
  expect(bar.textContent).toContain('Watching')
  expect(bar.textContent).not.toContain('inside Chat UI polish')
})

test('a top-level chat has no parent button', async () => {
  const host = await mount(h(ParentItem, { parent: null, mode: 'full' }))
  expect(host.querySelector('button')).toBeNull()
  expect(host.innerHTML).toBe('')
})
