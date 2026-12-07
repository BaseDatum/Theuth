// Create/edit task modal visual check, dev only: `bunx vite` then open `/src/dev/create-task-fixture.html?mock=1` at a phone-sized
// window (390x844) or a desktop one. Dark by default; `&light`. `&mode=create|edit` (default create); `&band=520` simulates the
// iOS keyboard up (`--visible-band` and `data-keyboard-open`, what lib/viewport.ts writes), no `band` is the full window;
// `&cost=three|flag|2x` gives the edited task a cost (17 calls over three sessions | flagged 7.2x | 2x, no flag); `&more` expands "More options" on a phone; `&focus` focuses the title (the keyboard-up state); `&projects=N` seeds N projects. The real TaskModal on the mock tasks.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { TaskModal } from '@/components/tasks/TaskModal'
import { FLAGGED_COST, FLAG_7_2, THREE_SESSION_COST, TWO_X_COST, costed } from '@/components/tasks/cost.fixtures'
import { TASKS } from '@/components/tasks/mock'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
const html = document.documentElement
html.classList.toggle('dark', !query.has('light'))
const band = query.get('band')
if (band) {
  html.style.setProperty('--visible-band', `${band}px`)
  if (Number(band) < window.innerHeight - 120) html.toggleAttribute('data-keyboard-open', true)
}
// `&projects=N` lists N projects through the sessions' project labels, so the project picker is tall enough to need its height cap.
const projectCount = Number(query.get('projects') ?? 0)
const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    name === 'then' ? undefined : async () => (name === 'list_sessions' ? Array.from({ length: projectCount }, (_, i) => ({ project: `project-${String(i + 1).padStart(2, '0')}` })) : []),
})
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

// The OpenUI devtools bubble (dev builds) floats over the footer; it is not part of the form.
document.head.append(Object.assign(document.createElement('style'), { textContent: '[data-openui-devtools-root]{display:none!important}' }))

const edit = query.get('mode') === 'edit'
const COSTS = { three: [THREE_SESSION_COST, undefined], flag: [FLAGGED_COST, FLAG_7_2], '2x': [TWO_X_COST, null] } as const
const cost = COSTS[query.get('cost') as keyof typeof COSTS]
if (cost && TASKS[2]) TASKS[2] = costed(TASKS[2], cost[0], cost[1])

function Fixture() {
  const [open, setOpen] = useState(true)
  useEffect(() => {
    const t = setTimeout(() => {
      if (query.has('more')) [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === 'More options')?.click()
      if (query.has('focus')) document.querySelector<HTMLInputElement>('input[aria-label="Task title"]')?.focus()
    }, 600)
    return () => clearTimeout(t)
  }, [])
  return edit ? (
    <TaskModal mode="edit" taskId={TASKS[2]?.id ?? null} open={open} onOpenChange={setOpen} />
  ) : (
    <TaskModal mode="create" open={open} onOpenChange={setOpen} project="launch" />
  )
}

// The edit modal links to the full page, so it needs a router.
const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="h-dvh bg-background p-4 text-sm text-fg-secondary">Background page</div>
        <Fixture />
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const router = createRouter({ routeTree: root, history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
