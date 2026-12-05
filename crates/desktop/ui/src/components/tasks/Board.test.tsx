import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { BoardSearch } from './boardMemory'

// The tests drive the real `Board` (its `byId`, `applyFilters`, both views); only data and routing are faked.
const env = vi.hoisted(() => ({ search: {} as Record<string, unknown>, all: [] as unknown[] }))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children }: { to: string; params?: { id: string }; children: unknown }) => createElement('a', { href: params ? to.replace('$id', params.id) : to }, children as never),
  useNavigate: () => () => {},
  getRouteApi: () => ({ useSearch: () => env.search, useNavigate: () => () => {} }),
}))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => false }))
vi.mock('@/rpc/capabilities', () => ({ useSupported: () => false }))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('./NewTaskSheet', () => ({ NewTaskSheet: () => null }))
vi.mock('./MoveHome', () => ({ CardMenu: () => null }))
vi.mock('./queries', () => {
  const rows = (f?: { owner?: string | null; project?: string | null; state?: string[] | null }) => {
    const all = env.all as Task[]
    // the engine narrows by owner/project/state; a bare call is every task
    return all.filter((t) => {
      const owner = t.owner.type === 'user' ? 'user' : `agent:${(t.owner as { name: string }).name}`
      return (!f?.owner || owner === f.owner) && (!f?.project || t.project === f.project) && (!f?.state || f.state.includes(t.state))
    })
  }
  const idle = { data: undefined, isPending: false, isError: false }
  return {
    useTasks: (f?: Parameters<typeof rows>[0]) => ({ data: rows(f), isPending: false, isError: false }),
    useAgents: () => ({ ...idle, data: [] }),
    useBoardProjects: () => [],
    useMesh: () => idle,
    useMoveTask: () => ({ mutate: () => {} }),
    useLiveTasks: () => {},
  }
})

const { Board } = await import('./Board')

const task = (t: Partial<Task>): Task =>
  receiveComponent('method.roster.output.Task', {
    id: 'x', title: 't', brief: '', done_when: null, attachments: [], owner: { type: 'user' }, state: 'todo', reviewer: null, blockers: [], blocks: [], parent: null, project: null,
    where: null, home: null, harness: null, external: [], thread: null, checkout: null, schedule: null, created_by: 'user',
    created_ms: 0, updated_ms: 0, no_progress_count: 0, next_wake_after_ms: null, priority: 'medium', resolved_blockers: [], ...t,
  })

const BLOCKER = '00000000-0000-4000-8000-0000000000b1'
const writer = { type: 'agent', name: 'writer' } as const
const ALL = [
  task({ id: BLOCKER, title: 'Writer is on it', state: 'doing', owner: writer, project: 'other' }),
  task({ id: 'blocked-row', title: 'Waits for the writer', state: 'todo', blockers: [BLOCKER], project: 'sre' }),
  task({ id: 'free-row', title: 'Free text blocker', state: 'review', blockers: ['no continuation'], project: 'sre' }),
  task({ id: 'clear-row', title: 'Nothing in the way', state: 'todo', project: 'sre' }),
]

let unmount = async () => {}
async function titles(search: BoardSearch): Promise<string[]> {
  env.search = search
  env.all = ALL
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(Board)))
  unmount = () => act(async () => root.unmount())
  const cards = search.view === 'list' ? host.querySelectorAll('li a') : host.querySelectorAll('[data-task-id]')
  return [...cards].map((c) => c.textContent ?? '')
}
const has = (shown: string[], title: string) => shown.some((s) => s.includes(title))

beforeEach(() => localStorage.clear())
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

test.each(['list', 'board'] as const)("%s view: 'Not blocked' hides a row blocked by a task the owner filter excludes", async (view) => {
  const shown = await titles({ agent: 'user', unblocked: true, view })
  expect(has(shown, 'Waits for the writer')).toBe(false)
  expect(has(shown, 'Nothing in the way')).toBe(true)
})

test.each(['list', 'board'] as const)("%s view: 'Not blocked' hides a row blocked by a task the project filter excludes", async (view) => {
  const shown = await titles({ project: 'sre', unblocked: true, view })
  expect(has(shown, 'Waits for the writer')).toBe(false)
  expect(has(shown, 'Nothing in the way')).toBe(true)
})

test.each(['list', 'board'] as const)("%s view: 'Not blocked' hides a review row blocked on free text", async (view) => {
  const shown = await titles({ unblocked: true, view })
  expect(has(shown, 'Free text blocker')).toBe(false)
  expect(has(shown, 'Nothing in the way')).toBe(true)
})
