// Library artifact sub-type visual check, dev only: `bunx vite` then open `/src/dev/library-artifacts-fixture.html` (dark; `&light` for light;
// `&step=1` clicks the Artifacts type chip, `&step=2` then the PDF sub-type chip). The real UnifiedLibrary over the real artifactsSource with seeded artifacts of
// mixed kinds; no engine (discovery `legacy`), every other call answers empty.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { UnifiedLibrary } from '@/components/library/UnifiedLibrary'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))

const NOW = Math.floor(Date.now() / 1000)
const seed: [string, Artifact['kind'], string, number | null][] = [
  ['q3-report.pdf', 'pdf', 'Q3 revenue report', 12],
  ['latency.pdf', 'pdf', 'Latency benchmark', 9],
  ['onboarding.pdf', 'pdf', 'Onboarding handbook', 31],
  ['hero.png', 'image', 'Hero mockup', null],
  ['avatar.png', 'image', 'Avatar variants', null],
  ['plan.md', 'markdown', 'Migration plan', null],
  ['notes.md', 'markdown', 'Standup notes', null],
  ['changelog.md', 'markdown', 'Changelog draft', null],
  ['metrics.csv', 'csv', 'Weekly metrics', null],
  ['arch.mmd', 'mermaid', 'Architecture diagram', null],
  ['logo.svg', 'svg', 'Logo', null],
  ['demo.mp4', 'video', 'Demo recording', null],
  ['bracket.glb', 'model', 'Bracket model', null],
]
const artifacts = seed.map(([name, kind, title, pages], i) => ({
  bytes: 40_000 + i * 17_000, call_id: `call-${i}`, created_at: NOW - (i + 1) * 5_400, id: `id${i}`, kind, mime: '', name, origin: null,
  pages, path: '', preview: null, project: i % 2 ? 'theuth' : 'infra', session: `sess-${i}`, source: null, title, version: 1,
})) as unknown as Artifact[]

const api = new Proxy({} as Api, {
  get: (_t, name: string) => (name === 'then' ? undefined : async () => (name === 'list_artifacts' ? artifacts : name === 'terminal_history_list' ? { records: [] } : [])),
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
const library = createRoute({ getParentRoute: () => root, path: '/library', component: UnifiedLibrary })
const router = createRouter({
  routeTree: root.addChildren([library]),
  history: createMemoryHistory({ initialEntries: ['/library'] }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)

// Drive the real chips (headless screenshots cannot click): `step` 1 = Artifacts chip, 2 = also the PDF sub-type chip.
const step = Number(query.get('step') ?? 0)
const click = (sel: string, then: () => void) => {
  const t = setInterval(() => {
    const el = document.querySelector<HTMLButtonElement>(sel)
    if (!el) return
    clearInterval(t)
    el.click()
    setTimeout(then, 100)
  }, 100)
}
if (step >= 1) click('[data-type-chip="artifact"]', () => step >= 2 && click('[data-sub-chip="pdf"]', () => {}))
