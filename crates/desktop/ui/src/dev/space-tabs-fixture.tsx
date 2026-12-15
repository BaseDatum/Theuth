// Dev fixture for Space tab memory (A -> B -> A) and sidebar picks opening a new tab in the active pane:
// `bunx vite` then open `/src/dev/space-tabs-fixture.html` (dark; `?light` for light).
// Real AppSidebar-style rows (WorkspaceRow + SessionItem + view rows), real WorkspaceHost, real `/c/$session` and
// `/workspace` routes with live Trellis Panes, and StatusBar on a memory router (no engine required).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Link, Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, useRouterState } from '@tanstack/react-router'
import { Feather, Pyramid, Scale } from 'lucide-react'
import { StrictMode, type MouseEvent as ReactMouseEvent } from 'react'
import { createRoot } from 'react-dom/client'
import { projectsKey } from '@/components/projects/list'
import { SessionItem } from '@/components/sidebar/SessionItem'
import { WorkspaceRow } from '@/components/sidebar/Workspaces'
import { WorkspaceHost } from '@/components/sidebar/WorkspaceSwitcher'
import { StatusBar } from '@/components/status/StatusBar'
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem, SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { CHAT, openTabInActivePane, STORAGE_KEY, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY, type WorkspaceRecord } from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import { Route as SessionRoute } from '@/routes/c.$session'
import { Route as WorkspaceRoute } from '@/routes/workspace'
import type { Api } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))

localStorage.removeItem(STORAGE_KEY)
localStorage.removeItem(WORKSPACES_STORAGE_KEY)
localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)

