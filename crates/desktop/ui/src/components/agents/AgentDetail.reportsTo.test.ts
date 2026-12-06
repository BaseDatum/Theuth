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
// theuth > ops > sre > oncall, theuth > research (paused) > writer
const roster = (): Record<string, File> => ({
  theuth: mk('theuth', 'user'),
  ops: mk('ops', 'theuth'),
  sre: mk('sre', 'ops'),
  oncall: mk('oncall', 'sre'),
  research: mk('research', 'theuth', { paused: true }),
  writer: mk('writer', 'research'),
})
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'agent_get': return files[String(params[0])] as T
      case 'agents_list': return Object.values(files).map((file) => receiveComponent('method.roster.output.AgentSummary', { file, status: file.paused ? 'paused' : 'idle', desk: null, open_tasks: 0, spent_month: 0 } as never)) as T
      case 'agent_put': {
        if (putError) throw putError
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
  putError = undefined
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
const puts = () => calls.filter((c) => c.method === 'agent_put').map((c) => c.params[0] as File)
const trigger = () => document.getElementById('rt-manager') as HTMLButtonElement
const open = async () => {
  await act(async () => {
    trigger().focus()
    trigger().dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
  })
  await vi.waitFor(() => expect(document.querySelectorAll('[role="option"]').length).toBeGreaterThan(0))
  return [...document.querySelectorAll<HTMLElement>('[role="option"]')]
}
const pick = async (text: string) => click((await open()).find((o) => o.textContent?.includes(text))!)
const mountRuntime = async (name = 'ops') => {
  await mount(h(AgentDetail, { name, tab: 'runtime' as Tab }))
  await vi.waitFor(() => expect(document.getElementById('rt-tools')).toBeTruthy())
  // The roster list decides the options: wait for it so the select is not the loading stub.
  if (name !== 'theuth') await vi.waitFor(() => expect(trigger().disabled).toBe(false))
}

test('a hired agent offers theuth and every agent outside its own subtree, with the current manager selected', async () => {
  await mountRuntime('ops')
  expect(document.body.textContent).toContain('Who this agent reports to. Its tasks get reviewed by them.')
  expect(document.querySelector('label[for="rt-manager"]')?.textContent).toBe('Reports to')
  expect(trigger().textContent).toContain('theuth (built-in root)')
  const options = await open()
  expect(options.map((o) => o.textContent)).toEqual(['theuth (built-in root)', 'Research desk · research (paused)', 'Writer desk · writer'])
  expect(options[0]!.getAttribute('aria-selected')).toBe('true')
  const text = options.map((o) => o.textContent).join('|')
  for (const gone of ['ops', 'sre', 'oncall']) expect(text, gone).not.toMatch(new RegExp(`· ${gone}\\b`))
  expect(button('Save changes').disabled).toBe(true)
})

test('the built-in root has no Reports to select', async () => {
  await mountRuntime('theuth')
  expect(document.getElementById('rt-manager')).toBeNull()
  expect(document.body.textContent).not.toContain('Who this agent reports to')
})

test('choosing a manager and saving sends the whole file with only reports_to changed', async () => {
  await mountRuntime('ops')
  await pick('Research desk')
  expect(trigger().textContent).toContain('Research desk')
  expect(document.body.textContent).toContain('You have unsaved changes.')
  expect(puts()).toHaveLength(0)
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  const before = roster().ops!
  expect(puts()[0]).toEqual({ ...before, reports_to: 'research' })
  expect(Object.keys(puts()[0]!).sort()).toEqual(Object.keys(before).sort())
})

test('after a save the reloaded file shows the new manager, clean, and the Overview row follows it', async () => {
  await mountRuntime('ops')
  await pick('Writer desk')
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  // The roster and the file refetch after the put (the roster key invalidation), and the form remounts from the fetched file.
  await vi.waitFor(() => expect(calls.filter((c) => c.method === 'agents_list').length).toBeGreaterThan(1))
  await vi.waitFor(() => expect(trigger().textContent).toContain('Writer desk'))
  expect(button('Save changes').disabled).toBe(true)
  expect(document.body.textContent).not.toContain('You have unsaved changes.')
  await mount(h(AgentDetail, { name: 'ops', tab: 'overview' as Tab }))
  await vi.waitFor(() => expect(document.body.textContent).toContain('Reports to'))
  const row = [...document.querySelectorAll('dt')].find((d) => d.textContent === 'Reports to')!.nextElementSibling!
  await vi.waitFor(() => expect(row.textContent).toContain('writer'))
  const change = row.querySelector<HTMLAnchorElement>('a[aria-label="Change who this agent reports to"]')!
  expect(change.textContent).toBe('Change')
  expect(change.getAttribute('href')).toBe('/agents/ops/runtime')
})

test('the root Overview has no Change link', async () => {
  await mount(h(AgentDetail, { name: 'theuth', tab: 'overview' as Tab }))
  await vi.waitFor(() => expect([...document.querySelectorAll('dt')].some((d) => d.textContent === 'Reports to')).toBe(true))
  expect(document.querySelector('a[aria-label="Change who this agent reports to"]')).toBeNull()
})

test('a manager that is not on the roster stays selected, labelled, and an unrelated save keeps it', async () => {
  files.ops = mk('ops', 'ghost')
  await mountRuntime('ops')
  expect(trigger().textContent).toContain('ghost')
  expect(trigger().textContent).toContain('(not on the roster)')
  expect(button('Save changes').disabled).toBe(true)
  await click(item('MCP servers', 'None'))
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]).toEqual({ ...mk('ops', 'ghost'), mcp: [] })
  // It stays pickable after choosing another manager.
  await mountRuntime('ops')
  await pick('Research desk')
  const options = await open()
  expect(options.map((o) => o.textContent)).toContain('ghost (not on the roster)')
})

test("a refused put shows the engine's message in the footer and keeps the draft", async () => {
  const REFUSAL = 'agent_put ops: reports_to research would make a reporting loop'
  putError = new RpcError(-32602, REFUSAL)
  await mountRuntime('ops')
  await pick('Research desk')
  await click(button('Save changes'))
  await vi.waitFor(() => expect(document.querySelector('footer [role="alert"]')?.textContent).toBe(REFUSAL))
  expect(trigger().textContent).toContain('Research desk')
  expect(button('Save changes').disabled).toBe(false)
  await pick('theuth')
  expect(document.querySelector('footer [role="alert"]')).toBeNull()
})
