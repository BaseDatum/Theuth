// A limit item's screen is the engine's own text and its Lift: the budget bar and "· paused" belong to a spend alert, not a rate breach.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { ATTENTION_FIXTURE } from '@/components/settings/attention-fixtures'
import type * as Router from '@tanstack/react-router'
import type * as Rpc from '@/lib/rpc'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { BudgetScreen } from './PlainScreens'

const agents = vi.hoisted(() => [{ file: { name: 'research', paused: true, budget: { type: 'monthly', amount: 60, currency: 'USD' } }, spent_month: 61.2 }])
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => false }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children }: { children: ReactNode }) => createElement('a', null, children),
  useNavigate: () => () => undefined,
}))
vi.mock('@/components/tasks/queries', async (original) => ({
  ...(await original<object>()),
  useAgents: () => ({ data: agents }),
  useMesh: () => ({ data: undefined }),
  useTask: () => ({ data: undefined }),
  useTasks: () => ({ data: undefined }),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn() }) }))

const render = (item: AttentionItem) => renderToStaticMarkup(createElement(QueryClientProvider, { client: new QueryClient(), children: createElement(BudgetScreen, { item }) }))
const budget = ATTENTION_FIXTURE.find((i) => i.id === 'budget:research') as AttentionItem

test('a budget item keeps its spend bar and paused note; a limit item for the same agent shows neither', () => {
  const spend = render(budget)
  expect(spend).toContain('role="progressbar"')
  expect(spend).toContain('· paused')
  const limit = render({ ...budget, id: 'limit:research:max_spawns_per_hour', detail: 'refusing spawns (not paused): 30/30 spawns in last 60m', actions: [{ id: 'lift_limit', label: 'Lift', method: 'agent_limit_lift', params: { name: 'research', limit: 'max_spawns_per_hour' } }] })
  expect(limit).not.toContain('role="progressbar"')
  expect(limit).not.toContain('· paused')
  expect(limit).toContain('refusing spawns (not paused): 30/30 spawns in last 60m')
  expect(limit).toContain('>Lift<')
})
