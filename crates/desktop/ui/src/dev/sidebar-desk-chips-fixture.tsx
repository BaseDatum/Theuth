// T-823 visual fixture for the left sidebar: desk chips without open-in-pane/window buttons,
// "Agents" section heading on desktop, collapsed rail, and phone sheet (light & dark).
// Dev only: `bunx vite --port 5289 --strictPort` then open:
//   /src/dev/sidebar-desk-chips-fixture.html?mode=expanded&theme=light
//   /src/dev/sidebar-desk-chips-fixture.html?mode=rail&theme=dark
//   /src/dev/sidebar-desk-chips-fixture.html?mode=phone&theme=light  (at 390x844)
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { AppSidebar } from '@/components/sidebar/AppSidebar'
import { keys as taskKeys } from '@/components/tasks/queries'
import { SidebarInset, SidebarProvider, useSidebar } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { usePanes } from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { ProjectStyle, SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { AgentSummary } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { empty } from '@/store/reduce'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
const MODE = query.get('mode') ?? 'expanded'
const THEME = query.get('theme') === 'dark' ? 'dark' : 'light'
document.documentElement.classList.toggle('dark', THEME === 'dark')

const NOW = Date.parse('2026-12-16T23:30:00Z')
const minsAgo = (m: number) => new Date(NOW - m * 60_000).toISOString()
const hoursAgo = (h: number) => new Date(NOW - h * 3_600_000).toISOString()

const makeAgent = (name: string, desk: string | null, status: 'working' | 'idle' = 'idle'): AgentSummary =>
  ({
    desk,
    status,
    file: { name, role: `${name} agent` },
  }) as unknown as AgentSummary

const AGENTS: AgentSummary[] = [
  makeAgent('theuth', 'd-theuth', 'working'),
  makeAgent('research', 'd-research', 'idle'),
  makeAgent('yoda', 'd-yoda', 'idle'),
  makeAgent('scout', 'd-scout', 'working'),
  makeAgent('maya', null, 'idle'),
]

const STYLES: ProjectStyle[] = [
  { name: 'theuth', icon: 'Code', color: 'ochre' },
  { name: 'orion', icon: 'Rocket', color: 'lapis' },
]

const makeSession = (id: string, title: string, opts: Partial<SessionSummary> = {}): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id,
    title,
    created_at: hoursAgo(6),
    updated_at: minsAgo(2),
    finished_at: minsAgo(2),
    tags: [],
    model: 'anthropic/claude-sonnet-4-5',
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
  makeSession('d-theuth', 'theuth', { desk: 'theuth', name: 'theuth', running: true }),
  makeSession('d-research', 'research', { desk: 'research', name: 'research' }),
  makeSession('d-yoda', 'yoda', { desk: 'yoda', name: 'yoda' }),
  makeSession('d-scout', 'scout', { desk: 'scout', name: 'scout', running: true }),
  makeSession('sub-scout-1', 'web-audit', { parent: 'd-scout', name: 'web-audit', running: true }),
  makeSession('s-active', 'Sidebar desk chip polish', { project: 'theuth', running: true, updated_at: minsAgo(1) }),
  makeSession('s-pin', 'Release checklist v0.32', { project: 'orion', pinned: true, updated_at: hoursAgo(2) }),
  makeSession('s-plain', 'Review inbox routing', { project: 'theuth', updated_at: hoursAgo(4) }),
]

const qc = active().qc
qc.setDefaultOptions({ queries: { staleTime: Number.POSITIVE_INFINITY, retry: false } })
qc.setQueryData(taskKeys.agents, AGENTS)
qc.setQueryData(queryKeys.sessions, SESSIONS)
qc.setQueryData(queryKeys.projectStyles, STYLES)

const api = new Proxy({} as Api, {
  get: (_t, name: string) => {
    if (name === 'then') return undefined
    return async () => {
      switch (name) {
        case 'list_sessions':
          return SESSIONS
        case 'agents_list':
          return AGENTS
        case 'list_project_styles':
          return STYLES
        case 'mesh_status':
          return { joined: false, nodes: [], peers: [], self_id: 'local', self_name: 'local' }
        case 'attention_summary':
          return { total: 0, urgent: 0, waiting: 0, lane1: 0 }
        case 'attention_list':
        case 'plugin_surfaces':
        case 'plugin_list':
        case 'profile_offers':
        case 'deck_list':
          return []
        default:
          return name.startsWith('list_') || name.endsWith('_list') || name.endsWith('_surfaces') ? [] : null
      }
    }
  },
})

active().connection.setState({
  api,
  client: {} as RpcClient,
  info: { default_model: 'anthropic/claude-sonnet-4-5', default_effort: null, favorite_models: [] } as never,
  state: 'open',
  discovery: { ...active().connection.getState().discovery, phase: 'legacy' },
})

useSessions.setState({
  sessions: {
    'd-theuth': { ...empty('d-theuth'), running: true },
    'd-scout': { ...empty('d-scout'), running: true },
    's-active': { ...empty('s-active'), activity: 'tool', running: true },
  },
  activeSessionsKey: 'd-theuth:1|d-scout:1|s-active:1',
})
usePanes.setState({ leaves: ['s-active'], focused: 's-active', selected: 's-active' })

function Shell() {
  const { isMobile, setOpenMobile } = useSidebar()
  useEffect(() => {
    if (MODE === 'phone' && isMobile) setOpenMobile(true)
  }, [isMobile, setOpenMobile])
  return (
    <>
      <AppSidebar session="s-active" />
      <SidebarInset className="flex items-center justify-center p-8 text-sm text-fg-tertiary">
        <div className="space-y-1 text-center">
          <p className="font-medium text-foreground">T-823 Sidebar Fixture ({MODE} · {THEME})</p>
          <p>Agents nav row keeps actions; desk chips under Agents heading have none.</p>
        </div>
      </SidebarInset>
    </>
  )
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider rail defaultOpen={MODE !== 'rail'}>
        <Outlet />
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const routes = ['/', '/c/$session', '/attention', '/agents', '/projects', '/tasks', '/library', '/secrets', '/new', '/settings', '/settings/appearance'].map((path) =>
  createRoute({ getParentRoute: () => root, path, component: Shell }),
)
const router = createRouter({
  routeTree: root.addChildren(routes),
  history: createMemoryHistory({ initialEntries: ['/c/s-active'] }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
