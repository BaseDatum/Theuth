// The task comment box shows the master switch's banner exactly when a comment can wake an agent, as `Ledger::comment`
// (`crates/tasks/src/ledger.rs`) decides it: the owner when it is an agent, the reviewer when it is an agent and the task
// is in review, and every agent named with `@name` (`mentioned_agents`). Board wakes are held while paused.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type { AgentSummary, Owner, Task } from '@/rpc/bindings/method.roster.output'
import { commentWakesAgent, mentionedAgents } from './helpers'

vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn() }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({}) }))
vi.mock('@/store/pause-all', async (original) => ({
  ...(await original<object>()),
  usePauseAll: () => ({ available: true, paused: true, unknown: false, pending: false, error: null, set: vi.fn(), clearError: vi.fn(), retry: vi.fn(), retrying: false, sinceMs: null, setBy: null }),
}))
const roster = vi.hoisted(() => ({ data: undefined as unknown }))
vi.mock('./queries', async (original) => ({ ...(await original<object>()), useAgents: () => ({ data: roster.data }), useInvalidateTasks: () => () => {} }))

const { Thread } = await import('./TaskDetail')

const agentFile = (name: string) => ({ file: { name }, status: 'idle' }) as unknown as AgentSummary
const ROSTER = ['ops', 'qa_lead'].map(agentFile)
const USER: Owner = { type: 'user' }
const ops: Owner = { type: 'agent', name: 'ops' }

const task = (owner: Owner, state: Task['state'], reviewer: Owner | null) => ({ id: 't1', owner, state, reviewer, thread: null }) as unknown as Task

let host: HTMLElement | undefined
afterEach(() => {
  host?.remove()
  host = undefined
})
async function mountThread(t: Task, typed: string) {
  host = document.body.appendChild(document.createElement('div'))
  const qc = new QueryClient()
  const root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(Thread, { task: t }))))
  const box = host.querySelector('textarea')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(box, typed)
    box.dispatchEvent(new Event('input', { bubbles: true }))
  })
  const shown = host.querySelector('[data-pause-all-banner]') !== null
  await act(async () => root.unmount())
  return shown
}

describe('the paused banner above the task comment box', () => {
  test.each([
    ['owner user, no reviewer agent, no mention', task(USER, 'doing', null), '', false],
    ['owner user, reviewer is an agent but the task is not in review', task(USER, 'doing', ops), '', false],
    ['owner user, review state, reviewer is the user', task(USER, 'review', USER), '', false],
    ['owner user, review state, no reviewer (the owner\'s manager)', task(USER, 'review', null), '', false],
    ['owner user, an @ that names nobody on the roster', task(USER, 'doing', null), 'thanks @nobody', false],
    ['owner user, an email address', task(USER, 'doing', null), 'write to a@ops.dev', false],
    ['owner is an agent', task(ops, 'doing', null), '', true],
    ['owner user, agent reviewer, task in review', task(USER, 'review', ops), '', true],
    ['owner user, @mention of a roster agent', task(USER, 'doing', null), 'please look, @qa_lead', true],
    ['owner user, @mention of theuth', task(USER, 'doing', null), '@theuth ?', true],
  ] as const)('%s', async (_name, t, typed, banner) => {
    roster.data = ROSTER
    expect(await mountThread(t, typed)).toBe(banner)
  })

  test('the roster not read yet: any @token counts, plain text does not', async () => {
    roster.data = undefined
    expect(await mountThread(task(USER, 'doing', null), 'ping @someone')).toBe(true)
    expect(await mountThread(task(USER, 'doing', null), 'no mention here')).toBe(false)
  })
})

test('mentionedAgents mirrors mentioned_agents in the ledger', () => {
  expect(mentionedAgents('@Ops, then (@qa_lead)!', ROSTER)).toEqual(['ops', 'qa_lead'])
  expect(mentionedAgents('@@ops @ops', ROSTER)).toEqual(['ops'])
  expect(mentionedAgents('é@ops 1@ops user@ops.dev', ROSTER)).toEqual([])
  expect(mentionedAgents('@ops-x @ops_x @', ROSTER)).toEqual([])
  expect(mentionedAgents('[@ops](agent:ops) \u{1F600}@qa_lead', ROSTER)).toEqual(['ops', 'qa_lead'])
  expect(commentWakesAgent(task(USER, 'doing', null), '@ops', ROSTER)).toBe(true)
})
