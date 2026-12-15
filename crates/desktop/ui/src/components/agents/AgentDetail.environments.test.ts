import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as EnvApi from '@/components/environments/api'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Guest from '@/link/guest'
import type * as Rpc from '@/lib/rpc'
import { makeApi } from '@/rpc/bindings/client'
import { receiveComponent } from '@/rpc/bindings/receive'
import { RpcError } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { AgentDetail } from './AgentDetail'

type File = Record<string, unknown>
const env = vi.hoisted(() => ({
  guest: false,
  supported: true,
  list: { data: undefined as unknown, isPending: false, isError: false },
}))
const row = (name: string, status: 'draft' | 'approved' | 'archived') => ({ name, title: name, color: 'blue', status, rules: 'normal', guard: 'off', auto_off: null, primitive_counts: {}, checks_passed: null, active_sessions: [], archived: status === 'archived' })
const ROWS = [row('prod-read', 'approved'), row('aws-sandbox', 'approved'), row('github-ci', 'approved'), row('scratch-draft', 'draft'), row('old-vpn', 'archived')]
vi.mock('@/components/environments/api', async (original) => ({ ...(await original<typeof EnvApi>()), useEnvironmentsList: () => env.list, useEnvironmentsSupport: () => env.supported }))
vi.mock('@/link/guest', async (original) => ({ ...(await original<typeof Guest>()), isGuest: () => env.guest }))

const calls: { method: string; params: unknown[] }[] = []
let files: Record<string, File>
let putError: Error | undefined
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
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'agent_get': return files[String(params[0])] as T
      case 'agents_list': return Object.values(files).map((file) => receiveComponent('method.roster.output.AgentSummary', { file, status: 'idle', desk: null, open_tasks: 0, spent_month: 0 } as never)) as T
      case 'agent_put': {
        if (putError) throw putError
        files[String((params[0] as File).name)] = params[0] as File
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
  putError = undefined
  env.guest = false
  env.supported = true
  env.list = { data: ROWS, isPending: false, isError: false }
  files = { theuth: mk('theuth', 'user'), ops: mk('ops', 'theuth', { environments: ['prod-read', 'aws-sandbox'] }) }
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
}
const mountRuntime = async (name = 'ops') => {
  await mount(h(AgentDetail, { name, tab: 'runtime' }))
  await vi.waitFor(() => expect(document.getElementById('rt-tools')).toBeTruthy())
}
const click = (element: Element) => act(async () => (element as HTMLElement).click())
const button = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === text)!
const chips = () => [...document.querySelectorAll<HTMLElement>('[data-env-chip]')]
const chip = (name: string) => document.querySelector<HTMLElement>(`[data-env-chip="${name}"]`)
const names = () => chips().map((c) => c.dataset.envChip)
const remove = (name: string) => click(document.querySelector(`button[aria-label="Remove ${name}"]`)!)
const add = () => click(button('Add environment'))
const choices = () => [...document.querySelectorAll('[cmdk-item]')].map((i) => i.textContent)
const puts = () => calls.filter((c) => c.method === 'agent_put').map((c) => c.params[0] as File)
const item = (group: string, text: string) => [...document.querySelectorAll<HTMLButtonElement>(`[aria-label="${group}"] button`)].find((b) => b.textContent === text)!

test('the Runtime tab shows the agent\'s environments as removable chips with the lock hint', async () => {
  await mountRuntime()
  expect(names()).toEqual(['prod-read', 'aws-sandbox'])
  expect(document.querySelector('button[aria-label="Remove prod-read"]')).toBeTruthy()
  expect(document.body.textContent).toContain('Auto-activated in every session this agent starts. Setting the list is your approval. The agent can still ask for others.')
  expect(document.querySelector('[data-skipped]')).toBeNull()
})

test('the picker offers only approved environments not yet chosen, and picking one adds a chip that Save puts', async () => {
  await mountRuntime()
  await add()
  expect(choices()).toEqual(['github-ci'])
  await click(document.querySelector('[cmdk-item]')!)
  expect(names()).toEqual(['prod-read', 'aws-sandbox', 'github-ci'])
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]!.environments).toEqual(['prod-read', 'aws-sandbox', 'github-ci'])
})

test('with every approved environment chosen the picker says there are no others', async () => {
  files.ops = mk('ops', 'theuth', { environments: ['prod-read', 'aws-sandbox', 'github-ci'] })
  await mountRuntime()
  await add()
  expect(document.body.textContent).toContain('No other approved environments')
  expect(choices()).toEqual([])
})

