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
import { useConnection } from '@/store/connection'
import { AgentDetail, type Tab } from './AgentDetail'
import { ERR_ORG_CONTROL_CHARS, ERR_ORG_TOO_LONG, ORG_MAX_CHARS } from './org-groups'

type File = Record<string, unknown>
const calls: { method: string; params: unknown[] }[] = []
let files: Record<string, File>
const mk = (name: string, reports_to: string, extra: File = {}): File =>
  receiveComponent('method.roster.output.AgentFile', {
    name,
    title: name === 'theuth' ? 'theuth' : `${name[0]!.toUpperCase()}${name.slice(1)} desk`,
    reports_to,
    model: 'anthropic/claude-opus-4-8',
    effort: 'high',
    tools: 'destructive',
    mcp: null,
    budget: { type: 'none' },
    capabilities: 'Does the work.',
    paused: false,
    proposed_by: null,
    runs_in: 'any',
    isolated_memory: false,
    memory: 'log',
    streams: 2,
    body: `Charter of ${name}.`,
    ...extra,
  } as never) as unknown as File
const roster = (): Record<string, File> => ({
  theuth: mk('theuth', 'user'),
  ops: mk('ops', 'theuth'),
  sre: mk('sre', 'ops', { org: '4aDay' }),
  platform: mk('platform', 'theuth', { org: 'GSC' }),
  billing: mk('billing', 'theuth', { org: '4aDay' }),
})
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'agent_get': return files[String(params[0])] as T
      case 'agents_list': return Object.values(files).map((file) => receiveComponent('method.roster.output.AgentSummary', { file, status: file.paused ? 'paused' : 'idle', desk: null, open_tasks: 0, spent_month: 0 } as never)) as T
      case 'agent_put': {
        const file = params[0] as File
        files[String(file.name)] = file
        return null as T
      }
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
  files = roster()
  useConnection.setState({ discovery: { ...useConnection.getState().discovery, phase: 'legacy' } })
})
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  document.body.innerHTML = ''
})
async function mount(element: ReactElement) {
  await act(async () => root?.unmount())
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false } } })
  const host = document.createElement('div')
  document.body.replaceChildren(host)
  root = createRoot(host)
  const router = createRouter({ routeTree: createRootRoute({ component: () => element }), history: createMemoryHistory() })
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(SidebarProvider, null, h(RouterProvider, { router }))))))
}
const button = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === text)!
const click = (element: HTMLElement) => act(async () => element.click())
const item = (group: string, text: string) => [...document.querySelectorAll<HTMLButtonElement>(`[aria-label="${group}"] button`)].find((b) => b.textContent === text)!
async function type(field: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(field, value)
    field.dispatchEvent(new Event('input', { bubbles: true }))
  })
}
const puts = () => calls.filter((c) => c.method === 'agent_put').map((c) => c.params[0] as File)
const orgInput = () => document.getElementById('rt-org') as HTMLInputElement
const mountRuntime = async (name = 'ops') => {
  await mount(h(AgentDetail, { name, tab: 'runtime' as Tab }))
  await vi.waitFor(() => expect(document.getElementById('rt-tools')).toBeTruthy())
  if (name !== 'theuth') await vi.waitFor(() => expect(document.getElementById('rt-org')).toBeTruthy())
}

test('header renders org-badge when file.org is set and omits it when absent', async () => {
  await mount(h(AgentDetail, { name: 'sre', tab: 'overview' as Tab }))
  await vi.waitFor(() => expect(document.querySelector('[data-slot="org-badge"]')).toBeTruthy())
  expect(document.querySelector('[data-slot="org-badge"]')?.textContent).toBe('4aDay')

  await mount(h(AgentDetail, { name: 'ops', tab: 'overview' as Tab }))
  await vi.waitFor(() => expect(document.querySelector('h3')?.textContent).toBe('Ops desk'))
  expect(document.querySelector('[data-slot="org-badge"]')).toBeNull()
})

