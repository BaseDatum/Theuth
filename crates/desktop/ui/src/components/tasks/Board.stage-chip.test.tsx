import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { BoardSearch } from './boardMemory'

const env = vi.hoisted(() => ({ search: {} as Record<string, unknown>, all: [] as Task[] }))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ to, params, children }: { to: string; params?: { id: string }; children: unknown }) =>
    createElement('a', { href: params ? to.replace('$id', params.id) : to }, children as never),
  useNavigate: () => () => {},
  getRouteApi: () => ({ useSearch: () => env.search, useNavigate: () => () => {} }),
}))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => false }))
vi.mock('@/rpc/capabilities', () => ({ useSupported: () => false }))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('./NewTaskSheet', () => ({ NewTaskSheet: () => null }))
vi.mock('./MoveHome', () => ({ CardMenu: () => null }))
vi.mock('./items/ItemsBoard', () => ({ ItemsBoard: () => null }))
vi.mock('./queries', () => {
  const idle = { data: undefined, isPending: false, isError: false }
  return {
    useTasks: () => ({ data: env.all, isPending: false, isError: false }),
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
    id: 'x',
    title: 't',
    brief: '',
    done_when: null,
    attachments: [],
    owner: { type: 'agent', name: 'builder' },
    state: 'review',
    reviewer: { type: 'agent', name: 'rv-1' },
    blockers: [],
    blocks: [],
    parent: null,
    project: 'theuth',
    where: null,
    home: null,
    harness: null,
    external: [],
    thread: null,
    checkout: null,
    schedule: null,
    created_by: 'user',
    created_ms: 0,
    updated_ms: 0,
    no_progress_count: 0,
    next_wake_after_ms: null,
    priority: 'medium',
    resolved_blockers: [],
    graph: null,
    stage: null,
    params: {},
    assign: {},
    rounds: {},
    tree: null,
    ...t,
  })

let unmount = async () => {}
async function renderBoard(tasks: Task[], search: BoardSearch = { view: 'board' }): Promise<HTMLElement> {
  env.search = search
  env.all = tasks
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => root.render(createElement(Board)))
  unmount = () => act(async () => root.unmount())
  return host
}

beforeEach(() => localStorage.clear())
afterEach(async () => {
  await unmount()
  document.body.replaceChildren()
})

describe('Board card stage chip (243 §3 E)', () => {
  test('renders a stage chip for a graph task and nothing for freeform tasks', async () => {
    const host = await renderBoard([
      task({
        id: 'graph-review',
        title: 'Graph task in review',
        state: 'review',
        graph: 'software-feature@2',
        stage: 'review',
        rounds: { 'review>build': 1 },
      }),
      task({
        id: 'graph-manager',
        title: 'Graph task at manager',
        state: 'todo',
        graph: 'software-fix@1',
        stage: '@manager',
      }),
      task({
        id: 'freeform-null',
        title: 'Freeform null task',
        state: 'todo',
        graph: null,
        stage: null,
      }),
      task({
        id: 'freeform-explicit',
        title: 'Freeform named task',
        state: 'todo',
        graph: 'freeform',
        stage: null,
      }),
    ])

    const reviewCard = host.querySelector('[data-task-id="graph-review"]')
    const reviewChip = reviewCard?.querySelector('[data-slot="stage-chip"]')
    expect(reviewChip).not.toBeNull()
    expect(reviewChip?.textContent).toContain('review · r1')

    const mgrCard = host.querySelector('[data-task-id="graph-manager"]')
    const mgrChip = mgrCard?.querySelector('[data-slot="stage-chip"]')
    expect(mgrChip).not.toBeNull()
    expect(mgrChip?.textContent).toContain('@manager')

    const freeNullCard = host.querySelector('[data-task-id="freeform-null"]')
    expect(freeNullCard?.querySelector('[data-slot="stage-chip"]')).toBeNull()

    const freeNamedCard = host.querySelector('[data-task-id="freeform-explicit"]')
    expect(freeNamedCard?.querySelector('[data-slot="stage-chip"]')).toBeNull()
  })
})
