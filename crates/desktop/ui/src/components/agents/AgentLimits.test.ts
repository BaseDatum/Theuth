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
import { AgentDetail, type Tab } from './AgentDetail'

type File = Record<string, unknown>
const calls: { method: string; params: unknown[] }[] = []
let files: Record<string, File>
let putError: Error | undefined
// What the mock engine applies: the file's own value, else its default; `ops-budget` shows a budget-derived call rate.
const DEFAULTS = { max_live_children: 6, max_live_children_agent: 12, max_spawns_per_hour: 30, max_model_calls_per_hour: 1500 }
const effective = (file: File) => ({ ...DEFAULTS, ...(file.name === 'tight' ? { max_model_calls_per_hour: 900 } : {}), ...((file.limits as object | null) ?? {}) })
const mk = (name: string, extra: File = {}): File =>
  receiveComponent('method.roster.output.AgentFile', {
    name,
    title: `${name[0]!.toUpperCase()}${name.slice(1)} desk`,
    reports_to: 'theuth',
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
    limits: null,
    body: `Charter of ${name}.`,
    ...extra,
  } as never) as unknown as File
const roster = (): Record<string, File> => ({
  theuth: mk('theuth', { reports_to: 'user' }),
  ops: mk('ops', { limits: { max_spawns_per_hour: 5, max_model_calls_per_hour: 100 } }),
  plain: mk('plain'),
  tight: mk('tight'),
})
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'agent_get': return files[String(params[0])] as T
      case 'agents_list': return Object.values(files).map((file) => receiveComponent('method.roster.output.AgentSummary', { file, status: 'idle', desk: null, open_tasks: 0, spent_month: 0, effective_limits: effective(file) } as never)) as T
      case 'agent_put': {
        if (putError) throw putError
        const file = params[0] as File
        files[String(file.name)] = file
        return null as T
      }
      case 'tasks_list': case 'list_sessions': case 'engine_agents_list': return [] as T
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
const discovery = () => useConnection.getState().discovery
beforeEach(() => {
  calls.length = 0
  putError = undefined
  files = roster()
  useConnection.setState({ discovery: { ...discovery(), phase: 'legacy', unavailable: new Set() } })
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
const mountLimits = async (name: string) => {
  await mount(h(AgentDetail, { name, tab: 'overview' as Tab }))
  await vi.waitFor(() => expect(document.querySelector('form[aria-label="Limits"]')).toBeTruthy())
  // The effective notes come from the roster list, which lands after the file.
  await vi.waitFor(() => expect(document.body.textContent).not.toContain('Effective value not reported'))
}
const KEYS = ['max_live_children', 'max_live_children_agent', 'max_spawns_per_hour', 'max_model_calls_per_hour'] as const
let currentName = 'ops'
const input = (key: string) => document.getElementById(`lim-${currentName}-${key}-input`) as HTMLInputElement | null
const note = (key: string) => document.getElementById(`lim-${currentName}-${key}-note`)?.textContent
const button = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === text)!
async function type(field: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(field, value)
    field.dispatchEvent(new window.Event('input', { bubbles: true }))
  })
}
const puts = () => calls.filter((c) => c.method === 'agent_put').map((c) => c.params[0] as File)
const open = async (name: string) => {
  currentName = name
  await mountLimits(name)
}

test('the card shows what the engine applies per agent, and whether the file sets it', async () => {
  await open('ops')
  expect(document.querySelector('form[aria-label="Limits"]')?.closest('section')?.textContent).toContain('owner only')
  expect(note('max_spawns_per_hour')).toBe('Effective 5 · set here')
  expect(note('max_model_calls_per_hour')).toBe('Effective 100 · set here')
  expect(note('max_live_children')).toBe('Effective 6 · default')
  expect(note('max_live_children_agent')).toBe('Effective 12 · default')
  expect(input('max_spawns_per_hour')!.value).toBe('5')
  expect(input('max_live_children')!.value).toBe('')
  expect(input('max_live_children')!.placeholder).toBe('default')

  // A budget-derived default is read from the engine's effective_limits, not assumed.
  await open('tight')
  expect(note('max_model_calls_per_hour')).toBe('Effective 900 · default')
  expect(note('max_spawns_per_hour')).toBe('Effective 30 · default')
  expect(KEYS.every((k) => input(k)!.value === '')).toBe(true)
})