test('Overview Identity card shows Org row with value or none and Change link; root omits it', async () => {
  await mount(h(AgentDetail, { name: 'sre', tab: 'overview' as Tab }))
  await vi.waitFor(() => expect([...document.querySelectorAll('dt')].some((d) => d.textContent === 'Org')).toBe(true))
  const sreRow = [...document.querySelectorAll('dt')].find((d) => d.textContent === 'Org')!.nextElementSibling!
  expect(sreRow.textContent).toContain('4aDay')
  const sreChange = sreRow.querySelector<HTMLAnchorElement>('a[aria-label="Change organisation"]')!
  expect(sreChange.textContent).toBe('Change')
  expect(sreChange.getAttribute('href')).toBe('/agents/sre/runtime')

  await mount(h(AgentDetail, { name: 'ops', tab: 'overview' as Tab }))
  await vi.waitFor(() => expect([...document.querySelectorAll('dt')].some((d) => d.textContent === 'Org')).toBe(true))
  const opsRow = [...document.querySelectorAll('dt')].find((d) => d.textContent === 'Org')!.nextElementSibling!
  expect(opsRow.textContent).toContain('none')
  const opsChange = opsRow.querySelector<HTMLAnchorElement>('a[aria-label="Change organisation"]')!
  expect(opsChange.textContent).toBe('Change')
  expect(opsChange.getAttribute('href')).toBe('/agents/ops/runtime')

  await mount(h(AgentDetail, { name: 'theuth', tab: 'overview' as Tab }))
  await vi.waitFor(() => expect([...document.querySelectorAll('dt')].some((d) => d.textContent === 'Reports to')).toBe(true))
  expect([...document.querySelectorAll('dt')].some((d) => d.textContent === 'Org')).toBe(false)
  expect(document.querySelector('a[aria-label="Change organisation"]')).toBeNull()
})

test('Runtime tab shows #rt-org with distinct roster suggestions and omits it for theuth', async () => {
  await mountRuntime('ops')
  expect(document.querySelector('label[for="rt-org"]')?.textContent).toBe('Organisation')
  expect(orgInput().getAttribute('list')).toBe('rt-org-options')
  await vi.waitFor(() => expect(document.querySelectorAll('#rt-org-options option').length).toBe(2))
  const options = [...document.querySelectorAll<HTMLOptionElement>('#rt-org-options option')].map((o) => o.value)
  expect(options).toEqual(['4aDay', 'GSC'])

  await mountRuntime('theuth')
  expect(document.getElementById('rt-org')).toBeNull()
  expect(document.getElementById('rt-org-options')).toBeNull()
})

test('editing #rt-org from unset to padded value trims on agent_put', async () => {
  await mountRuntime('ops')
  expect(button('Save changes').disabled).toBe(true)
  await type(orgInput(), '  GSC  ')
  expect(button('Save changes').disabled).toBe(false)
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]).toEqual({ ...roster().ops!, org: 'GSC' })
})

test('clearing #rt-org from a saved value omits org from agent_put', async () => {
  await mountRuntime('sre')
  expect(orgInput().value).toBe('4aDay')
  expect(button('Save changes').disabled).toBe(true)
  await type(orgInput(), '')
  expect(button('Save changes').disabled).toBe(false)
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  const sent = puts()[0]!
  expect('org' in sent).toBe(false)
  const { org: _, ...expected } = roster().sre!
  expect(sent).toEqual(expected)
})

test('entering >64 chars or control chars disables Save changes and shows inline validation error', async () => {
  await mountRuntime('ops')
  await type(orgInput(), 'x'.repeat(ORG_MAX_CHARS + 1))
  expect(button('Save changes').disabled).toBe(true)
  expect(orgInput().getAttribute('aria-invalid')).toBe('true')
  expect(document.body.textContent).toContain(ERR_ORG_TOO_LONG)

  await type(orgInput(), 'a\u0007b')
  expect(button('Save changes').disabled).toBe(true)
  expect(orgInput().getAttribute('aria-invalid')).toBe('true')
  expect(document.body.textContent).toContain(ERR_ORG_CONTROL_CHARS)

  await type(orgInput(), 'GSC')
  expect(button('Save changes').disabled).toBe(false)
  expect(orgInput().getAttribute('aria-invalid')).toBe('false')
  expect(document.body.textContent).not.toContain(ERR_ORG_TOO_LONG)
  expect(document.body.textContent).not.toContain(ERR_ORG_CONTROL_CHARS)
})

test('editing an unrelated field when org is unset does not add an org key to agent_put', async () => {
  await mountRuntime('ops')
  await click(item('MCP servers', 'None'))
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  const sent = puts()[0]!
  const before = roster().ops!
  expect('org' in sent).toBe(false)
  expect(sent).toEqual({ ...before, mcp: [] })
  expect(Object.keys(sent).sort()).toEqual(Object.keys(before).sort())
})
