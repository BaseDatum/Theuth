// The engine's per-agent rate-limit breach (`limit:<agent>:<kind>`, kind `budget`) carries its own one-press action: the card draws
// a button from `item.actions` and runs that action's method with its params. An item without actions has no such button.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { ATTENTION_FIXTURE, ATTENTION_FIXTURE_NOW as NOW } from '@/components/settings/attention-fixtures'
import type * as Router from '@tanstack/react-router'
import type * as Rpc from '@/lib/rpc'
import type { AttentionAction, AttentionItem } from '@/rpc/bindings/method.roster.output'
import { RequestRow } from './EffortCard'
import { chipLabel } from './labels'

const api = vi.hoisted(() => ({
  agent_limit_lift: vi.fn(async (_name: string, _limit: string | null): Promise<null> => null),
  agent_pause: vi.fn(async (_name: string, _paused: boolean): Promise<null> => null),
  sandboxes_list: vi.fn(async () => []),
  secret_requests_list: vi.fn(async () => []),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children }: { children: ReactNode }) => createElement('a', null, children),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn() }) }))

const SPAWN_DETAIL = 'refusing spawns (not paused): 30/30 spawns in last 60m; lift (Attention › Lift or `agent_limit_lift`) to reset window'
const CALLS_DETAIL = 'paused: 1500/1500 model calls in last 60m; lift (Attention › Lift or `agent_limit_lift`) to resume and reset window'
const lift = (name: string, limit: string): AttentionAction => ({ id: 'lift_limit', label: 'Lift', method: 'agent_limit_lift', params: { name, limit } })
const limitItem = (over: Partial<AttentionItem>): AttentionItem => ({
  ...(ATTENTION_FIXTURE.find((i) => i.id === 'budget:research') as AttentionItem),
  id: 'limit:ops:max_spawns_per_hour',
  agent: 'ops',
  title: 'ops hit max_spawns_per_hour (30/30 in 60m)',
  ask_line: null,
  detail: SPAWN_DETAIL,
  actions: [lift('ops', 'max_spawns_per_hour')],
  ...over,
})

let root: Root | undefined
beforeEach(() => vi.clearAllMocks())
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  document.body.innerHTML = ''
})
async function mount(item: AttentionItem) {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root!.render(createElement(QueryClientProvider, { client: qc }, createElement(RequestRow, { item, now: NOW, onSelect: () => undefined }))))
  return host
}
const buttons = (host: HTMLElement) => [...host.querySelectorAll('button')].map((b) => b.textContent)
const press = (host: HTMLElement, text: string) => act(async () => [...host.querySelectorAll('button')].find((b) => b.textContent === text)!.click())

test("a limit item's Lift is drawn from its own action and runs that action's method with its params", async () => {
  const host = await mount(limitItem({}))
  expect(buttons(host)).toContain('Lift')
  await press(host, 'Lift')
  expect(api.agent_limit_lift).toHaveBeenCalledTimes(1)
  expect(api.agent_limit_lift).toHaveBeenCalledWith('ops', 'max_spawns_per_hour')
  expect(api.agent_pause).not.toHaveBeenCalled()
})

test('the params and label are the action’s, not the button’s', async () => {
  const host = await mount(limitItem({ id: 'limit:research:max_model_calls_per_hour', agent: 'research', detail: CALLS_DETAIL, actions: [{ ...lift('research', 'max_model_calls_per_hour'), label: 'Lift and resume' }] }))
  expect(buttons(host)).toContain('Lift and resume')
  expect(buttons(host)).not.toContain('Lift')
  await press(host, 'Lift and resume')
  expect(api.agent_limit_lift).toHaveBeenCalledWith('research', 'max_model_calls_per_hour')
})

test('an owner-chat item (no agent) lifts by the session name its action carries', async () => {
  const host = await mount(limitItem({ id: 'limit::max_spawns_per_hour', agent: null, actions: [lift('session:019a2070-0000-7000-8000-000000000001', 'max_spawns_per_hour')] }))
  await press(host, 'Lift')
  expect(api.agent_limit_lift).toHaveBeenCalledWith('session:019a2070-0000-7000-8000-000000000001', 'max_spawns_per_hour')
})

test('an item without actions has no Lift; a limit item with an action this app does not know has none either, and keeps Un-pause', async () => {
  expect(buttons(await mount(limitItem({ actions: undefined })))).not.toContain('Lift')
  await act(async () => root?.unmount())
  document.body.innerHTML = ''
  const host = await mount(limitItem({ actions: [{ id: 'lift_limit', label: 'Lift', method: 'agent_remove', params: { name: 'ops' } }] }))
  expect(buttons(host)).not.toContain('Lift')
  expect(buttons(host)).toContain('Un-pause')
  const plain = await mount(ATTENTION_FIXTURE.find((i) => i.id === 'budget:research') as AttentionItem)
  expect(buttons(plain)).toContain('Un-pause')
  expect(buttons(plain)).not.toContain('Lift')
})

test('a spawn-limit item reads the engine’s words: the card adds no "paused", no Un-pause, and the chip says limit', async () => {
  const item = limitItem({})
  const host = await mount(item)
  expect(host.textContent).toContain(item.title)
  expect(host.textContent).toContain(SPAWN_DETAIL)
  // Everything on the card but the engine's own title and detail.
  const own = (host.textContent ?? '').replace(item.title, '').replace(SPAWN_DETAIL, '')
  expect(own).not.toMatch(/paus/i)
  expect(buttons(host)).not.toContain('Un-pause')
  expect(chipLabel(item)).toBe('limit')
})
