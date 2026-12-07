// Visual check, dev only: `bunx vite` then open `/src/dev/narrow-corner-fixture.html` (dark; `?light` for light).
// The real `TabBand` (Settings' top tab band: `SidebarLead` + the category's tabs) and `SectionRow` of the narrow Settings
// layout, on the macOS desktop shell (`__TAURI_INTERNALS__` + a Macintosh UA = `isMacDesktop()`), with three circles
// where the window's traffic lights sit (12 px at x = 13 / 33 / 53, y = 14). Size the window to 720 px for the narrow
// layout (< 768 px: the sidebar is a Sheet) or 1100 px for the wide one; `?sidebar=closed` collapses the wide sidebar.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { Bot, Brain, Eye, FlaskConical, RefreshCw, ShieldCheck } from 'lucide-react'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { SectionRow } from '@/components/nav/SectionRow'
import { TabBand } from '@/components/nav/SectionBand'
import { Sidebar, SidebarInset, SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
// `container()` reads these at render time: the macOS Tauri shell.
Object.assign(window, { __TAURI_INTERNALS__: {} })
// Discovery `legacy`: every method counts as present, so the search trigger shows as it does on a live engine.
active().connection.setState({ state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const TABS = [
  { id: 'sync', label: 'Sync', icon: RefreshCw },
  { id: 'agent', label: 'Agent', icon: Brain },
  { id: 'safety', label: 'Safety', icon: ShieldCheck },
  { id: 'view', label: 'View', icon: Eye },
  { id: 'labs', label: 'Labs', icon: FlaskConical },
  { id: 'robot', label: 'Robot', icon: Bot },
] as const

const Light = ({ left, color }: { left: number; color: string }) => (
  <span aria-hidden className="pointer-events-none fixed z-[100] size-3 rounded-full" style={{ left, top: 14, background: color, boxShadow: 'inset 0 0 0 0.5px rgba(0,0,0,.25)' }} />
)

function Page() {
  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <TabBand tabs={TABS} value="agent" onValueChange={() => {}} inset />
      <SectionRow back={{ to: '/settings', label: 'Back to settings' }} title="Agent" />
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-4 text-sm text-fg-secondary">
        <h3 className="pb-2 text-base font-semibold text-foreground">Defaults</h3>
        <p>Default mode for new chats; each draft can still pick its own mode.</p>
      </div>
    </article>
  )
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider defaultOpen={query.get('sidebar') !== 'closed'}>
        <div className="flex h-dvh w-screen bg-background text-foreground">
          <Sidebar>
            <div className="p-3 pt-14 text-sm text-fg-secondary">Sidebar</div>
          </Sidebar>
          <SidebarInset className="flex min-w-0 flex-1 flex-col">
            <Page />
          </SidebarInset>
        </div>
        <Light left={13} color="#ff5f57" />
        <Light left={33} color="#febc2e" />
        <Light left={53} color="#28c840" />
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
