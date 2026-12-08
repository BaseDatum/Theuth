// Board | List toggle visual check, dev only: `bunx vite` then open `/src/dev/tasks-list-fixture.html?mock=1` (`/src/dev/tasks-list-phone.html?mock=1` frames it at 360 px) (dark; `&light`
// for light; `&filter=not-blocked|active|needs-you|not-blocked-prio` starts with that preset, `&filter=review-only|review-blocked|owner|projects|legacy-hide` starts with that show-only selection (`legacy-hide` is the old `hide=` URL, converted on parse),  `&n=500` appends 500 more tasks (the list is virtual: a window of rows renders), `&menu` opens the first row's state menu, `&scroll=PX` scrolls the list pane, `&mascot` adds a stand-in for the shell's floating round button, `&popover` opens the Filters popover (the Filters sheet, with the State/Owner/Project lists, at phone width), `&popover=state|owner|project` that list's popover (desktop); `&view=list|board` forces a view, else the URL carries none and a phone-width window opens the list). The real
// Board on the mock tasks of `tasks/mock.ts` plus a few more so the list scrolls; no engine (discovery `legacy`). Three of the added tasks carry a cost (`cost.fixtures.ts`); `&detail=three|flag|2x` opens that task's full page `/tasks/<id>` for its Task cost block.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { Board } from '@/components/tasks/Board'
import { TaskDetail } from '@/components/tasks/TaskDetail'
import { parseBoardSearch } from '@/components/tasks/boardMemory'
import { FLAGGED_COST, FLAG_7_2, THREE_SESSION_COST, TWO_X_COST, costed } from '@/components/tasks/cost.fixtures'
import { MESH, TASKS } from '@/components/tasks/mock'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
// The tasks, agents and mesh come from the mock (`?mock=1`); any other call (the project list, …) answers empty.
// `session_cost` rejects (no session reported a cost), so the full page's per-session Cost reads "—" instead of `[]`.
const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    name === 'then'
      ? undefined
      : async () => {
          if (name === 'session_cost') throw new Error('no cost reported')
          return []
        },
})
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

// More rows than a screen holds, a child task (parent chip), a long title, and every priority.
const H = 3_600_000
const more = [
  { title: 'Migrate the staging cluster to the new ingress controller and verify every route still answers', state: 'doing', priority: 'urgent' },
  { title: 'Triage the weekend pager alerts', state: 'todo', priority: 'high' },
  { title: 'Draft the onboarding checklist', state: 'todo', priority: 'low' },
  { title: 'Update the status page template', state: 'backlog', priority: 'low' },
  { title: 'Fix typo in the pricing table', state: 'review', priority: 'medium' },
  { title: 'Archive the 2024 incident reports', state: 'done', priority: 'low' },
  { title: 'Cut the 0.9 release branch', state: 'done', priority: 'high' },
  { title: 'Child: update the runbook links', state: 'todo', priority: 'medium', parent: TASKS[0]?.id ?? null },
  // 242: tasks that wait on something: a blocked one, and todo/review ones whose blockers are still open.
  { title: 'Publish the changelog once the release branch is cut', state: 'todo', priority: 'high', blockers: ['0192a000-0000-7000-8000-000000000001'] },
  { title: 'Wait for the vendor to confirm the new rate limits', state: 'blocked', priority: 'urgent', blockers: ['person:vendor'] },
  { title: 'Sign off the pricing page', state: 'review', priority: 'medium', blockers: ['0192a000-0000-7000-8000-000000000103'] },
] as const
more.forEach((m, i) => {
  const base = TASKS[i % TASKS.length]
  if (!base) return
  TASKS.push({
    ...base,
    id: `0192a000-0000-7000-8000-${String(100 + i).padStart(12, '0')}`,
    title: m.title,
    state: m.state,
    priority: m.priority,
    parent: 'parent' in m ? m.parent : null,
    blockers: 'blockers' in m ? [...m.blockers] : [],
    checkout: m.state === 'doing' ? base.checkout : null,
    updated_ms: Date.now() - (i + 1) * 1.7 * H,
  })
})

