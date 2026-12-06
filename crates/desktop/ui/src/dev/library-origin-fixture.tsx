// Library origin visual check, dev only: `bunx vite` then open `/src/dev/library-origin-fixture.html?view=library|terminal|whiteboard|artifact|note`
// (dark; `&light` for light). `library`: the REAL UnifiedLibrary restored from `/library?q=type:artifact sub:pdf report` (the Artifacts + PDF
// chips and a query), i.e. what Back lands on. The other views render the REAL shell band (`LibraryOriginBand` -> `LibraryBackBand`, opened with
// `?from=library`) over a REPLICA of the page body (terminal header, whiteboard canvas, artifact bar, note page): the real views need an engine,
// a PTY, tldraw-like canvas and an editor, so only their chrome is mimicked.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { X } from 'lucide-react'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { UnifiedLibrary } from '@/components/library/UnifiedLibrary'
import { libraryOriginSearch, validateLibrarySearch } from '@/components/library/origin'
import { LibraryOriginBand } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
const view = query.get('view') ?? 'library'

const NOW = Math.floor(Date.now() / 1000)
const seed: [string, Artifact['kind'], string, number | null][] = [
  ['q3-report.pdf', 'pdf', 'Q3 revenue report', 12],
  ['latency.pdf', 'pdf', 'Latency benchmark report', 9],
  ['onboarding.pdf', 'pdf', 'Onboarding handbook', 31],
  ['hero.png', 'image', 'Hero mockup', null],
  ['plan.md', 'markdown', 'Migration plan', null],
  ['metrics.csv', 'csv', 'Weekly metrics', null],
]
const artifacts = seed.map(([name, kind, title, pages], i) => ({
  bytes: 40_000 + i * 17_000, call_id: `call-${i}`, created_at: NOW - (i + 1) * 5_400, id: `id${i}`, kind, mime: '', name, origin: null,
  pages, path: '', preview: null, project: i % 2 ? 'theuth' : 'infra', session: `sess-${i}`, source: null, title, version: 1,
})) as unknown as Artifact[]
const api = new Proxy({} as Api, {
  get: (_t, name: string) => (name === 'then' ? undefined : async () => (name === 'list_artifacts' ? artifacts : name === 'terminal_history_list' ? { records: [] } : [])),
})
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

function Terminal() {
  return (
    <div className="flex h-full min-h-0 flex-1 flex-col bg-[#12100e]">
      <header className="flex h-[52px] shrink-0 items-center gap-1 border-b bg-background px-2 text-foreground">
        <span className="min-w-0 flex-1 truncate px-1 text-sm font-medium">This machine terminal</span>
        <X className="mr-1 size-5 text-fg-secondary" aria-hidden />
      </header>
      <pre className="p-4 font-mono text-xs text-[#d6d0c4]">{'sky@mac theuth % cargo test -p artifact\n   Compiling artifact v0.1.0\n    Finished test [unoptimized] in 2.31s\nsky@mac theuth % ▌'}</pre>
    </div>
  )
}
function Whiteboard() {
  return (
    <div className="relative min-h-0 flex-1 bg-layer-1" style={{ backgroundImage: 'radial-gradient(var(--border) 1px, transparent 1px)', backgroundSize: '20px 20px' }}>
      <div className="absolute top-24 left-16 rounded-xl border bg-background p-4 text-sm shadow">Q3 roadmap</div>
      <div className="absolute top-40 left-56 rounded-xl border bg-background p-4 text-sm shadow">Ship Library back</div>
      <span className="absolute top-4 right-4 grid size-11 place-items-center rounded-full border bg-background"><X className="size-4" aria-hidden /></span>
    </div>
  )
}
function ArtifactPage() {
  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionRow>
        <h2 className="min-w-0 flex-1 truncate text-sm font-semibold">Q3 revenue report</h2>
        <span className="text-xs text-fg-tertiary">PDF · 12 pages</span>
      </SectionRow>
      <div className="grid flex-1 place-items-center bg-layer-1 text-sm text-fg-tertiary">PDF preview</div>
    </article>
  )
}
function Note() {
  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionRow>
        <h2 className="min-w-0 flex-1 truncate text-sm font-semibold">Standup notes</h2>
      </SectionRow>
      <div className="mx-auto w-full max-w-2xl flex-1 space-y-3 p-6 text-sm">
        <h1 className="text-2xl font-semibold">Standup notes</h1>
        <p>Back to the Library keeps the Artifacts and PDF chips.</p>
      </div>
    </article>
  )
}
const BODY: Record<string, () => React.JSX.Element> = { terminal: Terminal, whiteboard: Whiteboard, artifact: ArtifactPage, note: Note }
const PATH: Record<string, string> = {
  terminal: '/terminal/self/term-1',
  whiteboard: '/whiteboards/w1',
  artifact: '/artifacts/call-1',
  note: '/notes/n1',
}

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
const page = createRoute({
  getParentRoute: () => root,
  path: '$',
  validateSearch: (s: Record<string, unknown>) => libraryOriginSearch(s),
  component: BODY[view] ?? Terminal,
})
const router = createRouter({
  routeTree: root.addChildren([library, page]),
  history: createMemoryHistory({
    initialEntries: [view === 'library' ? '/library?q=type%3Aartifact+sub%3Apdf+report' : `${PATH[view] ?? PATH.terminal}?from=library`],
  }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
