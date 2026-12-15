// Item-to-item dependencies visual check, dev only:
//   /src/dev/item-deps-fixture.html?mock=1                (Items board, dark; &light for light; &open=N expands N-th row)
//   /src/dev/item-deps-fixture.html?mock=1&mode=graph     (ItemGraph showing item→item arrows with counts)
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
import { ItemGraph } from '@/components/tasks/graph/ItemGraph'
import { item, task } from '@/components/tasks/items/fixtures'
import { TASKS } from '@/components/tasks/mock'
import type { Api } from '@/rpc/bindings/client'
import type { Item } from '@/rpc/bindings/method.tasks.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))

const H = 3_600_000
const now = Date.now()
let seq = 1
const mkTask = (title: string, state: 'todo' | 'doing' | 'review' | 'blocked' | 'done', owner: string, blockers: string[] = []) =>
  task({
    id: `0192d000-0000-7000-8000-${String(seq++).padStart(12, '0')}`,
    title,
    state,
    owner: { type: 'agent', name: owner },
    project: 'theuth',
    reviewer: { type: 'user' },
    blockers,
    updated_ms: now - seq * H,
    checkout: null,
  })

const tProf1 = mkTask('Built-in profiles for every kind of work', 'doing', 'backend-c')
const tProf2 = mkTask('Profile drafting tool and approval card', 'review', 'backend-c')
const tProf3 = mkTask('Settings › Profiles stacking editor', 'todo', 'frontend')
const tProf4 = mkTask('Tool groups split for real jobs', 'done', 'backend-a')

const tLimits1 = mkTask('Pause active streams on provider rate limit', 'doing', 'backend-a')
const tLimits2 = mkTask('Resume queued turns when reset window passes', 'todo', 'backend-a')

const tGraph1 = mkTask('Graph files, schema validation, and store', 'blocked', 'backend-c', [tProf1.id])
const tGraph2 = mkTask('Agent role bindings and resolver', 'blocked', 'backend-c', [tProf1.id])
const tGraph3 = mkTask('Stage execution transitions and verdicts', 'blocked', 'backend-c', [tProf2.id])
const tGraph4 = mkTask('Filing refusals and built-in briefs', 'blocked', 'backend-a', [tProf2.id])
const tGraph5 = mkTask('Graph picker and stage chips in Tasks UI', 'blocked', 'frontend', [tProf3.id])
const tGraph6 = mkTask('Graph editor approval flow', 'blocked', 'frontend', [tProf3.id])

const tFallback1 = mkTask('Per-agent fallback model chain on 429', 'blocked', 'backend-b', [tLimits1.id])
const tFallback2 = mkTask('Fallback editor in agent settings', 'blocked', 'frontend', [tLimits2.id])

const tBlocked1 = mkTask('Decide retention policy for archived decks', 'blocked', 'eng-lead', ['decision:d-retention'])
const tBlocked2 = mkTask('Wait on legal sign-off for export format', 'blocked', 'eng-lead', ['person:counsel'])

const tUpkeep1 = mkTask('Keep smoke tests green on macOS 15', 'todo', 'qa')

const FIXTURE_ITEMS: Item[] = [
  item(
    {
      id: 'item-tool-profiles',
      name: 'Tool profiles',
      outcome: 'Every agent runs on a stackable tool profile',
      project: 'theuth',
      status: 'moving',
      blocks: [{ item: 'item-task-graphs', name: 'Task graphs', count: 6 }],
    },
    [tProf1, tProf2, tProf3, tProf4],
  ),
  item(
    {
      id: 'item-task-graphs',
      name: 'Task graphs',
      outcome: 'Multi-stage execution graphs with role routing and verdicts',
      project: 'theuth',
      status: 'waiting',
      depends_on: [{ item: 'item-tool-profiles', name: 'Tool profiles', count: 6 }],
    },
    [tGraph1, tGraph2, tGraph3, tGraph4, tGraph5, tGraph6],
  ),
  item(
    {
      id: 'item-usage-limits',
      name: 'Usage limits pause and resume',
      outcome: 'Hitting a provider cap pauses cleanly and resumes automatically',
      project: 'theuth',
      status: 'moving',
      blocks: [{ item: 'item-fallback-models', name: 'Fallback models per agent', count: 2 }],
    },
    [tLimits1, tLimits2],
  ),
  item(
    {
      id: 'item-fallback-models',
      name: 'Fallback models per agent',
      outcome: 'Each agent degrades to its ordered backup model chain',
      project: 'theuth',
      status: 'waiting',
      depends_on: [
        { item: 'item-usage-limits', name: 'Usage limits pause and resume', count: 2 },
        { item: 'item-tool-profiles', name: 'Tool profiles', count: 1 },
      ],
    },
    [tFallback1, tFallback2],
  ),
  item(
    {
      id: 'item-deck-archive',
      name: 'Deck retention & export',
      outcome: 'Clear retention rules for archived decks before public export',
      project: 'theuth',
      status: 'blocked',
    },
    [tBlocked1, tBlocked2],
  ),
  item(
    {
      id: 'item-upkeep',
      name: 'Upkeep',
      outcome: 'Bugs and follow-ups that belong to no item',
      project: 'theuth',
      is_upkeep: true,
      status: 'ready',
    },
    [tUpkeep1],
  ),
]

TASKS.length = 0
for (const it of FIXTURE_ITEMS) TASKS.push(...it.tasks)

const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    name === 'then'
      ? undefined
      : async (...args: unknown[]) => {
          if (name === 'item_list') return FIXTURE_ITEMS
          if (name === 'item_get') {
            const [id] = args as [string]
            return FIXTURE_ITEMS.find((i) => i.id === id) ?? FIXTURE_ITEMS[0]
          }
          if (name === 'session_cost') throw new Error('no cost reported')
          return []
        },
})
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const mode = query.get('mode')

if (mode === 'graph') {
  createRoot(document.getElementById('root') as HTMLElement).render(
    <StrictMode>
      <div className="flex h-dvh w-full flex-col bg-background text-foreground">
        <div className="flex h-11 shrink-0 items-center justify-between border-b border-border-subtle px-4">
          <span className="text-sm font-semibold">theuth · Item dependencies</span>
          <span className="text-xs text-fg-tertiary">{FIXTURE_ITEMS.length} open items</span>
        </div>
        <div className="min-h-0 flex-1">
          <ItemGraph items={FIXTURE_ITEMS} onOpen={() => {}} />
        </div>
      </div>
    </StrictMode>,
  )
} else {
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
  const router = createRouter({
    routeTree: root.addChildren([tasks.addChildren([index])]),
    history: createMemoryHistory({ initialEntries: ['/tasks?project=theuth'] }),
  })
  if (query.has('open'))
    setTimeout(() => {
      const idx = Number(query.get('open') ?? 0)
      const rows = [...document.querySelectorAll<HTMLElement>('[data-item-id]')]
      if (idx > 0) rows[idx - 1]?.querySelector<HTMLButtonElement>('button[aria-expanded]')?.click()
    }, 600)
  createRoot(document.getElementById('root') as HTMLElement).render(
    <StrictMode>
      <QueryClientProvider client={active().qc}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </StrictMode>,
  )
}
