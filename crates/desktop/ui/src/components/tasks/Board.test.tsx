import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { BoardSearch } from './boardMemory'

// The tests drive the real `Board` (its `byId`, `applyFilters`, both views); only data and routing are faked.
const env = vi.hoisted(() => ({ search: {} as Record<string, unknown>, all: [] as unknown[] }))
// Every `useMoveTask().mutate` call: the drag, Start and the list's state menu share it.
const moves = vi.hoisted(() => ({ mutate: vi.fn() }))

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
    useMoveTask: () => ({ mutate: moves.mutate }),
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

// jsdom has no layout, and the list view's rows are virtual: the vertical pane is 800 px tall, every row 32 px.
Object.defineProperty(window.HTMLElement.prototype, 'offsetHeight', {
  configurable: true,
  get(this: HTMLElement) {
    return this.className.includes('overflow-y-auto') ? 800 : 32
  },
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
let lastHost: HTMLElement = document.body
async function titles(search: BoardSearch, data: Task[] = ALL): Promise<string[]> {
  env.search = search
  env.all = data
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(Board)))
  unmount = () => act(async () => root.unmount())
  lastHost = host
  const cards = search.view === 'list' ? host.querySelectorAll('li a') : host.querySelectorAll('[data-task-id]')
  return [...cards].map((c) => c.textContent ?? '')
}
const has = (shown: string[], title: string) => shown.some((s) => s.includes(title))

beforeEach(() => {
  localStorage.clear()
  moves.mutate.mockReset()
})
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

test.each(['list', 'board'] as const)("%s view: 'Not blocked' hides a row blocked by a task the owner filter excludes", async (view) => {
  const shown = await titles({ owners: ['user'], unblocked: true, view })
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

// ---- the filters select what to SHOW ---------------------------------------------------------------------------------

const backendA = { type: 'agent', name: 'backend-a' } as const
const qa = { type: 'agent', name: 'qa' } as const
const MIX = [
  task({ id: 'm1', title: 'Talk tail fix', state: 'review', owner: backendA, project: 'sre' }),
  task({ id: 'm2', title: 'Tool tiers', state: 'blocked', owner: qa, project: 'ops' }),
  task({ id: 'm3', title: 'Companion tags', state: 'review', owner: qa, project: 'ops' }),
  task({ id: 'm4', title: 'Write the docs', state: 'todo', owner: backendA, project: 'sre' }),
  task({ id: 'm5', title: 'Ship it', state: 'doing', owner: { type: 'user' }, project: 'sre' }),
]
const columnsShown = () => [...lastHost.querySelectorAll('section[data-state]')].map((c) => c.getAttribute('data-state'))

test.each(['list', 'board'] as const)('%s view: states [review] shows only review tasks', async (view) => {
  const shown = await titles({ states: ['review'], view }, MIX)
  expect(shown).toHaveLength(2)
  expect(has(shown, 'Talk tail fix')).toBe(true)
  expect(has(shown, 'Companion tags')).toBe(true)
  expect(has(shown, 'Tool tiers') || has(shown, 'Write the docs') || has(shown, 'Ship it')).toBe(false)
  if (view === 'board') expect(columnsShown()).toEqual(['review'])
})

test('board view: states [review, blocked] renders just those two columns', async () => {
  await titles({ states: ['review', 'blocked'], view: 'board' }, MIX)
  expect(columnsShown()).toEqual(['review', 'blocked'])
  await unmount()
  await titles({ view: 'board' }, MIX)
  expect(columnsShown()).toEqual(['backlog', 'todo', 'doing', 'review', 'blocked', 'done'])
})

test.each(['list', 'board'] as const)('%s view: owners [agent:backend-a] shows only that owner; two owners show both', async (view) => {
  const one = await titles({ owners: ['agent:backend-a'], view }, MIX)
  expect(one.filter((t) => t.includes('Talk tail fix') || t.includes('Write the docs'))).toHaveLength(2)
  expect(one).toHaveLength(2)
  await unmount()
  const two = await titles({ owners: ['agent:backend-a', 'user'], view }, MIX)
  expect(two).toHaveLength(3)
  expect(has(two, 'Ship it')).toBe(true)
  expect(has(two, 'Tool tiers')).toBe(false)
})

test.each(['list', 'board'] as const)('%s view: projects [ops] shows only that project when the view spans projects', async (view) => {
  const shown = await titles({ project: '', projects: ['ops'], view }, MIX)
  expect(shown).toHaveLength(2)
  expect(has(shown, 'Tool tiers')).toBe(true)
})

test('a stale project list is ignored (and not offered) once one project is the scope', async () => {
  const shown = await titles({ project: 'sre', projects: ['ops'], view: 'list' }, MIX)
  expect(shown).toHaveLength(3)
  const triggers = [...lastHost.querySelectorAll('button')].map((b) => b.textContent ?? '')
  expect(triggers.some((t) => t.startsWith('Project:') || t === 'Project')).toBe(false)
  expect(lastHost.querySelector('[data-slot="filter-chips"]')?.textContent).not.toContain('project:')
})

test('the bar offers State, Owner and Project show-only buttons that name the selection; the old single selects are gone', async () => {
  await titles({ project: '', states: ['review', 'blocked'], owners: ['agent:qa'], view: 'list' }, MIX)
  const buttons = [...lastHost.querySelectorAll('button')].map((b) => b.textContent ?? '')
  expect(buttons).toContain('State: review, blocked')
  expect(buttons).toContain('Owner: agent:qa')
  expect(buttons).toContain('Project')
  expect(lastHost.querySelector('[aria-label="Agent"]')).toBeNull()
  expect(lastHost.querySelector('[aria-label="State"]')).toBeNull()
  expect(lastHost.querySelector('[data-slot="filter-chips"]')?.textContent).toContain('state: review, blocked')
})

test("list view: a row's state menu fires the board's move mutation once with (id, state)", async () => {
  await titles({ view: 'list' })
  const row = lastHost.querySelector<HTMLElement>('[data-task-id="clear-row"]')!
  const trigger = row.querySelector<HTMLButtonElement>('button[data-slot="state-trigger"]')!
  expect(trigger.textContent).toBe('todo')
  await act(async () => void trigger.focus())
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })))
  const items = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
  const doing = items.find((i) => i.textContent === 'doing')!
  expect(doing).toBeDefined()
  expect(moves.mutate).not.toHaveBeenCalled()
  await act(async () => void doing.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })))
  expect(moves.mutate).toHaveBeenCalledTimes(1)
  expect(moves.mutate).toHaveBeenCalledWith({ id: 'clear-row', state: 'doing' })
})
