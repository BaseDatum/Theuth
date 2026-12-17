import '../settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { parseDeepLink } from '@/lib/deep-links'
import { DEFAULT_WORKSPACE_ID, DEFAULT_WORKSPACE_NAME, usePanes } from '@/lib/panes'
import type { Item, Task } from '@/rpc/bindings/method.tasks.output'
import { useConnection } from '@/store/connection'
import { parseBoardSearch } from './boardMemory'
import { item, task } from './items/fixtures'

notifyManager.setScheduler(queueMicrotask)

const env = vi.hoisted(() => ({
  tasks: [] as Task[],
  items: [] as Item[],
  projects: ['Theuth', 'command-center', 'ops'] as string[],
  itemGet: vi.fn(),
  itemList: vi.fn(),
}))

vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => false }))
vi.mock('@/rpc/capabilities', () => ({
  useSupported: () => false,
  useQuerySupport: () => true,
}))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('./NewTaskSheet', () => ({ NewTaskSheet: () => null }))
vi.mock('./MoveHome', () => ({ CardMenu: () => null }))
vi.mock('./Queue', () => ({
  QueueBar: () => null,
  QueueList: () => null,
  useQueue: () => ({ total: 0, decisions: 0, reviews: 0, proposed: 0, rows: [] }),
  useQueueOpen: () => [false, () => {}] as const,
}))
vi.mock('./queries', () => {
  const idle = { data: undefined, isPending: false, isError: false }
  return {
    keys: { tasks: ['tasks'] },
    useTasks: (f?: { project?: string | null; engine?: string | null }) => ({
      data: env.tasks.filter(
        (t) =>
          (!f?.project || t.project === f.project) &&
          (!f?.engine || t.where === f.engine),
      ),
      isPending: false,
      isError: false,
    }),
    useAgents: () => ({ ...idle, data: [] }),
    useBoardProjects: () => env.projects,
    useMesh: () => idle,
    useMoveTask: () => ({ mutate: () => {} }),
    useLiveTasks: () => {},
  }
})
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({
    item_get: env.itemGet,
    item_list: env.itemList,
    task_update: vi.fn(),
  }),
}))

const { Board } = await import('./Board')

// jsdom has no layout, and the list view's rows are virtual: give the pane a height.
window.scrollTo = () => {}
for (const prop of ['offsetHeight', 'clientHeight']) {
  Object.defineProperty(window.HTMLElement.prototype, prop, {
    configurable: true,
    get(this: HTMLElement) {
      return this.className.includes('overflow-y-auto') ? 800 : 32
    },
  })
}

const ITEM_E3_ID = '01a27758-e599-70f1-a9d3-a2985edf273d'
const ITEM_OTHER_ID = '01a27758-e599-70f1-a9d3-a2985edf0002'
const BLOCKER_UUID = '00000000-0000-4000-8000-000000000099'

const frontend = { type: 'agent', name: 'frontend' } as const
const backend = { type: 'agent', name: 'backend' } as const

const CC_TASKS: Task[] = [
  task({ id: 'cc-1', title: 'Studio overview card', state: 'doing', owner: frontend, project: 'command-center', item: ITEM_E3_ID }),
  task({ id: 'cc-2', title: 'Studio latency chart', state: 'todo', owner: backend, project: 'command-center', item: ITEM_E3_ID }),
  task({ id: 'cc-3', title: 'Other epic task', state: 'todo', owner: frontend, project: 'command-center', item: ITEM_OTHER_ID }),
]