test('removing a chip saves the shorter list, and removing the last one saves an empty list', async () => {
  await mountRuntime()
  await remove('prod-read')
  expect(names()).toEqual(['aws-sandbox'])
  await remove('aws-sandbox')
  expect(document.body.textContent).toContain('None. Sessions start with no environment on.')
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]!.environments).toEqual([])
})

test('an agent saved without environments never starts sending the key, even after add and remove', async () => {
  files.ops = mk('ops', 'theuth')
  await mountRuntime()
  expect(document.body.textContent).toContain('None. Sessions start with no environment on.')
  await add()
  await click(document.querySelector('[cmdk-item]')!)
  expect(button('Save changes').disabled).toBe(false)
  await remove('prod-read')
  expect(button('Save changes').disabled).toBe(true)
  await click(item('MCP servers', 'None'))
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect('environments' in puts()[0]!).toBe(false)
})

test('the engine\'s environments refusal reads under the field and keeps the chips', async () => {
  const REFUSAL = 'environments: environment `scratch-draft` is not approved'
  putError = new RpcError(-32602, REFUSAL)
  await mountRuntime()
  await add()
  await click(document.querySelector('[cmdk-item]')!)
  await click(button('Save changes'))
  await vi.waitFor(() => expect(document.querySelector('#ac-envs-label')!.parentElement!.querySelector('[role="alert"]')?.textContent).toBe(REFUSAL))
  expect(names()).toEqual(['prod-read', 'aws-sandbox', 'github-ci'])
  expect(document.querySelector('footer [role="alert"]')).toBeNull()
  expect(button('Save changes').disabled).toBe(false)
  await remove('github-ci')
  expect(document.querySelector('#ac-envs-label')!.parentElement!.querySelector('[role="alert"]')).toBeNull()
})

test('a refusal that is not about environments stays out of the field', async () => {
  putError = new RpcError(-32602, 'agent_put ops: tools: unknown level')
  await mountRuntime()
  await click(item('MCP servers', 'None'))
  await click(button('Save changes'))
  await vi.waitFor(() => expect(document.querySelector('footer [role="alert"]')?.textContent).toBe('agent_put ops: tools: unknown level'))
  expect(document.querySelector('#ac-envs-label')!.parentElement!.querySelector('[role="alert"]')).toBeNull()
})

test('chips the engine would skip are marked, still removable, and unmarked while the list loads or failed', async () => {
  files.ops = mk('ops', 'theuth', { environments: ['prod-read', 'old-vpn', 'scratch-draft', 'gone-env'] })
  await mountRuntime()
  expect(chip('prod-read')!.dataset.skipped).toBeUndefined()
  expect(chip('old-vpn')!.dataset.skipped).toBe('not approved')
  expect(chip('scratch-draft')!.dataset.skipped).toBe('not approved')
  expect(chip('gone-env')!.dataset.skipped).toBe('not found')
  expect(chip('gone-env')!.textContent).toContain('skipped: not found')
  expect(chip('old-vpn')!.textContent).toContain('skipped: not approved')
  expect(chip('gone-env')!.title).toBe('Skipped when a session starts')
  await remove('gone-env')
  expect(names()).toEqual(['prod-read', 'old-vpn', 'scratch-draft'])
  await act(async () => root?.unmount())
  for (const list of [{ data: undefined, isPending: true, isError: false }, { data: undefined, isPending: false, isError: true }]) {
    env.list = list
    await mountRuntime()
    expect(names()).toEqual(['prod-read', 'old-vpn', 'scratch-draft', 'gone-env'])
    expect(document.querySelector('[data-skipped]')).toBeNull()
    await act(async () => root?.unmount())
    root = undefined
    document.body.innerHTML = ''
  }
})

test('as a guest the chips are read-only: no remove, no add, and the owner-only hint', async () => {
  env.guest = true
  await mountRuntime()
  expect(names()).toEqual(['prod-read', 'aws-sandbox'])
  expect(document.querySelector('[data-env-chip] button')).toBeNull()
  expect(button('Add environment')).toBeUndefined()
  expect(document.body.textContent).toContain("Only the owner can change an agent's environments.")
})

test('an engine that cannot list environments shows the chips read-only without a picker', async () => {
  env.supported = false
  env.list = { data: undefined, isPending: false, isError: false }
  await mountRuntime()
  expect(names()).toEqual(['prod-read', 'aws-sandbox'])
  expect(document.querySelector('[data-env-chip] button')).toBeNull()
  expect(button('Add environment')).toBeUndefined()
})

test('the built-in root theuth has no environments field', async () => {
  await mountRuntime('theuth')
  expect(document.getElementById('ac-envs-label')).toBeNull()
  expect(button('Add environment')).toBeUndefined()
  expect(document.body.textContent).not.toContain('Auto-activated in every session')
})
