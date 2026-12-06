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
let gate: Promise<void> | undefined
const mk = (name: string, suggestions: boolean): File =>
  receiveComponent('method.roster.output.AgentFile', {
    name,
    title: name === 'theuth' ? 'theuth' : 'Ops desk',
    reports_to: name === 'theuth' ? 'user' : 'theuth',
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
    suggestions,
    body: `Charter of ${name}.`,
  } as never) as unknown as File
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'agent_get': return files[String(params[0])] as T
      case 'agents_list': return Object.values(files).map((file) => receiveComponent('method.roster.output.AgentSummary', { file, status: 'idle', desk: null, open_tasks: 0, spent_month: 0 } as never)) as T
      case 'agent_put': {
        await gate
        if (putError) throw putError
        const file = params[0] as File
        // The engine keeps the root's charter in prompt.md: the empty body the UI sends never replaces it.
        files[String(file.name)] = file.name === 'theuth' ? { ...file, body: files.theuth!.body } : file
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
  gate = undefined
  files = { theuth: mk('theuth', true), ops: mk('ops', false) }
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
// The switch is found the way a person finds it: by its label.
const toggle = () => {
  const label = [...document.querySelectorAll('label')].find((l) => l.textContent === 'Reply suggestions')
  return (label ? document.getElementById(label.getAttribute('for') ?? '') : null) as HTMLButtonElement
}
const mountRuntime = async (name: string) => {
  await mount(h(AgentDetail, { name, tab: 'runtime' as Tab }))
  await vi.waitFor(() => expect(document.getElementById('rt-tools')).toBeTruthy())
}

test('the switch shows the loaded value: off for a hired agent, on for the root theuth, with its hint', async () => {
  await mountRuntime('ops')
  expect(toggle().getAttribute('role')).toBe('switch')
  expect(toggle().getAttribute('aria-checked')).toBe('false')
  expect(document.body.textContent).toContain("Suggest replies at the end of a turn you typed in this agent's chat")
  await mountRuntime('theuth')
  expect(toggle().getAttribute('aria-checked')).toBe('true')
})

test('toggling a hired agent sends agent_put with the whole file and only suggestions changed, and again to turn it off', async () => {
  await mountRuntime('ops')
  await click(toggle())
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  const before = mk('ops', false)
  expect(puts()[0]).toEqual({ ...before, suggestions: true })
  expect(Object.keys(puts()[0]!).sort()).toEqual(Object.keys(before).sort())
  await vi.waitFor(() => expect(toggle().getAttribute('aria-checked')).toBe('true'))
  await vi.waitFor(() => expect(toggle().disabled).toBe(false))
  await click(toggle())
  await vi.waitFor(() => expect(puts()).toHaveLength(2))
  expect(puts()[1]).toEqual({ ...before, suggestions: false })
})

test('toggling the root saves through agent_put with its empty body and only suggestions changed', async () => {
  await mountRuntime('theuth')
  await click(toggle())
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  const before = mk('theuth', true)
  expect(puts()[0]).toEqual({ ...before, body: '', suggestions: false })
  expect(Object.keys(puts()[0]!).sort()).toEqual(Object.keys(before).sort())
  await vi.waitFor(() => expect(toggle().getAttribute('aria-checked')).toBe('false'))
})

test('while the save is pending the switch is disabled and shows the new value', async () => {
  const { promise, resolve: release } = Promise.withResolvers<void>()
  gate = promise
  await mountRuntime('ops')
  await click(toggle())
  await vi.waitFor(() => expect(toggle().disabled).toBe(true))
  expect(toggle().getAttribute('aria-checked')).toBe('true')
  expect(document.body.textContent).toContain('Saving…')
  await act(async () => release())
  await vi.waitFor(() => expect(toggle().disabled).toBe(false))
  expect(toggle().getAttribute('aria-checked')).toBe('true')
  expect(document.body.textContent).not.toContain('Saving…')
})

test('a failed save puts the switch back and shows the engine error inline', async () => {
  const REFUSAL = 'agent_put ops: the roster is read-only'
  putError = new RpcError(-32602, REFUSAL)
  await mountRuntime('ops')
  await click(toggle())
  await vi.waitFor(() => expect(document.querySelector('[role="alert"]')?.textContent).toBe(REFUSAL))
  expect(toggle().getAttribute('aria-checked')).toBe('false')
  expect(toggle().disabled).toBe(false)
  expect(toggle().getAttribute('aria-invalid')).toBe('true')
  // The next try clears the message.
  putError = undefined
  await click(toggle())
  await vi.waitFor(() => expect(toggle().getAttribute('aria-checked')).toBe('true'))
  expect(document.querySelector('[role="alert"]')).toBeNull()
})

test('the saved value survives a reload, for the hired agent and the root', async () => {
  await mountRuntime('ops')
  await click(toggle())
  await vi.waitFor(() => expect(files.ops!.suggestions).toBe(true))
  await mountRuntime('ops')
  expect(toggle().getAttribute('aria-checked')).toBe('true')
  await mountRuntime('theuth')
  await click(toggle())
  await vi.waitFor(() => expect(files.theuth!.suggestions).toBe(false))
  await mountRuntime('theuth')
  expect(toggle().getAttribute('aria-checked')).toBe('false')
})

test('an unsaved form edit is not saved by the switch, and a later Save keeps the new suggestions value', async () => {
  await mountRuntime('ops')
  await click(item('MCP servers', 'None'))
  await click(toggle())
  await vi.waitFor(() => expect(puts()).toHaveLength(1))
  expect(puts()[0]).toEqual({ ...mk('ops', false), suggestions: true }) // the saved file, not the draft
  await vi.waitFor(() => expect(toggle().disabled).toBe(false))
  expect(document.body.textContent).toContain('You have unsaved changes.')
  await click(button('Save changes'))
  await vi.waitFor(() => expect(puts()).toHaveLength(2))
  expect(puts()[1]).toEqual({ ...mk('ops', false), suggestions: true, mcp: [] })
})