const THEUTH_TASKS: Task[] = [
  task({ id: BLOCKER_UUID, title: 'Frontend doing task', state: 'doing', owner: frontend, project: 'Theuth', item: 'item-th-1' }),
  task({ id: 'th-blocked', title: 'Frontend blocked task', state: 'blocked', owner: frontend, project: 'Theuth', blockers: ['person:sky'], item: 'item-th-1' }),
  task({ id: 'th-dep-blocked', title: 'Frontend waiting on blocker', state: 'todo', owner: frontend, project: 'Theuth', blockers: [BLOCKER_UUID], item: 'item-th-1' }),
  task({ id: 'th-done', title: 'Frontend shipped feature', state: 'done', owner: frontend, project: 'Theuth', item: 'item-th-1' }),
  task({ id: 'th-cancelled', title: 'Frontend cancelled spike', state: 'cancelled', owner: frontend, project: 'Theuth', item: 'item-th-1' }),
  task({ id: 'th-todo', title: 'Frontend clean todo', state: 'todo', owner: frontend, project: 'Theuth', item: 'item-th-2' }),
  task({ id: 'th-backend-doing', title: 'Backend doing task', state: 'doing', owner: backend, project: 'Theuth', item: 'item-th-2' }),
]

const ITEMS_FIXTURE: Item[] = [
  item({ id: ITEM_E3_ID, key: 'CC-3', name: 'E3: Studio at a glance', project: 'command-center', status: 'moving' }, CC_TASKS.slice(0, 2)),
  item({ id: ITEM_OTHER_ID, key: 'CC-4', name: 'E4: Alerts', project: 'command-center', status: 'ready' }, [CC_TASKS[2]!]),
  item({ id: 'item-th-1', key: 'T-1', name: 'Deep links', project: 'Theuth', status: 'moving' }, THEUTH_TASKS.slice(0, 5)),
  item({ id: 'item-th-2', key: 'T-2', name: 'Other work', project: 'Theuth', status: 'moving' }, THEUTH_TASKS.slice(5)),
]

let cleanup = async () => {}

async function openDeepLinkOnTasksRoute(rawLink: string) {
  const parsed = parseDeepLink(rawLink)
  if (!parsed) throw new Error(`parseDeepLink returned null for ${rawLink}`)

  const rootRoute = createRootRoute({ component: () => createElement(Outlet) })
  const tasksRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: '/tasks/',
    validateSearch: parseBoardSearch,
    component: Board,
  })
  const routeTree = rootRoute.addChildren([tasksRoute])
  const router = createRouter({
    routeTree,
    history: createMemoryHistory({ initialEntries: [parsed.path] }),
  })
  await router.load()

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } })
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await act(async () => {
    root.render(createElement(QueryClientProvider, { client: qc }, createElement(RouterProvider, { router: router as never })))
  })
  await act(async () => void (await new Promise((r) => setTimeout(r, 10))))

  cleanup = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  return { host, router, parsed }
}

const taskIds = (host: HTMLElement) =>
  [...host.querySelectorAll<HTMLElement>('[data-task-id]')].map((el) => el.dataset.taskId)

const statusCount = (host: HTMLElement) =>
  host.querySelector('[data-slot="filter-chips"] [role="status"]')?.textContent?.trim()

const chipsText = (host: HTMLElement) =>
  [...host.querySelectorAll<HTMLButtonElement>('button[aria-label^="Remove filter"]')].map((b) => b.textContent?.trim())

beforeEach(() => {
  localStorage.clear()
  usePanes.setState({
    workspaces: [{ id: DEFAULT_WORKSPACE_ID, name: DEFAULT_WORKSPACE_NAME, status: 'active', projects: null, layout: null }],
    activeWorkspaceId: DEFAULT_WORKSPACE_ID,
  })
  useConnection.setState({
    discovery: { phase: 'legacy', methods: new Set(), topics: new Set() } as never,
    api: { item_get: env.itemGet, item_list: env.itemList } as never,
  })
  env.tasks = [...CC_TASKS, ...THEUTH_TASKS]
  env.items = ITEMS_FIXTURE
  env.itemGet.mockReset().mockImplementation(async (id: string) => {
    const hit = env.items.find((i) => i.id === id || i.key === id)
    if (!hit) throw new Error(`item not found: ${id}`)
    return hit
  })
  env.itemList.mockReset().mockImplementation(async (f?: { project?: string | null }) =>
    env.items.filter((i) => !f?.project || i.project === f.project),
  )
})

