import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { makeApi } from '@/rpc/bindings/client'
import { receiveComponent } from '@/rpc/bindings/receive'
import { RpcError } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { AgentSubagentExceed, HarnessSubagentExceed, SessionSubagentExceed } from './SubagentExceed'

const calls: { method: string; params: unknown[] }[] = []
let harness: boolean
let sessionState: { harness: boolean; session: boolean; agent: string | null }
let refuse: RpcError | undefined
const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'subagents_exceed_parent':
        return harness as T
      case 'set_subagents_exceed_parent':
        if (refuse) throw refuse
        harness = params[0] as boolean
        return harness as T
      case 'session_subagent_exceed':
        return sessionState as T
      case 'set_session_subagent_exceed':
        if (refuse) throw refuse
        sessionState = { ...sessionState, session: params[1] as boolean }
        return sessionState as T
      case 'agent_subagents_exceed_set':
        if (refuse) throw refuse
        return ops(params[1] as boolean) as T
      default:
        throw new Error(`test: ${method} not answered`)
    }
  },
})
const ops = (on: boolean) =>
  receiveComponent('method.roster.output.AgentFile', {
    name: 'ops',
    title: 'Ops desk',
    reports_to: 'theuth',
    model: null,
    effort: null,
    tools: 'destructive',
    mcp: null,
    budget: { type: 'none' },
    capabilities: null,
    paused: false,
    proposed_by: null,
    runs_in: 'any',
    subagents_exceed_parent: on,
    body: 'Charter.',
  } as never)

vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
notifyManager.setScheduler(queueMicrotask)
let root: Root | undefined
let qc: QueryClient
beforeEach(() => {
  calls.length = 0
  harness = false
  sessionState = { harness: false, session: false, agent: null }
  refuse = undefined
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
  document.body.replaceChildren(host)
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, element)))
}
const theSwitch = () => document.querySelector<HTMLButtonElement>('[role="switch"]')!
const click = (el: HTMLElement) => act(async () => el.click())
const sets = (method: string) => calls.filter((c) => c.method === method).map((c) => c.params)

test('Settings › Profiles: the harness-wide switch shows the engine value and turns it on with one press', async () => {
  await mount(h(HarnessSubagentExceed))
  await vi.waitFor(() => expect(theSwitch().disabled).toBe(false))
  expect(theSwitch().getAttribute('aria-checked')).toBe('false')
  expect(document.body.textContent).toContain('Subagents may exceed their parent’s tools')
  expect(document.body.textContent).toContain('agents can read it')
  await click(theSwitch())
  await vi.waitFor(() => expect(sets('set_subagents_exceed_parent')).toEqual([[true]]))
  await vi.waitFor(() => expect(theSwitch().getAttribute('aria-checked')).toBe('true'))
})

test('a refused change keeps the switch where the engine has it and shows the engine’s words', async () => {
  refuse = new RpcError(-32001, 'letting subagents exceed their parent’s tools is the owner’s own setting')
  await mount(h(HarnessSubagentExceed))
  await vi.waitFor(() => expect(theSwitch().disabled).toBe(false))
  await click(theSwitch())
  await vi.waitFor(() => expect(document.querySelector('[role="alert"]')?.textContent).toContain('the owner’s own setting'))
  expect(theSwitch().getAttribute('aria-checked')).toBe('false')
})

test('the session menu switch names an override already in force and sets this chat’s switch', async () => {
  sessionState = { harness: false, session: false, agent: 'ops' }
  await mount(h(SessionSubagentExceed, { session: 's-1' }))
  await vi.waitFor(() => expect(theSwitch().disabled).toBe(false))
  expect(document.body.textContent).toContain('Subagents may exceed this chat’s tools')
  expect(document.body.textContent).toContain('Already allowed for agent ops.')
  await click(theSwitch())
  await vi.waitFor(() => expect(sets('set_session_subagent_exceed')).toEqual([['s-1', true]]))
  await vi.waitFor(() => expect(theSwitch().getAttribute('aria-checked')).toBe('true'))
})

test('the agent’s Profiles tab switch reads the file and saves only through agent_subagents_exceed_set', async () => {
  await mount(h(AgentSubagentExceed, { file: ops(true) as never }))
  expect(theSwitch().getAttribute('aria-checked')).toBe('true')
  expect(document.body.textContent).toContain('May exceed this agent’s tools')
  await click(theSwitch())
  await vi.waitFor(() => expect(sets('agent_subagents_exceed_set')).toEqual([['ops', false]]))
  expect(calls.some((c) => c.method === 'agent_put')).toBe(false)
})