const SESSIONS = [
  { id: 's-design', project: 'Product', title: 'Design review', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T10:00:00Z', updated_at: '2026-12-15T12:00:00Z' },
  { id: 's-tabs', project: 'Product', title: 'Tab memory spec', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T10:10:00Z', updated_at: '2026-12-15T12:10:00Z' },
  { id: 's-release', project: 'Product', title: 'Release checklist', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T10:20:00Z', updated_at: '2026-12-15T12:20:00Z' },
  { id: 's-mobile', project: 'Product', title: 'Mobile QA pass', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T10:30:00Z', updated_at: '2026-12-15T12:30:00Z' },
  { id: 's-perf', project: 'Product', title: 'Perf audit', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T10:40:00Z', updated_at: '2026-12-15T12:32:00Z' },
  { id: 's-onboarding', project: 'Product', title: 'Onboarding copy', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T10:50:00Z', updated_at: '2026-12-15T12:35:00Z' },
  { id: 's-incident', project: 'Ops', title: 'Incident drill', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T11:00:00Z', updated_at: '2026-12-15T12:40:00Z' },
  { id: 's-alerts', project: 'Ops', title: 'Alerting rules', pinned: false, archived: false, tags: [], here: true, owner: '', epoch: 1, running: false, created_at: '2026-12-15T11:15:00Z', updated_at: '2026-12-15T12:45:00Z' },
]

const HISTORY: Record<string, { name: string; project: string | null; user: string; assistant: string }> = {
  's-design': {
    name: 'Design review',
    project: 'Product',
    user: 'Review the workspace tab strip spacing on desktop and iPad.',
    assistant: 'Tabs stay readable with horizontal overflow scroll and always-visible close buttons on touch.',
  },
  's-tabs': {
    name: 'Tab memory spec',
    project: 'Product',
    user: 'Confirm what each Space persists when switching A -> B -> A.',
    assistant: 'Each Space remembers its full panel/tab tree, each panel’s active tab, and the focused pane across restarts.',
  },
  's-release': {
    name: 'Release checklist',
    project: 'Product',
    user: 'List the remaining release gates before shipping.',
    assistant: 'Typecheck, full vitest suite, iOS check, and clean merge-tree against bd/main.',
  },
  's-mobile': {
    name: 'Mobile QA pass',
    project: 'Product',
    user: 'How should sidebar picks behave on iPad vs iPhone?',
    assistant: 'iPad (>= 768px) uses the tabbed pane strip; phone keeps single-pane navigation and closes the sidebar sheet.',
  },
  's-perf': {
    name: 'Perf audit',
    project: 'Product',
    user: 'Check tab strip overflow performance with 6+ open tabs.',
    assistant: 'Horizontal pan-x scrolling stays smooth on touch and desktop with zero layout reflow.',
  },
  's-onboarding': {
    name: 'Onboarding copy',
    project: 'Product',
    user: 'Draft the short tooltip for opening sidebar items in a new tab.',
    assistant: 'Click to open a new tab in the active pane; middle-click or use the row menu to open in a new pane or window.',
  },
  's-incident': {
    name: 'Incident drill',
    project: 'Ops',
    user: 'Run through the Q4 failover tabletop.',
    assistant: 'Primary failover verified in 14 seconds with zero dropped messages.',
  },
  's-alerts': {
    name: 'Alerting rules',
    project: 'Ops',
    user: 'Audit noisy paging thresholds.',
    assistant: 'Raised p99 latency threshold from 400ms to 650ms for batch workers.',
  },
}

const PROJECTS = [
  { name: 'Product', description: 'Product & UI', status: 'active', icon: null, color: 'lapis', metadata: {}, implicit: false },
  { name: 'Ops', description: 'Operations & on-call', status: 'active', icon: null, color: 'carnelian', metadata: {}, implicit: false },
]

const answers: Record<string, (...args: unknown[]) => unknown> = {
  list_sessions: () => SESSIONS,
  project_list: () => PROJECTS,
  a2a_status: () => ({ exports: [] }),
  session_cost: () => null,
  load_session: (id: unknown) => {
    const key = String(id ?? 's-tabs')
    const meta = HISTORY[key] ?? HISTORY['s-tabs']!
    return {
      kind: 'chat',
      observed: null,
      harness_model: null,
      resume: null,
      running: false,
      model: 'claude-sonnet',
      effort: null,
      queued: [],
      undone: 0,
      agent: null,
      name: meta.name,
      parent: null,
      skills: [],
      harness_commands: [],
      context_revision: '1',
      context_editable: true,
      context_reason: null,
      context_estimate: null,
      settled: true,
      todos: null,
      communication: null,
      project: meta.project,
      retention: 'durable',
      history: [
        { context: null, peer: null, role: 'user', text: meta.user, turn: 1 },
        { context: null, peer: null, role: 'assistant', text: meta.assistant, turn: 1 },
      ],
      first_seq: 1,
      more: false,
    }
  },
  list_agents: () => [],
  list_terminals: () => [],
  list_reminders: () => [],
  get_todos: () => ({ version: 1, source: 'native', items: [] }),
  get_always_ask: () => ({ global: [], session: [], inherited: [] }),
  mesh_status: () => ({ self_id: 'self', peers: [] }),
}

const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    name === 'then'
      ? undefined
      : async (...args: unknown[]) => {
          if (name in answers) return answers[name]!(...args)
          throw new Error(`no engine: ${name}`)
        },
})

active().connection.setState({
  api,
  client: {} as RpcClient,
  info: { name: 'Studio Mac' } as Info,
  state: 'open',
  discovery: { ...active().connection.getState().discovery, phase: 'legacy' },
})
active().qc.setQueryData(queryKeys.sessions, SESSIONS)
active().qc.setQueryData(projectsKey, PROJECTS)
for (const s of SESSIONS) {
  active().qc.setQueryData(queryKeys.sessionCost(s.id), {
    total: { returned: [], estimated_for_unavailable: [], unavailable: 0 },
  })
}

const panelLayout = (panelId: string, views: string[], selected: string): NonNullable<WorkspaceRecord['layout']> => ({
  schema: 1,
  root: { kind: 'panel', id: panelId, views, selected },
  floating: [],
  hidden: [],
  views: Object.fromEntries(views.map((id) => [id, { type: CHAT, params: { engine: 'local' } }])),
})

const spaces: WorkspaceRecord[] = [
  {
    id: 'main',
    name: 'Main',
    status: 'active',
    projects: null,
    layout: panelLayout('panel-main', ['s-design'], 's-design'),
    focused: 's-design',
    selected: 's-design',
  },
  {
    id: 'ws-space-a',
    name: 'Space A',
    status: 'active',
    color: 'lapis',
    projects: ['Product'],
    layout: panelLayout('panel-a', ['s-design', 's-tabs', 's-release'], 's-tabs'),
    focused: 's-tabs',
    selected: 's-tabs',
  },
  {
    id: 'ws-space-b',
    name: 'Space B',
    status: 'active',
    color: 'carnelian',
    projects: ['Ops'],
    layout: panelLayout('panel-b', ['s-incident', 's-alerts'], 's-incident'),
    focused: 's-incident',
    selected: 's-incident',
  },
]

usePanes.setState({
  workspaces: spaces,
  activeWorkspaceId: 'ws-space-a',
  leaves: ['s-design', 's-tabs', 's-release'],
  focused: 's-tabs',
  selected: 's-tabs',
})

function FixtureSidebar() {
  const activeSpaceId = usePanes((s) => s.activeWorkspaceId)
  const focused = usePanes((s) => s.focused)
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const activeSpace = usePanes((s) => s.workspaces.find((w) => w.id === activeSpaceId))
  const visibleSessions = SESSIONS.filter((s) => {
    if (!activeSpace || activeSpace.projects === null) return true
    return activeSpace.projects?.includes(s.project)
  })

  const openView = (e: ReactMouseEvent, path: string, title: string) => {
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return
    if (openTabInActivePane({ kind: 'view', path, title }) !== null) {
      e.preventDefault()
    }
  }

  return (
    <aside className="flex w-60 shrink-0 flex-col gap-2 border-r border-border-subtle bg-sidebar p-2">
      <SidebarMenu>
        <WorkspaceRow className="h-9 rounded-[10px] px-2.5" />
        <SidebarMenuItem>
          <SidebarMenuButton asChild isActive={pathname === '/agents'} className="h-9 rounded-[10px] px-2.5">
            <Link to="/agents" data-fixture-nav="agents" onClick={(e) => openView(e, '/agents', 'Agents')}>
              <Feather /> Agents
            </Link>
          </SidebarMenuButton>
        </SidebarMenuItem>
        <SidebarMenuItem>
          <SidebarMenuButton asChild isActive={pathname === '/tasks'} className="h-9 rounded-[10px] px-2.5">
            <Link to="/tasks" data-fixture-nav="tasks" onClick={(e) => openView(e, '/tasks', 'Tasks')}>
              <Pyramid /> Tasks
            </Link>
          </SidebarMenuButton>
        </SidebarMenuItem>
        <SidebarMenuItem>
          <SidebarMenuButton asChild isActive={pathname === '/costs'} className="h-9 rounded-[10px] px-2.5">
            <Link to="/costs" data-fixture-nav="costs" onClick={(e) => openView(e, '/costs', 'Costs')}>
              <Scale /> Costs
            </Link>
          </SidebarMenuButton>
        </SidebarMenuItem>
      </SidebarMenu>
      <div className="px-2 pt-2 text-[11px] font-medium text-fg-tertiary">Chats</div>
      <div className="flex flex-col gap-0.5" data-fixture-sessions="">
        {visibleSessions.map((s) => (
          <SessionItem
            key={s.id}
            id={s.id}
            title={s.title}
            created={s.created_at}
            tags={s.tags}
            pinned={s.pinned}
            archived={s.archived}
            project={s.project}
            owner={s.owner}
            epoch={s.epoch}
            here={s.here}
            running={s.running}
            endless={false}
            subagents={undefined}
            active={focused === s.id}
            selected={false}
            selecting={false}
            select={() => {}}
          />
        ))}
      </div>
    </aside>
  )
}

function SimpleView({ title, body }: { title: string; body: string }) {
  return (
    <div className="flex h-full flex-col gap-3 p-6">
      <h1 className="text-lg font-semibold text-foreground">{title}</h1>
      <p className="text-sm text-fg-secondary">{body}</p>
    </div>
  )
}

const Shell = () => (
  <TooltipProvider>
    <SidebarProvider>
      <WorkspaceHost />
      <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background text-foreground">
        <div className="flex min-h-0 flex-1">
          <FixtureSidebar />
          <main className="flex min-h-0 min-w-0 flex-1 flex-col">
            <Outlet />
          </main>
        </div>
        <StatusBar />
      </div>
    </SidebarProvider>
  </TooltipProvider>
)

const root = createRootRoute({ component: Shell })
const chat = createRoute({ getParentRoute: () => root, path: '/c/$session', component: SessionRoute.options.component })
const workspace = createRoute({ getParentRoute: () => root, path: '/workspace', component: WorkspaceRoute.options.component })
const agents = createRoute({ getParentRoute: () => root, path: '/agents', component: () => <SimpleView title="Agents" body="Agent roster and live runs." /> })
const tasks = createRoute({ getParentRoute: () => root, path: '/tasks', component: () => <SimpleView title="Tasks" body="Project task board." /> })
const costs = createRoute({ getParentRoute: () => root, path: '/costs', component: () => <SimpleView title="Costs" body="Token usage and spend." /> })

const history = createMemoryHistory({ initialEntries: ['/c/s-tabs'] })
const router = createRouter({ routeTree: root.addChildren([chat, workspace, agents, tasks, costs]), history })

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
