// Visual check for Create Project icon/colour dialog & two-row sidebar session chips.
// Dev only: `bunx vite` then open:
//   /src/dev/sidebar-chips-fixture.html?view=dialog   (create-project dialog; &light for light mode)
//   /src/dev/sidebar-chips-fixture.html?view=sidebar  (sidebar with pinned, active & plain rows; desktop or 390x844)
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { NewProjectDialog } from '@/components/projects/NewProjectDialog'
import { SessionList } from '@/components/sidebar/SessionList'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { usePanes } from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { ProjectStyle, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { empty } from '@/store/reduce'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
const view = query.get('view') ?? 'sidebar'

const NOW = Date.now()
const minsAgo = (m: number) => new Date(NOW - m * 60_000).toISOString()
const hoursAgo = (h: number) => new Date(NOW - h * 3_600_000).toISOString()
const daysAgo = (d: number) => new Date(NOW - d * 86_400_000).toISOString()

const DEFAULT_MODEL = 'anthropic/claude-opus-4-1'

const STYLES: ProjectStyle[] = [
  { name: 'orion', icon: 'Rocket', color: 'lapis' },
  { name: 'theuth', icon: 'Code', color: 'ochre' },
  { name: 'enterprise-platform-migration-v2', icon: 'Server', color: 'malachite' },
  { name: 'design-system', icon: 'FlaskConical', color: 'plum' },
]

const makeSession = (id: string, title: string, opts: Partial<SessionSummary> = {}): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id,
    title,
    created_at: hoursAgo(12),
    updated_at: minsAgo(3),
    finished_at: minsAgo(3),
    tags: [],
    model: DEFAULT_MODEL,
    parent: null,
    name: null,
    effort: null,
    agent: null,
    harness_model: null,
    cwd: null,
    pinned: false,
    archived: false,
    project: null,
    notebook: null,
    retention: 'durable',
    running: false,
    owner: '',
    epoch: 1,
    memory: 'epochs',
    here: true,
    ...opts,
  })

const SESSIONS: SessionSummary[] = [
  // Running turn right now (Active section, 2 rows)
  makeSession('s-run', 'Deploy zero-downtime migration script', {
    project: 'orion',
    memory: 'endless',
    running: true,
    updated_at: minsAgo(1),
    finished_at: minsAgo(1),
    model: 'openai/gpt-5-mini',
  }),
  // Pinned + project with external harness (Pinned section, 2 rows)
  makeSession('s-pin-1', 'Sidebar chip architecture notes', {
    project: 'theuth',
    memory: 'log',
    pinned: true,
    updated_at: hoursAgo(5),
    finished_at: hoursAgo(5),
    agent: 'codex',
    harness_model: 'gpt-5-codex',
  }),
  // Pinned without project (Pinned section, 2 rows, no project chip)
  makeSession('s-pin-2', 'Weekly priorities & open decisions', {
    project: null,
    memory: 'epochs',
    pinned: true,
    updated_at: daysAgo(2),
    finished_at: daysAgo(2),
    model: 'anthropic/claude-sonnet-4-5',
  }),
  // Open in focused pane, long project name that must ellipsize (2 rows)
  makeSession('s-open-1', 'Audit shard rebalance latency spikes', {
    project: 'enterprise-platform-migration-v2',
    memory: 'epochs',
    updated_at: minsAgo(18),
    finished_at: minsAgo(18),
    model: DEFAULT_MODEL,
  }),
  // Open in secondary split pane (2 rows)
  makeSession('s-open-2', 'Token contrast audit for mineral palette', {
    project: 'design-system',
    memory: 'endless',
    updated_at: minsAgo(42),
    finished_at: minsAgo(42),
    model: 'google/gemini-3-pro',
  }),
  // Plain unpinned inactive sessions (1 row each)
  makeSession('s-plain-1', 'Quick regex check for log parser', {
    project: 'orion',
    memory: 'epochs',
    updated_at: hoursAgo(4),
    finished_at: hoursAgo(4),
  }),
  makeSession('s-plain-2', 'Draft changelog for v0.24 release', {
    project: 'theuth',
    memory: 'log',
    updated_at: daysAgo(1),
    finished_at: daysAgo(1),
  }),
  makeSession('s-plain-3', 'Investigate Safari scroll jitter', {
    project: null,
    memory: 'epochs',
    updated_at: daysAgo(3),
    finished_at: daysAgo(3),
  }),
]

