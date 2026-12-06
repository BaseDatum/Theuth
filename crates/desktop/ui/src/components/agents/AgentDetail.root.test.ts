import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Rpc from '@/lib/rpc'
import { makeApi } from '@/rpc/bindings/client'
import { receiveComponent } from '@/rpc/bindings/receive'
import { RpcError } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { AgentDetail } from './AgentDetail'

const REFUSAL = 'agent_put theuth: reports_to is not editable for the built-in root'
const calls: { method: string; params: unknown[] }[] = []
let putError: Error | undefined
let spent = 0
let rootFile: Record<string, unknown>
const mkRoot = (budget: unknown = { type: 'none' }) =>
  receiveComponent('method.roster.output.AgentFile', {
    name: 'theuth',
    title: 'theuth',
    reports_to: 'user',
    model: 'anthropic/claude-opus-4-8',
    effort: 'high',
    tools: 'destructive',
    mcp: null,
    budget,
    capabilities: 'Routes work to the roster.',
    paused: false,
    proposed_by: null,
    runs_in: 'any',
    isolated_memory: false,
    memory: 'log',
    streams: 2,
    body: 'Standing instructions (prompt.md).',
  } as never) as unknown as Record<string, unknown>
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'agent_get': return rootFile as T
      case 'agents_list': return [receiveComponent('method.roster.output.AgentSummary', { file: rootFile, status: 'idle', desk: null, open_tasks: 0, spent_month: spent } as never)] as T
      case 'agent_put': if (putError) throw putError; return null as T
      case 'theuth_agent_model': return { id: 'anthropic/claude-opus-4-8' } as T
      case 'theuth_agent_effort': return 'high' as T
      case 'list_models': return [{ id: 'anthropic/claude-opus-4-8', name: 'Claude Opus 4.8', provider: 'anthropic', context: 200000, reasoning: true, image: true, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false }] as T
      case 'list_mcp': return [{ name: 'grafana', tools: [], connected: true }] as T
      case 'tasks_list': case 'list_sessions': case 'list_acp': case 'sandboxes_list': case 'engine_agents_list': return [] as T
      default: throw new Error(`test: ${method} not answered`)
    }
  },
})

vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
notifyManager.setScheduler(queueMicrotask)
window.HTMLElement.prototype.scrollIntoView = () => {}
let root: Root | undefined
let qc: QueryClient
beforeEach(() => {
  calls.length = 0
  putError = undefined
  spent = 0
  rootFile = mkRoot()
  useConnection.setState({ discovery: { ...useConnection.getState().discovery, phase: 'legacy' } })
})
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  document.body.innerHTML = ''
})
async function mount(element: ReactElement) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false } } })
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const router = createRouter({ routeTree: createRootRoute({ component: () => element }), history: createMemoryHistory() })
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(SidebarProvider, null, h(RouterProvider, { router }))))))
  return host
}
const button = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === text)!
const click = (element: HTMLElement) => act(async () => element.click())
// Radix ToggleGroup items are buttons whose accessible state is `data-state`.
const item = (group: string, text: string) => [...document.querySelectorAll<HTMLButtonElement>(`[aria-label="${group}"] button`)].find((b) => b.textContent === text)!
async function type(field: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(field, value)
    field.dispatchEvent(new Event('input', { bubbles: true }))
  })
}
const puts = () => calls.filter((c) => c.method === 'agent_put').map((c) => c.params[0] as Record<string, unknown>)
const mountRuntime = async () => {
  await mount(h(AgentDetail, { name: 'theuth', tab: 'runtime' }))
  await vi.waitFor(() => expect(document.getElementById('rt-tools')).toBeTruthy())
}

test('the root Runtime tab edits tools, MCP, budget, context mode and streams, and not what the engine refuses', async () => {
  await mountRuntime()
  for (const id of ['rt-tools', 'rt-memory', 'rt-streams', 'rt-tail-mode', 'rt-memory-model', 'rt-profile', 'rt-runs-in']) expect(document.getElementById(id), id).toBeTruthy()
  expect(document.querySelector('[aria-label="MCP servers"]')).toBeTruthy()
  expect(document.querySelector('[aria-label="Budget"]')).toBeTruthy()
  // The model picker above is the only model control; isolated memory and the per-agent model chips are gone.
  expect(document.querySelectorAll('#theuth-model')).toHaveLength(1)
  for (const id of ['rt-model', 'rt-isolated-memory']) expect(document.getElementById(id), id).toBeNull()
  expect(document.body.textContent).not.toContain('Isolated memory')
  expect(document.body.textContent).not.toContain('only its model and effort')
  expect(document.body.textContent).toContain('Tools, MCP servers, budget, context mode and streams are configured below')
})

