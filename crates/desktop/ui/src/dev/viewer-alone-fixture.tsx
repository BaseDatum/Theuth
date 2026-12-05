// Viewer-alone visual check, dev only: `bunx vite` then open `/src/dev/viewer-alone-fixture.html?view=redirect|viewer|origin` (dark; `&light`
// for light). `redirect`: the REAL `/artifacts` redirect into the REAL UnifiedLibrary, i.e. the Library with the Artifacts chip selected.
// `viewer`: the REAL Viewer at `/artifacts/call-1` alone (its Details rail, its own back control to the Library). `origin`: the same opened with
// `?from=library` under the REAL shell band (`LibraryOriginBand`). No engine: a proxy api serves one fake artifact (discovery `legacy`).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { type AnyRoute, Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { Viewer } from '@/components/artifacts/Viewer'
import { UnifiedLibrary } from '@/components/library/UnifiedLibrary'
import { libraryOriginSearch, validateLibrarySearch } from '@/components/library/origin'
import { LibraryOriginBand } from '@/components/nav/SectionBand'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { Route as ArtifactsIndex } from '@/routes/artifacts.index'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
const view = query.get('view') ?? 'redirect'

const NOW = Math.floor(Date.now() / 1000)
const seed: [string, Artifact['kind'], string, number | null][] = [
  ['q3-report.pdf', 'pdf', 'Q3 revenue report', 12],
  ['latency.pdf', 'pdf', 'Latency benchmark report', 9],
  ['hero.png', 'image', 'Hero mockup', null],
  ['plan.md', 'markdown', 'Migration plan', null],
  ['metrics.csv', 'csv', 'Weekly metrics', null],
]
const artifacts = seed.map(([name, kind, title, pages], i) => ({
  bytes: 40_000 + i * 17_000, call_id: `call-${i}`, created_at: NOW - (i + 1) * 5_400, id: `id${i}`, kind, mime: '', name, origin: null,
  pages, path: '', preview: null, project: i % 2 ? 'theuth' : 'infra', session: `sess-${i}`, source: null, title, version: 1,
})) as unknown as Artifact[]
// The viewer's record is a `file`: no bytes to load, so the body is the plain file card beside the real Details rail.
const record = { ...artifacts[0]!, kind: 'file', name: 'q3-report.bin', title: 'Q3 revenue report', call_id: 'call-0' } as Artifact
const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    name === 'then' ? undefined : async () => (name === 'list_artifacts' ? artifacts : name === 'get_artifact' ? record : name === 'terminal_history_list' ? { records: [] } : []),
})
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background">
          <LibraryOriginBand />
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const library = createRoute({ getParentRoute: () => root, path: '/library', validateSearch: validateLibrarySearch, component: UnifiedLibrary })
const index: AnyRoute = createRoute({
  getParentRoute: () => root,
  path: '/artifacts',
  validateSearch: ArtifactsIndex.options.validateSearch as never,
  beforeLoad: ArtifactsIndex.options.beforeLoad as never,
}) as unknown as AnyRoute
const artifact = createRoute({
  getParentRoute: () => root,
  path: '/artifacts/$callId',
  validateSearch: (s: Record<string, unknown>) => libraryOriginSearch(s),
  component: Viewer,
})
const router = createRouter({
  routeTree: root.addChildren([library, index, artifact]),
  history: createMemoryHistory({
    initialEntries: [view === 'redirect' ? '/artifacts' : view === 'origin' ? '/artifacts/call-0?from=library' : '/artifacts/call-0'],
  }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