test('inputs are labelled and described by their effective note; nothing is saved while pristine', async () => {
  await open('ops')
  for (const key of KEYS) {
    const field = input(key)!
    expect(document.querySelector(`label[for="${field.id}"]`)?.textContent).toBeTruthy()
    expect(field.getAttribute('aria-describedby')).toBe(`lim-ops-${key}-note`)
  }
  expect(button('Save limits').disabled).toBe(true)
})

test('saving sends the whole file with only limits changed, omits unset fields, and refetches the roster', async () => {
  await open('ops')
  await type(input('max_spawns_per_hour')!, '10')
  await type(input('max_live_children')!, ' 3 ')
  await type(input('max_model_calls_per_hour')!, '')
  expect(button('Save limits').disabled).toBe(false)
  const listed = calls.filter((c) => c.method === 'agents_list').length
  await act(async () => button('Save limits').click())
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  const before = roster().ops!
  expect(puts()[0]).toEqual({ ...before, limits: { max_live_children: 3, max_spawns_per_hour: 10 } })
  expect(Object.keys(puts()[0]!).sort()).toEqual(Object.keys(before).sort())
  await vi.waitFor(() => expect(calls.filter((c) => c.method === 'agents_list').length).toBeGreaterThan(listed))
  // The refetched agent shows the new effective values and is pristine again.
  await vi.waitFor(() => expect(note('max_spawns_per_hour')).toBe('Effective 10 · set here'))
  expect(note('max_model_calls_per_hour')).toBe('Effective 1500 · default')
  expect(button('Save limits').disabled).toBe(true)
})

test('Reset to defaults empties every field and saving it unsets limits', async () => {
  await open('ops')
  await act(async () => button('Reset to defaults').click())
  expect(KEYS.every((k) => input(k)!.value === '')).toBe(true)
  expect(button('Reset to defaults').disabled).toBe(true)
  await act(async () => button('Save limits').click())
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]).toEqual({ ...roster().ops!, limits: null })
})

test('an invalid number is named inline and blocks Save until it is fixed', async () => {
  await open('plain')
  for (const bad of ['0', '1.5', 'abc', '-2', '4294967296']) {
    await type(input('max_spawns_per_hour')!, bad)
    const field = input('max_spawns_per_hour')!
    expect(field.getAttribute('aria-invalid'), bad).toBe('true')
    const error = document.getElementById('lim-plain-max_spawns_per_hour-error')
    expect(error?.textContent, bad).toContain('whole number, 1 or more')
    expect(field.getAttribute('aria-describedby')).toBe('lim-plain-max_spawns_per_hour-note lim-plain-max_spawns_per_hour-error')
    expect(button('Save limits').disabled, bad).toBe(true)
  }
  await type(input('max_spawns_per_hour')!, '7')
  expect(document.getElementById('lim-plain-max_spawns_per_hour-error')).toBeNull()
  expect(input('max_spawns_per_hour')!.getAttribute('aria-invalid')).toBeNull()
  expect(button('Save limits').disabled).toBe(false)
  expect(puts()).toHaveLength(0)
})

test("a refused put shows the engine's own message, keeps the draft and the form usable", async () => {
  putError = new RpcError(-32602, 'limits.max_spawns_per_hour: expected a whole number >= 1, got 0')
  await open('plain')
  await type(input('max_spawns_per_hour')!, '7')
  await act(async () => button('Save limits').click())
  await vi.waitFor(() => expect(document.querySelector('form[aria-label="Limits"] [role="alert"]')?.textContent).toBe('limits.max_spawns_per_hour: expected a whole number >= 1, got 0'))
  expect(input('max_spawns_per_hour')!.value).toBe('7')
  expect(button('Save limits').disabled).toBe(false)
  // Editing again clears the stale message.
  await type(input('max_spawns_per_hour')!, '8')
  expect(document.querySelector('form[aria-label="Limits"] [role="alert"]')).toBeNull()
})

test('a connection that cannot agent_put reads the effective values and has no editor', async () => {
  useConnection.setState({ discovery: { ...discovery(), phase: 'legacy', unavailable: new Set(['agent_put']) } })
  await open('ops')
  expect(note('max_spawns_per_hour')).toBe('Effective 5 · set here')
  expect(note('max_live_children')).toBe('Effective 6 · default')
  expect(document.querySelector('form[aria-label="Limits"] input')).toBeNull()
  expect(document.querySelector('form[aria-label="Limits"]')?.textContent).toContain('Only the owner can change limits.')
  expect(['Save limits', 'Reset to defaults'].some((t) => [...document.querySelectorAll('button')].some((b) => b.textContent === t))).toBe(false)
})