test('Save sends the fetched file with an empty body and only the edited accepted keys changed', async () => {
  await mountRuntime()
  await click(item('MCP servers', 'None'))
  await click(item('Budget', 'Monthly cap'))
  expect(button('Save changes').disabled).toBe(true) // a monthly cap needs an amount
  await type(document.getElementById('rt-budget-amount') as HTMLInputElement, '5')
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  const sent = puts()[0]!
  expect(sent).toEqual({ ...rootFile, body: '', mcp: [], budget: { type: 'monthly', amount: 5, currency: 'USD' } })
  for (const k of ['model', 'effort', 'paused', 'reports_to', 'title', 'capabilities', 'proposed_by', 'isolated_memory'])
    expect(JSON.stringify(sent[k]), k).toBe(JSON.stringify(rootFile[k]))
  expect(sent.body).toBe('')
  expect(Object.keys(sent).sort()).toEqual(Object.keys(rootFile).sort())
})

test("the engine's -32602 refusal reads in the form footer and keeps the draft", async () => {
  putError = new RpcError(-32602, REFUSAL)
  await mountRuntime()
  await click(item('MCP servers', 'None'))
  await click(button('Save changes'))
  await vi.waitFor(() => expect(document.querySelector('footer [role="alert"]')?.textContent).toBe(REFUSAL))
  expect(item('MCP servers', 'None').getAttribute('data-state')).toBe('on')
  expect(button('Save changes').disabled).toBe(false)
  await click(item('MCP servers', 'All servers'))
  expect(document.querySelector('footer [role="alert"]')).toBeNull()
})

test('Discard puts the fetched file back', async () => {
  await mountRuntime()
  await click(item('MCP servers', 'None'))
  await click(item('Budget', 'Monthly cap'))
  expect(button('Discard').disabled).toBe(false)
  await click(button('Discard'))
  expect(item('MCP servers', 'All servers').getAttribute('data-state')).toBe('on')
  expect(item('Budget', 'No cap').getAttribute('data-state')).toBe('on')
  expect(button('Discard').disabled).toBe(true)
  expect(button('Save changes').disabled).toBe(true)
  expect(puts()).toHaveLength(0)
})

test('the root Budget card sets a cap through agent_put and never says the root is uncapped by design', async () => {
  await mount(h(AgentDetail, { name: 'theuth', tab: 'overview' }))
  await vi.waitFor(() => expect(button('Set budget')).toBeTruthy())
  expect(document.body.textContent).toContain('No cap configured. Spend is counted but wakes are never held.')
  expect(document.body.textContent).not.toContain('never capped')
  await click(button('Set budget'))
  await type(document.getElementById('bc-amount') as HTMLInputElement, '7.5')
  await click(button('Set budget'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]).toEqual({ ...rootFile, body: '', budget: { type: 'monthly', amount: 7.5, currency: 'USD' } })
})

test('over its cap the root says wakes are held, never that it is paused, and the cap can be changed or removed', async () => {
  rootFile = mkRoot({ type: 'monthly', amount: 10, currency: 'USD' })
  spent = 12
  await mount(h(AgentDetail, { name: 'theuth', tab: 'overview' }))
  await vi.waitFor(() => expect(button('Change budget')).toBeTruthy())
  const text = document.body.textContent ?? ''
  expect(text).toContain('Over the cap: new wakes are held until you raise or clear the budget.')
  expect(text).not.toContain('never capped')
  expect(text).not.toContain('switch it back to Active')
  expect(text).not.toContain('pauses it')
  await click(button('Change budget'))
  await click(button('Remove cap'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]).toEqual({ ...rootFile, body: '', budget: { type: 'none' } })
})
