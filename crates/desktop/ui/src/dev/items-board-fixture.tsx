// Items board visual check, dev only: `bunx vite --port <free port>` then open `/src/dev/items-board-fixture.html?mock=1` (dark; `&light` for light;
// `&open=N` opens the N-th row (1-based), `&over=N` shows the drag-over highlight on the N-th row with a task of the first row in flight,
// `&view=board|list` forces another view, `&filter=owner` filters to one owner inside the items). The real Board over a mocked engine: items from
// `items-board-data.ts` (the owner-approved mock's data), tasks from the same rows; `task_update { item }` moves a task between items here.
// Nothing reaches a real engine.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { Board } from '@/components/tasks/Board'
import { parseBoardSearch } from '@/components/tasks/boardMemory'
import { item, task } from '@/components/tasks/items/fixtures'
import { TASKS } from '@/components/tasks/mock'
import type { Item, ItemStatus, Task } from '@/rpc/bindings/method.tasks.output'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { ITEM_DATA } from './items-board-data'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))

const H = 3_600_000
const STATE = { todo: 'todo', blocked: 'blocked', review: 'review', doing: 'doing', done: 'done' } as const
const status = (ts: Task[]): ItemStatus =>
  ts.some((t) => t.state === 'doing') ? 'moving' : ts.some((t) => t.state === 'review') ? 'in_review' : ts.some((t) => t.state === 'blocked') ? 'waiting' : 'ready'

// The task page (`tasks_list`, hierarchy) reads the mock's TASKS; replace them with the items' tasks.
let n = 0
const youIds = new Set<string>()
const built = ITEM_DATA.map(([name, outcome, rows]) => ({
  name,
  outcome,
  tasks: rows.map(([state, owner, you, title]) => {
    const t = task({
      id: `0192a000-0000-7000-8000-${String(5000 + n++).padStart(12, '0')}`,
      title,
      state: STATE[state as keyof typeof STATE],
      owner: { type: 'agent', name: owner },
      project: 'theuth',
      reviewer: { type: 'user' },
      updated_ms: Date.now() - (n % 17) * 1.3 * H,
      checkout: null,
    })
    if (you) youIds.add(t.id)
    return t
  }),
}))
TASKS.length = 0
const items = new Map<string, Item>()
built.forEach((b, i) => {
  const upkeep = b.name === 'Upkeep'
  const id = `0192b000-0000-7000-8000-${String(i + 1).padStart(12, '0')}`
  const it = item({ id, name: b.name, outcome: b.outcome, is_upkeep: upkeep, project: 'theuth', status: b.name === 'Kill switch' ? 'done' : status(b.tasks), closed_ms: b.name === 'Kill switch' ? 1 : null }, b.tasks)
  it.waiting_on_you = it.tasks.filter((t) => youIds.has(t.id)).map((t) => ({ head: 'Needs your review', key: `review:${t.id}`, kind: 'review', since_ms: Date.now() - H, task: t.id, title: t.title })) as Item['waiting_on_you']
  items.set(id, it)
  TASKS.push(...it.tasks)
})
// The engine answers the Upkeep item wherever it sits; the board puts it last.
const list = () => [...items.values()].sort((a, b) => Number(b.is_upkeep) - Number(a.is_upkeep))

const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    name === 'then'
      ? undefined
      : async (...args: unknown[]) => {
          if (name === 'item_list') return list()
          if (name === 'task_update') {
            const [id, patch] = args as [string, { item?: string }]
            const from = [...items.values()].find((i) => i.tasks.some((t) => t.id === id))
            const to = patch.item ? items.get(patch.item) : undefined
            const t = from?.tasks.find((x) => x.id === id)
            if (from && to && t) {
              from.tasks = from.tasks.filter((x) => x.id !== id)
              to.tasks = [...to.tasks, { ...t, item: to.id }]
              for (const i of [from, to]) {
                i.counts = { backlog: 0, todo: 0, doing: 0, review: 0, blocked: 0, done: 0, cancelled: 0 }
                for (const x of i.tasks) i.counts[x.state]++
              }
            }
            return t
          }
          if (name === 'session_cost') throw new Error('no cost reported')
          return []
        },
})
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background">
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const tasks = createRoute({ getParentRoute: () => root, path: '/tasks' })
const index = createRoute({ getParentRoute: () => tasks, path: '/', component: Board, validateSearch: parseBoardSearch })
const view = query.get('view')
const FILTERS: Record<string, string> = { owner: '&owners=%5B%22agent%3Abackend-a%22%5D' }
const router = createRouter({
  routeTree: root.addChildren([tasks.addChildren([index])]),
  history: createMemoryHistory({ initialEntries: [`/tasks?project=theuth${view ? `&view=${view}` : ''}${FILTERS[query.get('filter') ?? ''] ?? ''}`] }),
})

// `&open=N`: the N-th row opened; `&over=N`: a task of the first open row picked up and held over the N-th row (the drop highlight).
const dragEvent = (type: string) => {
  const ev = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(ev, 'dataTransfer', { value: { setData() {}, effectAllowed: '', dropEffect: '' } })
  return ev
}
if (query.has('open') || query.has('over'))
  setTimeout(() => {
    const rows = () => [...document.querySelectorAll<HTMLElement>('[data-item-id]')]
    const open = Number(query.get('open') ?? 0)
    if (open) rows()[open - 1]?.querySelector<HTMLButtonElement>('button[aria-expanded]')?.click()
    const over = Number(query.get('over') ?? 0)
    if (over) {
      const from = rows()[0]
      if (from && from.querySelector('[data-task-id]') === null) from.querySelector<HTMLButtonElement>('button[aria-expanded]')?.click()
      setTimeout(() => {
        rows()[0]?.querySelector('[data-task-id]')?.dispatchEvent(dragEvent('dragstart'))
        rows()[over - 1]?.dispatchEvent(dragEvent('dragover'))
      }, 200)
    }
  }, 1200)

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