afterEach(async () => {
  await cleanup()
  cleanup = async () => {}
  document.body.replaceChildren()
  vi.restoreAllMocks()
})

describe('T-858 deep links on /tasks and theuth://items/<id>', () => {
  test('theuth://items/<id> resolves the item project, opens Items view scoped to it, expands the item, and does not use title search q', async () => {
    const { host } = await openDeepLinkOnTasksRoute(`theuth://items/${ITEM_E3_ID}`)

    await vi.waitFor(() => {
      const section = host.querySelector<HTMLElement>(`[data-item-id="${ITEM_E3_ID}"]`)
      expect(section).not.toBeNull()
      expect(section?.querySelector('button[aria-expanded]')?.getAttribute('aria-expanded')).toBe('true')
    })

    // Scoped to command-center, not defaulted to Theuth.
    expect(env.itemList).toHaveBeenCalledWith({ include_closed: true, project: 'command-center' })
    // Search input must NOT contain the raw UUID.
    const searchInput = host.querySelector<HTMLInputElement>('input[aria-label="Search task titles"]')
    expect(searchInput?.value).toBe('')
    // Item's tasks are visible inside the expanded item.
    expect(taskIds(host)).toEqual(['cc-1', 'cc-2'])
    expect(statusCount(host)).toBe('2 of 3 tasks')
  })

  test('theuth://items/<missing> shows a clear item-not-found state, not a silent empty search', async () => {
    const { host } = await openDeepLinkOnTasksRoute('theuth://items/01a27758-0000-0000-0000-000000000404')

    await vi.waitFor(() => {
      expect(host.querySelector('[data-slot="item-not-found"]')?.textContent).toMatch(/not found/i)
    })
    expect(host.textContent).not.toContain('No item has a task matching these filters')
  })

  test('filter param: project scopes the board to that project', async () => {
    const { host } = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=command-center')
    expect(taskIds(host)).toEqual(['cc-2', 'cc-3', 'cc-1'])
    expect(statusCount(host)).toBe('3 of 3 tasks')
  })

  test('filter param: state supports repeated params (?state=doing&state=blocked) and comma-separated (?state=doing,blocked)', async () => {
    const r1 = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&state=doing&state=blocked')
    expect(taskIds(r1.host)).toEqual([BLOCKER_UUID, 'th-backend-doing', 'th-blocked'])
    expect(chipsText(r1.host)).toContain('state: doing, blocked')
    expect(statusCount(r1.host)).toBe('3 of 6 tasks')
    await cleanup()

    const r2 = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&state=doing,blocked')
    expect(taskIds(r2.host)).toEqual([BLOCKER_UUID, 'th-backend-doing', 'th-blocked'])
    expect(chipsText(r2.host)).toContain('state: doing, blocked')
  })

  test('filter param: item narrows board/list tasks and counts to that item', async () => {
    const { host } = await openDeepLinkOnTasksRoute(`theuth://tasks?view=board&project=command-center&item=${ITEM_E3_ID}`)
    expect(taskIds(host)).toEqual(['cc-2', 'cc-1'])
    expect(statusCount(host)).toBe('2 of 3 tasks')
    expect(chipsText(host).some((c) => c?.startsWith('item:'))).toBe(true)
  })

  test('filter param: owner normalizes bare agent name (owner=frontend -> agent:frontend)', async () => {
    const { host } = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&owner=frontend')
    expect(taskIds(host)).not.toContain('th-backend-doing')
    expect(taskIds(host)).toContain(BLOCKER_UUID)
    expect(taskIds(host)).toContain('th-blocked')
    expect(chipsText(host)).toContain('owner: agent:frontend')
    expect(statusCount(host)).toBe('5 of 6 tasks')
  })

  test('filter param: blocked=true shows only blocked tasks (state=blocked or open blocker); blocked=false hides open blockers', async () => {
    const r1 = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&blocked=true')
    expect(taskIds(r1.host)).toEqual(['th-dep-blocked', 'th-blocked'])
    expect(chipsText(r1.host)).toContain('blocked')
    expect(statusCount(r1.host)).toBe('2 of 6 tasks')
    await cleanup()

    const r2 = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&blocked=false')
    expect(taskIds(r2.host)).not.toContain('th-dep-blocked')
    expect(taskIds(r2.host)).not.toContain('th-blocked')
    expect(taskIds(r2.host)).toContain('th-todo')
    expect(chipsText(r2.host)).toContain('no open blockers')
  })

  test('filter param: view switches between items, board, and list', async () => {
    const rItems = await openDeepLinkOnTasksRoute('theuth://tasks?view=items&project=command-center')
    expect(rItems.host.querySelector('[data-item-id]')).not.toBeNull()
    await cleanup()

    const rBoard = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=command-center')
    expect(rBoard.host.querySelector('section[data-state="todo"]')).not.toBeNull()
    await cleanup()

    const rList = await openDeepLinkOnTasksRoute('theuth://tasks?view=list&project=command-center')
    expect(rList.host.querySelector('ul[aria-label="Tasks"]')).not.toBeNull()
  })

  test('filter param: include-done=false hides done tasks; include-cancelled=true shows cancelled tasks', async () => {
    const rNoDone = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&include-done=false')
    expect(taskIds(rNoDone.host)).not.toContain('th-done')
    expect(rNoDone.host.querySelector('section[data-state="done"]')).toBeNull()
    expect(statusCount(rNoDone.host)).toBe('5 of 6 tasks')
    await cleanup()

    const rCancelled = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&include-cancelled=true')
    expect(taskIds(rCancelled.host)).toContain('th-cancelled')
    expect(rCancelled.host.querySelector('section[data-state="cancelled"]')).not.toBeNull()
    expect(statusCount(rCancelled.host)).toBe('7 of 7 tasks')
  })

  test('filter param: q filters by title and is not dropped', async () => {
    const { host } = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=command-center&q=latency')
    expect(taskIds(host)).toEqual(['cc-2'])
    expect(chipsText(host)).toContain('title “latency”')
    expect(statusCount(host)).toBe('1 of 3 tasks')
  })

  test('combined sample link opens project Theuth with doing/blocked/done states for agent:frontend (board & default items view)', async () => {
    const { host } = await openDeepLinkOnTasksRoute(
      'theuth://tasks?view=board&project=Theuth&state=doing&state=blocked&owner=frontend&include-done=true',
    )
    expect(taskIds(host)).toEqual([BLOCKER_UUID, 'th-blocked', 'th-done'])
    expect(chipsText(host)).toEqual(['state: doing, blocked, done', 'owner: agent:frontend'])
    expect(statusCount(host)).toBe('3 of 6 tasks')
    await cleanup()

    // Without explicit view= (and with fresh device memory), defaults to Items view with the same filters and counts applied.
    localStorage.clear()
    const defaultView = await openDeepLinkOnTasksRoute(
      'theuth://tasks?project=Theuth&state=doing&state=blocked&owner=frontend&include-done=true',
    )
    expect(chipsText(defaultView.host)).toEqual(['state: doing, blocked, done', 'owner: agent:frontend'])
    expect(statusCount(defaultView.host)).toBe('3 of 6 tasks')
    await vi.waitFor(() => {
      const shownItems = [...defaultView.host.querySelectorAll<HTMLElement>('[data-item-id]')].map((el) => el.dataset.itemId)
      expect(shownItems).toEqual(['item-th-1'])
    })
  })

  test('unknown query params warn via console.warn and stay in the URL', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const { router } = await openDeepLinkOnTasksRoute('theuth://tasks?view=board&project=Theuth&mystery=42')
    expect(warn).toHaveBeenCalled()
    expect(router.state.location.href).toContain('mystery=42')
  })
})
