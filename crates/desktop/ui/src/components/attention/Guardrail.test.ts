// A `guardrail:` item (a flag-only detector: pacer, spawn_loop) is kind `budget` with an agent, but nothing paused and nothing was spent:
// its chip says guardrail, the screen shows the detector's message instead of a spend bar and "· paused", and neither offers Un-pause.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { ATTENTION_FIXTURE, ATTENTION_FIXTURE_NOW as NOW } from '@/components/settings/attention-fixtures'
import type * as Router from '@tanstack/react-router'
import type * as Rpc from '@/lib/rpc'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { RequestRow } from './EffortCard'
import { chipLabel, itemLabel } from './labels'
import { BudgetScreen } from './PlainScreens'

// The agent's budget is monthly and it is paused: the old code drew the spend bar and "· paused" for any budget item with an agent.
const agents = vi.hoisted(() => [{ file: { name: 'backend-b', paused: true, budget: { type: 'monthly', amount: 60, currency: 'USD' } }, spent_month: 61.2 }])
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

const wrap = (child: ReactNode) => renderToStaticMarkup(createElement(QueryClientProvider, { client: new QueryClient(), children: child }))
const screen = (item: AttentionItem) => wrap(createElement(BudgetScreen, { item }))
const card = (item: AttentionItem) => wrap(createElement(RequestRow, { item, now: NOW, onSelect: () => undefined }))

const base = ATTENTION_FIXTURE.find((i) => i.id === 'budget:research') as AttentionItem
const guardrail = (id: string, detail: string): AttentionItem => ({ ...base, id, agent: 'backend-b', title: 'backend-b tripped a guardrail', detail, actions: undefined })
const PACER = guardrail('guardrail:pacer:s-1', 'backend-b made 64 model calls in 10 minutes')
const LOOP = guardrail('guardrail:spawn_loop:s-2', 'backend-b spawned 12 children in 5 minutes')

test.each([PACER, LOOP])('$id: guardrail chip, the detector’s message, no Un-pause, no spend bar, no "paused"', (item) => {
  expect(chipLabel(item)).toBe('guardrail')
  expect(itemLabel(item)).toBe('guardrail')
  const c = card(item)
  expect(c).toContain('>guardrail<')
  expect(c).not.toContain('Un-pause')
  expect(c).toContain(item.detail as string)
  const s = screen(item)
  expect(s).toContain(item.detail as string)
  expect(s).not.toContain('Un-pause')
  expect(s).not.toContain('· paused')
  expect(s).not.toContain('role="progressbar"')
  expect(s).not.toContain('this month')
})

test('a spend item for the same agent keeps Un-pause, the bar and "· paused"; a limit item still reads limit', () => {
  const spend = { ...base, agent: 'backend-b' }
  expect(chipLabel(spend)).toBe('budget')
  expect(card(spend)).toContain('Un-pause')
  const s = screen(spend)
  expect(s).toContain('Un-pause')
  expect(s).toContain('role="progressbar"')
  expect(s).toContain('· paused')
  expect(chipLabel({ ...spend, id: 'limit:backend-b:max_spawns_per_hour' })).toBe('limit')
})