// 01a24df3: what a task cost. A three-session rollup (17 calls, 182k tokens, 2 children), one the engine flagged (7.2x,
// the pacer incident's shape) and a 2x one with a cost and no flag. `/tasks/<id>` is not routed here: the modal block is
// `&detail=three|flag|2x` here, or the edit dialog of `dev/create-task-fixture.html?mode=edit&cost=three|flag|2x`.
const COSTED = [
  { title: 'Rewrite the release notes across three sessions', state: 'review', cost: THREE_SESSION_COST, flag: undefined },
  { title: 'Review the pacer ticks: 13 ticks in 25 minutes', state: 'review', cost: FLAGGED_COST, flag: FLAG_7_2 },
  { title: 'Tidy the changelog headings', state: 'review', cost: TWO_X_COST, flag: null },
] as const
COSTED.forEach((m, i) => {
  const base = TASKS[i % TASKS.length]
  if (!base) return
  TASKS.push(
    costed(
      { ...base, id: `0192a000-0000-7000-8000-${String(200 + i).padStart(12, '0')}`, title: m.title, state: m.state, parent: null, blockers: [], checkout: null, updated_ms: Date.now() - (i + 1) * 0.4 * H },
      m.cost,
      m.flag,
    ),
  )
})
// The list's columns: children under the first task (progress `2/5`: two done), one task homed on a paired machine
// (muted, its state menu disabled), one with an accent colour.
const parent = TASKS[0]
if (parent) {
  const kid = (n: number, state: Task['state']) => TASKS.push({ ...parent, id: `0192a000-0000-7000-8000-${String(300 + n).padStart(12, '0')}`, title: `Subtask ${n}: ${['wire the flag', 'backfill the rows', 'update the dashboards', 'announce the change'][n % 4]}`, state, parent: parent.id, checkout: null, blockers: [], updated_ms: Date.now() - (n + 1) * H })
  ;(['done', 'done', 'doing', 'todo', 'backlog'] as const).forEach((state, n) => kid(n, state))
}
if (TASKS[3]) TASKS[3] = { ...TASKS[3], home: MESH.peers[0]?.id ?? null }
if (TASKS[4]) TASKS[4] = { ...TASKS[4], accent: 'lapis' }
const bulk = Number(query.get('n') ?? 0)
for (let i = 0; i < bulk; i++) {
  const base = TASKS[i % 9]
  if (base) TASKS.push({ ...base, id: `0192a000-0000-7000-8000-${String(1000 + i).padStart(12, '0')}`, title: `Bulk task ${i}: ${base.title}`, parent: null, priority: (['urgent', 'high', 'medium', 'low'] as const)[i % 4] ?? 'medium', updated_ms: Date.now() - i * 60_000 })
}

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
const FILTERS: Record<string, string> = {
  'not-blocked': '&states=%5B%22backlog%22%2C%22todo%22%2C%22doing%22%2C%22review%22%2C%22done%22%2C%22cancelled%22%5D&unblocked=true',
  active: '&states=%5B%22todo%22%2C%22doing%22%2C%22review%22%5D',
  'needs-you': '&needsYou=true',
  'not-blocked-prio': '&states=%5B%22backlog%22%2C%22todo%22%2C%22doing%22%2C%22review%22%2C%22done%22%2C%22cancelled%22%5D&unblocked=true&prio=%5B%22urgent%22%2C%22high%22%5D',
  'review-only': '&states=%5B%22review%22%5D',
  'review-blocked': '&states=%5B%22review%22%2C%22blocked%22%5D',
  owner: '&states=%5B%22review%22%2C%22blocked%22%5D&owners=%5B%22agent%3Awriter%22%5D',
  projects: '&projects=%5B%22launch%22%5D',
  // The old URL form: `hide=` / `state=` / `agent=` are read as show-only lists and never written back.
  'legacy-hide': '&hide=%5B%22done%22%2C%22cancelled%22%5D&agent=agent%3Aops',
}
const detailRoute = createRoute({ getParentRoute: () => tasks, path: '$id', component: () => <TaskDetail id={detail?.id ?? ''} /> })
const detail = COSTED.map((_, i) => ({ key: ['three', 'flag', '2x'][i], id: `0192a000-0000-7000-8000-${String(200 + i).padStart(12, '0')}` })).find((d) => d.key === query.get('detail'))
const router = createRouter({
  routeTree: root.addChildren([tasks.addChildren([index, detailRoute])]),
  history: createMemoryHistory({ initialEntries: [detail ? `/tasks/${detail.id}` : `/tasks?project=${view ? `&view=${view}` : ''}${FILTERS[query.get('filter') ?? ''] ?? ''}`] }),
})
// `&mascot`: the app shell's floating round button (bottom-right, 48 px, above the page) is not part of this fixture; this stands in for it.
if (query.has('mascot')) {
  const m = document.createElement('div')
  m.style.cssText = 'position:fixed;right:12px;bottom:12px;z-index:60;width:48px;height:48px;border-radius:9999px;background:#161412;color:#fff;display:flex;align-items:center;justify-content:center;border:2px solid #fff'
  document.body.append(m)
}
// `&menu`: the first row's state menu; `&scroll=PX`: the list pane (the first `overflow-y-auto` ancestor of the rows) scrolled.
if (query.has('menu') || query.has('scroll'))
  setTimeout(() => {
    const scroll = Number(query.get('scroll') ?? 0)
    if (scroll) {
      let el = document.querySelector('[data-task-id]')?.parentElement ?? null
      while (el && !/auto|scroll/.test(getComputedStyle(el).overflowY)) el = el.parentElement
      el?.scrollTo({ top: scroll })
    }
    if (query.has('menu')) document.querySelector<HTMLButtonElement>('button[data-slot="state-trigger"]')?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  }, 1500)
// `&popover`: the Filters button; `&popover=state|owner|project`: that show-only list's own button (desktop bar).
if (query.has('popover'))
  setTimeout(() => {
    const list = query.get('popover')
    const buttons = [...document.querySelectorAll<HTMLButtonElement>('button')]
    const target = list ? buttons.find((b) => b.textContent?.toLowerCase().startsWith(list)) : document.querySelector<HTMLButtonElement>('button[aria-label^="Filters"]')
    target?.click()
  }, 1500)

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