const answers: Record<string, (...a: unknown[]) => unknown> = {
  list_sessions: () => SESSIONS,
  list_project_styles: () => STYLES,
  list_agents: () => [],
  projects_list: () => [],
  project_create: (name, description, icon, color, metadata) => ({
    name,
    description,
    status: 'active',
    icon,
    color,
    created_ms: Date.now(),
    metadata: metadata ?? {},
    implicit: false,
  }),
}

const api = new Proxy({} as Api, {
  get: (_t, name: string) => (name === 'then' ? undefined : async (...args: unknown[]) => answers[name]?.(...args) ?? []),
})

active().connection.setState({
  api,
  client: {} as RpcClient,
  info: { default_model: DEFAULT_MODEL, default_effort: null, favorite_models: [] } as never,
  state: 'open',
  discovery: { ...active().connection.getState().discovery, phase: 'legacy' },
})
active().qc.setQueryData(queryKeys.projectStyles, STYLES)
active().qc.setQueryData(queryKeys.sessions, SESSIONS)

useSessions.setState({
  sessions: {
    's-run': { ...empty('s-run'), activity: 'tool', running: true },
  },
  activeSessionsKey: 's-run:1',
})
usePanes.setState({
  leaves: ['s-open-1', 's-open-2'],
  focused: 's-open-1',
  selected: 's-open-1',
})

function DialogPage() {
  const [open, setOpen] = useState(true)
  useEffect(() => {
    const t = setTimeout(() => {
      const input = document.querySelector<HTMLInputElement>('#new-project-name')
      if (input) {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
        setter.call(input, 'Orion')
        input.dispatchEvent(new Event('input', { bubbles: true }))
      }
      document.querySelector<HTMLButtonElement>('[role="radiogroup"][aria-label="Icon"] [role="radio"][aria-label="Rocket"]')?.click()
      document.querySelector<HTMLButtonElement>('[role="radiogroup"][aria-label="Colour"] [role="radio"][aria-label="Lapis"]')?.click()
    }, 100)
    return () => clearTimeout(t)
  }, [])
  return (
    <div className="flex h-dvh w-full items-center justify-center bg-background text-foreground">
      <NewProjectDialog open={open} onOpenChange={setOpen} />
    </div>
  )
}

function SidebarPage() {
  const [scrollEl, setScrollEl] = useState<HTMLDivElement | null>(null)
  const isNarrow = window.innerWidth < 500
  return (
    <div className="flex h-dvh w-full bg-background text-foreground">
      <aside
        data-slot="sidebar"
        className={isNarrow ? 'flex h-full w-full flex-col bg-sidebar text-sidebar-foreground' : 'flex h-full w-[264px] shrink-0 flex-col border-r border-border-subtle bg-sidebar text-sidebar-foreground'}
      >
        <div className="flex items-center justify-between border-b border-border-subtle px-3.5 py-2.5">
          <span className="text-xs font-semibold tracking-wide text-fg-secondary">Chats</span>
          <span className="text-[11px] text-fg-tertiary">{isNarrow ? '390×844' : 'Desktop sidebar'}</span>
        </div>
        <div ref={setScrollEl} className="min-h-0 flex-1 overflow-y-auto py-1">
          <SessionList scrollEl={scrollEl} barEl={null} active="s-open-1" />
        </div>
      </aside>
      {!isNarrow && (
        <main className="flex flex-1 items-center justify-center p-8 text-sm text-fg-tertiary">
          Active panes: Audit shard rebalance latency spikes · Token contrast audit
        </main>
      )}
    </div>
  )
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background text-foreground">
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const index = createRoute({ getParentRoute: () => root, path: '/', component: view === 'dialog' ? DialogPage : SidebarPage })
const chatRoute = createRoute({ getParentRoute: () => root, path: '/c/$session', component: view === 'dialog' ? DialogPage : SidebarPage })
const router = createRouter({ routeTree: root.addChildren([index, chatRoute]), history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
