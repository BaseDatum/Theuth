// Pre-flight checklist visual check, dev only: `VITE_ROUTINES_FIXTURE=1 bunx vite` then open
// `/src/dev/routines-preflight-fixture.html?mock=1&page=list` (RoutinesView: `nightly-ops` wears the red Pre-flight failed badge) or
// `?page=detail&name=nightly-ops` (its detail page; the Test button runs the checklist, `&test` presses it). Dark by default, `&light` for light.
// The real RoutinesView / RoutineDetail over the routines fixture's answers; no engine.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { RoutineDetail } from '@/components/routines/RoutineDetail'
import { RoutinesView } from '@/components/routines/RoutinesView'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
localStorage.setItem('routines-fixture', '1')
// The mesh comes from the tasks mock (`&mock=1`); any other call answers empty.
const api = new Proxy({} as Api, { get: (_t, name: string) => (name === 'then' ? undefined : async () => []) })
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
const list = createRoute({ getParentRoute: () => root, path: '/routines', component: RoutinesView })
const detail = createRoute({
  getParentRoute: () => root,
  path: '/routines/$name/$section',
  component: () => <RoutineDetail name={detail.useParams().name} section="overview" chat={undefined} />,
})
const name = query.get('name') ?? 'nightly-ops'
const router = createRouter({
  routeTree: root.addChildren([list, detail]),
  history: createMemoryHistory({ initialEntries: [query.get('page') === 'detail' ? `/routines/${name}/overview` : '/routines'] }),
})
if (query.has('test'))
  setTimeout(() => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === 'Test')?.click(), 1500)

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
